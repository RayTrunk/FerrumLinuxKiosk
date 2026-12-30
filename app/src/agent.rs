//! `flk agent`: takes settings and commands from the server and from `flk ctl`, passes them to
//! the session next to the browser and reports the state of the device.
use crate::config::{parse_shell, replace_file, write_shell, Engine};
use crate::control::{Command, Core, Overrides, Source};
use crate::events::Events;
use crate::pin::{Check, PinLock};
use crate::schedule::Moment;
use crate::settings::Settings;
use crate::telemetry::Sampler;
use crate::wire::{receive, send, Hello, Request, Status, Task, ToAgent, ToSession};
use crate::{mqtt, pair, tv};
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};

/// Characters of the log in one answer.
const LOG_LENGTH: usize = 4000;
const TICK: Duration = Duration::from_secs(1);
/// A new version of the app or the browser has proven itself after this time.
const PROOF_TIME: Duration = Duration::from_secs(120);
const REPORT_INTERVAL: Duration = Duration::from_secs(30);
/// How long a command may take until its sender gets an answer.
const PATIENCE: Duration = Duration::from_secs(8);
/// A new resolution or rotation has to be confirmed within this time.
const TRIAL_TIME: Duration = Duration::from_secs(16);
/// The settings screen asks for the state every other second while it is open.
const UNLOCK_TIME: Duration = Duration::from_secs(30);

pub struct Options {
    pub conf: PathBuf,
    /// Partition that keeps its content, with the folders `certs` and `state`.
    pub data: PathBuf,
    /// Is empty after a restart of the device.
    pub run: PathBuf,
    /// Folder for policies of Chromium.
    pub policies: PathBuf,
    pub systemctl: String,
    /// Scripts that are told that the new version works.
    pub good: Vec<String>,
    pub proof_time: Duration,
    /// The user that may act as the session.
    pub kiosk_uid: u32,
    /// The user that may give commands.
    pub admin_uid: u32,
    /// Is different after every start of the device.
    pub boot_id: String,
}

impl Options {
    pub fn device() -> Self {
        let users = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        let uid = users
            .lines()
            .find_map(|l| l.strip_prefix("kiosk:")?.split(':').nth(1)?.parse().ok());
        Options {
            conf: crate::config::CONF_PATH.into(),
            data: "/data".into(),
            run: "/run/flk".into(),
            policies: "/etc/chromium/policies/managed".into(),
            systemctl: "systemctl".into(),
            good: ["flk-app", "flk-browser"].map(|name| format!("/usr/local/sbin/{name}")).into(),
            proof_time: PROOF_TIME,
            kiosk_uid: uid.unwrap_or(0),
            admin_uid: 0,
            boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap_or_default()
                .trim()
                .into(),
        }
    }
}

pub enum Event {
    /// Topic without the part that names the device.
    Message {
        topic: String,
        payload: Vec<u8>,
        /// The broker had stored it before this connection.
        resent: bool,
    },
    /// The connection to the server has changed.
    Online,
    Paired(pair::Access, oneshot::Sender<Result<()>>),
    Local(Hello, oneshot::Sender<Value>),
    SessionStarted(u64, mpsc::UnboundedSender<ToSession>),
    Session(u64, ToAgent),
    SessionEnded(u64),
}

type Answer = Pin<Box<dyn Future<Output = Value> + Send>>;

fn now(answer: Value) -> Answer {
    Box::pin(std::future::ready(answer))
}

struct Agent {
    options: Options,
    core: Core,
    identity: Value,
    settings: Settings,
    /// The commands as they are in the file that survives a restart of the agent.
    saved: Overrides,
    seq: u64,
    display_on: Option<bool>,
    session: Option<(u64, mpsc::UnboundedSender<ToSession>)>,
    status: watch::Sender<Option<Status>>,
    waiting: HashMap<u64, oneshot::Sender<Result<Option<String>, String>>>,
    last_task: u64,
    pin: PinLock,
    /// Until when the settings screen may change something.
    unlocked: Option<Instant>,
    /// What applies again if nobody confirms the new settings.
    trial: Option<(Core, Instant)>,
    /// Since when the app and the browser have been working without a break.
    works_since: [Option<Instant>; 2],
    proven: [bool; 2],
    broker: Option<mqtt::Broker>,
    events: mpsc::Sender<Event>,
    sampler: Sampler,
    log: Events,
    /// A session has ended since the agent started.
    session_lost: bool,
}

