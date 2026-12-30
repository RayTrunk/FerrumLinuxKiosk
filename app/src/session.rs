//! Runs Chromium and keeps either the configured page or the status screen in front.
use crate::cdp::{Cdp, Event};
use crate::codecs::HIDE_AV1;
use crate::config::{CookieBanner, OskLayout};
use crate::cookies::{self, Cookies, Reply};
use crate::net::Link;
use crate::osk::{Action, Command as Board, Field, Key, Kind};
use crate::page::{judge, Page, State, Verdict};
use crate::panel;
use crate::status::{self, Lang, View};
use crate::wire::Request;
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
/// Reports text fields and the held corner, from a world that the page cannot reach.
const FOCUS: &str = include_str!("focus.js");
const WORLD: &str = "flk";
/// Moving to the next field must not make the keyboard flicker.
const HIDE_DELAY: Duration = Duration::from_millis(200);
/// A visitor who leaves does not put the keyboard away.
const BOARD_IDLE: Duration = Duration::from_secs(60);
/// The page gets the focus back when the settings close. Nobody has touched a field then.
const FOCUS_RETURN: Duration = Duration::from_secs(1);
const CRASH_LIMIT: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);
const PING_INTERVAL: Duration = Duration::from_secs(30);

pub struct Options {
    pub url: Option<String>,
    /// What the screen shows, for everybody who wants to know.
    pub state: watch::Sender<State>,
    pub device_id: String,
    pub lang: Lang,
    pub cookies: CookieBanner,
    pub hide_av1: bool,
    pub profile: PathBuf,
    pub browser: String,
    pub extra_args: Vec<String>,
    pub links: fn() -> Vec<Link>,
    /// Questions of the settings screen, answered by the agent.
    pub agent: mpsc::Sender<(Request, oneshot::Sender<Value>)>,
    /// For the event log of the agent.
    pub notes: mpsc::Sender<String>,
    pub keyboard: Box<dyn Fn(Board) + Send>,
    /// `None` when no keyboard may appear.
    pub layout: Option<OskLayout>,
}

/// Requests to the running session.
pub enum Control {
    State(oneshot::Sender<State>),
    /// Evaluates a script in the window in front.
    Evaluate(String, oneshot::Sender<Value>),
    Url(Option<String>),
    Language(Lang),
    /// Restarts the browser if this is new.
    Cookies(CookieBanner),
    /// Restarts the browser if this is new.
    HideAv1(bool),
    /// Loads the page again, or tries it at once if it is not on screen. False without a page.
    Reload(oneshot::Sender<bool>),
    RestartBrowser,
    OpenSettings,
    Keyboard(Option<OskLayout>),
    Key(Key),
    /// Shows the device ID and the addresses over the page for some seconds.
    Identify(u64),
    /// Closes the browser and ends the session.
    Quit,
}

