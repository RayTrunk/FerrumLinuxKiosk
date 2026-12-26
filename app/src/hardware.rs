//! Brings display and sound to the current settings and keeps them there.
use crate::config::AudioOutput;
use crate::outputs::{self, Display};
use crate::settings::Settings;
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

/// Also catches what nobody reports, such as a sound server that starts late.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// Number of the settings that have been applied.
    pub applied: u64,
    pub error: Option<String>,
    pub display: Option<Display>,
    pub audio_output: Option<AudioOutput>,
    pub touch: bool,
}

/// Runs a tool and returns its output if it succeeded within 5 seconds.
pub async fn output(program: &str, args: &[&str]) -> Option<String> {
    let run = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), run).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn json(program: &str, args: &[&str]) -> Option<Value> {
    serde_json::from_str(&output(program, args).await?).ok()
}

pub async fn displays() -> Option<Value> {
    json("swaymsg", &["-t", "get_outputs", "-r"]).await
}

/// The kernel lists the mode first that the display prefers.
fn preferred(name: &str) -> Option<String> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?.flatten();
    let connector = entries
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|f| f.to_string_lossy().ends_with(&format!("-{name}"))))?;
    let modes = std::fs::read_to_string(connector.join("modes")).ok()?;
    modes.lines().next().map(Into::into)
}

async fn apply(settings: &Settings) -> Report {
    let mut report = Report::default();
    let current = displays().await.unwrap_or_default();
    let (commands, error) = outputs::display_changes(&current, settings, preferred);
    report.error = error;
    for command in &commands {
        if output("swaymsg", &[command]).await.is_none() {
            report.error = Some(format!("The display does not accept: {command}"));
        }
    }
    let current = if commands.is_empty() {
        current
    } else {
        displays().await.unwrap_or_default()
    };
    report.display = outputs::describe_display(&current);

    let dump = json("pw-dump", &[]).await.unwrap_or_default();
    let (commands, audio_output) = outputs::sound_changes(&dump, settings);
    report.audio_output = audio_output;
    for command in &commands {
        let args: Vec<&str> = command.iter().map(String::as_str).filter(|a| !a.is_empty()).collect();
        output("wpctl", &args).await;
    }
    let inputs = json("swaymsg", &["-t", "get_inputs", "-r"]).await.unwrap_or_default();
    report.touch = inputs.as_array().is_some_and(|all| all.iter().any(|i| i["type"] == "touch"));
    // Without this the touches do not turn with the picture.
    if let Some(name) = outputs::first_display(&current).filter(|_| report.touch) {
        output("swaymsg", &[&format!("input type:touch map_to_output {name}")]).await;
    }
    report
}

/// The keys for volume and settings are bound in sway.conf to `nop flk <action>`. `wake` fires when a display comes or goes.
async fn listen(keys: impl Fn(&str), wake: mpsc::Sender<()>) {
    loop {
        let child = Command::new("swaymsg")
            .args(["-m", "-r", "-t", "subscribe", r#"["binding","output"]"#])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        if let Ok(mut child) = child {
            let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some((_, action)) = line.split_once("\"nop flk ") {
                    keys(action.split('"').next().unwrap_or(""));
                } else if line.contains("\"change\"") {
                    let _ = wake.try_send(());
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub async fn keep(mut settings: watch::Receiver<(u64, Settings)>, reports: watch::Sender<Report>, keys: impl Fn(&str) + Send + 'static) {
    let (wake, mut woken) = mpsc::channel(1);
    tokio::spawn(listen(keys, wake));
    loop {
        let (seq, wanted) = settings.borrow_and_update().clone();
        let report = Report {
            applied: seq,
            ..apply(&wanted).await
        };
        reports.send_if_modified(|last| {
            if report.error.is_some() && report.error != last.error {
                eprintln!("[flk] {}", report.error.as_deref().unwrap_or(""));
            }
            let new = *last != report;
            *last = report;
            new
        });
        tokio::select! {
            changed = settings.changed() => if changed.is_err() { return },
            _ = woken.recv() => {}
            _ = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}