/// Runs until `stop` is ready.
pub async fn run(options: Options, stop: impl Future<Output = ()>) -> Result<()> {
    let mut stop = std::pin::pin!(stop);
    let (events, mut queue) = mpsc::channel(64);
    listen(&options, events.clone())?;
    let mut agent = Agent::new(options, events);
    agent.refresh();
    agent.write_policy();
    // The settings screen must work even if the connection is configured wrongly.
    if let Err(error) = agent.connect() {
        eprintln!("[flk] Connecting to the server: {error:#}");
    }
    notify("READY=1");

    let mut tick = tokio::time::interval(TICK);
    let mut report = tokio::time::interval(REPORT_INTERVAL);
    loop {
        tokio::select! {
            () = &mut stop => {
                agent.stop();
                return Ok(());
            }
            event = queue.recv() => if let Some(event) = event { agent.handle(event) },
            _ = tick.tick() => {
                if agent.trial.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
                    agent.end_trial(false);
                }
                agent.refresh();
                agent.prove();
                agent.log.tick();
                notify("WATCHDOG=1");
            }
            _ = report.tick() => agent.report(),
        }
    }
}

fn listen(options: &Options, events: mpsc::Sender<Event>) -> Result<()> {
    let path = options.run.join("agent.sock");
    std::fs::create_dir_all(&options.run)?;
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("opening {}", path.display()))?;
    // Everybody may connect, `serve` checks who it is.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    let users = (options.kiosk_uid, options.admin_uid);
    tokio::spawn(async move {
        let mut id = 0;
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    id += 1;
                    let events = events.clone();
                    tokio::spawn(async move {
                        if let Err(error) = serve(stream, id, users, events).await {
                            eprintln!("[flk] Local connection: {error:#}");
                        }
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    });
    Ok(())
}

async fn serve(stream: UnixStream, id: u64, (kiosk, admin): (u32, u32), events: mpsc::Sender<Event>) -> Result<()> {
    let uid = stream.peer_cred()?.uid();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let hello = tokio::time::timeout(PATIENCE, receive(&mut reader)).await.context("no request")??;
    match hello {
        None => {}
        Some(Hello::Session) if uid == kiosk => {
            let (out, mut messages) = mpsc::unbounded_channel();
            events.send(Event::SessionStarted(id, out)).await?;
            let writing = tokio::spawn(async move {
                while let Some(message) = messages.recv().await {
                    if send(&mut writer, &message).await.is_err() {
                        break;
                    }
                }
            });
            let result = loop {
                match receive(&mut reader).await {
                    Ok(Some(message)) => events.send(Event::Session(id, message)).await?,
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                }
            };
            writing.abort();
            events.send(Event::SessionEnded(id)).await?;
            return result;
        }
        Some(request) if uid == admin && !matches!(request, Hello::Session) => {
            let (reply, answer) = oneshot::channel();
            events.send(Event::Local(request, reply)).await?;
            send(&mut writer, &answer.await?).await?;
        }
        Some(_) => send(&mut writer, &json!({"ok": false, "detail": "not permitted, run it as root"})).await?,
    }
    Ok(())
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_default()).unwrap_or_default()
}

