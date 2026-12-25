use anyhow::{bail, Result};
use flk::config::{Config, CONF_PATH};
use flk::session::{self, Control};
use flk::{codecs, net, outputs, status::Lang};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("session") => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run_session()),
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("Usage: flk session | flk --version"),
    }
}

/// Runs a tool and returns its output if it succeeded within 5 seconds.
async fn output(program: &str, args: &[&str]) -> Option<String> {
    let run = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), run).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn run_session() -> Result<()> {
    let conf = std::env::var("FLK_CONF").unwrap_or(CONF_PATH.into());
    let config = Config::load(Path::new(&conf));
    apply_display(&config).await;
    tokio::spawn(keep_sound(config.volume, config.muted));

    let home = PathBuf::from(std::env::var("HOME").unwrap_or("/home/kiosk".into()));
    let mut extra_args = vec!["--ozone-platform=wayland".into()];
    if config.muted {
        extra_args.push("--mute-audio".into());
    }
    let options = session::Options {
        device_id: device_id(),
        lang: Lang::from_locale(&locale()),
        hide_av1: codecs::hide_av1(config.av1, output("vainfo", &["--display", "drm"]).await.as_deref()),
        profile: home.join("chromium"),
        browser: "/usr/bin/chromium".into(),
        extra_args,
        links: net::links,
        url: config.url,
    };
    let (control, requests) = mpsc::channel(1);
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

/// Without any display Chromium opens no window and keeps two CPU cores half busy. This matters
/// only at the start, a running browser copes with a display that is removed.
async fn wait_for_display() {
    while let Some(outputs) = output("swaymsg", &["-t", "get_outputs", "-r"]).await {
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

async fn apply_display(config: &Config) {
    let transform = if config.rotation == 0 {
        "normal".into()
    } else {
        config.rotation.to_string()
    };
    let mut commands = vec![format!("output * transform {transform}")];
    if let Some(mode) = &config.resolution {
        commands.push(format!(
            "output * mode {}Hz",
            if mode.contains('@') { mode.clone() } else { format!("{mode}@60") }
        ));
    }
    for command in commands {
        if output("swaymsg", &[&command]).await.is_none() {
            eprintln!("[flk] The display does not accept: {command}");
        }
    }
}

/// Applies the setting again and again: the sound server starts at about the same time, and the
/// output of a display refuses it until that display is plugged in. `--mute-audio` covers the gap.
async fn keep_sound(volume: u8, muted: bool) {
    let (level, mute) = (format!("{volume}%"), if muted { "1" } else { "0" });
    loop {
        let status = output("wpctl", &["status"]).await.unwrap_or_default();
        for sink in outputs::sinks(&status) {
            if sink.muted != muted {
                output("wpctl", &["set-mute", &sink.id, mute]).await;
            }
            if sink.volume != volume {
                output("wpctl", &["set-volume", &sink.id, &level]).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
