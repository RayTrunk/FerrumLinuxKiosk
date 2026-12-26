//! Notices a finger that holds the top left corner. It reads the touchscreen itself: on a long
//! press the browser takes the touch away from the page, and a page may also have stopped working.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HOLD: Duration = Duration::from_secs(5);
/// Part of the width and height that counts as the corner.
const CORNER: f32 = 0.08;
const SEARCH_INTERVAL: Duration = Duration::from_secs(5);

const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const SLOT: u16 = 0x2f;
const X: u16 = 0x35;
const Y: u16 = 0x36;
const TRACKING_ID: u16 = 0x39;

/// Follows the fingers on one touchscreen.
#[derive(Default)]
struct Fingers {
    slot: i32,
    /// Position of every finger that is down, from 0 to 1 on the panel.
    down: BTreeMap<i32, (f32, f32)>,
    x: (i32, i32),
    y: (i32, i32),
    since: Option<Instant>,
}

fn share(value: i32, (min, max): (i32, i32)) -> f32 {
    (value - min) as f32 / (max - min).max(1) as f32
}

/// Whether a place on the panel is the top left corner of the picture, which is turned clockwise
/// by `rotation` degrees to match a panel turned the other way.
fn in_corner((x, y): (f32, f32), rotation: u16) -> bool {
    let (left, top) = match rotation {
        90 => (y, 1.0 - x),
        180 => (1.0 - x, 1.0 - y),
        270 => (1.0 - y, x),
        _ => (x, y),
    };
    left < CORNER && top < CORNER
}

impl Fingers {
    fn event(&mut self, kind: u16, code: u16, value: i32, rotation: u16, now: Instant) {
        match (kind, code) {
            (EV_ABS, SLOT) => self.slot = value,
            (EV_ABS, TRACKING_ID) if value < 0 => drop(self.down.remove(&self.slot)),
            // The position follows. Until then the finger must not count as in the corner.
            (EV_ABS, TRACKING_ID) => drop(self.down.insert(self.slot, (0.5, 0.5))),
            (EV_ABS, X) => {
                let x = share(value, self.x);
                self.down.entry(self.slot).and_modify(|p| p.0 = x);
            }
            (EV_ABS, Y) => {
                let y = share(value, self.y);
                self.down.entry(self.slot).and_modify(|p| p.1 = y);
            }
            (EV_SYN, _) => {
                let holds = self.down.len() == 1 && self.down.values().all(|p| in_corner(*p, rotation));
                self.since = holds.then(|| self.since.unwrap_or(now));
            }
            _ => {}
        }
    }

    /// True once per touch.
    fn held(&mut self, now: Instant) -> bool {
        let held = self.since.is_some_and(|at| now >= at + HOLD);
        if held {
            self.down.clear();
            self.since = None;
        }
        held
    }
}

struct Screen {
    path: PathBuf,
    file: File,
    fingers: Fingers,
}

/// `_IOC(read, 'E', number, size)`
const fn request(number: u64, size: u64) -> u64 {
    2 << 30 | size << 16 | (b'E' as u64) << 8 | number
}

fn range(file: &File, axis: u16) -> Option<(i32, i32)> {
    let mut info = [0i32; 6];
    let done = unsafe { libc::ioctl(file.as_raw_fd(), request(0x40 + u64::from(axis), 24) as _, info.as_mut_ptr()) };
    (done >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
}

fn open(path: PathBuf) -> Option<Screen> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&path).ok()?;
    let mut properties = [0u8; 4];
    let done = unsafe { libc::ioctl(file.as_raw_fd(), request(0x09, 4) as _, properties.as_mut_ptr()) };
    // Bit 1 tells a touchscreen from a touchpad.
    if done < 0 || properties[0] & 2 == 0 {
        return None;
    }
    let fingers = Fingers {
        x: range(&file, X)?,
        y: range(&file, Y)?,
        ..Fingers::default()
    };
    Some(Screen { path, file, fingers })
}

fn search(screens: &mut Vec<Screen>) {
    let entries = std::fs::read_dir("/dev/input").into_iter().flatten().flatten();
    for path in entries.map(|e| e.path()) {
        let is_event = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"));
        if is_event && !screens.iter().any(|s| s.path == path) {
            screens.extend(open(path));
        }
    }
}