impl Agent {
    fn new(options: Options, events: mpsc::Sender<Event>) -> Self {
        let values = parse_shell(&std::fs::read_to_string(&options.conf).unwrap_or_default());
        let server = read_json(options.data.join("state/desired-config.json"));
        let overrides = serde_json::from_value(read_json(options.run.join("overrides.json"))).unwrap_or_default();
        let mut identity = read_json(options.data.join("identity.json"));
        if !identity["device_id"].is_string() {
            let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
            identity = json!({"device_id": name.trim(), "interface": "unknown", "mac": "00:00:00:00:00:00"});
        }
        let mut core = Core::new(values, server.as_object().cloned().unwrap_or_default(), overrides);
        let settings = core.settings(Moment::now());
        let pin = PinLock::load(options.data.join("state/pin.json"));
        let log = Events::start(options.data.join("state"), options.boot_id.clone(), env!("CARGO_PKG_VERSION"));
        Agent {
            options,
            core,
            identity,
            settings,
            saved: Overrides::default(),
            seq: 1,
            display_on: None,
            session: None,
            status: watch::channel(None).0,
            waiting: HashMap::new(),
            last_task: 0,
            pin,
            unlocked: None,
            trial: None,
            works_since: [None; 2],
            proven: [false; 2],
            broker: None,
            events,
            sampler: Sampler::default(),
            log,
            session_lost: false,
        }
    }

    /// Scripts that restart the device leave a reason for the log.
    fn restart_reason(&self) -> PathBuf {
        self.options.run.join("restart-reason")
    }

    fn stop(&mut self) {
        let reason = std::fs::read_to_string(self.restart_reason()).unwrap_or_default();
        self.log.stop(&reason);
    }

    /// Passes on what is new since the last call.
    fn refresh(&mut self) {
        let moment = Moment::now();
        let on = self.core.display_on(moment);
        let settings = self.core.settings(moment);
        if settings != self.settings {
            self.settings = settings;
            self.seq += 1;
            self.send_settings();
        }
        if self.display_on != Some(on) {
            println!("[flk] Display {}", if on { "on" } else { "off" });
            self.display_on = Some(on);
            tokio::spawn(tv::switch(self.core.config(), on));
        }
        if self.core.overrides != self.saved {
            self.saved = self.core.overrides.clone();
            let text = serde_json::to_string(&self.core.overrides).unwrap_or_default();
            if let Err(error) = replace_file(&self.options.run.join("overrides.json"), &text) {
                eprintln!("[flk] Saving the command: {error:#}");
            }
        }
    }

    /// Notices when a new version has been working for a while, see flk-app and flk-browser.
    fn prove(&mut self) {
        let status = self.status.borrow().clone();
        let no_display = status.as_ref().is_some_and(|s| s.display.is_none());
        let shows = status
            .as_ref()
            .is_some_and(|s| !["", "connecting"].contains(&s.page_state.as_str()));
        // Cog has no session that reports. Without a display the browser does not start at all.
        let app = self.core.config().engine == Engine::Cog || shows || no_display;
        let flag = self.options.run.join("no-display");
        if no_display != flag.exists() {
            let _ = if no_display {
                std::fs::write(flag, "")
            } else {
                std::fs::remove_file(flag)
            };
        }
        for (i, works) in [app, shows].into_iter().enumerate() {
            let since = &mut self.works_since[i];
            *since = works.then(|| since.unwrap_or_else(Instant::now));
            if !self.proven[i] && since.is_some_and(|s| s.elapsed() >= self.options.proof_time) {
                self.proven[i] = true;
                let run = tokio::process::Command::new(&self.options.good[i])
                    .arg("good")
                    .stdin(Stdio::null())
                    .status();
                tokio::spawn(async move {
                    if let Err(error) = run.await {
                        eprintln!("[flk] Confirming the version: {error}");
                    }
                });
            }
        }
    }

