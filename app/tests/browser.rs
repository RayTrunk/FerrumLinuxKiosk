//! Runs the session against a real, headless Chromium. Needs `FLK_TEST_BROWSER`, see tests/browser.sh.
use flk::config::{CookieBanner, OskLayout};
use flk::net::Link;
use flk::osk::{Command as Board, Field, Key, Kind};
use flk::page::State;
use flk::session::{run, Control, Options};
use flk::status::Lang;
use flk::wire::Request;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};

type Pages = Arc<Mutex<HashMap<&'static str, (u16, String)>>>;

/// Small web server. Unknown paths drop the connection without an answer.
struct Server {
    port: u16,
    pages: Pages,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn on(port: u16) -> Self {
        let listener = TcpListener::bind(("0.0.0.0", port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let pages = Pages::default();
        let shared = pages.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let pages = shared.clone();
                tokio::spawn(async move {
                    let mut request = vec![0; 8192];
                    let n = stream.read(&mut request).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&request[..n]).into_owned();
                    let path = text.split(' ').nth(1).unwrap_or("").split('?').next().unwrap_or("").to_string();
                    let page = pages.lock().unwrap().get(path.as_str()).cloned();
                    if let Some((code, body)) = page {
                        let head = format!(
                            "HTTP/1.1 {code} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all((head + &body).as_bytes()).await;
                    }
                });
            }
        });
        Server { port, pages, task }
    }
    async fn new() -> Self {
        Self::on(0).await
    }
    fn set(&self, path: &'static str, code: u16, body: &str) -> String {
        self.pages.lock().unwrap().insert(path, (code, body.into()));
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

struct Kiosk {
    notes: mpsc::Receiver<String>,
    control: mpsc::Sender<Control>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    profile: PathBuf,
    board: Arc<Mutex<Option<Field>>>,
}

fn links() -> Vec<Link> {
    vec![Link {
        wireless: false,
        address: Some("192.168.1.50".into()),
    }]
}

impl Kiosk {
    fn start(name: &str, url: Option<String>) -> Self {
        Self::with(name, url, CookieBanner::Off)
    }
    fn with(name: &str, url: Option<String>, cookies: CookieBanner) -> Self {
        let board = Arc::new(Mutex::new(None));
        let shown = board.clone();
        let (notes, noted) = mpsc::channel(8);
        let (agent, mut questions) = mpsc::channel::<(Request, oneshot::Sender<Value>)>(8);
        // Stands in for the agent. The PIN is 1234.
        tokio::spawn(async move {
            let open = || {
                serde_json::json!({"ok": true, "state": {"settings_pin_set": true, "app_version": "1"}, "settings": {
                    "player_url": "https://p.example/", "volume": 40, "muted": true, "resolution": "auto", "rotation": 0,
                    "display_power": "on", "schedule": {"dark_start": "22:00", "dark_end": "06:00", "days": []},
                    "display_off_method": "auto", "audio_output": "auto", "osk": "auto", "osk_layout": "de",
                    "cookie_banner": "off", "language": "en", "save_passwords": true}})
            };
            let mut server = Value::Null;
            let mut changed = serde_json::Map::new();
            while let Some((request, reply)) = questions.recv().await {
                let _ = reply.send(match request {
                    Request::Open => serde_json::json!({"ok": false, "why": "pin"}),
                    Request::Unlock { pin } if pin != "1234" => serde_json::json!({"ok": false, "why": "wrong", "left": 4}),
                    Request::Pair { code, .. } if code != "482 916" => {
                        serde_json::json!({"ok": false, "detail": "the code is wrong or not valid any more"})
                    }
                    Request::Pair { server: host, .. } => {
                        server = serde_json::json!({"host": host, "online": true});
                        serde_json::json!({"ok": true})
                    }
                    Request::Unpair => {
                        server = Value::Null;
                        serde_json::json!({"ok": true})
                    }
                    other => {
                        if let Request::Config { fields, .. } = other {
                            changed.extend(fields);
                        }
                        let mut answer = open();
                        answer["settings"].as_object_mut().unwrap().extend(changed.clone());
                        answer["state"]["server"] = server.clone();
                        answer
                    }
                });
            }
        });
        let profile = std::env::temp_dir().join(format!("flk-test-{name}"));
        let options = Options {
            url,
            state: watch::channel(State::Connecting).0,
            device_id: "FLK-A1B2C3".into(),
            lang: Lang::En,
            cookies,
            hide_av1: true,
            profile: profile.clone(),
            browser: std::env::var("FLK_TEST_BROWSER").expect("FLK_TEST_BROWSER is the path of Chromium"),
            extra_args: vec!["--headless=new".into()],
            links,
            agent,
            notes,
            keyboard: Box::new(move |command| {
                *shown.lock().unwrap() = match command {
                    Board::Show(field) => Some(field),
                    Board::Hide => None,
                }
            }),
            layout: Some(OskLayout::De),
        };
        let (control, requests) = mpsc::channel(8);
        Kiosk {
            notes: noted,
            control,
            task: tokio::spawn(run(options, requests)),
            profile,
            board,
        }
    }
    async fn eval(&self, script: &str) -> Value {
        let (tx, rx) = oneshot::channel();
        self.control.send(Control::Evaluate(script.into(), tx)).await.unwrap();
        // A window that is just being closed does not answer any more.
        let answer = tokio::time::timeout(Duration::from_secs(2), rx).await;
        answer.ok().and_then(Result::ok).unwrap_or_default()
    }
    async fn state(&self) -> State {
        let (tx, rx) = oneshot::channel();
        self.control.send(Control::State(tx)).await.unwrap();
        rx.await.unwrap_or(State::None)
    }
    /// Waits until the script returns true.
    async fn until(&self, script: &str) {
        let start = Instant::now();
        while self.eval(script).await != true {
            if start.elapsed() > Duration::from_secs(15) {
                let page = self.eval("location.href + ' ' + document.body.innerText").await;
                panic!("{script} stays false, state {:?}, page {page}", self.state().await);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    async fn shows(&self, text: &str) {
        self.until(&format!(
            "!!document.body && document.body.innerText.includes({})",
            serde_json::json!(text)
        ))
        .await;
    }
    /// Waits for the keyboard and returns the kind of field and whether it appears above.
    async fn keyboard(&self, wanted: Option<(Kind, bool)>) {
        for _ in 0..50 {
            let board = self.board.lock().unwrap().map(|f| (f.kind, f.above));
            if board == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("keyboard is {:?}, not {wanted:?}", self.board.lock().unwrap());
    }
    async fn type_keys(&self, text: &str) {
        for c in text.chars() {
            let key = match c {
                '<' => Key::Backspace,
                '>' => Key::Action,
                c => Key::Text(c.into()),
            };
            self.control.send(Control::Key(key)).await.unwrap();
        }
    }
    /// Keys arrive in the browser with a delay, so a script must not act before they are there.
    async fn enter_pin(&self) {
        self.until("!document.querySelector('[data-x=ok]').disabled").await;
        self.eval("document.querySelector('[data-x=ok]').click()").await;
    }
    async fn reload(&self) -> bool {
        let (tx, rx) = oneshot::channel();
        self.control.send(Control::Reload(tx)).await.unwrap();
        rx.await.unwrap()
    }
    async fn quit(self) {
        self.control.send(Control::Quit).await.unwrap();
        self.task.await.unwrap().unwrap();
    }
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

#[tokio::test]
async fn without_a_page_the_device_introduces_itself() {
    let k = Kiosk::start("none", None);
    for text in ["FLK-A1B2C3", "192.168.1.50", "No page configured"] {
        k.shows(text).await;
    }
    assert_eq!(k.state().await, State::None);
    k.quit().await;
}

#[tokio::test]
async fn a_refused_connection_shows_the_status_screen_until_the_page_answers() {
    let port = free_port().await;
    let k = Kiosk::start("refused", Some(format!("http://127.0.0.1:{port}/")));
    k.shows("Page not reachable").await;
    k.shows("does not answer").await;
    let server = Server::on(port).await;
    server.set("/", 200, "hello page");
    k.shows("hello page").await;
    assert_eq!(k.state().await, State::Ok);
    k.quit().await;
}

#[tokio::test]
async fn an_unknown_host_is_named() {
    let k = Kiosk::start("dns", Some("http://no-such-host.test/secret".into()));
    k.shows("no-such-host.test is not known").await;
    assert_eq!(k.eval("location.host").await, "flk.invalid");
    k.quit().await;
}

#[tokio::test]
async fn server_errors_are_replaced_but_not_found_is_delivered() {
    let server = Server::new().await;
    let url = server.set("/", 503, "raw server error");
    let k = Kiosk::start("http", Some(url));
    k.shows("reports an error (HTTP 503)").await;
    server.set("/", 404, "custom not found page");
    k.shows("custom not found page").await;
    k.quit().await;
}

#[tokio::test]
async fn an_invalid_certificate_shows_the_status_screen() {
    let port = free_port().await;
    let dir = std::env::temp_dir().join("flk-test-tls");
    std::fs::create_dir_all(&dir).unwrap();
    let make = "openssl req -x509 -newkey rsa:2048 -nodes -keyout k.pem -out c.pem -days 1 -subj /CN=localhost 2>/dev/null";
    assert!(std::process::Command::new("sh")
        .args(["-c", make])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    let mut tls = std::process::Command::new("openssl")
        .args([
            "s_server",
            "-quiet",
            "-www",
            "-key",
            "k.pem",
            "-cert",
            "c.pem",
            "-accept",
            &port.to_string(),
        ])
        .current_dir(&dir)
        .spawn()
        .unwrap();
    let k = Kiosk::start("cert", Some(format!("https://127.0.0.1:{port}/")));
    k.shows("No secure connection to 127.0.0.1").await;
    assert_eq!(k.eval("location.host").await, "flk.invalid");
    k.quit().await;
    let _ = (tls.kill(), tls.wait());
}

#[tokio::test]
async fn a_running_page_survives_a_failed_reload_and_comes_back() {
    let server = Server::new().await;
    let port = server.port;
    let url = server.set("/", 200, "first version");
    let k = Kiosk::start("reload", Some(url));
    k.shows("first version").await;
    server.stop().await;
    k.eval("window.kept = true; location.reload()").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(k.eval("window.kept").await, true, "the old document is still running");
    assert_eq!(k.state().await, State::Ok);
    let server = Server::on(port).await;
    server.set("/", 200, "second version");
    k.shows("second version").await;
    k.quit().await;
}

#[tokio::test]
async fn a_dead_link_changes_nothing() {
    let server = Server::new().await;
    let url = server.set("/", 200, "start");
    let dead = free_port().await;
    let k = Kiosk::start("link", Some(url));
    k.shows("start").await;
    k.eval(&format!("location.href = 'http://127.0.0.1:{dead}/'")).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    k.shows("start").await;
    assert_eq!(k.state().await, State::Ok);
    k.quit().await;
}

#[tokio::test]
async fn failing_frames_stay_black_also_inside_other_sites() {
    let server = Server::new().await;
    // A frame of the same site is readable for the page, an error page of the browser is not.
    let probe = "<iframe id=f src=/drop></iframe><script>f.onload = () => { let r = 'error page'; \
                 try { r = 'black ' + f.contentDocument.body.childElementCount } catch (e) {} parent.postMessage(r, '*') }</script>";
    server.set("/inner", 200, probe);
    let outer = format!(
        "outer<script>window.got = []; onmessage = e => got.push(e.data)</script>{probe}<iframe src='http://localhost:{}/inner'></iframe>",
        server.port
    );
    let k = Kiosk::start("frames", Some(server.set("/", 200, &outer)));
    k.until("window.got && got.length === 2").await;
    assert_eq!(k.eval("got.join()").await, "black 0,black 0");
    k.shows("outer").await;
    k.quit().await;
}

#[tokio::test]
async fn new_windows_open_in_the_existing_one() {
    let server = Server::new().await;
    server.set("/next", 200, "second page");
    let k = Kiosk::start("popup", Some(server.set("/", 200, "start")));
    k.shows("start").await;
    k.eval("window.open('/next', '_blank'); 1").await;
    k.shows("second page").await;
    k.quit().await;
}

#[tokio::test]
async fn sound_needs_no_touch_and_av1_is_hidden_everywhere() {
    let server = Server::new().await;
    let probe = "<script>const t = c => MediaSource.isTypeSupported('video/webm; codecs=\"' + c + '\"');\
                 parent.postMessage([t('av01.0.05M.08'), t('vp9')].join(), '*')</script>";
    server.set("/inner", 200, probe);
    let page = format!(
        "<script>window.got = []; onmessage = e => got.push(e.data)</script>{probe}<iframe src='http://localhost:{}/inner'></iframe>",
        server.port
    );
    let k = Kiosk::start("media", Some(server.set("/", 200, &page)));
    k.until("window.got && got.length === 2").await;
    assert_eq!(k.eval("got.join(' ')").await, "false,true false,true");
    assert_eq!(k.eval("new AudioContext().state").await, "running");
    let menu = "!document.body.dispatchEvent(new MouseEvent('contextmenu', {bubbles: true, cancelable: true}))";
    assert_eq!(k.eval(menu).await, true, "the browser menu stays closed");
    k.quit().await;
}

#[tokio::test]
async fn a_crashed_page_is_opened_again() {
    let server = Server::new().await;
    let mut k = Kiosk::start("crash", Some(server.set("/", 200, "alive")));
    k.shows("alive").await;
    k.eval("window.old = true").await;
    let kill = format!("pkill -KILL -f 'type=renderer.*{}'", k.profile.display());
    assert!(std::process::Command::new("sh").args(["-c", &kill]).status().is_ok());
    k.until("document.body && document.body.innerText.includes('alive') && !window.old")
        .await;
    assert_eq!(k.notes.try_recv().unwrap(), "The page crashed");
    k.quit().await;
}

#[tokio::test]
async fn a_second_session_waits_for_the_first() {
    let server = Server::new().await;
    let url = server.set("/", 200, "page");
    let first = Kiosk::start("lock", Some(url.clone()));
    first.shows("page").await;
    let second = Kiosk::start("lock", Some(url));
    tokio::time::sleep(Duration::from_secs(2)).await;
    first.shows("page").await;
    first.quit().await;
    second.shows("page").await;
    second.quit().await;
}

#[tokio::test]
async fn logins_survive_a_restart() {
    let server = Server::new().await;
    let url = server.set("/", 200, "login");
    let k = Kiosk::start("login", Some(url.clone()));
    k.shows("login").await;
    k.eval("document.cookie = 'lasting=1; max-age=99999'; document.cookie = 'session=1'; localStorage.pairing = 'abc'")
        .await;
    k.quit().await;
    let k = Kiosk::start("login", Some(url));
    k.shows("login").await;
    let kept = k
        .eval("[document.cookie.includes('lasting=1'), document.cookie.includes('session=1'), localStorage.pairing].join()")
        .await;
    assert_eq!(kept, "true,true,abc");
    k.quit().await;
}

#[tokio::test]
async fn the_address_changes_without_a_restart() {
    let server = Server::new().await;
    let first = server.set("/", 200, "first page");
    let second = server.set("/second", 200, "second page");
    let k = Kiosk::start("url", Some(first));
    k.shows("first page").await;
    k.control.send(Control::Url(Some(second))).await.unwrap();
    k.shows("second page").await;
    k.control.send(Control::Url(None)).await.unwrap();
    k.shows("No page configured").await;
    assert!(!k.reload().await, "there is nothing to reload");
    k.quit().await;
}

#[tokio::test]
async fn reload_and_restart_bring_the_new_content() {
    let server = Server::new().await;
    let k = Kiosk::start("renew", Some(server.set("/", 200, "old")));
    k.shows("old").await;
    server.set("/", 200, "new");
    assert!(k.reload().await);
    k.shows("new").await;
    server.set("/", 200, "newest");
    k.control.send(Control::RestartBrowser).await.unwrap();
    k.shows("newest").await;
    k.quit().await;
}

#[tokio::test]
async fn identify_appears_above_the_page_and_goes_away() {
    let server = Server::new().await;
    let policy = "<meta http-equiv=Content-Security-Policy content=\"default-src 'none'; script-src 'unsafe-inline'\">page";
    let k = Kiosk::start("identify", Some(server.set("/", 200, policy)));
    k.shows("page").await;
    k.control.send(Control::Identify(2)).await.unwrap();
    k.until("(e => !!e && e.matches(':popover-open') && e.offsetHeight > 50 && e.offsetWidth === innerWidth)(document.getElementById('flk-identify'))")
        .await;
    let content = k
        .eval("document.getElementById('flk-identify').shadowRoot === null && !document.body.innerText.includes('FLK')")
        .await;
    assert_eq!(content, true, "the page cannot read it");
    k.until("!document.getElementById('flk-identify')").await;
    k.quit().await;
}

#[tokio::test]
async fn the_keyboard_types_into_pages_and_frames() {
    let server = Server::new().await;
    server.set(
        "/inner",
        200,
        "<input id=i oninput=\"parent.postMessage('inner ' + value, '*')\"><script>onmessage = () => i.focus()</script>",
    );
    let body = format!(
        "<style>input {{ display: block }}</style><script>window.got = []; onmessage = e => got.push(e.data)</script>\
         <form onsubmit='got.push(\"sent\"); return false'><input id=a><input id=b type=email><button>Send</button></form>\
         <input id=n type=number><input id=r readonly><div id=c contenteditable>x</div><dialog id=d><input id=m></dialog>\
         <iframe id=f src='http://localhost:{}/inner'></iframe>",
        server.port
    );
    let k = Kiosk::start("type", Some(server.set("/", 200, &body)));
    k.until("!!window.got && !!document.getElementById('f')").await;
    k.keyboard(None).await;
    k.eval("a.focus()").await;
    k.keyboard(Some((Kind::Text, false))).await;
    k.type_keys("Grüße ÄÖß€x<").await;
    k.until("a.value === 'Grüße ÄÖß€'").await;
    k.type_keys(">").await;
    k.keyboard(Some((Kind::Email, false))).await;
    k.type_keys("a@b.de>").await;
    k.until("b.value === 'a@b.de' && got.includes('sent')").await;
    k.eval("n.focus()").await;
    k.keyboard(Some((Kind::Number, false))).await;
    k.eval("r.focus()").await;
    k.keyboard(None).await;
    k.eval("c.focus()").await;
    k.keyboard(Some((Kind::Text, false))).await;
    // Everything outside of a modal dialog is dead for the page, but the keyboard is not part of it.
    k.eval("d.showModal(); m.focus()").await;
    k.type_keys("modal").await;
    k.until("m.value === 'modal'").await;
    k.eval("d.close(); document.activeElement.blur()").await;
    k.keyboard(None).await;
    // The frame belongs to another site and runs in a process of its own.
    k.eval("f.focus(); f.contentWindow.postMessage(1, '*')").await;
    k.keyboard(Some((Kind::Text, false))).await;
    k.type_keys("Öl").await;
    k.until("got.includes('inner Öl')").await;
    k.eval("f.focus(); 1").await;
    k.type_keys("\t").await;
    k.quit().await;
}

#[tokio::test]
async fn the_page_cannot_reach_the_keyboard_or_open_the_settings() {
    let server = Server::new().await;
    let page = "<input id=a autofocus><script>window.found = [typeof flkFocus, typeof flkNext, typeof flkAgent].join()</script>";
    let k = Kiosk::start("shield", Some(server.set("/", 200, page)));
    k.until("window.found === 'undefined,undefined,undefined'").await;
    k.keyboard(Some((Kind::Text, false))).await;
    k.control.send(Control::Key(Key::Hide)).await.unwrap();
    k.keyboard(None).await;
    // Only a real finger counts, not an event that the page makes up.
    k.eval("dispatchEvent(new PointerEvent('pointerdown', {screenX: 1, screenY: 1})); window.mine = 1")
        .await;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(k.eval("window.mine").await, 1, "the page is still in front");
    k.quit().await;
}

#[tokio::test]
async fn the_settings_screen_covers_the_page_until_it_is_closed() {
    let server = Server::new().await;
    let k = Kiosk::start("settings", Some(server.set("/", 200, "<input id=a autofocus>running page")));
    k.shows("running page").await;
    k.eval("window.kept = 1").await;
    k.control.send(Control::OpenSettings).await.unwrap();
    k.shows("Enter the PIN").await;
    k.keyboard(None).await;
    k.type_keys("9999").await;
    k.enter_pin().await;
    k.shows("Wrong PIN. 4 attempts left.").await;
    k.type_keys("1234").await;
    k.enter_pin().await;
    k.shows("(C) R. Trunk").await;
    k.eval("document.getElementById('url').focus()").await;
    k.keyboard(Some((Kind::Url, false))).await;
    k.type_keys("neu").await;
    k.until("document.getElementById('url').value.startsWith('neu')").await;
    k.eval("document.querySelector('[data-sect=sound]').click(); document.querySelector('[data-sect=page]').click()")
        .await;
    k.until("document.getElementById('url').value.startsWith('neu')").await;
    k.eval("document.querySelector('[data-do=done]').click()").await;
    k.shows("running page").await;
    assert_eq!(k.eval("window.kept").await, 1, "the page was not loaded again");
    k.until("document.visibilityState === 'visible'").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    k.keyboard(None).await;
    k.control.send(Control::OpenSettings).await.unwrap();
    k.shows("Enter the PIN").await;
    k.quit().await;
}

#[tokio::test]
async fn the_settings_screen_changes_language_and_cookie_banners() {
    let k = Kiosk::start("choices", None);
    k.shows("No page configured").await;
    k.control.send(Control::OpenSettings).await.unwrap();
    k.shows("Enter the PIN").await;
    k.type_keys("1234").await;
    k.enter_pin().await;
    k.shows("Banners stay until somebody answers them.").await;
    k.eval("document.querySelector('[data-seg=cookie_banner][data-v=reject]').click()")
        .await;
    k.shows("Rejects everything that is not necessary.").await;
    k.eval("document.querySelector('[data-sect=device]').click()").await;
    k.shows("Device ID").await;
    k.eval("document.querySelector('[data-seg=language][data-v=de]').click()").await;
    k.shows("Geräte-ID").await;
    k.shows("Tastatur").await;
    k.quit().await;
}

#[tokio::test]
async fn the_settings_screen_connects_to_a_server() {
    let k = Kiosk::start("connect", None);
    k.shows("No page configured").await;
    k.control.send(Control::OpenSettings).await.unwrap();
    k.shows("Enter the PIN").await;
    k.type_keys("1234").await;
    k.enter_pin().await;
    k.shows("(C) R. Trunk").await;
    let click = |what: &'static str| k.eval(what);
    click("document.querySelector('[data-sect=device]').click()").await;
    click("document.querySelector('[data-do=link]').click()").await;
    k.until("document.activeElement.id === 'server'").await;
    k.keyboard(Some((Kind::Text, true))).await;
    k.type_keys("10.0.0.5:8443").await;
    k.until("document.getElementById('server').value === '10.0.0.5:8443'").await;
    click("document.getElementById('code').focus()").await;
    k.type_keys("111 111").await;
    k.until("document.getElementById('code').value === '111 111'").await;
    click("document.querySelector('[data-do=connect]').click()").await;
    k.shows("The code is wrong or not valid any more.").await;
    // What has been typed stays, only the code has to be corrected.
    k.until("document.getElementById('server').value === '10.0.0.5:8443'").await;
    click("document.getElementById('code').select()").await;
    k.type_keys("482 916").await;
    k.until("document.getElementById('code').value === '482 916'").await;
    click("document.querySelector('[data-do=connect]').click()").await;
    k.shows("Connected to this server.").await;
    click("document.querySelector('[data-do=unlink]').click()").await;
    click("document.querySelector('.box [data-x=\"1\"]').click()").await;
    k.shows("Connect to a server").await;
    k.quit().await;
}

/// A banner that no rule knows, with the words that such banners use.
const UNKNOWN: &str = "<div style='position:fixed;bottom:0;left:0;right:0;height:200px;background:#eee' id=box><p>We use cookies to improve this website.</p>\
    <button onclick=\"answer('yes')\">Accept all</button> <button onclick=\"answer('no')\">Reject all</button></div>";
/// Looks like Cookiebot, whose rule checks and calls functions of the page itself.
const COOKIEBOT: &str = "<div id=CybotCookiebotDialog style='position:fixed;top:0;width:500px;height:300px;background:#eee'>\
    <div id=CybotCookiebotDialogBodyUnderlay></div><p>This website uses cookies. We use cookies to improve it.</p>\
    <button id=CybotCookiebotDialogBodyLevelButtonLevelOptinAllowAll onclick=\"answer('yes')\">Allow all</button>\
    <button id=CybotCookiebotDialogBodyButtonDecline onclick=\"answer('no')\">Deny</button></div>\
    <script>var Cookiebot = {hasResponse: false, dialog: {visible: true, submitDecline(){ answer('no') }}, \
    submitCustomConsent(){ answer('no') }, hide(){}, withdraw(){}, show(){}}</script>";

fn with_banner(banner: &str) -> String {
    let script =
        "function answer(a) { document.title += a; const b = document.querySelector('#box, #CybotCookiebotDialog'); if (b) b.remove(); \
        if (window.Cookiebot) Cookiebot.hasResponse = true }";
    format!("<title>:</title><body><h1>Shop</h1><script>{script}</script>{banner}</body>")
}

#[tokio::test]
async fn cookie_banners_are_answered_as_configured() {
    let server = Server::new().await;
    for (name, banner) in [("unknown", UNKNOWN), ("cookiebot", COOKIEBOT)] {
        for (wanted, title) in [(CookieBanner::Reject, ":no"), (CookieBanner::Accept, ":yes")] {
            let url = server.set("/", 200, &with_banner(banner));
            let k = Kiosk::with(&format!("cookies-{name}-{}", wanted.name()), Some(url), wanted);
            k.until(&format!("document.title === '{title}'")).await;
            assert_eq!(k.eval("typeof flkCookies + typeof flkConsent").await, "undefinedundefined");
            k.quit().await;
        }
    }
}

#[tokio::test]
async fn other_questions_and_switched_off_banners_stay() {
    let server = Server::new().await;
    let other = UNKNOWN.replace(
        "We use cookies to improve this website.",
        "Three colleagues want to join your team.",
    );
    let url = server.set("/", 200, &with_banner(&other));
    let k = Kiosk::with("cookies-other", Some(url), CookieBanner::Accept);
    let off = Kiosk::start("cookies-off", Some(server.set("/off", 200, &with_banner(UNKNOWN))));
    k.shows("Three colleagues").await;
    off.shows("We use cookies").await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    for kiosk in [k, off] {
        assert_eq!(kiosk.eval("document.title").await, ":");
        kiosk.quit().await;
    }
}

#[tokio::test]
async fn a_banner_that_always_returns_does_not_reload_forever() {
    let server = Server::new().await;
    let page = with_banner(UNKNOWN).replace(
        "document.title += a;",
        "sessionStorage.n = +(sessionStorage.n ?? 0) + 1; location.reload();",
    );
    let k = Kiosk::with("cookies-loop", Some(server.set("/", 200, &page)), CookieBanner::Reject);
    k.until("sessionStorage.n === '3'").await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(k.eval("sessionStorage.n").await, "3");
    k.quit().await;
}

#[tokio::test]
async fn the_language_changes_at_once() {
    let k = Kiosk::start("language", None);
    k.shows("No page configured").await;
    k.control.send(Control::Language(Lang::De)).await.unwrap();
    k.until("document.documentElement.lang === 'de' && document.body.innerText.includes('eingerichtet')")
        .await;
    k.quit().await;
}
