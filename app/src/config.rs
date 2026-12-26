//! Reads flk.conf, the shell-style file shared with the maintenance scripts.
use crate::schedule::{self, Schedule};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;

pub const CONF_PATH: &str = "/etc/flk/flk.conf";

/// Everything `flk.conf` says, with defaults for missing or invalid values.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub engine: Engine,
    /// `None` when no page is configured.
    pub url: Option<String>,
    /// `None` leaves the choice to the monitor.
    pub resolution: Option<String>,
    pub rotation: u16,
    pub power: Power,
    pub schedule: Schedule,
    pub off_method: OffMethod,
    pub ddc: bool,
    pub volume: u8,
    pub muted: bool,
    pub audio_output: AudioOutput,
    pub local_volume_keys: bool,
    pub osk: Osk,
    pub osk_layout: OskLayout,
    pub save_passwords: bool,
    pub cookie_banner: CookieBanner,
    /// Language of the status screen, the settings screen and the on-screen keyboard.
    pub language: Language,
    pub av1: Av1,
}

/// A setting with a fixed list of values. The first one is the default.
macro_rules! choice {
    ($name:ident { $($variant:ident = $text:literal),+ }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const NAMES: &'static [&'static str] = &[$($text),+];

            pub fn parse(text: &str) -> Self {
                match text {
                    $($text => Self::$variant,)+
                    _ => Self::parse(Self::NAMES[0]),
                }
            }
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
    };
}

choice!(Engine { Chromium = "chromium", Cog = "cog" });
choice!(Power { On = "on", Off = "off", Schedule = "schedule" });
choice!(OffMethod { Auto = "auto", Signal = "signal", Cec = "cec", Black = "black" });
choice!(AudioOutput { Auto = "auto", Hdmi = "hdmi", Analog = "analog" });
choice!(Osk { Auto = "auto", On = "on", Off = "off" });
choice!(OskLayout { En = "en", De = "de" });
choice!(CookieBanner { Off = "off", Reject = "reject", Accept = "accept" });
choice!(Language { En = "en", De = "de" });
choice!(Av1 { Auto = "auto", On = "on", Off = "off" });

pub fn parse_shell(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            let valid = !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            valid.then(|| (key.to_string(), unquote(value)))
        })
        .collect()
}

/// First shell word of `value`.
fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut quote = None;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, ' ' | '\t') => break,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            (None | Some('"'), '\\') => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