    fn send_settings(&self) {
        if let Some((_, session)) = &self.session {
            let _ = session.send(ToSession::Settings {
                seq: self.seq,
                settings: self.settings.clone(),
            });
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Message { topic, payload, resent } => {
                let source = if resent { Source::Resent } else { Source::Server };
                let answer = match serde_json::from_slice::<Value>(&payload) {
                    Ok(Value::Object(message)) if topic == "config" => self.configure(&message, source),
                    Ok(message @ Value::Object(_)) => self.command(&message),
                    _ => now(json!({"ok": false, "detail": "the message is not a JSON object"})),
                };
                if let Some(broker) = self.broker.clone() {
                    tokio::spawn(async move { broker.publish("cmd/ack", &answer.await, false) });
                }
                self.report();
            }
            Event::Online => self.report(),
            Event::Paired(access, reply) => {
                let _ = reply.send(self.use_server(access));
            }
            Event::Local(request, reply) => {
                let answer = match request {
                    Hello::Status | Hello::Session => now(self.state()),
                    Hello::Config(message) => self.configure(&message, Source::Local),
                    Hello::Command(message) => self.command(&message),
                    Hello::Pair { server, code } => self.pair(server, code),
                    Hello::Unpair => self.unpair(),
                };
                tokio::spawn(async move { reply.send(answer.await) });
                self.report();
            }
            Event::SessionStarted(id, out) => {
                if std::mem::take(&mut self.session_lost) {
                    self.log.note("The browser session started again");
                }
                self.unlocked = None;
                self.session = Some((id, out));
                self.send_settings();
            }
            Event::SessionEnded(id) if self.is_session(id) => {
                self.session = None;
                self.session_lost = true;
                self.waiting.clear();
                self.status.send_replace(None);
                self.report();
            }
            Event::Session(id, message) if self.is_session(id) => match message {
                ToAgent::Status(status) => {
                    self.status.send_replace(Some(*status));
                    self.report();
                }
                ToAgent::Done { id, error, image } => {
                    if let Some(waiting) = self.waiting.remove(&id) {
                        let _ = waiting.send(error.map_or(Ok(image), Err));
                    }
                }
                ToAgent::Key(key) => self.volume_key(&key),
                ToAgent::Note(text) => self.log.note(&text),
                ToAgent::Request { id, request } => {
                    let answer = self.screen(request);
                    if let Some((_, session)) = &self.session {
                        let session = session.clone();
                        tokio::spawn(async move { session.send(ToSession::Answer { id, answer: answer.await }) });
                    }
                }
            },
            Event::Session(..) | Event::SessionEnded(_) => {}
        }
    }

    fn is_session(&self, id: u64) -> bool {
        self.session.as_ref().is_some_and(|(current, _)| *current == id)
    }

    fn volume_key(&mut self, key: &str) {
        if !self.core.config().local_volume_keys {
            return;
        }
        match key {
            "volume_up" => drop(self.core.change_volume(5)),
            "volume_down" => drop(self.core.change_volume(-5)),
            "mute" => self.core.mute(!self.core.config().muted),
            _ => return,
        }
        self.refresh();
        self.report();
    }

    /// Serves the settings screen.
    fn screen(&mut self, request: Request) -> Answer {
        let open = self.unlocked.is_some_and(|until| Instant::now() < until);
        match request {
            Request::Open if self.pin.is_set() => now(json!({"ok": false, "why": "pin"})),
            // Without a PIN only a device that still shows nothing can be set up.
            Request::Open if self.core.config().url.is_some() => now(json!({"ok": false, "why": "no_pin"})),
            Request::Open => self.unlock(),
            Request::Unlock { pin } => match self.pin.check(&pin) {
                Check::Right => self.unlock(),
                Check::Wrong(left) => now(json!({"ok": false, "why": "wrong", "left": left})),
                Check::Locked(seconds) => now(json!({"ok": false, "why": "locked", "seconds": seconds})),
            },
            Request::Close => {
                self.unlocked = None;
                self.end_trial(false);
                now(json!({"ok": true}))
            }
            _ if !open => now(json!({"ok": false, "why": "closed"})),
            Request::State => self.unlock(),
            Request::Config { fields, trial } => self.change(&fields, Source::Local, trial),
            Request::Keep(keep) => now(json!({"ok": self.end_trial(keep)})),
            Request::Command(message) => self.command(&message),
            Request::Pair { server, code } => self.pair(server, code),
            Request::Unpair => self.unpair(),
        }
    }

    fn device_id(&self) -> String {
        self.identity["device_id"].as_str().unwrap_or("unknown").into()
    }

    fn connect(&mut self) -> Result<()> {
        if let Some(broker) = self.broker.take() {
            broker.close();
        }
        let certs = self.options.data.join("certs");
        self.broker = mqtt::connect(&self.core.values, &self.device_id(), &certs, self.events.clone())?;
        Ok(())
    }

