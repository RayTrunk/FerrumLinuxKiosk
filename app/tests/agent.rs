//! Runs the agent with a session and a command line made up by the test.
use flk::agent::{run, Options};
use flk::settings::{Screen, Settings};
use flk::wire::{receive, send, Hello, Request, Status, Task, ToAgent, ToSession};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

const CONF: &str = "ENGINE=chromium\nPLAYER_URL=https://a.example/\nMQTT_HOST=mqtt.example.invalid\nROOM='it'\"'\"'s here'\n";

struct Device {
    dir: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new(name: &str, conf: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("flk-agent-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["data/state", "run", "policies"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        std::fs::write(dir.join("flk.conf"), conf).unwrap();
        std::fs::write(
            dir.join("data/identity.json"),
            r#"{"device_id": "FLK-TEST01", "mac": "m", "interface": "lan"}"#,
        )
        .unwrap();
        let tool = dir.join("systemctl");
        std::fs::write(&tool, format!("#!/bin/sh\necho \"$*\" >> {}/calls\n", dir.display())).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut device = Device {
            dir,
            task: tokio::spawn(async {}),
        };
        device.start(None).await;
        device
    }
    async fn start(&mut self, users: Option<(u32, u32)>) {
        self.task.abort();
        let _ = std::fs::remove_file(self.dir.join("run/agent.sock"));
        let me = unsafe { libc::getuid() };
        let (kiosk_uid, admin_uid) = users.unwrap_or((me, me));
        let options = Options {
            conf: self.dir.join("flk.conf"),
            data: self.dir.join("data"),
            run: self.dir.join("run"),
            policies: self.dir.join("policies"),
            systemctl: self.dir.join("systemctl").to_str().unwrap().into(),
            kiosk_uid,
            admin_uid,
        };
        self.task = tokio::spawn(async move { run(options).await.unwrap() });
        while !self.dir.join("run/agent.sock").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn ask(&self, request: Hello) -> Value {
        let stream = UnixStream::connect(self.dir.join("run/agent.sock")).await.unwrap();
        let (reader, mut writer) = stream.into_split();
        send(&mut writer, &request).await.unwrap();
        receive(&mut BufReader::new(reader)).await.unwrap().unwrap()
    }
    async fn command(&self, message: Value) -> Value {
        self.ask(Hello::Command(message)).await
    }
    async fn set(&self, message: Value) -> Value {
        self.ask(Hello::Config(message.as_object().unwrap().clone())).await
    }
    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join(file)).unwrap_or_default()
    }
    async fn session(&self) -> Session {
        let stream = UnixStream::connect(self.dir.join("run/agent.sock")).await.unwrap();
        let (reader, mut writer) = stream.into_split();
        send(&mut writer, &Hello::Session).await.unwrap();
        Session {
            reader: BufReader::new(reader),
            writer,
        }
    }
}

struct Session {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Session {
    async fn next(&mut self) -> ToSession {
        let message = tokio::time::timeout(Duration::from_secs(5), receive(&mut self.reader)).await;
        message.expect("the agent sends something").unwrap().unwrap()
    }
    async fn settings(&mut self) -> (u64, Settings) {
        match self.next().await {
            ToSession::Settings { seq, settings } => (seq, settings),
            other => panic!("{other:?}"),
        }
    }
    /// Asks as the settings screen. New settings that arrive in the meantime are confirmed and returned.
    async fn ask(&mut self, request: Request) -> (Value, Option<Settings>) {
        send(&mut self.writer, &ToAgent::Request { id: 1, request }).await.unwrap();
        let mut new = None;
        loop {
            match self.next().await {
                ToSession::Answer { answer, .. } => return (answer, new),
                ToSession::Settings { seq, settings } => {
                    self.report(seq, None).await;
                    new = Some(settings);
                }
                other => panic!("{other:?}"),
            }
        }
    }
    async fn report(&mut self, applied: u64, error: Option<&str>) {
        let status = Status {
            applied,
            error: error.map(Into::into),
            page_state: "ok".into(),
            ..Status::default()
        };
        send(&mut self.writer, &ToAgent::Status(Box::new(status))).await.unwrap();
    }
}

#[tokio::test]
async fn settings_reach_the_file_and_the_session() {
    let d = Device::new("settings", CONF).await;
    let mut session = d.session().await;
    let (first, settings) = session.settings().await;
    assert_eq!((settings.volume, settings.muted, settings.screen), (40, true, Screen::On));

    let answer = d
        .set(json!({"volume": 30, "muted": false, "player_url": "", "rotation": 45, "debug_inspector": true}))
        .await;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["changed"], json!(["MUTED", "PLAYER_URL", "VOLUME"]));
    assert_eq!(answer["rejected"], json!({"rotation": "must be 0, 90, 180 or 270"}));
    assert_eq!(answer["ignored"], json!(["debug_inspector"]));
    let (second, settings) = session.settings().await;
    assert!(second > first);
    assert_eq!((settings.volume, settings.muted, settings.url), (30, false, None));
    let conf = d.read("flk.conf");
    assert!(
        conf.contains("VOLUME='30'\n") && conf.contains("ROOM='it'\"'\"'s here'\n"),
        "{conf}"
    );
    assert_eq!(d.read("calls"), "", "nothing is restarted");
}

