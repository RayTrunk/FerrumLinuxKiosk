//! What can be configured, and what the browser session needs to know of it.
use crate::config::{is_mode, is_page, AudioOutput, Av1, Config, CookieBanner, Engine, Language, OffMethod, Osk, OskLayout, Power};
use crate::schedule::Schedule;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Keys of `flk.conf` with their new values.
pub type Entries = Vec<(&'static str, String)>;

/// Checks one field of a `config` message. `None` means that it is accepted without any effect.
pub fn check(name: &str, value: &Value) -> Result<Option<Entries>, &'static str> {
    let text = value.as_str();
    let choice = |names: &[&str], why| text.filter(|t| names.contains(t)).map(String::from).ok_or(why);
    let flag = || value.as_bool().map(|b| b.to_string()).ok_or("must be true or false");
    let entry = match name {
        "engine" => ("ENGINE", choice(Engine::NAMES, "must be chromium or cog")?),
        // Older servers ask for the keyboard this way.
        "mode" if text == Some("wayland-osk") => return Ok(Some(vec![("MODE", "wayland-osk".into()), ("OSK", "on".into())])),
        "mode" => ("MODE", choice(&["drm"], "must be drm or wayland-osk")?),
        "osk" => ("OSK", choice(Osk::NAMES, "must be auto, on or off")?),
        "osk_layout" => ("OSK_LAYOUT", choice(OskLayout::NAMES, "must be en or de")?),
        "language" => ("UI_LANGUAGE", choice(Language::NAMES, "must be en or de")?),
        "cookie_banner" => ("COOKIE_BANNER", choice(CookieBanner::NAMES, "must be off, reject or accept")?),
        "player_url" => {
            let url = text.filter(|t| t.is_empty() || is_page(t));
            ("PLAYER_URL", url.ok_or("must be an http or https address, or empty")?.into())
        }
        "resolution" => {
            let mode = text.filter(|t| *t == "auto" || is_mode(t));
            ("DISPLAY_RESOLUTION", mode.ok_or("must be auto, 1920x1080 or 1920x1080@50")?.into())
        }
        "rotation" => {
            let degrees = value.as_u64().filter(|d| [0, 90, 180, 270].contains(d));
            ("DISPLAY_ROTATION", degrees.ok_or("must be 0, 90, 180 or 270")?.to_string())
        }
        "display_power" => ("DISPLAY_POWER", choice(Power::NAMES, "must be on, off or schedule")?),
        "schedule" => {
            let plan = Schedule::from_json(value).ok_or("needs dark_start and dark_end as HH:MM, days from 0 to 6")?;
            let time = |m: u16| format!("{:02}:{:02}", m / 60, m % 60);
            let days: Vec<_> = plan.days.iter().map(u8::to_string).collect();
            return Ok(Some(vec![
                ("DARK_START", time(plan.start)),
                ("DARK_END", time(plan.end)),
                ("DARK_DAYS", days.join(",")),
            ]));
        }
        "display_off_method" => (
            "DISPLAY_OFF_METHOD",
            choice(OffMethod::NAMES, "must be auto, signal, cec or black")?,
        ),
        "display_ddc" => ("DISPLAY_DDC", flag()?),
        "volume" => ("VOLUME", percent(value)?.to_string()),
        "muted" => ("MUTED", flag()?),
        "audio_output" => ("AUDIO_OUTPUT", choice(AudioOutput::NAMES, "must be auto, hdmi or analog")?),
        "local_volume_keys" => ("LOCAL_VOLUME_KEYS", flag()?),
        "save_passwords" => ("SAVE_PASSWORDS", flag()?),
        "av1" => ("AV1", choice(Av1::NAMES, "must be auto, on or off")?),
        // It opened a network port. Servers that still send it get no error.
        "debug_inspector" => return Ok(None),
        _ => return Err("unknown setting"),
    };
    Ok(Some(vec![entry]))
}

pub fn percent(value: &Value) -> Result<u8, &'static str> {
    let number = value.as_u64().filter(|v| *v <= 100);
    number.map(|v| v as u8).ok_or("must be a number from 0 to 100")
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Screen {
    On,
    /// No signal, the monitor goes to standby.
    Off,
    /// Black picture, the signal stays.
    Black,
}