    fn pair(&self, server: String, code: String) -> Answer {
        let (id, events) = (self.device_id(), self.events.clone());
        Box::pin(async move {
            let result = async {
                let access = pair::pair(&server, &code, &id).await?;
                let (reply, done) = oneshot::channel();
                events.send(Event::Paired(access, reply)).await?;
                done.await?
            };
            match result.await {
                Ok(()) => json!({"ok": true, "detail": "connected"}),
                Err(why) => json!({"ok": false, "detail": why.to_string()}),
            }
        })
    }

    fn use_server(&mut self, access: pair::Access) -> Result<()> {
        let certs = self.options.data.join("certs");
        replace_secret(&certs.join("ca.crt"), &access.ca)?;
        replace_secret(&certs.join("mqtt-token.txt"), &access.password)?;
        self.set_server(&[
            ("MQTT_HOST", &access.host),
            ("MQTT_PORT", &access.port.to_string()),
            ("MQTT_TLS", "true"),
            ("MQTT_SERVER_NAME", &access.name),
            ("TENANT_ID", &access.tenant),
        ])
    }

    fn unpair(&mut self) -> Answer {
        let result = self.set_server(&[("MQTT_HOST", ""), ("MQTT_SERVER_NAME", "")]);
        if result.is_ok() {
            for name in ["ca.crt", "mqtt-token.txt"] {
                let _ = std::fs::remove_file(self.options.data.join("certs").join(name));
            }
        }
        now(match result {
            Ok(()) => json!({"ok": true, "detail": "disconnected"}),
            Err(why) => json!({"ok": false, "detail": format!("{why:#}")}),
        })
    }

    fn set_server(&mut self, values: &[(&str, &str)]) -> Result<()> {
        self.end_trial(false);
        let before = self.core.clone();
        for (key, value) in values {
            self.core.values.insert((*key).into(), (*value).into());
        }
        // What the previous server wanted does not matter to the new one.
        self.core.server.clear();
        if let Err(error) = self.store(&before) {
            self.core = before;
            return Err(error);
        }
        self.connect()
    }

    fn unlock(&mut self) -> Answer {
        self.unlocked = Some(Instant::now() + UNLOCK_TIME);
        let state = self.state();
        now(json!({"ok": true, "settings": state["settings"], "state": state}))
    }

    /// The settings in the form in which they can be changed.
    fn current(&self) -> Value {
        let c = self.core.config();
        let time = |m: u16| format!("{:02}:{:02}", m / 60, m % 60);
        json!({
            "engine": c.engine.name(),
            "player_url": c.url.as_deref().unwrap_or(""),
            "resolution": c.resolution.as_deref().unwrap_or("auto"),
            "rotation": c.rotation,
            "display_power": c.power.name(),
            "schedule": {"dark_start": time(c.schedule.start), "dark_end": time(c.schedule.end), "days": c.schedule.days},
            "display_off_method": c.off_method.name(),
            "display_ddc": c.ddc,
            "volume": c.volume,
            "muted": c.muted,
            "audio_output": c.audio_output.name(),
            "local_volume_keys": c.local_volume_keys,
            "osk": c.osk.name(),
            "osk_layout": c.osk_layout.name(),
            "cookie_banner": c.cookie_banner.name(),
            "language": c.language.name(),
            "save_passwords": c.save_passwords,
            "av1": c.av1.name(),
        })
    }

    /// Returns false if there is nothing to confirm any more.
    fn end_trial(&mut self, keep: bool) -> bool {
        let Some((before, _)) = self.trial.take() else {
            return false;
        };
        let stored = keep
            && self
                .store(&before)
                .map_err(|e| eprintln!("[flk] Saving the settings: {e:#}"))
                .is_ok();
        if !stored {
            self.core = before;
            self.refresh();
        }
        stored
    }

    fn configure(&mut self, message: &Map<String, Value>, source: Source) -> Answer {
        self.change(message, source, false)
    }

