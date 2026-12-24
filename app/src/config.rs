//! Reads flk.conf, the shell-style file shared with the maintenance scripts.
use std::collections::HashMap;
use std::path::Path;

pub const CONF_PATH: &str = "/etc/flk/flk.conf";

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// `None` when no page is configured.
    pub url: Option<String>,
    pub resolution: Option<String>,
    pub rotation: u16,
    pub volume: u8,
    pub muted: bool,
    pub av1: Av1,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Av1 {
    Auto,
    On,
    Off,
}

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

fn is_page(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    let host = rest.map(|_| crate::status::host(url)).unwrap_or("");
    let name = host.split(':').next().unwrap_or("");
    !name.is_empty() && !name.ends_with(".invalid") && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// `1920x1080` or `1920x1080@50`
fn is_mode(mode: &str) -> bool {
    let number = |s: &str, len: std::ops::RangeInclusive<usize>| len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let (size, rate) = mode.split_once('@').unwrap_or((mode, "60"));
    size.split_once('x').is_some_and(|(w, h)| number(w, 3..=5) && number(h, 3..=5)) && number(rate, 2..=3)
}

impl Config {
    pub fn load(path: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Self {
        let v = parse_shell(text);
        let get = |key: &str| v.get(key).map(String::as_str).unwrap_or("");
        Config {
            url: Some(get("PLAYER_URL")).filter(|u| is_page(u)).map(Into::into),
            resolution: Some(get("DISPLAY_RESOLUTION")).filter(|r| is_mode(r)).map(Into::into),
            rotation: match get("DISPLAY_ROTATION") {
                "90" => 90,
                "180" => 180,
                "270" => 270,
                _ => 0,
            },
            volume: get("VOLUME").parse().ok().filter(|v| *v <= 100).unwrap_or(40),
            muted: get("MUTED") != "false",
            av1: match get("AV1") {
                "on" => Av1::On,
                "off" => Av1::Off,
                _ => Av1::Auto,
            },
        }
    }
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
}
