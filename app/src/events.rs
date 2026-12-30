//! Notes on the data partition when and why the device, the agent or the browser started again.
//! The journal is only in RAM, so after a restart nothing else tells what happened before it.
use crate::config::replace_file;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// At this size the older half goes. That is enough for years without trouble.
const LIMIT: usize = 256 * 1024;
/// How exactly the log knows when the power went out. Every note is a write to the SSD.
const ALIVE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// The browser also ends when the device shuts down. Such notes are dropped in `stop`.
const DELAY: Duration = Duration::from_secs(5);
/// The same note is written once within this time, then with the number of repetitions.
const REPEAT: Duration = Duration::from_secs(10 * 60);
const LONGEST_NOTE: usize = 200;

/// Is on the data partition while the agent runs.
#[derive(Debug, Serialize, Deserialize)]
struct Running {
    boot: String,
    version: String,
    at: String,
    /// Is there after an orderly end, with the reason if somebody has given one.
    stopped: Option<String>,
}

pub struct Events {
    folder: PathBuf,
    boot: String,
    version: String,
    alive: Instant,
    waiting: Vec<(Instant, String, String)>,
    recent: HashMap<String, (Instant, u32)>,
}

/// Local time with its distance from UTC.
fn now() -> String {
    let mut text = [0u8; 40];
    let length = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        let seconds = libc::time(std::ptr::null_mut());
        libc::localtime_r(&seconds, &mut local);
        libc::strftime(text.as_mut_ptr().cast(), text.len(), c"%Y-%m-%d %H:%M:%S %z".as_ptr(), &local)
    };
    String::from_utf8_lossy(&text[..length]).into()
}

/// One short line, whatever the session or a script sends.
fn tidy(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("");
    line.chars().filter(|c| !c.is_control()).take(LONGEST_NOTE).collect()
}

fn why_started(before: Option<&Running>, boot: &str, version: &str) -> String {
    let Some(before) = before else {
        return format!("Device started with version {version}. The log begins here.");
    };
    let update = if before.version == version {
        String::new()
    } else {
        format!(" Version before: {}.", before.version)
    };
    match (&before.stopped, before.boot == boot) {
        (Some(why), false) => {
            let why = if why.is_empty() { "no reason given" } else { why };
            format!("Device started with version {version}. Shut down at {}: {why}.{update}", before.at)
        }
        (None, false) => format!(
            "Device started with version {version}. NO SHUTDOWN before it, last sign of life at {}: power cut, crash or hang.{update}",
            before.at
        ),
        (Some(_), true) => format!("Agent started again with version {version}.{update}"),
        (None, true) => format!("Agent started again with version {version}. It had ENDED UNEXPECTEDLY.{update}"),
    }
}

impl Events {
    /// Notes the start and why it was necessary.
    pub fn start(folder: PathBuf, boot: String, version: &str) -> Self {
        let before = std::fs::read_to_string(folder.join("running.json")).unwrap_or_default();
        let before: Option<Running> = serde_json::from_str(&before).ok();
        let events = Events {
            folder,
            boot,
            version: version.into(),
            alive: Instant::now(),
            waiting: Vec::new(),
            recent: HashMap::new(),
        };
        let text = why_started(before.as_ref(), &events.boot, version);
        events.write(&now(), &text);
        events.sign_of_life(None);
        events
    }

    pub fn note(&mut self, text: &str) {
        let text = tidy(text);
        if text.is_empty() {
            return;
        }
        if let Some((_, count)) = self.recent.get_mut(&text) {
            *count += 1;
            return;
        }
        self.recent.insert(text.clone(), (Instant::now(), 0));
        self.waiting.push((Instant::now(), now(), text));
    }

    /// Has to be called regularly.
    pub fn tick(&mut self) {
        self.advance(Instant::now());
    }

    fn advance(&mut self, now_at: Instant) {
        let due = |since: &Instant, time| now_at.saturating_duration_since(*since) >= time;
        while self.waiting.first().is_some_and(|(since, ..)| due(since, DELAY)) {
            let (_, at, text) = self.waiting.remove(0);
            self.write(&at, &text);
        }
        let over: Vec<_> = self
            .recent
            .iter()
            .filter(|(_, (since, _))| due(since, REPEAT))
            .map(|(t, _)| t.clone())
            .collect();
        for text in over {
            if let Some((_, count @ 1..)) = self.recent.remove(&text) {
                self.write(&now(), &format!("{text} ({count} more times in 10 minutes)"));
            }
        }
        if due(&self.alive, ALIVE_INTERVAL) {
            self.alive = now_at;
            self.sign_of_life(None);
        }
    }

    /// An orderly end, which is not always one of the device.
    pub fn stop(&mut self, reason: &str) {
        self.waiting.clear();
        self.sign_of_life(Some(tidy(reason)));
    }