    fn change(&mut self, message: &Map<String, Value>, source: Source, trial: bool) -> Answer {
        self.end_trial(false);
        let before = self.core.clone();
        let id = message.get("id").cloned();
        let outcome = self.core.apply(message, source);
        if trial {
            self.trial = Some((before, Instant::now() + TRIAL_TIME));
        } else if let Err(error) = self.store(&before) {
            self.core = before;
            return now(json!({"type": "config", "id": id, "ok": false, "detail": format!("{error:#}")}));
        }
        if !outcome.rejected.is_empty() {
            eprintln!("[flk] Rejected settings: {:?}", outcome.rejected);
        }
        let changed = |keys: &[&str]| keys.iter().any(|k| outcome.changed.iter().any(|c| c == k));
        if changed(&["SAVE_PASSWORDS"]) {
            self.write_policy();
        }
        // Cog reads its settings only when it starts.
        let cog = self.core.config().engine == Engine::Cog;
        if changed(&["ENGINE"]) || cog && changed(&["MODE", "PLAYER_URL", "DISPLAY_RESOLUTION", "DISPLAY_ROTATION"]) {
            tokio::spawn(systemctl(self.options.systemctl.clone(), &["restart", "flk-kiosk.service"]));
        }
        self.refresh();
        let applied = changed(&["DISPLAY_RESOLUTION", "DISPLAY_ROTATION"]).then(|| self.applied());
        Box::pin(async move {
            let error = match applied {
                Some(applied) => applied.await,
                None => None,
            };
            json!({
                "type": "config",
                "id": id,
                "ok": outcome.rejected.is_empty() && error.is_none(),
                "changed": outcome.changed,
                "rejected": outcome.rejected,
                "ignored": outcome.ignored,
                "detail": error.unwrap_or_default(),
            })
        })
    }

    fn store(&self, before: &Core) -> Result<()> {
        if self.core.values != before.values {
            replace_file(&self.options.conf, &write_shell(&self.core.values)?)?;
        }
        if self.core.server != before.server {
            let text = serde_json::to_string_pretty(&self.core.server)?;
            replace_file(&self.options.data.join("state/desired-config.json"), &text)?;
        }
        Ok(())
    }

    /// Chromium notices changes in this folder by itself. It is in RAM and written at every start.
    fn write_policy(&self) {
        let path = self.options.policies.join("flk-passwords.json");
        let result = if self.core.config().save_passwords {
            std::fs::remove_file(&path)
                .or_else(|e| if path.exists() { Err(e) } else { Ok(()) })
                .map_err(Into::into)
        } else {
            replace_file(&path, "{\"PasswordManagerEnabled\": false}\n")
                .and_then(|()| Ok(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?))
        };
        if let Err(error) = result {
            eprintln!("[flk] Writing {}: {error:#}", path.display());
        }
    }

