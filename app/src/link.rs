//! The session's side of the connection to the agent.
use crate::hardware::Report;
use crate::page::State;
use crate::session::Control;
use crate::settings::Settings;
use crate::wire::{receive, send, Hello, Request, Status, Task, ToAgent, ToSession};
use anyhow::Result;
use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot, watch};

pub struct Link {
    pub socket: PathBuf,
    pub settings: watch::Sender<(u64, Settings)>,
    pub control: mpsc::Sender<Control>,
    pub reports: watch::Receiver<Report>,
    pub pages: watch::Receiver<State>,
    pub keys: mpsc::Receiver<String>,
    pub browser_version: String,
    /// Questions of the settings screen. Without an agent they get no answer.
    pub questions: mpsc::Receiver<(Request, oneshot::Sender<Value>)>,
    pub keyboard_visible: watch::Receiver<bool>,
    /// For the event log. They wait for the agent while it is not there.
    pub notes: mpsc::Receiver<String>,
}

impl Link {
    /// Without the agent the last settings stay in effect.
    pub async fn run(mut self) {
        loop {
            if let Ok(stream) = UnixStream::connect(&self.socket).await {
                if let Err(error) = self.talk(stream).await {
                    eprintln!("[flk] Connection to the agent: {error:#}");
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            while self.keys.try_recv().is_ok() {}
            while self.questions.try_recv().is_ok() {}
        }
    }

    fn status(&mut self) -> Status {
        let hardware = self.reports.borrow_and_update().clone();
        let (page_state, page_error) = match &*self.pages.borrow_and_update() {
            State::None => ("none", None),
            State::Connecting => ("connecting", None),
            State::Ok => ("ok", None),
            State::Unreachable(why) => ("unreachable", Some(why.clone())),
        };
        Status {
            applied: hardware.applied,
            error: hardware.error,
            page_state: page_state.into(),
            page_error,
            browser_version: self.browser_version.clone(),
            display: hardware.display,
            audio_output: hardware.audio_output,
            touch: hardware.touch,
            keyboard_visible: *self.keyboard_visible.borrow_and_update(),
        }
    }

    async fn talk(&mut self, stream: UnixStream) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        send(&mut writer, &Hello::Session).await?;
        let (incoming, mut messages) = mpsc::channel::<Result<ToSession>>(8);
        let reading = tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            while let Some(message) = receive(&mut reader).await.transpose() {
                let failed = message.is_err();
                if incoming.send(message).await.is_err() || failed {
                    break;
                }
            }
        });
        let (done, mut results) = mpsc::unbounded_channel();
        let mut last = None;
        let (mut asked, mut last_question) = (HashMap::new(), 0);
        let result = loop {
            let status = self.status();
            if last.as_ref() != Some(&status) {
                send(&mut writer, &ToAgent::Status(Box::new(status.clone()))).await?;
                last = Some(status);
            }
            tokio::select! {
                message = messages.recv() => match message {
                    Some(Ok(ToSession::Settings { seq, settings })) => { let _ = self.settings.send((seq, settings)); }
                    Some(Ok(ToSession::Do { id, task })) => self.start(id, task, done.clone()),
                    Some(Ok(ToSession::Answer { id, answer })) => {
                        if let Some(reply) = asked.remove(&id) {
                            let _: Result<(), Value> = oneshot::Sender::send(reply, answer);
                        }
                    }
                    Some(Err(error)) => break Err(error),
                    None => break Ok(()),
                },
                Some(result) = results.recv() => send(&mut writer, &result).await?,
                Some(note) = self.notes.recv() => send(&mut writer, &ToAgent::Note(note)).await?,
                Some(key) = self.keys.recv() => send(&mut writer, &ToAgent::Key(key)).await?,
                Some((request, reply)) = self.questions.recv() => {
                    last_question += 1;
                    asked.insert(last_question, reply);
                    send(&mut writer, &ToAgent::Request { id: last_question, request }).await?;
                }
                _ = self.keyboard_visible.changed() => {}
                _ = self.reports.changed() => {}
                _ = self.pages.changed() => {}
            }
        };
        reading.abort();
        result
    }

    fn start(&self, id: u64, task: Task, done: mpsc::UnboundedSender<ToAgent>) {
        if task == Task::Screenshot {
            tokio::task::spawn_blocking(move || {
                let (error, image) = match crate::screen::capture() {
                    Ok(picture) => (None, Some(BASE64_STANDARD.encode(picture))),
                    Err(why) => (Some(format!("{why:#}")), None),
                };
                let _ = done.send(ToAgent::Done { id, error, image });
            });
            return;
        }
        let (reply, answer) = oneshot::channel();
        let (request, answer) = match task {
            Task::Reload => (Control::Reload(reply), Some(answer)),
            Task::RestartBrowser => (Control::RestartBrowser, None),
            Task::Identify(seconds) => (Control::Identify(seconds), None),
            Task::Screenshot => return,
        };
        let accepted = self.control.try_send(request).is_ok();
        tokio::spawn(async move {
            let error = match answer {
                _ if !accepted => Some("the browser is not ready"),
                Some(answer) => match answer.await {
                    Ok(true) => None,
                    Ok(false) => Some("no page is configured"),
                    Err(_) => Some("the browser is not ready"),
                },
                None => None,
            };
            let _ = done.send(ToAgent::Done {
                id,
                error: error.map(Into::into),
                image: None,
            });
        });
    }
}
