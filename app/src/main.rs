use anyhow::{bail, Result};
use flk::config::{Config, Osk, Power, CONF_PATH};
use flk::hardware::{self, output};
use flk::link::Link;
use flk::page::State;
use flk::session::{self, Control};
use flk::settings::Settings;
use flk::{agent, codecs, ctl, installer, net, osk, osk_window, outputs, touch, update, wire};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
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
        Some("agent") => run_agent().await,
        Some("ctl") => {
            if !ctl::run(&args[1..]).await? {
                std::process::exit(1);
            }
            Ok(())
        }
        // Only the version that is ready goes to the standard output, for flk-maintenance-update.
        Some("update") => {
            match update::fetch_newer(&update::Options::device())? {
                Ok(version) => println!("{version}"),
                Err(why) => eprintln!("[flk] {why}"),
            }
            Ok(())
        }
        // Only on the USB stick
        Some("installer") => installer::run(&args[1..]),
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("Usage: flk session | flk agent | flk ctl ... | flk update | flk --version"),
    }
}

async fn run_agent() -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    agent::run(agent::Options::device(), async move { _ = terminate.recv().await }).await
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
    let (questions_out, questions) = mpsc::channel(8);
    let (notes_out, notes) = mpsc::channel(32);
    let (visible_out, keyboard_visible) = watch::channel(false);
    let typed = control.clone();
    let board = osk_window::start(move |key| drop(typed.try_send(Control::Key(key))));
    if let Err(error) = &board {
        eprintln!("[flk] No on-screen keyboard: {error:#}");
    }

    let home = PathBuf::from(std::env::var("HOME").unwrap_or("/home/kiosk".into()));
    let options = session::Options {
        device_id: device_id(),
        lang: settings.language,
        cookies: settings.cookie_banner,
        hide_av1: codecs::hide_av1(settings.av1, gpu.as_deref()),
        profile: home.join("chromium"),
        browser: "/usr/bin/chromium".into(),
        extra_args: vec!["--ozone-platform=wayland".into()],
        links: net::links,
        agent: questions_out,
        notes: notes_out,
        keyboard: Box::new(move |command| {
            visible_out.send_replace(matches!(command, osk::Command::Show(_)));
            if let Ok(board) = &board {
                board.send(command);
            }
        }),
        layout: None,
        url: settings.url,
        state: pages_out,
    };
    let rotation = Arc::new(AtomicU16::new(settings.rotation));
    let holding = control.clone();
    touch::watch(rotation.clone(), move || drop(holding.try_send(Control::OpenSettings)))?;
    let pressed = control.clone();
    let on_key = move |key: &str| {
        if key == "settings" {
            let _ = pressed.try_send(Control::OpenSettings);
        } else {
            let _ = keys_out.try_send(key.into());
        }
    };
    tokio::spawn(hardware::keep(settings_in.clone(), reports_out, on_key));
    tokio::spawn(follow_settings(settings_in, reports.clone(), control.clone(), gpu, rotation));
    let link = Link {
        socket: wire::SOCKET.into(),
        settings: settings_out,
        control: control.clone(),
        reports,
        pages,
        keys,
        questions,
        keyboard_visible,
        notes,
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
async fn follow_settings(
    mut settings: watch::Receiver<(u64, Settings)>,
    mut reports: watch::Receiver<hardware::Report>,
    control: mpsc::Sender<Control>,
    gpu: Option<String>,
    rotation: Arc<AtomicU16>,
) {
    let mut last_layout = None;
    loop {
        let (wanted, touch) = (settings.borrow_and_update().1.clone(), reports.borrow_and_update().touch);
        rotation.store(wanted.rotation, Ordering::Relaxed);
        let shown = match wanted.osk {
            Osk::On => true,
            Osk::Auto => touch,
            Osk::Off => false,
        };
        let layout = Some(shown.then_some(wanted.osk_layout));
        if layout != last_layout {
            let _ = control.send(Control::Keyboard(layout.flatten())).await;
            last_layout = layout;
        }
        let _ = control.send(Control::Language(wanted.language)).await;
        let _ = control.send(Control::Cookies(wanted.cookie_banner)).await;
        let _ = control.send(Control::Url(wanted.url)).await;
        let _ = control.send(Control::HideAv1(codecs::hide_av1(wanted.av1, gpu.as_deref()))).await;
        tokio::select! {
            changed = settings.changed() => if changed.is_err() { return },
            _ = reports.changed() => {}
        }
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
