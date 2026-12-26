//! Runs Chromium and keeps either the configured page or the status screen in front.
use crate::cdp::{Cdp, Event};
use crate::codecs::HIDE_AV1;
use crate::net::Link;
use crate::page::{judge, Page, State, Verdict};
use crate::status::{self, Lang, View};
use anyhow::{ensure, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};

/// Never leaves the device: every request to it is answered by `flk`.
const STATUS_URL: &str = "http://flk.invalid/";
const BLACK_PAGE: &str = "<!DOCTYPE html><style>html{background:#000}</style>";
/// The menu leads to developer tools and other pages. Pages can still react to the right button.
const NO_CONTEXT_MENU: &str = "addEventListener('contextmenu', e => e.preventDefault(), true)";
/// Shows the device over the page. The page can neither read nor change it.
const IDENTIFY: &str = include_str!("identify.js");
const CRASH_LIMIT: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);
const PING_INTERVAL: Duration = Duration::from_secs(30);

pub struct Options {
    pub url: Option<String>,
    /// What the screen shows, for everybody who wants to know.
    pub state: watch::Sender<State>,
    pub device_id: String,
    pub lang: Lang,
    pub hide_av1: bool,
    pub profile: PathBuf,
    pub browser: String,
    pub extra_args: Vec<String>,
    pub links: fn() -> Vec<Link>,
}

/// Requests to the running session.
pub enum Control {
    State(oneshot::Sender<State>),
    /// Evaluates a script in the current page.
    Evaluate(String, oneshot::Sender<Value>),
    Url(Option<String>),
    /// Restarts the browser if this is new.
    HideAv1(bool),
    /// Loads the page again, or tries it at once if it is not on screen. False without a page.
    Reload(oneshot::Sender<bool>),
    RestartBrowser,
    /// Shows the device ID and the addresses over the page for some seconds.
    Identify(u64),
    /// Closes the browser and ends the session.
    Quit,
}

enum End {
    Restart(&'static str),
    Quit,
}

struct Session<'a> {
    options: &'a mut Options,
    cdp: Cdp,
    started: Instant,
    /// Session and target ID of the only window.
    main: Option<(String, String)>,
    page: Page,
    links: Vec<Link>,
    /// The status screen is the current document.
    status_shown: bool,
    status_body: String,
    /// Address of the document on screen.
    current: String,
    /// Address to open next, differs from the configured one after a failed reload.
    wanted: Option<String>,
    crashes: VecDeque<Duration>,
    dialog_open: bool,
    ping_answered: Arc<AtomicBool>,
    pings_missed: u32,
}

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or("")
}

fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

pub fn arguments(options: &Options) -> Vec<String> {
    let mut args: Vec<String> = [
        "--remote-debugging-pipe",
        "--kiosk",
        "--no-first-run",
        "--no-default-browser-check",
        "--noerrdialogs",
        "--hide-crash-restore-bubble",
        "--password-store=basic",
        "--autoplay-policy=no-user-gesture-required",
        "--overscroll-history-navigation=0",
        "--disable-pinch",
        "--enable-features=AcceleratedVideoDecodeLinuxGL",
    ]
    .map(String::from)
    .to_vec();
    args.push(format!("--user-data-dir={}", options.profile.display()));
    args.extend(options.extra_args.iter().cloned());
    args.push("about:blank".into());
    args
}