    /// The latest notes, the newest at the end.
    pub fn latest(&self, characters: usize) -> String {
        let text = std::fs::read_to_string(self.file()).unwrap_or_default();
        let start = text.char_indices().rev().nth(characters.saturating_sub(1)).map_or(0, |(at, _)| at);
        // A line that is cut off would have no date.
        let start = if start == 0 {
            0
        } else {
            text[start..].find('\n').map_or(start, |at| start + at + 1)
        };
        text[start..].trim_end().into()
    }

    fn file(&self) -> PathBuf {
        self.folder.join("events.log")
    }

    fn sign_of_life(&self, stopped: Option<String>) {
        let running = Running {
            boot: self.boot.clone(),
            version: self.version.clone(),
            at: now(),
            stopped,
        };
        let text = serde_json::to_string(&running).unwrap_or_default();
        if let Err(error) = replace_file(&self.folder.join("running.json"), &text) {
            eprintln!("[flk] Saving the sign of life: {error:#}");
        }
    }

    fn write(&self, at: &str, text: &str) {
        println!("[flk] {text}");
        if let Err(error) = append(&self.file(), &format!("{at}  {text}\n")) {
            eprintln!("[flk] Writing the event log: {error:#}");
        }
    }
}

fn append(path: &Path, line: &str) -> Result<()> {
    let before = std::fs::read(path).unwrap_or_default();
    // After a power cut the last line may be incomplete.
    let broken = before.last().is_some_and(|end| *end != b'\n');
    if broken || before.len() + line.len() > LIMIT {
        let mut text = String::from_utf8_lossy(&before).into_owned();
        if text.len() + line.len() > LIMIT {
            let middle = text.len() / 2;
            let cut = text
                .bytes()
                .skip(middle)
                .position(|b| b == b'\n')
                .map_or(text.len(), |at| middle + at + 1);
            text.drain(..cut);
        }
        if broken && !text.is_empty() {
            text.push('\n');
        }
        return replace_file(path, &(text + line));
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("flk-events-{name}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }
    fn start(folder: &Path, boot: &str, version: &str) -> (Events, String) {
        let events = Events::start(folder.into(), boot.into(), version);
        let last = events.latest(9999).lines().last().unwrap().to_string();
        (events, last)
    }

    #[test]
    fn a_start_names_its_reason() {
        let dir = folder("start");
        let (mut events, line) = start(&dir, "one", "0.6.0");
        assert!(line.ends_with("version 0.6.0. The log begins here."), "{line}");
        assert_eq!(&line[4..5], "-");
        events.stop("nightly update\n");
        let (events, line) = start(&dir, "two", "0.7.0");
        assert!(
            line.contains("Shut down at 20") && line.ends_with(": nightly update. Version before: 0.6.0."),
            "{line}"
        );
        drop(events);
        let (mut events, line) = start(&dir, "three", "0.7.0");
        assert!(line.contains("NO SHUTDOWN before it, last sign of life at 20"), "{line}");
        events.stop("");
        let (mut events, line) = start(&dir, "four", "0.7.0");
        assert!(line.ends_with("no reason given."), "{line}");
        events.stop("");
        let (events, line) = start(&dir, "four", "0.7.0");
        assert!(line.ends_with("Agent started again with version 0.7.0."), "{line}");
        drop(events);
        assert!(start(&dir, "four", "0.7.0").1.ends_with("It had ENDED UNEXPECTEDLY."));
    }

    #[test]
    fn a_shutdown_is_no_crash_of_the_browser() {
        let dir = folder("shutdown");
        let (mut events, _) = start(&dir, "one", "1.0.0");
        events.note("The page crashed");
        events.advance(Instant::now() + DELAY);
        events.note("Browser restarted: it ended");
        events.stop("");
        let text = events.latest(9999);
        assert!(text.ends_with("The page crashed"), "{text}");
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn repetitions_are_counted() {
        let dir = folder("repeat");
        let (mut events, _) = start(&dir, "one", "1.0.0");
        for _ in 0..100 {
            events.note("Browser failed\nsecond line");
        }
        events.advance(Instant::now() + REPEAT);
        let text = events.latest(9999);
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.ends_with("Browser failed (99 more times in 10 minutes)"), "{text}");
        events.note("Browser failed");
        events.advance(Instant::now() + DELAY);
        assert!(events.latest(9999).ends_with("Browser failed"), "it counts from the start again");
    }

    #[test]
    fn the_file_stays_small_and_survives_a_power_cut() {
        let dir = folder("size");
        let (mut events, _) = start(&dir, "one", "1.0.0");
        std::fs::write(events.file(), format!("{}half a li", "old line\n".repeat(LIMIT / 9 - 2))).unwrap();
        events.note(&"ü".repeat(500));
        events.advance(Instant::now() + DELAY);
        let text = std::fs::read_to_string(events.file()).unwrap();
        assert!(text.len() < LIMIT * 2 / 3 && text.len() > LIMIT / 3);
        assert!(text.starts_with("old line\n") && text.contains("\nhalf a li\n20"));
        assert_eq!(text.matches('ü').count(), LONGEST_NOTE);
        let latest = events.latest(260);
        assert!(latest.starts_with("old line") || latest.starts_with("half a li"), "{latest}");
        assert!(latest.chars().count() < 260);
    }
}
