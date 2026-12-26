use anyhow::{bail, Result};
use flk::config::{Config, Power, CONF_PATH};
use flk::hardware::{self, output};
use flk::link::Link;
use flk::page::State;
use flk::session::{self, Control};
use flk::settings::Settings;
use flk::{agent, codecs, ctl, net, outputs, status::Lang, wire};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, watch};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("session") => run_session().await,
        Some("agent") => agent::run(agent::Options::device()).await,
        Some("ctl") => {
            if !ctl::run(&args[1..]).await? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("Usage: flk session | flk agent | flk ctl ... | flk --version"),
    }
}

async fn run_session() -> Result<()> {
    let conf = std::env::var("FLK_CONF").unwrap_or(CONF_PATH.into());
    let config = Config::load(Path::new(&conf));
    // Until the agent answers, a display with a schedule stays on.
    let settings = Settings::new(&config, config.power != Power::Off);
    let gpu = output("vainfo", &["--display", "drm"]).await;
    let version = output("/usr/bin/chromium", &["--version"]).await.unwrap_or_default();

    let (control, requests) = mpsc::channel(16);
    let (settings_out, settings_in) = watch::channel((0, settings.clone()));
    let (reports_out, reports) = watch::channel(hardware::Report::default());
    let (pages_out, pages) = watch::channel(State::Connecting);
    let (keys_out, keys) = mpsc::channel(8);

    let home = PathBuf::from(std::env::var("HOME").unwrap_or("/home/kiosk".into()));
    let options = session::Options {
        device_id: device_id(),
        lang: Lang::from_locale(&locale()),
        hide_av1: codecs::hide_av1(settings.av1, gpu.as_deref()),
        profile: home.join("chromium"),
        browser: "/usr/bin/chromium".into(),
        extra_args: vec!["--ozone-platform=wayland".into()],
        links: net::links,
        url: settings.url,
        state: pages_out,
    };
    tokio::spawn(hardware::keep(settings_in.clone(), reports_out, keys_out));
    tokio::spawn(follow_settings(settings_in, control.clone(), gpu));
    let link = Link {
        socket: wire::SOCKET.into(),
        settings: settings_out,
        control: control.clone(),
        reports,
        pages,
        keys,
        browser_version: version.split(" built").next().unwrap_or("").trim().into(),
    };
    tokio::spawn(link.run());

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = compositor_ended() => {}
        }
        let _ = control.send(Control::Quit).await;
        // Keeps the channel open, a closed one would also end the session.
        std::future::pending::<()>().await;
    });
    wait_for_display().await;
    session::run(options, requests).await
}

/// Passes on the settings that concern the browser, which ignores those that are not new.
async fn follow_settings(mut settings: watch::Receiver<(u64, Settings)>, control: mpsc::Sender<Control>, gpu: Option<String>) {
    while settings.changed().await.is_ok() {
        let (url, av1) = {
            let (_, settings) = &*settings.borrow_and_update();
            (settings.url.clone(), settings.av1)
        };
        let _ = control.send(Control::Url(url)).await;
        let _ = control.send(Control::HideAv1(codecs::hide_av1(av1, gpu.as_deref()))).await;
    }
}

/// Without any display Chromium opens no window and keeps two CPU cores half busy. This matters
/// only at the start, a running browser copes with a display that is removed.
async fn wait_for_display() {
    while let Some(outputs) = hardware::displays().await {
        if outputs::has_display(&outputs) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Returns when sway is gone. systemd does not end this process with the service, because the
/// login session puts it into a scope of its own.
async fn compositor_ended() {
    if let Ok(path) = std::env::var("SWAYSOCK") {
        if let Ok(mut socket) = UnixStream::connect(path).await {
            let _ = socket.read(&mut [0; 16]).await;
            return;
        }
    }
    std::future::pending().await
}

fn device_id() -> String {
    let identity = std::fs::read_to_string("/data/identity.json").unwrap_or_default();
    let identity: serde_json::Value = serde_json::from_str(&identity).unwrap_or_default();
    match identity["device_id"].as_str() {
        Some(id) => id.into(),
        None => std::fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap_or_default()
            .trim()
            .into(),
    }
}

fn locale() -> String {
    let system = || flk::config::parse_shell(&std::fs::read_to_string("/etc/default/locale").unwrap_or_default()).remove("LANG");
    std::env::var("LANG")
        .ok()
        .filter(|l| !l.is_empty() && !l.starts_with("C"))
        .or_else(system)
        .unwrap_or_default()
}
