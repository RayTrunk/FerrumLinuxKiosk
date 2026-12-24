//! Chrome DevTools Protocol over the pipe of `--remote-debugging-pipe`. No network port is involved.
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug)]
pub struct Event {
    pub method: String,
    pub params: Value,
    pub session: String,
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

#[derive(Clone)]
pub struct Cdp {
    out: mpsc::UnboundedSender<Vec<u8>>,
    last_id: Arc<AtomicU64>,
    waiting: Waiting,
}

/// Both ends are close-on-exec and above 9, so that they cannot collide with the fixed numbers 3 and 4.
fn high_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let low = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    let mut high = Vec::new();
    for fd in &low {
        let new = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if new < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        high.push(unsafe { OwnedFd::from_raw_fd(new) });
    }
    let write = high.pop().context("pipe")?;
    Ok((high.pop().context("pipe")?, write))
}

impl Cdp {
    /// Starts the browser, which reads commands from descriptor 3 and writes to descriptor 4.
    pub fn launch(mut command: Command) -> Result<(Child, Cdp, mpsc::UnboundedReceiver<Event>)> {
        let (child_in, our_out) = high_pipe()?;
        let (our_in, child_out) = high_pipe()?;
        let (read, write) = (child_in.as_raw_fd(), child_out.as_raw_fd());
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.kill_on_drop(true).spawn().context("starting the browser")?;
        drop((child_in, child_out));

        let (out, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
        let mut writer = pipe::Sender::from_owned_fd(our_out)?;
        tokio::spawn(async move {
            while let Some(mut message) = queue.recv().await {
                message.push(0);
                if writer.write_all(&message).await.is_err() {
                    break;
                }
            }
        });

        let (events, receiver) = mpsc::unbounded_channel();
        let waiting = Waiting::default();
        let answers = waiting.clone();
        let mut reader = BufReader::new(pipe::Receiver::from_owned_fd(our_in)?);
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            while matches!(reader.read_until(0, &mut buffer).await, Ok(n) if n > 0) {
                if buffer.last() == Some(&0) {
                    buffer.pop();
                }
                let message = serde_json::from_slice::<Value>(&buffer).unwrap_or_default();
                buffer.clear();
                if let Some(id) = message["id"].as_u64() {
                    if let Some(sender) = answers.lock().unwrap().remove(&id) {
                        let _ = sender.send(match message.get("error") {
                            Some(error) => Err(anyhow!("{}", error["message"].as_str().unwrap_or("unknown error"))),
                            None => Ok(message["result"].clone()),
                        });
                    }
                } else if let Some(method) = message["method"].as_str() {
                    let _ = events.send(Event {
                        method: method.into(),
                        params: message["params"].clone(),
                        session: message["sessionId"].as_str().unwrap_or("").into(),
                    });
                }
            }
            answers.lock().unwrap().clear();
        });
        let cdp = Cdp {
            out,
            last_id: Arc::default(),
            waiting,
        };
        Ok((child, cdp, receiver))
    }

    fn post(&self, id: u64, session: &str, method: &str, params: Value) {
        let mut message = json!({"id": id, "method": method, "params": params});
        if !session.is_empty() {
            message["sessionId"] = session.into();
        }
        let _ = self.out.send(message.to_string().into_bytes());
    }

    fn id(&self) -> u64 {
        self.last_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Sends a command without waiting for the answer. An empty session addresses the browser itself.
    pub fn send(&self, session: &str, method: &str, params: Value) {
        self.post(self.id(), session, method, params);
    }

    pub async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        let (sender, receiver) = oneshot::channel();
        let id = self.id();
        self.waiting.lock().unwrap().insert(id, sender);
        self.post(id, session, method, params);
        let answer = tokio::time::timeout(Duration::from_secs(30), receiver).await;
        self.waiting.lock().unwrap().remove(&id);
        answer.context("no answer from the browser")?.context("the browser is gone")?
    }
}