/// Runs until `Control::Quit`, starting the browser again whenever it ends.
pub async fn run(mut options: Options, mut control: mpsc::Receiver<Control>) -> Result<()> {
    let _lock = lock(&options.profile).await?;
    loop {
        // Chromium would bring back its last window, which is not in kiosk mode. The policy
        // RestoreOnStartup stays, because it also keeps session cookies.
        let _ = std::fs::remove_dir_all(options.profile.join("Default/Sessions"));
        // A lock left by a power cut or a changed host name would only show an error dialog.
        for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
            let _ = std::fs::remove_file(options.profile.join(name));
        }
        match browser(&mut options, &mut control).await {
            Ok(End::Quit) => return Ok(()),
            Ok(End::Restart(reason)) => eprintln!("[flk] Restarting the browser: {reason}"),
            Err(error) => eprintln!("[flk] Browser failed: {error:#}"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Waits until an earlier session has closed its browser, two of them must not share a profile.
async fn lock(profile: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(profile)?;
    let file = std::fs::File::create(profile.join("flk.lock"))?;
    let start = Instant::now();
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        ensure!(start.elapsed() < Duration::from_secs(20), "another session is still running");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(file)
}

async fn browser(options: &mut Options, control: &mut mpsc::Receiver<Control>) -> Result<End> {
    let mut command = Command::new(&options.browser);
    command.args(arguments(options));
    let (mut child, cdp, mut events) = Cdp::launch(command)?;
    let links = (options.links)();
    let online = links.iter().any(|l| l.address.is_some());
    let page = Page::new(options.url.is_some(), online);
    let mut session = Session {
        options,
        cdp,
        started: Instant::now(),
        main: None,
        page,
        links,
        status_shown: false,
        status_body: String::new(),
        current: String::new(),
        wanted: None,
        crashes: VecDeque::new(),
        dialog_open: false,
        ping_answered: Arc::new(AtomicBool::new(true)),
        pings_missed: 0,
    };
    session.cdp.send("", "Target.setDiscoverTargets", json!({"discover": true}));

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut network = tokio::time::interval(Duration::from_secs(3));
    let mut ping = tokio::time::interval(PING_INTERVAL);
    let end = loop {
        let end = tokio::select! {
            event = events.recv() => match event {
                Some(event) => session.handle(event),
                None => Some(End::Restart("it closed the connection")),
            },
            _ = child.wait() => Some(End::Restart("it ended")),
            _ = tick.tick() => { session.tick(); None }
            _ = network.tick() => { session.check_network(); None }
            _ = ping.tick() => session.ping(),
            request = control.recv() => match request {
                Some(Control::State(reply)) => { let _ = reply.send(session.page.state.clone()); None }
                Some(Control::Evaluate(script, reply)) => { session.evaluate(script, reply); None }
                Some(Control::Url(url)) => { session.set_url(url); None }
                Some(Control::HideAv1(hide)) => {
                    let new = std::mem::replace(&mut session.options.hide_av1, hide) != hide;
                    new.then_some(End::Restart("the AV1 setting changed"))
                }
                Some(Control::Reload(reply)) => { let _ = reply.send(session.reload()); None }
                Some(Control::RestartBrowser) => Some(End::Restart("requested")),
                Some(Control::Identify(seconds)) => { session.identify(seconds); None }
                Some(Control::Quit) | None => Some(End::Quit),
            },
        };
        session.options.state.send_if_modified(|state| {
            let new = *state != session.page.state;
            state.clone_from(&session.page.state);
            new
        });
        if let Some(end) = end {
            break end;
        }
    };
    // A regular exit writes cookies and logins to disk.
    session.cdp.send("", "Browser.close", json!({}));
    if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    Ok(end)
}

fn auto_attach() -> Value {
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": [{"type": "iframe"}],
    })
}

impl Session<'_> {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn main_session(&self) -> &str {
        self.main.as_ref().map_or("", |(session, _)| session)
    }

    fn navigate(&self, url: &str) {
        self.cdp.send(self.main_session(), "Page.navigate", json!({"url": url}));
    }

    fn handle(&mut self, event: Event) -> Option<End> {
        let p = &event.params;
        let text = |value: &Value| value.as_str().unwrap_or("").to_string();
        let from_main = !event.session.is_empty() && event.session == self.main_session();
        match event.method.as_str() {
            "Target.targetCreated" => self.created(&p["targetInfo"]),
            "Target.attachedToTarget" => self.attached(text(&p["sessionId"]), &p["targetInfo"]),
            "Page.windowOpen" => {
                let url = text(&p["url"]);
                if is_web(&url) {
                    self.navigate(&url);
                }
            }
            "Fetch.requestPaused" => self.request(&event.session, p),
            "Page.frameNavigated" if from_main && p["frame"]["parentId"].is_null() => self.navigated(&p["frame"]),
            "Page.navigatedWithinDocument" if from_main && self.is_main_frame(&p["frameId"]) => self.current = text(&p["url"]),
            "Page.javascriptDialogOpening" => {
                // Nobody may be there to close it. Questions stay open for the visitor.
                if matches!(p["type"].as_str(), Some("alert" | "beforeunload")) {
                    self.cdp
                        .send(&event.session, "Page.handleJavaScriptDialog", json!({"accept": true}));
                } else {
                    self.dialog_open = true;
                }
            }
            "Page.javascriptDialogClosed" => self.dialog_open = false,
            "Inspector.targetCrashed" if from_main => return self.crashed(),
            "Target.targetDestroyed" | "Target.detachedFromTarget" if self.is_main_frame(&p["targetId"]) => {
                return Some(End::Restart("its window was closed"));
            }
            _ => {}
        }
        None
    }

    /// The main frame has the same ID as the target.
    fn is_main_frame(&self, id: &Value) -> bool {
        self.main.as_ref().is_some_and(|(_, target)| id.as_str() == Some(target))
    }

    /// The first empty window becomes the kiosk, every later one is closed. Chromium also lists
    /// parts of its own interface as pages, these have to stay.
    fn created(&mut self, info: &Value) {
        let (target, url) = (&info["targetId"], info["url"].as_str().unwrap_or(""));
        if info["type"] != "page" || url.starts_with("chrome") {
            return;
        }
        if self.main.is_none() && url == "about:blank" {
            self.main = Some((String::new(), target.as_str().unwrap_or("").into()));
            self.cdp
                .send("", "Target.attachToTarget", json!({"targetId": target, "flatten": true}));
        } else {
            self.cdp.send("", "Target.closeTarget", json!({"targetId": target}));
        }
    }

    fn attached(&mut self, session: String, info: &Value) {
        let is_main = self.is_main_frame(&info["targetId"]);
        let send = |method: &str, params: Value| self.cdp.send(&session, method, params);
        if is_main {
            // Without the confirmation the status screen can be ready before its events are reported.
            let (cdp, id) = (self.cdp.clone(), session.clone());
            tokio::spawn(async move {
                let _ = cdp.call(&id, "Page.enable", json!({})).await;
                cdp.send(&id, "Page.navigate", json!({"url": STATUS_URL}));
            });
        } else {
            send("Page.enable", json!({}));
        }
        send("Inspector.enable", json!({}));
        send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": NO_CONTEXT_MENU, "runImmediately": true}),
        );
        if self.options.hide_av1 {
            send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": HIDE_AV1, "runImmediately": true}),
            );
        }
        send(
            "Fetch.enable",
            json!({"patterns": [
                {"urlPattern": format!("{STATUS_URL}*"), "requestStage": "Request"},
                {"urlPattern": "*", "resourceType": "Document", "requestStage": "Response"},
            ]}),
        );
        send("Target.setAutoAttach", auto_attach());
        send("Runtime.runIfWaitingForDebugger", json!({}));
        if is_main {
            self.main = self.main.take().map(|(_, target)| (session, target));
        }
    }

    fn request(&mut self, session: &str, p: &Value) {
        let url = p["request"]["url"].as_str().unwrap_or("");
        let id = &p["requestId"];
        let fulfill = |code: u16, body: &str| {
            self.cdp.send(
                session,
                "Fetch.fulfillRequest",
                json!({
                    "requestId": id,
                    "responseCode": code,
                    "responseHeaders": [
                        {"name": "Content-Type", "value": "text/html; charset=utf-8"},
                        {"name": "Cache-Control", "value": "no-store"},
                    ],
                    "body": BASE64_STANDARD.encode(body),
                }),
            );
        };
        if url.starts_with(STATUS_URL) {
            fulfill(200, &status::document(&self.view()));
            return;
        }
        let error = p["responseErrorReason"].as_str();
        let verdict = judge(error, p["responseStatusCode"].as_u64());
        match verdict {
            Verdict::Fail(reason) if error != Some("Aborted") => {
                if session == self.main_session() && self.is_main_frame(&p["frameId"]) {
                    // "No content" leaves the current document on screen instead of an error page.
                    fulfill(204, "");
                    let url = url.to_string();
                    // Chromium reports problems with the encryption only as a general failure.
                    let insecure = reason == "Failed" && url.starts_with("https:");
                    self.failed(if insecure { "Insecure".into() } else { reason }, &url);
                } else {
                    fulfill(200, BLACK_PAGE);
                }
            }
            _ => self.cdp.send(session, "Fetch.continueRequest", json!({"requestId": id})),
        }
    }

    fn failed(&mut self, reason: String, url: &str) {
        eprintln!("[flk] {} failed: {reason}", status::host(url));
        let running = self.page.state == State::Ok;
        if running && !self.page.is_opening() && without_fragment(url) != without_fragment(&self.current) {
            return; // A link that leads nowhere. The page simply stays.
        }
        if running {
            self.wanted = Some(url.to_string());
        }
        self.page.failed(reason, self.now());
    }

    fn navigated(&mut self, frame: &Value) {
        let url = frame["url"].as_str().unwrap_or("");
        self.status_shown = url.starts_with(STATUS_URL);
        self.status_body.clear();
        if self.status_shown && self.page.state == State::Ok {
            // The old page finished loading while the address was being changed.
            self.page.lost(self.now(), Duration::ZERO);
        }
        if frame["unreachableUrl"].is_string() || url.starts_with("chrome-error:") {
            // `request` should have caught this. An error page must not stay on screen in any case.
            self.page.lost(self.now(), Duration::ZERO);
            self.page.failed("ErrorPage".into(), self.now());
            self.wanted = None;
            self.navigate(STATUS_URL);
        } else if is_web(url) && !self.status_shown {
            self.current = url.to_string();
            self.wanted = None;
            self.page.loaded();
        }
    }

    fn crashed(&mut self) -> Option<End> {
        let now = self.now();
        self.crashes.push_back(now);
        while self.crashes.front().is_some_and(|at| *at + CRASH_WINDOW < now) {
            self.crashes.pop_front();
        }
        eprintln!("[flk] The page crashed ({} in the last minutes)", self.crashes.len());
        if self.crashes.len() >= CRASH_LIMIT {
            return Some(End::Restart("the page keeps crashing"));
        }
        self.status_shown = false;
        self.wanted = None;
        self.page.lost(now, Duration::from_secs(1));
        self.navigate(STATUS_URL);
        None
    }

    fn set_url(&mut self, url: Option<String>) {
        if self.options.url == url {
            return;
        }
        self.options.url = url;
        self.page = Page::new(self.options.url.is_some(), self.page.online());
        self.wanted = None;
        self.status_shown = false;
        self.navigate(STATUS_URL);
    }

    fn reload(&mut self) -> bool {
        match self.page.state {
            State::None => return false,
            State::Ok => self.cdp.send(self.main_session(), "Page.reload", json!({})),
            _ => self.page.retry(self.now()),
        }
        true
    }

    fn identify(&self, seconds: u64) {
        let Some((session, frame)) = self.main.clone() else { return };
        let mut lines = vec![self.options.device_id.clone()];
        lines.extend(self.links.iter().filter_map(|l| l.address.clone()));
        let script = format!("({IDENTIFY})({}, {seconds})", json!(lines));
        let cdp = self.cdp.clone();
        tokio::spawn(async move {
            // In a world of its own the page cannot replace the functions that the script uses.
            let world = json!({"frameId": frame, "worldName": "flk"});
            if let Ok(world) = cdp.call(&session, "Page.createIsolatedWorld", world).await {
                let params = json!({"expression": script, "contextId": world["executionContextId"]});
                cdp.send(&session, "Runtime.evaluate", params);
            }
        });
    }

    fn view(&self) -> View<'_> {
        View {
            lang: self.options.lang,
            device_id: &self.options.device_id,
            links: &self.links,
            state: &self.page.state,
            online: self.page.online(),
            url: self.options.url.as_deref(),
            retry_in: self.page.seconds_left(self.now()),
        }
    }

    fn tick(&mut self) {
        if !self.status_shown && self.page.state != State::Ok {
            return; // The status screen is still loading and opening the page now would cancel it.
        }
        if self.page.due(self.now()) {
            if let Some(url) = self.wanted.as_ref().or(self.options.url.as_ref()) {
                self.navigate(url);
            }
        }
        if self.status_shown {
            let body = status::body(&self.view());
            if body != self.status_body {
                let script = format!("document.querySelector('main').innerHTML = {}", json!(body));
                self.cdp
                    .send(self.main_session(), "Runtime.evaluate", json!({"expression": script}));
                self.status_body = body;
            }
        }
    }

    fn check_network(&mut self) {
        self.links = (self.options.links)();
        let online = self.links.iter().any(|l| l.address.is_some());
        self.page.network(online, self.now());
    }

    fn ping(&mut self) -> Option<End> {
        if self.main_session().is_empty() || self.dialog_open {
            return None;
        }
        if self.ping_answered.swap(false, Ordering::Relaxed) {
            self.pings_missed = 0;
        } else {
            self.pings_missed += 1;
            if self.pings_missed >= 3 {
                return Some(End::Restart("the page does not respond"));
            }
        }
        let (cdp, session, answered) = (self.cdp.clone(), self.main_session().to_string(), self.ping_answered.clone());
        tokio::spawn(async move {
            if cdp.call(&session, "Runtime.evaluate", json!({"expression": "1"})).await.is_ok() {
                answered.store(true, Ordering::Relaxed);
            }
        });
        None
    }

    fn evaluate(&self, script: String, reply: oneshot::Sender<Value>) {
        let (cdp, session) = (self.cdp.clone(), self.main_session().to_string());
        tokio::spawn(async move {
            let params = json!({"expression": script, "awaitPromise": true, "returnByValue": true, "userGesture": true});
            let answer = cdp.call(&session, "Runtime.evaluate", params).await.unwrap_or_default();
            let _ = reply.send(answer["result"]["value"].clone());
        });
    }
}