/// Everything the agent tells the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub url: Option<String>,
    pub resolution: Option<String>,
    pub rotation: u16,
    pub screen: Screen,
    pub volume: u8,
    pub muted: bool,
    pub audio_output: AudioOutput,
    pub volume_keys: bool,
    pub osk: Osk,
    pub osk_layout: OskLayout,
    pub av1: Av1,
    pub cookie_banner: CookieBanner,
    pub language: Language,
}

impl Settings {
    /// `on` says whether the display should show something right now.
    pub fn new(config: &Config, on: bool) -> Self {
        Settings {
            url: config.url.clone(),
            resolution: config.resolution.clone(),
            rotation: config.rotation,
            screen: match config.off_method {
                // The TV switches itself off, the agent tells it to.
                _ if on => Screen::On,
                OffMethod::Cec => Screen::On,
                OffMethod::Black => Screen::Black,
                OffMethod::Auto | OffMethod::Signal => Screen::Off,
            },
            volume: config.volume,
            muted: config.muted || !on,
            audio_output: config.audio_output,
            volume_keys: config.local_volume_keys,
            osk: config.osk,
            osk_layout: config.osk_layout,
            av1: config.av1,
            cookie_banner: config.cookie_banner,
            language: config.language,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_valid_values() {
        for (name, value, key, text) in [
            ("engine", json!("cog"), "ENGINE", "cog"),
            (
                "player_url",
                json!("https://p.example/x?k=1"),
                "PLAYER_URL",
                "https://p.example/x?k=1",
            ),
            ("player_url", json!(""), "PLAYER_URL", ""),
            ("resolution", json!("auto"), "DISPLAY_RESOLUTION", "auto"),
            ("resolution", json!("1920x1080@50"), "DISPLAY_RESOLUTION", "1920x1080@50"),
            ("rotation", json!(270), "DISPLAY_ROTATION", "270"),
            ("display_off_method", json!("black"), "DISPLAY_OFF_METHOD", "black"),
            ("volume", json!(0), "VOLUME", "0"),
            ("volume", json!(100), "VOLUME", "100"),
            ("muted", json!(false), "MUTED", "false"),
            ("cookie_banner", json!("reject"), "COOKIE_BANNER", "reject"),
            ("language", json!("de"), "UI_LANGUAGE", "de"),
        ] {
            assert_eq!(check(name, &value), Ok(Some(vec![(key, text.to_string())])), "{name}");
        }
        let plan = check("schedule", &json!({"dark_start": "9:05", "dark_end": "10:00", "days": [0, 6]}));
        let text = |s: &str| s.to_string();
        assert_eq!(
            plan,
            Ok(Some(vec![
                ("DARK_START", text("09:05")),
                ("DARK_END", text("10:00")),
                ("DARK_DAYS", text("0,6"))
            ]))
        );
        assert_eq!(check("debug_inspector", &json!(true)), Ok(None));
    }

    #[test]
    fn rejects_everything_else() {
        for (name, value) in [
            ("player_url", json!("https://x/a b")),
            ("player_url", json!("https://x\nMODE=evil")),
            ("player_url", json!("https://")),
            ("player_url", json!("file:///etc/passwd")),
            ("player_url", json!(null)),
            ("resolution", json!("$(id)")),
            ("rotation", json!(45)),
            ("rotation", json!("90")),
            ("mode", json!(["drm"])),
            ("schedule", json!({"dark_start": "25:00", "dark_end": "06:00"})),
            ("volume", json!(101)),
            ("volume", json!(-1)),
            ("volume", json!("40")),
            ("volume", json!(true)),
            ("muted", json!("false")),
            ("av1", json!("maybe")),
            ("cookie_banner", json!(true)),
            ("language", json!("fr")),
            ("PLAYER_URL", json!("https://x/")),
        ] {
            assert!(check(name, &value).is_err(), "{name} {value}");
        }
    }

    #[test]
    fn a_dark_display_is_always_silent() {
        let screen = |method: &str, on| {
            let s = Settings::new(&Config::parse(&format!("MUTED=false\nDISPLAY_OFF_METHOD={method}")), on);
            (s.screen, s.muted)
        };
        for method in ["auto", "signal", "cec", "black"] {
            assert_eq!(screen(method, true), (Screen::On, false));
        }
        assert_eq!(screen("auto", false), (Screen::Off, true));
        assert_eq!(screen("signal", false), (Screen::Off, true));
        assert_eq!(screen("black", false), (Screen::Black, true));
        assert_eq!(screen("cec", false), (Screen::On, true));
    }
}
