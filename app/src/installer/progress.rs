//! How far the Debian installer is, read from its log and its console.
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};

const LOG: &str = "/var/log/syslog";

/// The parts of the Debian installer that belong to a step, with the share of the time that the
/// step takes and the lines that it usually writes into the log.
const PARTS: [(&[&str], u32, u32); 5] = [
    (&["partman-base"], 5, 70),
    (&["bootstrap-base"], 20, 1400),
    (&["apt-setup-udeb", "pkgsel"], 57, 4800),
    (&["grub-installer"], 6, 370),
    (&["finish-install"], 12, 230),
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    /// The running part of the Debian installer
    pub item: String,
    pub step: Option<usize>,
    pub percent: u8,
}

#[derive(Default)]
pub struct Log {
    position: u64,
    rest: Vec<u8>,
    item: String,
    step: Option<usize>,
    lines: u32,
}

impl Log {
    pub fn read(&mut self) -> Progress {
        let mut new = vec![];
        if let Ok(mut file) = File::open(LOG) {
            if file.seek(SeekFrom::Start(self.position)).is_ok() {
                self.position += file.read_to_end(&mut new).unwrap_or(0) as u64;
            }
        }
        self.add(&new)
    }

    fn add(&mut self, bytes: &[u8]) -> Progress {
        self.rest.extend_from_slice(bytes);
        let end = self.rest.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        let complete: Vec<u8> = self.rest.drain(..end).collect();
        for line in String::from_utf8_lossy(&complete).lines() {
            let selected = line
                .contains("main-menu[")
                .then(|| line.split_once("Menu item '")?.1.split_once("' selected"))
                .flatten();
            if let Some((item, _)) = selected {
                self.item = item.into();
                let step = PARTS.iter().position(|(items, ..)| items.contains(&item));
                // A part that is repeated does not turn the display back.
                if step > self.step {
                    (self.step, self.lines) = (step, 0);
                }
            } else {
                self.lines += 1;
            }
        }
        let percent = self.step.map_or(0, |step| {
            let before: u32 = PARTS[..step].iter().map(|(_, share, _)| share).sum();
            let (_, share, usual) = PARTS[step];
            before + share * self.lines.min(usual) / usual
        });
        Progress {
            item: self.item.clone(),
            step: self.step,
            percent: percent.min(99) as u8,
        }
    }
}

/// Everything that needs an answer has a button on the console, a bar only offers "Cancel".
pub fn waits_for_an_answer() -> bool {
    fs::read("/dev/vcs1").is_ok_and(|console| asks(&console))
}

fn asks(console: &[u8]) -> bool {
    ["<Continue>", "<Go Back>", "<Yes>", "<No>"]
        .iter()
        .any(|button| console.windows(button.len()).any(|part| part == button.as_bytes()))
}

pub fn last_lines(count: usize) -> Vec<String> {
    let mut bytes = vec![];
    if let Ok(mut file) = File::open(LOG) {
        let _ = file.seek(SeekFrom::End(-20_000)).or_else(|_| file.rewind().map(|()| 0));
        let _ = file.read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..]
        .iter()
        .map(|line| line.chars().filter(|c| !c.is_control()).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(item: &str) -> String {
        format!("Dec 30 16:03:14 main-menu[2255]: INFO: Menu item '{item}' selected\n")
    }

    #[test]
    fn follows_the_steps_and_never_goes_back() {
        let mut log = Log::default();
        assert_eq!(log.add(selected("netcfg").as_bytes()).step, None);
        let mut last = 0;
        for (step, (items, _, usual)) in PARTS.iter().enumerate() {
            for item in *items {
                let progress = log.add(selected(item).as_bytes());
                assert_eq!((progress.step, progress.item.as_str()), (Some(step), *item));
                assert!(progress.percent >= last, "{item}");
                last = progress.percent;
            }
            let progress = log.add("a line\n".repeat(*usual as usize * 2).as_bytes());
            assert!(progress.percent > last);
            last = progress.percent;
        }
        assert_eq!(last, 99);
        let again = log.add(selected("pkgsel").as_bytes());
        assert_eq!((again.step, again.percent), (Some(4), 99));
    }

    #[test]
    fn a_line_may_arrive_in_two_parts() {
        let mut log = Log::default();
        let line = selected("partman-base");
        assert_eq!(log.add(&line.as_bytes()[..40]).step, None);
        assert_eq!(log.add(&line.as_bytes()[40..]).step, Some(0));
    }

    #[test]
    fn only_a_question_has_these_buttons() {
        assert!(asks(b"  Network autoconfiguration failed   <Go Back>    <Continue> "));
        assert!(!asks(b" Installing the base system   40%      <Cancel>  "));
        assert!(!asks(b""));
    }

    #[test]
    fn the_shares_make_a_whole() {
        assert_eq!(PARTS.iter().map(|(_, share, _)| share).sum::<u32>(), 100);
    }
}
