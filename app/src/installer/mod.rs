//! The screens of the USB installer. The Debian installer does the work on a console that nobody
//! sees, and this program shows what it does. It is also the only one that may release a disk:
//! without an answer to the question, `ask` never returns and nothing is erased.
mod console;
mod disks;
mod progress;
mod view;

use anyhow::{bail, Context, Result};
use console::{Console, Key};
use disks::Disk;
use progress::Progress;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use view::View;

const DIR: &str = "/tmp/flk";
const MIRROR: &str = "deb.debian.org";
const STEPS: [&str; 5] = [
    "Prepare the disk",
    "Copy the base system",
    "Download browser and drivers",
    "Write the start menu",
    "Set up the kiosk",
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Button {
    Cancel,
    Erase,
    OtherDisk,
    Retry,
    Log,
    Off,
    Restart,
}

impl Button {
    fn label(self) -> &'static str {
        match self {
            Self::Cancel => "Cancel",
            Self::Erase => "Erase and install",
            Self::OtherDisk => "Other disk",
            Self::Retry => "Try again",
            Self::Log => "Show log",
            Self::Off => "Switch off",
            Self::Restart => "Start again",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Screen {
    Preparing,
    Offline,
    NoDisk,
    Question,
    Running,
    Failed,
    Done,
}

/// Everything the screen depends on.
#[derive(Debug, Clone, Default, PartialEq)]
struct Facts {
    device_id: String,
    disks: Vec<Disk>,
    /// Index of the disk in question.
    disk: usize,
    /// The Debian installer has come to the point where it needs a disk.
    asked: bool,
    released: bool,
    finished: bool,
    /// `None` until the first check.
    online: Option<bool>,
    cable: bool,
    address: Option<String>,
    progress: Progress,
    /// The Debian installer has been waiting for an address for some time.
    no_address: bool,
    /// The Debian installer waits for an answer to a question it should not have.
    stuck: bool,
    /// The installer runs from a stick, whose removal can be seen.
    stick: bool,
}

fn screen(f: &Facts) -> Screen {
    if f.finished {
        Screen::Done
    } else if f.no_address {
        Screen::Offline
    } else if f.stuck {
        Screen::Failed
    } else if f.released {
        match f.progress.step {
            Some(2) if f.online == Some(false) => Screen::Offline,
            _ => Screen::Running,
        }
    } else if !f.asked || f.online.is_none() {
        Screen::Preparing
    } else if f.online == Some(false) {
        Screen::Offline
    } else if f.disks.is_empty() {
        Screen::NoDisk
    } else {
        Screen::Question
    }
}

/// The first one is selected and never does any harm.
fn buttons(screen: Screen, f: &Facts) -> Vec<Button> {
    match screen {
        Screen::Preparing | Screen::Running | Screen::Done => vec![],
        Screen::Question if f.disks.len() > 1 => vec![Button::Cancel, Button::Erase, Button::OtherDisk],
        Screen::Question => vec![Button::Cancel, Button::Erase],
        // It goes on by itself as soon as there is an address.
        Screen::Offline if f.no_address => vec![Button::Restart, Button::Log, Button::Off],
        Screen::Offline | Screen::NoDisk => vec![Button::Retry, Button::Log, Button::Off],
        Screen::Failed => vec![Button::Restart, Button::Log, Button::Off],
    }
}

fn view(screen: Screen, f: &Facts, selected: usize) -> View {
    let device = ("This device", f.device_id.clone());
    let lan = match (&f.address, f.cable) {
        // The address stays for a while after the cable is gone.
        (_, false) => "no cable detected".into(),
        (Some(address), true) => address.clone(),
        (None, true) => "no address".into(),
    };
    let mut v = View {
        buttons: buttons(screen, f).into_iter().map(Button::label).collect(),
        selected,
        ..View::default()
    };
    match screen {
        Screen::Preparing => {
            v.title = "Checking this device".into();
            v.lead = "Nothing is erased without your confirmation.".into();
        }
        Screen::Question => {
            let disk = &f.disks[f.disk];
            v.warn = true;
            v.title = "This disk will be erased completely".into();
            v.lead = "All data and operating systems on it will be lost. This cannot be undone.".into();
            v.facts = vec![("Disk", disk.name.clone()), ("On it now", disk.content.clone()), device];
        }
        Screen::Offline => {
            v.warn = true;
            v.title = "No internet connection".into();
            v.lead = match f.progress.step {
                Some(step) => format!(
                    "The installation is waiting at the step \"{}\". Check the network cable. It cannot finish without internet access.",
                    STEPS[step]
                ),
                None => {
                    "Check the network cable. The installation goes on by itself once the connection works. Nothing has been erased.".into()
                }
            };
            v.facts = vec![("LAN", lan), device];
        }
        Screen::NoDisk => {
            v.warn = true;
            v.title = "No suitable disk".into();
            v.lead = format!("The device needs a built-in disk with at least {} GB.", disks::MIN_GB);
            v.facts = vec![device];
        }
        Screen::Running => {
            v.progress = Some((f.progress.percent, f.progress.step.unwrap_or(0)));
        }
        Screen::Failed => {
            v.warn = true;
            v.title = "The installation has stopped".into();
            v.lead = if f.released {
                "The disk has no working system yet. Start again and choose the installation in the menu.".into()
            } else {
                "Nothing has been erased.".into()
            };
            let at = f.progress.step.map_or(f.progress.item.clone(), |step| STEPS[step].into());
            v.facts = vec![("Step", at), ("LAN", lan), device];
        }
        Screen::Done => {
            v.serial = Some(f.device_id.clone());
            v.facts = vec![("LAN", lan), ("Version", env!("CARGO_PKG_VERSION").into())];
            (v.title, v.lead) = if f.stick {
                (
                    "Installed. Remove the USB stick now.".into(),
                    "The device restarts as soon as the stick is removed.".into(),
                )
            } else {
                (
                    "Installed.".into(),
                    "Remove the installation medium and press Enter to restart.".into(),
                )
            };
        }
    }
    v
}

pub fn run(args: &[String]) -> Result<()> {
    fs::create_dir_all(DIR)?;
    let file = |name: &str| Path::new(DIR).join(name);
    match args.first().map(String::as_str) {
        Some("screen") => show(),
        // Prints the disk once somebody has agreed to erase it.
        Some("ask") => {
            fs::write(file("ask"), "")?;
            loop {
                match fs::read_to_string(file("disk")) {
                    Ok(disk) if disk.starts_with("/dev/") && disk.ends_with('\n') => {
                        print!("{disk}");
                        return Ok(());
                    }
                    _ => std::thread::sleep(Duration::from_millis(300)),
                }
            }
        }
        // Returns when the device may restart.
        Some("finish") => {
            // Nothing may be lost if somebody switches the device off now.
            unsafe { libc::sync() };
            fs::write(file("finished"), "")?;
            while !file("leave").exists() {
                std::thread::sleep(Duration::from_millis(300));
            }
            Ok(())
        }
        _ => bail!("Usage: flk installer screen | ask | finish"),
    }
}

/// The disk is only valid when the line is complete.
fn release(disk: &Disk) -> Result<()> {
    fs::write(Path::new(DIR).join("disk"), format!("{}\n", disk.path)).context("the answer could not be saved")
}

fn show() -> ! {
    let has = |name: &str| Path::new(DIR).join(name).exists();
    let unattended = fs::read_to_string("/proc/cmdline")
        .unwrap_or_default()
        .split_whitespace()
        .any(|word| word == "flk.unattended");
    let mut console = Console::open();
    let mut log = progress::Log::default();
    let mut facts = Facts::default();
    let online = watch_network();
    let (mut last_screen, mut last_view) = (None, None);
    let (mut selected, mut log_visible) = (0, false);
    let (mut next_look, mut suspicious, mut without_address) = (Instant::now(), 0, 0);
    loop {
        if Instant::now() >= next_look {
            next_look = Instant::now() + Duration::from_secs(1);
            facts.progress = log.read();
            facts.released = has("disk");
            facts.finished = has("finished");
            // A question may flash by while the installer answers it from its own list.
            suspicious = if progress::waits_for_an_answer() { suspicious + 1 } else { 0 };
            facts.stuck = suspicious >= 4;
            facts.device_id = device_id(Path::new("/sys/class/net"));
            facts.cable = cable(Path::new("/sys/class/net"));
            facts.address = crate::net::links().into_iter().find_map(|link| link.address);
            let waiting = facts.progress.item == "netcfg" && facts.address.is_none();
            without_address = if waiting { without_address + 1 } else { 0 };
            facts.no_address = without_address >= 15;
            facts.online = match online.load(Ordering::Relaxed) {
                0 => None,
                state => Some(state == ONLINE),
            };
            if !facts.asked && has("ask") {
                facts.asked = true;
                if let Some(stick) = disks::installer_disk() {
                    let _ = fs::write(Path::new(DIR).join("stick"), stick);
                }
            }
            let stick = fs::read_to_string(Path::new(DIR).join("stick")).unwrap_or_default();
            facts.stick = !stick.is_empty() && !stick.starts_with("sr");
            if facts.asked && !facts.released {
                let found = disks::find(Path::new("/sys/block"), Path::new("/dev"), Some(&stick));
                if found != facts.disks {
                    (facts.disks, facts.disk) = (found, 0);
                }
            }
            let blocks = Path::new("/sys/block");
            if facts.finished && facts.stick && blocks.exists() && !blocks.join(&stick).exists() {
                let _ = fs::write(Path::new(DIR).join("leave"), "");
            }
        }
        let now = screen(&facts);
        if last_screen != Some(now) {
            (selected, log_visible, last_screen) = (0, false, Some(now));
        }
        if unattended && now == Screen::Question {
            let _ = release(&facts.disks[0]);
            next_look = Instant::now();
        }
        let shown = if log_visible {
            View {
                log: Some(progress::last_lines(34)),
                ..View::default()
            }
        } else {
            view(now, &facts, selected)
        };
        if last_view.as_ref() != Some(&shown) {
            console.draw(&shown);
            last_view = Some(shown);
        }
        let buttons = buttons(now, &facts);
        match console.key(Duration::from_millis(250)) {
            Some(_) if log_visible => log_visible = false,
            Some(Key::Back) => selected = selected.saturating_sub(1),
            Some(Key::Next) => selected = (selected + 1).min(buttons.len().saturating_sub(1)),
            Some(Key::Enter) if now == Screen::Done => {
                let _ = fs::write(Path::new(DIR).join("leave"), "");
            }
            Some(Key::Enter) => match buttons.get(selected) {
                Some(Button::Cancel | Button::Restart) => end(libc::RB_AUTOBOOT),
                Some(Button::Off) => end(libc::RB_POWER_OFF),
                Some(Button::Log) => log_visible = true,
                Some(Button::OtherDisk) => facts.disk = (facts.disk + 1) % facts.disks.len(),
                Some(Button::Erase) => {
                    let _ = release(&facts.disks[facts.disk]);
                    next_look = Instant::now();
                }
                // While downloading, the connection is checked all the time anyway.
                Some(Button::Retry) if !facts.released => {
                    online.store(0, Ordering::Relaxed);
                    facts.online = None;
                }
                Some(Button::Retry) | None => {}
            },
            None => {}
        }
    }
}

fn end(how: i32) -> ! {
    unsafe {
        libc::sync();
        libc::reboot(how);
    }
    // Only without root rights
    std::process::exit(1)
}

const ONLINE: u8 = 1;
const OFFLINE: u8 = 2;

/// Asks the server that the installer needs, because a cable alone is not enough. A single failure
/// means nothing. 0 stands for "not known yet".
fn watch_network() -> Arc<AtomicU8> {
    let state = Arc::new(AtomicU8::new(0));
    let result = state.clone();
    std::thread::spawn(move || {
        let mut failures = 0;
        loop {
            if reachable().is_ok() {
                failures = 0;
                state.store(ONLINE, Ordering::Relaxed);
            } else {
                failures += 1;
                if failures >= 3 {
                    state.store(OFFLINE, Ordering::Relaxed);
                }
            }
            std::thread::sleep(Duration::from_secs(if failures > 0 { 2 } else { 5 }));
        }
    });
    result
}

fn reachable() -> Result<()> {
    let limit = Duration::from_secs(4);
    let address = (MIRROR, 80).to_socket_addrs()?.next().context("no address")?;
    let mut server = TcpStream::connect_timeout(&address, limit)?;
    server.set_read_timeout(Some(limit))?;
    write!(server, "HEAD /debian/ HTTP/1.1\r\nHost: {MIRROR}\r\nConnection: close\r\n\r\n")?;
    let mut answer = [0; 12];
    server.read_exact(&mut answer)?;
    if !answer.ends_with(b" 200") {
        bail!("unexpected answer");
    }
    Ok(())
}

/// The physical network ports, wired ones first, as `flk-identity` picks them.
fn ports(net: &Path) -> Vec<std::path::PathBuf> {
    let mut ports: Vec<_> = fs::read_dir(net)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("device").exists())
        .collect();
    ports.sort_by_key(|path| (path.join("wireless").exists(), path.clone()));
    ports
}

fn device_id(net: &Path) -> String {
    let mac = ports(net).first().and_then(|port| fs::read_to_string(port.join("address")).ok());
    let digits: String = mac.unwrap_or_default().trim().replace(':', "").to_uppercase();
    match digits.len() {
        12 => format!("FLK-{}", &digits[6..]),
        _ => "FLK".into(),
    }
}

fn cable(net: &Path) -> bool {
    ports(net)
        .iter()
        .any(|port| fs::read_to_string(port.join("carrier")).is_ok_and(|carrier| carrier.trim() == "1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(name: &str) -> Disk {
        Disk {
            path: format!("/dev/{name}"),
            name: "Example SSD, 256 GB".into(),
            content: "Windows, 3 partitions".into(),
        }
    }

    fn facts() -> Facts {
        Facts {
            device_id: "FLK-A1B2C3".into(),
            disks: vec![disk("sda")],
            asked: true,
            online: Some(true),
            cable: true,
            address: Some("192.168.1.50".into()),
            stick: true,
            ..Facts::default()
        }
    }

    fn running(step: usize) -> Facts {
        let progress = Progress {
            item: "pkgsel".into(),
            step: Some(step),
            percent: 46,
        };
        Facts {
            released: true,
            progress,
            ..facts()
        }
    }

    #[test]
    fn the_question_comes_only_with_a_disk_and_a_connection() {
        assert_eq!(screen(&facts()), Screen::Question);
        assert_eq!(screen(&Facts { asked: false, ..facts() }), Screen::Preparing);
        assert_eq!(screen(&Facts { online: None, ..facts() }), Screen::Preparing);
        assert_eq!(
            screen(&Facts {
                online: Some(false),
                ..facts()
            }),
            Screen::Offline
        );
        assert_eq!(screen(&Facts { disks: vec![], ..facts() }), Screen::NoDisk);
    }

    #[test]
    fn no_screen_starts_on_the_button_that_erases() {
        let two = Facts {
            disks: vec![disk("sda"), disk("sdb")],
            ..facts()
        };
        assert_eq!(buttons(Screen::Question, &facts()), [Button::Cancel, Button::Erase]);
        assert_eq!(buttons(Screen::Question, &two), [Button::Cancel, Button::Erase, Button::OtherDisk]);
        for screen in [Screen::Offline, Screen::NoDisk, Screen::Failed, Screen::Running, Screen::Done] {
            assert!(!buttons(screen, &two).contains(&Button::Erase), "{screen:?}");
        }
    }

    #[test]
    fn a_lost_connection_matters_only_while_downloading() {
        for (step, wanted) in [(1, Screen::Running), (2, Screen::Offline), (4, Screen::Running)] {
            let f = Facts {
                online: Some(false),
                ..running(step)
            };
            assert_eq!(screen(&f), wanted, "step {step}");
        }
    }

    #[test]
    fn an_unexpected_question_is_shown_as_a_failure() {
        assert_eq!(screen(&Facts { stuck: true, ..running(1) }), Screen::Failed);
        let mut early = Facts {
            stuck: true,
            asked: false,
            ..facts()
        };
        early.progress.item = "ethdetect".into();
        assert_eq!(screen(&early), Screen::Failed);
        assert_eq!(
            screen(&Facts {
                finished: true,
                stuck: true,
                ..facts()
            }),
            Screen::Done
        );
    }

    #[test]
    fn without_an_address_the_installation_waits() {
        let waiting = Facts {
            no_address: true,
            asked: false,
            ..facts()
        };
        assert_eq!(screen(&waiting), Screen::Offline);
        assert_eq!(buttons(Screen::Offline, &waiting), [Button::Restart, Button::Log, Button::Off]);
        assert_eq!(buttons(Screen::Offline, &facts())[0], Button::Retry);
    }

    #[test]
    fn the_device_id_is_the_one_of_the_installed_device() {
        let dir = std::env::temp_dir().join(format!("flk-net-{}", std::process::id()));
        for (name, mac, wireless) in [("eth9", "84:47:09:15:fe:78", false), ("awlan", "02:00:00:00:00:01", true)] {
            fs::create_dir_all(dir.join(name).join("device")).unwrap();
            if wireless {
                fs::create_dir_all(dir.join(name).join("wireless")).unwrap();
            }
            fs::write(dir.join(name).join("address"), format!("{mac}\n")).unwrap();
        }
        fs::create_dir_all(dir.join("lo")).unwrap();
        assert_eq!(device_id(&dir), "FLK-15FE78");
        assert!(!cable(&dir));
        fs::write(dir.join("eth9/carrier"), "1\n").unwrap();
        assert!(cable(&dir));
        fs::remove_dir_all(dir).unwrap();
    }

    /// With FLK_PICTURES the screens are also saved, for a look at them.
    #[test]
    fn every_screen_fits_on_every_display() {
        let offline = Facts {
            online: Some(false),
            cable: false,
            ..running(2)
        };
        assert_eq!(view(Screen::Offline, &offline, 0).facts[0].1, "no cable detected");
        let two = Facts {
            disks: vec![disk("sda"), disk("sdb")],
            ..facts()
        };
        let all = [
            ("preparing", view(Screen::Preparing, &facts(), 0)),
            ("question", view(Screen::Question, &two, 0)),
            ("running", view(Screen::Running, &running(2), 0)),
            ("offline", view(Screen::Offline, &offline, 0)),
            ("no-disk", view(Screen::NoDisk, &facts(), 0)),
            ("failed", view(Screen::Failed, &running(4), 1)),
            ("done", view(Screen::Done, &facts(), 0)),
            (
                "log",
                View {
                    log: Some(vec!["Dec 30 16:03:14 main-menu: INFO".repeat(8); 34]),
                    ..View::default()
                },
            ),
        ];
        for (name, view) in all {
            for (width, height) in [(1920, 1080), (1024, 768), (800, 600), (1366, 768)] {
                let (pixels, bottom) = view.render(width, height);
                assert!(bottom <= height as f32, "{name} is {bottom} high at {width}x{height}");
                if let Ok(dir) = std::env::var("FLK_PICTURES") {
                    let mut file = format!("P6 {width} {height} 255\n").into_bytes();
                    file.extend(pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
                    fs::write(format!("{dir}/{name}-{width}.ppm"), file).unwrap();
                }
            }
            assert!(view.text().contains("FLK") || view.log.is_some());
        }
    }
}