/// Calls `held` in a thread of its own. `rotation` is the current one of the display.
pub fn watch(rotation: Arc<AtomicU16>, held: impl Fn() + Send + 'static) -> std::io::Result<()> {
    let run = move || {
        let mut screens = Vec::new();
        loop {
            search(&mut screens);
            let next = Instant::now() + SEARCH_INTERVAL;
            while Instant::now() < next {
                wait(&mut screens, next, rotation.load(Ordering::Relaxed));
                let now = Instant::now();
                if screens.iter_mut().any(|s| s.fingers.held(now)) {
                    held();
                }
            }
        }
    };
    std::thread::Builder::new().name("touch".into()).spawn(run).map(drop)
}

fn wait(screens: &mut Vec<Screen>, next: Instant, rotation: u16) {
    let now = Instant::now();
    let until = screens
        .iter()
        .filter_map(|s| s.fingers.since.map(|at| at + HOLD))
        .chain([next])
        .min();
    let timeout = until.map_or(0, |at| at.saturating_duration_since(now).as_millis() as i32 + 1);
    let mut fds: Vec<_> = screens
        .iter()
        .map(|s| libc::pollfd {
            fd: s.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
    let mut ready = fds.iter().map(|f| f.revents);
    screens.retain_mut(|screen| ready.next() == Some(0) || read(screen, rotation));
}

/// Returns false when the device is gone.
fn read(screen: &mut Screen, rotation: u16) -> bool {
    const SIZE: usize = std::mem::size_of::<libc::input_event>();
    let mut buffer = [0u8; SIZE * 64];
    match screen.file.read(&mut buffer) {
        Ok(0) => false,
        Ok(length) => {
            for event in buffer[..length].as_chunks::<SIZE>().0 {
                let tail = &event[SIZE - 8..];
                let kind = u16::from_ne_bytes([tail[0], tail[1]]);
                let code = u16::from_ne_bytes([tail[2], tail[3]]);
                let value = i32::from_ne_bytes([tail[4], tail[5], tail[6], tail[7]]);
                screen.fingers.event(kind, code, value, rotation, Instant::now());
            }
            true
        }
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Panel(Fingers, Instant);

    impl Panel {
        fn new() -> Self {
            let fingers = Fingers {
                x: (0, 1000),
                y: (0, 1000),
                ..Fingers::default()
            };
            Panel(fingers, Instant::now())
        }
        fn send(&mut self, at: u64, events: &[(u16, i32)]) {
            let now = self.1 + Duration::from_millis(at);
            for (code, value) in events {
                self.0.event(EV_ABS, *code, *value, 0, now);
            }
            self.0.event(EV_SYN, 0, 0, 0, now);
        }
        fn held(&mut self, at: u64) -> bool {
            self.0.held(self.1 + Duration::from_millis(at))
        }
    }

    #[test]
    fn a_finger_in_the_corner_counts_after_5_seconds_and_once() {
        let mut p = Panel::new();
        p.send(0, &[(TRACKING_ID, 1), (X, 20), (Y, 30)]);
        p.send(3000, &[(X, 25)]);
        assert!(!p.held(4900));
        assert!(p.held(5000));
        assert!(!p.held(20000));
    }

    #[test]
    fn leaving_lifting_or_a_second_finger_ends_it() {
        for end in [
            vec![(X, 500)],
            vec![(TRACKING_ID, -1)],
            vec![(SLOT, 1), (TRACKING_ID, 2), (X, 10), (Y, 10)],
        ] {
            let mut p = Panel::new();
            p.send(0, &[(TRACKING_ID, 1), (X, 20), (Y, 30)]);
            p.send(1000, &end);
            assert!(!p.held(9000), "{end:?}");
        }
    }

    #[test]
    fn a_touch_elsewhere_never_counts() {
        let mut p = Panel::new();
        p.send(0, &[(TRACKING_ID, 1), (X, 300), (Y, 30)]);
        assert!(!p.held(9000));
    }

    #[test]
    fn the_corner_turns_with_the_picture() {
        for (rotation, corner) in [(0, (0.01, 0.01)), (90, (0.99, 0.01)), (180, (0.99, 0.99)), (270, (0.01, 0.99))] {
            for place in [(0.01, 0.01), (0.99, 0.01), (0.99, 0.99), (0.01, 0.99)] {
                assert_eq!(in_corner(place, rotation), place == corner, "{rotation} {place:?}");
            }
        }
    }
}