#[tokio::test]
async fn an_impossible_resolution_is_reported_to_the_sender() {
    let d = Device::new("resolution", CONF).await;
    let mut session = d.session().await;
    let (seq, _) = session.settings().await;
    session.report(seq, None).await;
    let request = json!({"resolution": "800x600"});
    let (answer, _) = tokio::join!(d.set(request), async {
        let (seq, settings) = session.settings().await;
        assert_eq!(settings.resolution.as_deref(), Some("800x600"));
        session.report(seq, Some("The display does not offer 800x600")).await;
    });
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["detail"], "The display does not offer 800x600");
}

#[tokio::test]
async fn commands_hold_and_survive_a_restart_of_the_agent() {
    let mut d = Device::new("commands", CONF).await;
    let mut session = d.session().await;
    session.settings().await;
    let answer = d.command(json!({"id": "7", "action": "set_volume", "value": 80})).await;
    assert_eq!(
        answer,
        json!({"id": "7", "action": "set_volume", "ok": true, "detail": "volume 80"})
    );
    assert_eq!(session.settings().await.1.volume, 80);
    d.command(json!({"action": "unmute"})).await;
    assert!(!session.settings().await.1.muted);
    d.command(json!({"action": "display_off"})).await;
    let (_, settings) = session.settings().await;
    assert_eq!((settings.screen, settings.muted), (Screen::Off, true), "dark means silent");
    assert_eq!(d.read("flk.conf"), CONF, "commands are not settings");

    drop(session);
    d.start(None).await;
    let (_, settings) = d.session().await.settings().await;
    assert_eq!((settings.screen, settings.volume), (Screen::Off, 80));
    d.command(json!({"action": "display_on"})).await;
    let state = d.ask(Hello::Status).await;
    assert_eq!(
        (&state["volume"], &state["muted"], &state["display_power"]),
        (&json!(80), &json!(false), &json!("on"))
    );
    assert_eq!(state["device_id"], "FLK-TEST01");
}

#[tokio::test]
async fn the_browser_answers_through_the_agent() {
    let d = Device::new("tasks", CONF).await;
    let answer = d.command(json!({"action": "identify"})).await;
    assert_eq!(answer["ok"], false);
    d.command(json!({"action": "reload"})).await;
    assert_eq!(
        d.read("calls"),
        "restart flk-kiosk.service\n",
        "without a session the service restarts"
    );

    let mut session = d.session().await;
    session.settings().await;
    let reload = d.command(json!({"action": "reload"}));
    let (answer, _) = tokio::join!(reload, async {
        let ToSession::Do { id, task: Task::Reload } = session.next().await else {
            panic!()
        };
        let error = Some("no page is configured".into());
        send(&mut session.writer, &ToAgent::Done { id, error, image: None }).await.unwrap();
    });
    assert_eq!((&answer["ok"], &answer["detail"]), (&json!(false), &json!("no page is configured")));
}

#[tokio::test]
async fn a_screenshot_travels_with_the_answer() {
    let d = Device::new("picture", CONF).await;
    let mut session = d.session().await;
    session.settings().await;
    let image = "x".repeat(700_000);
    let (answer, _) = tokio::join!(d.command(json!({"id": "1", "action": "screenshot"})), async {
        let ToSession::Do {
            id,
            task: Task::Screenshot,
        } = session.next().await
        else {
            panic!()
        };
        let image = Some(image.clone());
        send(&mut session.writer, &ToAgent::Done { id, error: None, image }).await.unwrap();
    });
    assert_eq!((&answer["ok"], &answer["detail"]), (&json!(true), &json!("screenshot taken")));
    assert_eq!(answer["image"], image);
}