enum End {
    Restart(&'static str),
    Quit,
}

/// The settings screen, a second window in front of the page.
#[derive(Default)]
struct Panel {
    target: String,
    session: String,
}

/// The selected text field.
struct Focus {
    /// Where it is: the session of its frame and the world of `FOCUS` in it.
    session: String,
    context: Value,
    action: Action,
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
    panel: Option<Panel>,
    focus: Option<Focus>,
    board_shown: bool,
    hide_at: Option<Duration>,
    ignore_focus_until: Duration,
    cookies: Cookies,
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
            Ok(End::Restart(reason)) => note(&options, format!("Restarting the browser: {reason}")),
            Err(error) => note(&options, format!("Browser failed: {error:#}")),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn note(options: &Options, text: String) {
    eprintln!("[flk] {text}");
    let _ = options.notes.try_send(text);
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
        panel: None,
        focus: None,
        board_shown: false,
        hide_at: None,
        ignore_focus_until: Duration::ZERO,
        cookies: Cookies::default(),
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
                Some(Control::Language(lang)) => { session.options.lang = lang; None }
                Some(Control::Cookies(wanted)) => {
                    let new = std::mem::replace(&mut session.options.cookies, wanted) != wanted;
                    new.then_some(End::Restart("the cookie setting changed"))
                }
                Some(Control::HideAv1(hide)) => {
                    let new = std::mem::replace(&mut session.options.hide_av1, hide) != hide;
                    new.then_some(End::Restart("the AV1 setting changed"))
                }
                Some(Control::Reload(reply)) => { let _ = reply.send(session.reload()); None }
                Some(Control::RestartBrowser) => Some(End::Restart("requested")),
                Some(Control::OpenSettings) => { session.open_panel(); None }
                Some(Control::Keyboard(layout)) => { session.allow_keyboard(layout); None }
                Some(Control::Key(key)) => { session.key(key); None }
                Some(Control::Identify(seconds)) => { session.identify(seconds); None }
                Some(Control::Quit) | None => Some(End::Quit),
            },
        };
        // Without a window nothing is on screen yet, whatever is meant to be there.
        let shown = if session.main.is_some() {
            &session.page.state
        } else {
            &State::Connecting
        };
        session.options.state.send_if_modified(|state| {
            let new = state != shown;
            state.clone_from(shown);
            new
        });
        if let Some(end) = end {
            break end;
        }
    };
    session.hide_board();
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
            "Runtime.executionContextCreated" if self.cookies.world(&event.session, &p["context"]) => {
                let binding = json!({"name": cookies::BINDING, "executionContextName": cookies::WORLD});
                self.cdp.send(&event.session, "Runtime.addBinding", binding);
            }
            "Runtime.executionContextDestroyed" => self.cookies.gone(&event.session, p["executionContextId"].as_i64()),
            "Runtime.executionContextsCleared" => self.cookies.gone(&event.session, None),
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
            // Chromium forgets bindings when a page starts in a new process.
            "Runtime.executionContextCreated" if self.is_panel(&event.session) && p["context"]["auxData"]["isDefault"] == true => {
                self.cdp.send(&event.session, "Runtime.addBinding", json!({"name": "flkAgent"}));
            }
            "Runtime.executionContextCreated" if p["context"]["name"] == WORLD => {
                let binding = json!({"name": "flkFocus", "executionContextName": WORLD});
                self.cdp.send(&event.session, "Runtime.addBinding", binding);
            }
            "Runtime.bindingCalled" => self.called(&event.session, p),
            "Inspector.targetCrashed" if from_main => return self.crashed(),
            "Inspector.targetCrashed" if self.is_panel(&event.session) => self.close_panel(),
            "Target.targetDestroyed" if self.panel.as_ref().is_some_and(|w| p["targetId"] == *w.target) => self.panel_gone(),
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
        if self.panel.as_ref().is_some_and(|w| w.target.is_empty()) && info["openerId"].is_null() && self.main.is_some() {
            // Only this window has no opener.
            let target = target.as_str().unwrap_or("").to_string();
            self.cdp
                .send("", "Target.attachToTarget", json!({"targetId": target, "flatten": true}));
            self.panel = Some(Panel {
                target,
                session: String::new(),
            });
        } else if self.main.is_none() && url == "about:blank" {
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
                // Text fields report nothing in a window without the focus.
                cdp.send(&id, "Page.bringToFront", json!({}));
                cdp.send(&id, "Page.navigate", json!({"url": STATUS_URL}));
            });
        } else {
            send("Page.enable", json!({}));
        }
        let panel = self.panel.as_mut().filter(|w| info["targetId"] == *w.target);
        let is_panel = panel.map(|w| w.session.clone_from(&session)).is_some();
        // Without this the calls of the bindings are not reported.
        send("Runtime.enable", json!({}));
        if is_panel {
            send("Runtime.addBinding", json!({"name": "flkAgent"}));
        }
        send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": FOCUS, "worldName": WORLD, "runImmediately": true}),
        );
        send("Inspector.enable", json!({}));
        send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": NO_CONTEXT_MENU, "runImmediately": true}),
        );
        if !is_panel && self.options.cookies != CookieBanner::Off {
            send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": cookies::SCRIPT, "worldName": cookies::WORLD, "runImmediately": true}),
            );
        }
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
        if is_panel {
            send("Page.navigate", json!({"url": STATUS_URL}));
        }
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
            let panel = self.is_panel(session);
            let settings = || panel::document(self.options.lang, &self.options.device_id, &self.links);
            fulfill(200, &if panel { settings() } else { status::document(&self.view()) });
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
        if self.focus.as_ref().is_some_and(|f| f.session == self.main_session()) {
            self.unfocus();
        }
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
        note(self.options, "The page crashed".into());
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
        self.cookies.reset();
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

    fn is_panel(&self, session: &str) -> bool {
        self.panel.as_ref().is_some_and(|w| !session.is_empty() && w.session == session)
    }

    /// The session of the window in front.
    fn front(&self) -> &str {
        match &self.panel {
            Some(panel) if !panel.session.is_empty() => &panel.session,
            _ => self.main_session(),
        }
    }

    fn open_panel(&mut self) {
        if self.panel.is_none() && !self.main_session().is_empty() {
            self.panel = Some(Panel::default());
            self.focus = None;
            self.hide_board();
            self.cdp.send("", "Target.createTarget", json!({"url": "about:blank"}));
        }
    }

    fn close_panel(&mut self) {
        if let Some(panel) = self.panel.as_ref().filter(|w| !w.target.is_empty()) {
            self.cdp.send("", "Target.closeTarget", json!({"targetId": panel.target}));
        }
    }

    fn panel_gone(&mut self) {
        self.panel = None;
        self.focus = None;
        self.ignore_focus_until = self.now() + FOCUS_RETURN;
        self.hide_board();
        // Also when it crashed, the agent must not leave the settings unlocked.
        let _ = self.options.agent.try_send((Request::Close, oneshot::channel().0));
        self.cdp.send(self.main_session(), "Page.bringToFront", json!({}));
    }

    /// A script of flk has something to say.
    fn called(&mut self, session: &str, p: &Value) {
        let message: Value = serde_json::from_str(p["payload"].as_str().unwrap_or("")).unwrap_or_default();
        match p["name"].as_str() {
            Some("flkAgent") if self.is_panel(session) => self.ask_agent(message),
            Some(cookies::BINDING) => self.cookie_script(session, p["executionContextId"].as_i64().unwrap_or(0), &message),
            Some("flkFocus") if message["corner"] == true => self.open_panel(),
            Some("flkFocus") => self.focused(session, &p["executionContextId"], &message["focus"]),
            _ => {}
        }
    }

    fn cookie_script(&mut self, session: &str, context: i64, message: &Value) {
        let now = self.now();
        let evaluate = |script: String, context: i64| json!({"expression": script, "contextId": context, "returnByValue": true});
        match self.cookies.message(self.options.cookies, message, now) {
            Some(Reply::Tell(script)) => self.cdp.send(session, "Runtime.evaluate", evaluate(script, context)),
            Some(Reply::Check(script, id)) => {
                let Some(page) = self.cookies.page(session, context) else { return };
                let (cdp, session) = (self.cdp.clone(), session.to_string());
                tokio::spawn(async move {
                    let answer = cdp
                        .call(&session, "Runtime.evaluate", evaluate(format!("!!({script})"), page))
                        .await
                        .unwrap_or_default();
                    let script = cookies::found(&id, answer["result"]["value"] == true);
                    cdp.send(&session, "Runtime.evaluate", evaluate(script, context));
                });
            }
            None => {}
        }
    }

    fn ask_agent(&mut self, message: Value) {
        let Ok(request) = serde_json::from_value::<Request>(message["request"].clone()) else {
            return;
        };
        if request == Request::Close {
            return self.close_panel();
        }
        let (reply, answer) = oneshot::channel();
        let asked = self.options.agent.try_send((request, reply)).is_ok();
        let (cdp, session, id) = (self.cdp.clone(), self.front().to_string(), message["id"].clone());
        tokio::spawn(async move {
            let answer = if asked { answer.await.unwrap_or_default() } else { Value::Null };
            let script = format!("flk.answer({id}, {answer})");
            cdp.send(&session, "Runtime.evaluate", json!({"expression": script}));
        });
    }

    fn focused(&mut self, session: &str, context: &Value, field: &Value) {
        // The page behind the settings screen has to wait.
        if self.panel.is_some() && !self.is_panel(session) {
            return;
        }
        let kind = match field["kind"].as_str() {
            Some("text") => Kind::Text,
            Some("email") => Kind::Email,
            Some("url") => Kind::Url,
            Some("number") => Kind::Number,
            Some("tel") => Kind::Phone,
            _ => {
                // Another frame may already have the focus.
                if self.focus.as_ref().is_some_and(|f| f.session == session && f.context == *context) {
                    self.unfocus();
                }
                return;
            }
        };
        let action = match field["action"].as_str() {
            Some("next") => Action::Next,
            Some("open") => Action::Open,
            Some("search") => Action::Search,
            Some("newline") => Action::Newline,
            _ => Action::Ok,
        };
        self.focus = Some(Focus {
            session: session.into(),
            context: context.clone(),
            action,
        });
        if self.now() < self.ignore_focus_until {
            return;
        }
        self.hide_at = Some(self.now() + BOARD_IDLE);
        if let Some(layout) = self.options.layout {
            let size = |key: &str, default| field[key].as_u64().filter(|v| (200..20_000).contains(v)).unwrap_or(default) as u32;
            self.board_shown = true;
            (self.options.keyboard)(Board::Show(Field {
                kind,
                action,
                layout,
                lang: self.options.lang,
                screen: (size("width", 1920), size("height", 1080)),
                above: field["y"].as_f64().is_some_and(|y| y > 0.5),
            }));
        }
    }

    fn unfocus(&mut self) {
        self.focus = None;
        self.hide_at = Some(self.now() + HIDE_DELAY);
    }

    fn hide_board(&mut self) {
        self.hide_at = None;
        if std::mem::take(&mut self.board_shown) {
            (self.options.keyboard)(Board::Hide);
        }
    }

    fn allow_keyboard(&mut self, layout: Option<OskLayout>) {
        self.options.layout = layout;
        if layout.is_none() {
            self.hide_board();
        }
    }

    /// Passes a key of the on-screen keyboard to the selected field.
    fn key(&mut self, key: Key) {
        self.hide_at = Some(self.now() + BOARD_IDLE);
        let press = |name: &str, code: u32, text: &str| {
            let mut event =
                json!({"type": if text.is_empty() { "rawKeyDown" } else { "keyDown" }, "key": name, "windowsVirtualKeyCode": code});
            if code < 32 {
                event["code"] = name.into();
            }
            if !text.is_empty() {
                event["text"] = text.into();
            }
            self.cdp.send(self.front(), "Input.dispatchKeyEvent", event.clone());
            event["type"] = "keyUp".into();
            self.cdp.send(self.front(), "Input.dispatchKeyEvent", event);
        };
        match key {
            Key::Text(text) => {
                for c in text.chars() {
                    let code = c.to_ascii_uppercase();
                    let code = if code.is_ascii_alphanumeric() || code == ' ' {
                        code as u32
                    } else {
                        0
                    };
                    press(&c.to_string(), code, &c.to_string());
                }
            }
            Key::Backspace => press("Backspace", 8, ""),
            Key::Hide => self.hide_board(),
            Key::Action => match &self.focus {
                Some(focus) if focus.action == Action::Next => {
                    let script = json!({"expression": "flkNext()", "contextId": focus.context});
                    self.cdp.send(&focus.session, "Runtime.evaluate", script);
                }
                Some(_) => press("Enter", 13, "\r"),
                None => {}
            },
        }
    }

    fn tick(&mut self) {
        if self.hide_at.is_some_and(|at| at <= self.now()) {
            self.hide_board();
        }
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
                let script = format!(
                    "document.documentElement.lang = '{}'; document.querySelector('main').innerHTML = {}",
                    self.options.lang.name(),
                    json!(body)
                );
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
        let (cdp, session) = (self.cdp.clone(), self.front().to_string());
        tokio::spawn(async move {
            let params = json!({"expression": script, "awaitPromise": true, "returnByValue": true, "userGesture": true});
            let answer = cdp.call(&session, "Runtime.evaluate", params).await.unwrap_or_default();
            let _ = reply.send(answer["result"]["value"].clone());
        });
    }
}