    /// Waits until the session has applied the current settings and returns its complaint.
    fn applied(&self) -> impl Future<Output = Option<String>> + Send + 'static {
        let (seq, mut status, running) = (self.seq, self.status.subscribe(), self.session.is_some());
        async move {
            if !running {
                return None;
            }
            let wait = status.wait_for(|s| s.as_ref().is_none_or(|s| s.applied >= seq));
            match tokio::time::timeout(PATIENCE, wait).await {
                Ok(Ok(status)) => status.as_ref().and_then(|s| s.error.clone()),
                _ => Some("the display did not confirm the change".into()),
            }
        }
    }

    fn command(&mut self, message: &Value) -> Answer {
        let answer = |ok: bool, detail: String| json!({"id": message["id"], "action": message["action"], "ok": ok, "detail": detail});
        let command = match Command::parse(message) {
            Ok(command) => command,
            Err(why) => return now(answer(false, why)),
        };
        let tool = self.options.systemctl.clone();
        let is_picture = command == Command::Screenshot;
        let result: Pin<Box<dyn Future<Output = Result<String, String>> + Send>> = match command {
            Command::Volume(volume) => {
                self.core.set_volume(volume);
                self.done(format!("volume {volume}"))
            }
            Command::VolumeBy(step) => {
                let volume = self.core.change_volume(step);
                self.done(format!("volume {volume}"))
            }
            Command::Mute(muted) => {
                self.core.mute(muted);
                self.done(if muted { "muted" } else { "unmuted" }.into())
            }
            Command::Display(on) => {
                self.core.switch_display(on, Moment::now());
                self.done(if on { "on" } else { "off" }.into())
            }
            Command::Reload if self.session.is_some() => self.ask(Task::Reload, "page reloaded"),
            Command::RestartBrowser if self.session.is_some() => self.ask(Task::RestartBrowser, "browser restarted"),
            Command::Screenshot => self.ask(Task::Screenshot, ""),
            Command::Identify(seconds) => self.ask(Task::Identify(seconds), "shown"),
            Command::Reload | Command::RestartBrowser => Box::pin(async {
                systemctl(tool, &["restart", "flk-kiosk.service"]).await?;
                Ok("kiosk restarted".into())
            }),
            Command::Update => Box::pin(async {
                systemctl(tool, &["start", "--no-block", "flk-maintenance.service"]).await?;
                Ok("maintenance update triggered".into())
            }),
            Command::UpdateApp => Box::pin(async {
                systemctl(tool, &["start", "--no-block", "flk-app-update.service"]).await?;
                Ok("app update triggered".into())
            }),
            Command::Reboot => {
                let _ = std::fs::write(self.restart_reason(), "requested by a command");
                tokio::spawn(async {
                    // Leaves time for the answer.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    systemctl(tool, &["reboot"]).await
                });
                Box::pin(std::future::ready(Ok("reboot initiated".into())))
            }
            Command::Logs => Box::pin(logs()),
            Command::History => Box::pin(std::future::ready(Ok(self.log.latest(LOG_LENGTH)))),
            Command::SetPin(pin) => {
                let result = self.pin.set(&pin).map(|()| "PIN set".into()).map_err(|e| format!("{e:#}"));
                Box::pin(std::future::ready(result))
            }
            Command::Ping => Box::pin(std::future::ready(Ok("pong".into()))),
        };
        let (id, action) = (message["id"].clone(), message["action"].clone());
        Box::pin(async move {
            let (ok, detail) = match result.await {
                Ok(detail) => (true, detail),
                Err(why) => (false, why),
            };
            if is_picture && ok {
                return json!({"id": id, "action": action, "ok": true, "detail": "screenshot taken", "image": detail});
            }
            json!({"id": id, "action": action, "ok": ok, "detail": detail})
        })
    }

    fn done(&mut self, detail: String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> {
        self.refresh();
        Box::pin(std::future::ready(Ok(detail)))
    }

    fn ask(&mut self, task: Task, success: &'static str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> {
        let Some((_, session)) = &self.session else {
            return Box::pin(std::future::ready(Err("the browser session is not running".into())));
        };
        self.last_task += 1;
        let (reply, answer) = oneshot::channel();
        self.waiting.retain(|_, waiting| !waiting.is_closed());
        self.waiting.insert(self.last_task, reply);
        let _ = session.send(ToSession::Do { id: self.last_task, task });
        Box::pin(async move {
            match tokio::time::timeout(PATIENCE, answer).await {
                Ok(Ok(Ok(image))) => Ok(image.unwrap_or(success.into())),
                Ok(Ok(Err(why))) => Err(why),
                Ok(Err(_)) => Err("the browser session has ended".into()),
                Err(_) => Err("no answer from the browser session".into()),
            }
        })
    }

    fn state(&mut self) -> Value {
        let config = self.core.config();
        let status = self.status.borrow().clone();
        let running = status.is_some();
        let text = |key: &str, default: &str| self.core.values.get(key).cloned().unwrap_or(default.into());
        let state_file = |name: &str| std::fs::read_to_string(self.options.data.join("state").join(name)).ok();
        let date = |name: &str| state_file(name).map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let rollback: Option<Value> = state_file("last-rollback.json").and_then(|t| serde_json::from_str(&t).ok());
        let display = status.as_ref().and_then(|s| s.display.clone());
        let mut state = self.sampler.sample(&self.options.data);
        let more = json!({
            "online": true,
            "device_id": self.identity["device_id"],
            "mac": self.identity["mac"],
            "interface": self.identity["interface"],
            "mode": text("MODE", "drm"),
            "player_url": text("PLAYER_URL", ""),
            "resolution": text("DISPLAY_RESOLUTION", ""),
            "rotation": text("DISPLAY_ROTATION", "0"),
            "display_power": if self.display_on == Some(false) { "off" } else { "on" },
            // Cog has no session that reports, so for it only the service counts.
            "kiosk_service_active": running || config.engine == Engine::Cog && service_runs(),
            "last_update": date("last-update.txt"),
            "last_app_update": date("last-app-update.txt"),
            "last_browser_update": date("last-browser-update.txt"),
            "last_rollback": rollback,
            "app_version": env!("CARGO_PKG_VERSION"),
            "engine": config.engine.name(),
            "volume": config.volume,
            "muted": config.muted,
            "display_off_method": config.off_method.name(),
            "cec_present": !tv::cec_adapters().is_empty(),
            "browser_version": status.as_ref().map(|s| &s.browser_version),
            "page_state": status.as_ref().map(|s| &s.page_state),
            "page_error": status.as_ref().and_then(|s| s.page_error.as_ref()),
            "audio_output": status.as_ref().and_then(|s| s.audio_output),
            "touch_present": status.as_ref().map(|s| s.touch),
            "osk_visible": status.as_ref().map(|s| s.keyboard_visible),
            "settings_pin_set": self.pin.is_set(),
            "display_name": display.as_ref().map(|d| &d.name),
            "display_modes": display.as_ref().map(|d| &d.modes),
            "display_resolution": display.as_ref().map(|d| &d.resolution),
            "refresh_hz": display.as_ref().map(|d| d.refresh_hz),
            "settings": self.current(),
            "server": self.broker.as_ref().map(|b| json!({"host": b.host(), "online": b.is_online()})),
            "display_error": status.as_ref().and_then(|s| s.error.as_ref()),
        });
        state.extend(more.as_object().cloned().unwrap_or_default());
        let active = state["kiosk_service_active"] == true;
        state.insert("kiosk_ctl_status".into(), if active { "active" } else { "inactive" }.into());
        state.into()
    }

    fn report(&mut self) {
        if self.broker.as_ref().is_some_and(mqtt::Broker::is_online) {
            let state = self.state();
            if let Some(broker) = &self.broker {
                broker.publish("state", &state, true);
            }
        }
    }
}