pub fn is_page(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    let host = rest.map(|_| crate::status::host(url)).unwrap_or("");
    let name = host.split(':').next().unwrap_or("");
    !name.is_empty() && !name.ends_with(".invalid") && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// `1920x1080` or `1920x1080@50`
pub fn is_mode(mode: &str) -> bool {
    let number = |s: &str, len: std::ops::RangeInclusive<usize>| len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let (size, rate) = mode.split_once('@').unwrap_or((mode, "60"));
    size.split_once('x').is_some_and(|(w, h)| number(w, 3..=5) && number(h, 3..=5)) && number(rate, 2..=3)
}

impl Config {
    pub fn load(path: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Self {
        Self::from_values(&parse_shell(text))
    }

    pub fn from_values(values: &HashMap<String, String>) -> Self {
        let get = |key: &str| values.get(key).map(String::as_str).unwrap_or("");
        let time = |key: &str, default| schedule::minutes(get(key)).unwrap_or(default);
        Config {
            engine: Engine::parse(get("ENGINE")),
            url: Some(get("PLAYER_URL")).filter(|u| is_page(u)).map(Into::into),
            resolution: Some(get("DISPLAY_RESOLUTION")).filter(|r| is_mode(r)).map(Into::into),
            rotation: match get("DISPLAY_ROTATION") {
                "90" => 90,
                "180" => 180,
                "270" => 270,
                _ => 0,
            },
            power: Power::parse(get("DISPLAY_POWER")),
            schedule: Schedule {
                start: time("DARK_START", 22 * 60),
                end: time("DARK_END", 6 * 60),
                days: schedule::days(get("DARK_DAYS")),
            },
            off_method: OffMethod::parse(get("DISPLAY_OFF_METHOD")),
            ddc: get("DISPLAY_DDC") == "true",
            volume: get("VOLUME").parse().ok().filter(|v| *v <= 100).unwrap_or(40),
            muted: get("MUTED") != "false",
            audio_output: AudioOutput::parse(get("AUDIO_OUTPUT")),
            local_volume_keys: get("LOCAL_VOLUME_KEYS") == "true",
            osk: Osk::parse(get("OSK")),
            osk_layout: OskLayout::parse(get("OSK_LAYOUT")),
            save_passwords: get("SAVE_PASSWORDS") != "false",
            cookie_banner: CookieBanner::parse(get("COOKIE_BANNER")),
            language: Language::parse(get("UI_LANGUAGE")),
            av1: Av1::parse(get("AV1")),
        }
    }
}

/// Writes the values so that the shell scripts that source the file read them literally.
pub fn write_shell(values: &BTreeMap<String, String>) -> Result<String> {
    let mut text = String::from("# Managed by flk, persistent at /data/config/flk.conf\n");
    for (key, value) in values {
        ensure!(!value.chars().any(char::is_control), "{key} contains control characters");
        text += &format!("{key}='{}'\n", value.replace('\'', "'\"'\"'"));
    }
    Ok(text)
}

/// Replaces a file in one step, so that a power cut leaves either the old or the new content.
pub fn replace_file(path: &Path, content: &str) -> Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or(path.into());
    let dir = target.parent().context("no directory")?;
    std::fs::create_dir_all(dir)?;
    let temporary = target.with_extension("tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temporary, &target)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_shell_quoting() {
        let v = parse_shell("# note\nA=\"x y\"\nB='it'\"'\"'s'\nC=plain # tail\nD=\"q\\\"q\"\n\nbroken\nE=\n");
        assert_eq!(v["A"], "x y");
        assert_eq!(v["B"], "it's");
        assert_eq!(v["C"], "plain");
        assert_eq!(v["D"], "q\"q");
        assert_eq!(v["E"], "");
        assert_eq!(v.len(), 5);
    }

    #[test]
    fn missing_file_gives_safe_defaults() {
        let c = Config::load(Path::new("/nonexistent/flk.conf"));
        assert_eq!(c.url, None);
        assert_eq!((c.rotation, c.volume, c.muted, c.av1), (0, 40, true, Av1::Auto));
        assert_eq!(c.resolution, None);
        assert_eq!(
            (c.language, c.osk_layout, c.cookie_banner),
            (Language::En, OskLayout::En, CookieBanner::Off)
        );
    }

    #[test]
    fn placeholder_and_unsafe_addresses_count_as_no_page() {
        for url in [
            "",
            "https://player.example.invalid/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
        ] {
            assert_eq!(Config::parse(&format!("PLAYER_URL='{url}'")).url, None, "{url}");
        }
        assert_eq!(
            Config::parse("PLAYER_URL=http://10.0.0.5:8080/x?k=1").url.unwrap(),
            "http://10.0.0.5:8080/x?k=1"
        );
    }

    #[test]
    fn reads_values_and_ignores_invalid_ones() {
        let c = Config::parse("DISPLAY_RESOLUTION=1280x720@50\nDISPLAY_ROTATION=270\nVOLUME=75\nMUTED=false\nAV1=off");
        assert_eq!(c.resolution.as_deref(), Some("1280x720@50"));
        assert_eq!((c.rotation, c.volume, c.muted, c.av1), (270, 75, false, Av1::Off));
        let c = Config::parse("DISPLAY_RESOLUTION='1x1; reboot'\nDISPLAY_ROTATION=45\nVOLUME=101\nMUTED=maybe\nAV1=x");
        assert_eq!(c, Config::parse(""));
        assert_eq!(Config::parse("DISPLAY_RESOLUTION=auto").resolution, None);
    }

    #[test]
    fn reads_the_device_settings() {
        let c = Config::parse(
            "ENGINE=cog\nDISPLAY_POWER=schedule\nDARK_START=20:30\nDARK_END=7:00\nDARK_DAYS=5,6\nDISPLAY_OFF_METHOD=black\n\
             DISPLAY_DDC=true\nAUDIO_OUTPUT=analog\nLOCAL_VOLUME_KEYS=true\nSAVE_PASSWORDS=false",
        );
        assert_eq!((c.engine, c.power, c.off_method), (Engine::Cog, Power::Schedule, OffMethod::Black));
        assert_eq!((c.schedule.start, c.schedule.end, c.schedule.days), (1230, 420, vec![5, 6]));
        assert_eq!((c.ddc, c.local_volume_keys, c.save_passwords), (true, true, false));
        assert_eq!(c.audio_output.name(), "analog");
        let c = Config::parse("ENGINE=x\nDARK_START=99:00");
        assert_eq!(
            (c.engine, c.schedule.start, c.save_passwords, c.ddc),
            (Engine::Chromium, 1320, true, false)
        );
    }

    #[test]
    fn written_values_reach_the_shell_literally() {
        for value in ["https://x/$(echo pwned)", "https://x/`id`", "a\\", "it's \"quoted\"", "$HOME", ""] {
            let text = write_shell(&[("A".to_string(), value.to_string())].into()).unwrap();
            assert_eq!(parse_shell(&text)["A"], value);
            let script = format!("{text}printf %s \"$A\"");
            let out = std::process::Command::new("sh").args(["-c", &script]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), value);
        }
        assert!(write_shell(&[("A".to_string(), "x\nMODE=evil".to_string())].into()).is_err());
    }

    #[test]
    fn replacing_a_file_follows_its_link() {
        let dir = std::env::temp_dir().join(format!("flk-conf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (real, link) = (dir.join("real.conf"), dir.join("link.conf"));
        std::fs::write(&real, "old").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        replace_file(&link, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert!(link.is_symlink());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