#[tokio::test]
async fn volume_keys_need_permission() {
    let d = Device::new("keys", CONF).await;
    let mut session = d.session().await;
    session.settings().await;
    let up = ToAgent::Key("volume_up".into());
    send(&mut session.writer, &up).await.unwrap();
    d.set(json!({"local_volume_keys": true})).await;
    assert_eq!(session.settings().await.1.volume, 40, "the first key had no effect");
    send(&mut session.writer, &up).await.unwrap();
    assert_eq!(session.settings().await.1.volume, 45);
}

#[tokio::test]
async fn only_root_commands_and_only_the_kiosk_shows() {
    let mut d = Device::new("rights", CONF).await;
    let me = unsafe { libc::getuid() };
    d.start(Some((me, me + 1))).await;
    let answer = d.command(json!({"action": "reboot"})).await;
    assert_eq!(answer["ok"], false);
    d.start(Some((me + 1, me))).await;
    assert_eq!(d.ask(Hello::Session).await["ok"], false);
    assert_eq!(d.command(json!({"action": "ping"})).await["detail"], "pong");
    assert_eq!(d.read("calls"), "");
}

#[tokio::test]
async fn passwords_and_engine_change_outside_the_session() {
    let d = Device::new("policy", CONF).await;
    d.set(json!({"save_passwords": false})).await;
    assert_eq!(d.read("policies/flk-passwords.json"), "{\"PasswordManagerEnabled\": false}\n");
    d.set(json!({"save_passwords": true})).await;
    assert!(!d.dir.join("policies/flk-passwords.json").exists());
    d.set(json!({"engine": "cog"})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(d.read("calls"), "restart flk-kiosk.service\n");
}

#[tokio::test]
async fn a_setting_that_cannot_be_saved_does_not_apply() {
    let d = Device::new("full", CONF).await;
    std::fs::create_dir(d.dir.join("flk.tmp")).unwrap();
    let answer = d.set(json!({"volume": 30})).await;
    assert_eq!(answer["ok"], false);
    assert_eq!(d.ask(Hello::Status).await["volume"], 40);
}

fn fields(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[tokio::test]
async fn the_settings_screen_needs_the_pin() {
    let d = Device::new("pin", CONF).await;
    let mut session = d.session().await;
    session.settings().await;
    let change = || Request::Config {
        fields: fields(json!({"volume": 10})),
        trial: false,
    };
    let why = |(answer, _): (Value, _)| answer["why"].clone();
    assert_eq!(why(session.ask(Request::Open).await), "no_pin", "a page is running");
    assert_eq!(why(session.ask(change()).await), "closed");

    assert_eq!(d.command(json!({"action": "set_pin", "pin": "0815"})).await["detail"], "PIN set");
    assert_eq!(why(session.ask(Request::Open).await), "pin");
    let (answer, _) = session.ask(Request::Unlock { pin: "1111".into() }).await;
    assert_eq!((&answer["why"], &answer["left"]), (&json!("wrong"), &json!(4)));
    assert_eq!(why(session.ask(change()).await), "closed");

    let (answer, _) = session.ask(Request::Unlock { pin: "0815".into() }).await;
    assert_eq!((&answer["ok"], &answer["settings"]["volume"]), (&json!(true), &json!(40)));
    let (answer, settings) = session.ask(change()).await;
    assert_eq!((&answer["ok"], settings.unwrap().volume), (&json!(true), 10));
    session.ask(Request::Close).await;
    assert_eq!(why(session.ask(Request::State).await), "closed");
    assert_eq!(d.ask(Hello::Status).await["settings_pin_set"], true);
}

#[tokio::test]
async fn a_new_device_opens_without_a_pin() {
    let d = Device::new("fresh", "PLAYER_URL=\n").await;
    let mut session = d.session().await;
    session.settings().await;
    assert_eq!(session.ask(Request::Open).await.0["ok"], true);
    let set = json!({"action": "set_pin", "pin": "1234"});
    assert_eq!(session.ask(Request::Command(set)).await.0["ok"], true);
    assert_eq!(session.ask(Request::Open).await.0["why"], "pin");
}

#[tokio::test]
async fn an_unconfirmed_resolution_returns() {
    let d = Device::new("trial", "PLAYER_URL=\n").await;
    let mut session = d.session().await;
    session.settings().await;
    session.ask(Request::Open).await;
    let turn = |degrees| Request::Config {
        fields: fields(json!({"rotation": degrees})),
        trial: true,
    };
    let (answer, settings) = session.ask(turn(90)).await;
    assert_eq!((&answer["ok"], settings.unwrap().rotation), (&json!(true), 90));
    assert!(
        !d.read("flk.conf").contains("DISPLAY_ROTATION"),
        "a power cut now also brings back the old one"
    );
    let (_, settings) = session.ask(Request::Keep(false)).await;
    assert_eq!(settings.unwrap().rotation, 0);

    session.ask(turn(180)).await;
    assert_eq!(session.ask(Request::Keep(true)).await.0["ok"], true);
    assert!(d.read("flk.conf").contains("DISPLAY_ROTATION='180'"));
    assert_eq!(session.ask(Request::Keep(true)).await.0["ok"], false, "nothing is left to confirm");
}

/// One request to the management API of the test server.
async fn api(key: &str, method: &str, path: &str, body: Value) -> Value {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect("127.0.0.1:8080").await.unwrap();
    let head = format!(
        "{method} /api/v1/tenants/test/devices{path} HTTP/1.0\r\nX-API-Key: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all((head + &body).as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// Needs the server of tests/server.sh, `FLK_TEST_SERVER` is its folder.
#[tokio::test]
async fn the_server_controls_the_device() {
    let Ok(server) = std::env::var("FLK_TEST_SERVER").map(PathBuf::from) else {
        return;
    };
    let secret = |name: &str| std::fs::read_to_string(server.join(name)).unwrap().trim().to_string();
    let mut d = Device::new("server", CONF).await;
    let certs = d.dir.join("data/certs");
    std::fs::create_dir_all(&certs).unwrap();
    std::fs::copy(server.join("mosquitto/config/certs/ca.crt"), certs.join("ca.crt")).unwrap();
    std::fs::write(certs.join("mqtt-token.txt"), secret("device-token")).unwrap();
    std::fs::write(d.dir.join("data/identity.json"), r#"{"device_id": "FLK-123456"}"#).unwrap();
    std::fs::write(
        d.dir.join("flk.conf"),
        "TENANT_ID=test\nMQTT_HOST=127.0.0.1\nMQTT_PORT=8883\nROOM=lobby\n",
    )
    .unwrap();
    let key = secret("api-key");
    let device = || async { api(&key, "GET", "", json!({})).await["devices"]["FLK-123456"].clone() };
    let reaches = |field: &'static str, wanted: Value| async move {
        for _ in 0..50 {
            if device().await[field] == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{field} is {}, not {wanted}", device().await[field]);
    };
    // Clears what an earlier run has left on the broker.
    api(&key, "PUT", "/FLK-123456/config", json!({"rotation": 0})).await;
    d.start(None).await;
    reaches("online", json!(true)).await;

    api(&key, "PUT", "/FLK-123456/config", json!({"rotation": 90, "display_power": "off"})).await;
    reaches("rotation", json!("90")).await;
    reaches("display_power", json!("off")).await;
    assert!(d.read("flk.conf").contains("DISPLAY_ROTATION='90'"));

    let id = api(&key, "POST", "/FLK-123456/cmd", json!({"action": "ping"})).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ack = api(&key, "GET", &format!("/FLK-123456/acks/{id}"), json!({})).await;
    assert_eq!(ack["detail"], "pong");

    // Sending the same value again is an order, even if the device has a different one by now.
    api(
        &key,
        "PUT",
        "/FLK-123456/config",
        json!({"volume": 33, "rotation": 90, "osk": "on"}),
    )
    .await;
    reaches("volume", json!(33)).await;
    d.set(json!({"volume": 66})).await;
    reaches("volume", json!(66)).await;
    api(
        &key,
        "PUT",
        "/FLK-123456/config",
        json!({"volume": 33, "rotation": 90, "osk": "on"}),
    )
    .await;
    reaches("volume", json!(33)).await;
    let pin = api(&key, "POST", "/FLK-123456/cmd", json!({"action": "set_pin", "pin": "0815"})).await;
    assert_eq!(pin["ok"], true);
    reaches("settings_pin_set", json!(true)).await;

    // A change on the device survives the stored message that comes with the next connection.
    d.set(json!({"rotation": 180})).await;
    d.start(None).await;
    reaches("rotation", json!("180")).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    reaches("rotation", json!("180")).await;
}