/// Nobody but root may read it, at no time.
fn replace_secret(path: &std::path::Path, content: &str) -> Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    replace_file(path, content)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn service_runs() -> bool {
    let status = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "flk-kiosk.service"])
        .status();
    status.is_ok_and(|s| s.success())
}

async fn systemctl(program: String, args: &'static [&'static str]) -> Result<(), String> {
    let run = tokio::process::Command::new(program).args(args).stdin(Stdio::null()).output();
    let out = tokio::time::timeout(Duration::from_secs(15), run).await;
    let out = out.map_err(|_| "systemctl does not answer")?.map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    eprintln!("[flk] systemctl {}: {why}", args.join(" "));
    Err(why)
}

async fn logs() -> Result<String, String> {
    let args = ["-u", "flk-kiosk.service", "-u", "flk-agent.service", "-n", "40", "--no-pager"];
    let run = tokio::process::Command::new("journalctl").args(args).stdin(Stdio::null()).output();
    let out = tokio::time::timeout(PATIENCE, run)
        .await
        .map_err(|_| "journalctl does not answer")?;
    let text = String::from_utf8_lossy(&out.map_err(|e| e.to_string())?.stdout).into_owned();
    let start = text.char_indices().rev().nth(LOG_LENGTH - 1).map_or(0, |(at, _)| at);
    Ok(text[start..].into())
}

/// Tells systemd that the agent is alive.
fn notify(message: &str) {
    if let Some(path) = std::env::var_os("NOTIFY_SOCKET") {
        if let Ok(socket) = std::os::unix::net::UnixDatagram::unbound() {
            let _ = socket.send_to(message.as_bytes(), path);
        }
    }
}
