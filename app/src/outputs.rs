//! Compares displays and sound outputs with the settings and says what has to be changed. No I/O.
use crate::config::AudioOutput;
use crate::settings::{Screen, Settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The browser opens on sway's first workspace, the other one stays empty and therefore black.
const PAGE: &str = "1";
const BLACK: &str = "black";

/// `outputs` is the answer of `swaymsg -t get_outputs -r`.
pub fn has_display(outputs: &Value) -> bool {
    active(outputs).next().is_some()
}

/// Name of the display that shows the page.
pub fn first_display(outputs: &Value) -> Option<&str> {
    active(outputs).next()?["name"].as_str()
}

fn active(outputs: &Value) -> impl Iterator<Item = &Value> {
    outputs.as_array().into_iter().flatten().filter(|o| o["active"] == true)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Mode {
    width: u64,
    height: u64,
    /// In thousandths of a hertz.
    refresh: u64,
}

impl Mode {
    fn read(value: &Value) -> Option<Self> {
        Some(Mode {
            width: value["width"].as_u64()?,
            height: value["height"].as_u64()?,
            refresh: value["refresh"].as_u64()?,
        })
    }
    fn hertz(self) -> u64 {
        (self.refresh + 500) / 1000
    }
    fn name(self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.hertz())
    }
}

/// The offered mode for `1920x1080` or `1920x1080@50`. 59.94 Hz counts as 60, and 60 is preferred.
fn pick(modes: &[Mode], wanted: &str) -> Option<Mode> {
    let (size, rate) = wanted.split_once('@').map_or((wanted, None), |(s, r)| (s, r.parse::<u64>().ok()));
    let distance = |m: &Mode| m.refresh.abs_diff(rate.unwrap_or(60) * 1000);
    modes
        .iter()
        .filter(|m| format!("{}x{}", m.width, m.height) == size)
        .filter(|m| rate.is_none() || distance(m) <= 600)
        .min_by_key(|m| distance(m))
        .copied()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub name: String,
    pub resolution: String,
    pub refresh_hz: u64,
    pub modes: Vec<String>,
}

/// Commands for sway that bring every display to the settings, and what is not possible.
/// `preferred` returns the size that a display itself prefers, such as `1920x1080`.
pub fn display_changes(outputs: &Value, settings: &Settings, preferred: impl Fn(&str) -> Option<String>) -> (Vec<String>, Option<String>) {
    let (mut commands, mut error) = (Vec::new(), None);
    for output in active(outputs) {
        let name = output["name"].as_str().unwrap_or("*");
        let transform = match settings.rotation {
            0 => "normal".to_string(),
            degrees => degrees.to_string(),
        };
        if output["transform"] != transform.as_str() {
            commands.push(format!("output {name} transform {transform}"));
        }
        let modes: Vec<_> = output["modes"].as_array().into_iter().flatten().filter_map(Mode::read).collect();
        let current = Mode::read(&output["current_mode"]);
        let wanted = match &settings.resolution {
            Some(mode) => {
                let found = pick(&modes, mode);
                if found.is_none() {
                    error = Some(format!("The display does not offer {mode}"));
                }
                found
            }
            None => preferred(name).and_then(|size| pick(&modes, &size)),
        };
        if let Some(mode) = wanted.filter(|m| Some(*m) != current) {
            let (hertz, rest) = (mode.refresh / 1000, mode.refresh % 1000);
            commands.push(format!("output {name} mode {}x{}@{hertz}.{rest:03}Hz", mode.width, mode.height));
        }
        let power = settings.screen != Screen::Off;
        if output["power"] != power {
            commands.push(format!("output {name} power {}", if power { "on" } else { "off" }));
        }
        let black = settings.screen == Screen::Black;
        if black != (output["current_workspace"] == BLACK) {
            commands.push(format!("workspace {}", if black { BLACK } else { PAGE }));
        }
    }
    (commands, error)
}

pub fn describe_display(outputs: &Value) -> Option<Display> {
    let output = active(outputs).next()?;
    let mode = Mode::read(&output["current_mode"])?;
    let word = |key: &str| output[key].as_str().filter(|w| *w != "Unknown").unwrap_or("");
    let mut modes: Vec<String> = Vec::new();
    for mode in output["modes"].as_array().into_iter().flatten().filter_map(Mode::read) {
        if !modes.contains(&mode.name()) {
            modes.push(mode.name());
        }
    }
    Some(Display {
        name: format!("{} {}", word("make"), word("model")).trim().into(),
        resolution: format!("{}x{}", mode.width, mode.height),
        refresh_hz: mode.hertz(),
        modes,
    })
}

#[derive(Debug, PartialEq)]
struct Sink {
    id: u64,
    name: String,
    hdmi: bool,
    /// `Some(false)` when nothing is plugged in, `None` when the hardware cannot tell.
    plugged: Option<bool>,
    volume: u8,
    muted: bool,
}

/// `dump` is the output of `pw-dump`.
fn sinks(dump: &Value) -> Vec<Sink> {
    let objects = || dump.as_array().into_iter().flatten();
    let plugged = |device: &Value, port: &Value| {
        let device = objects().find(|o| o["id"] == *device && !device.is_null())?;
        let route = device["info"]["params"]["EnumRoute"].as_array()?.iter().find(|r| {
            let ports = r["devices"].as_array();
            r["direction"] == "Output" && ports.is_some_and(|all| all.contains(port))
        })?;
        match route["available"].as_str()? {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        }
    };
    objects()
        .filter(|o| o["info"]["props"]["media.class"] == "Audio/Sink")
        .filter_map(|o| {
            let props = &o["info"]["props"];
            let port = &props["card.profile.device"];
            // A device with ports keeps the state of the active one, its sink then has old values.
            let device = objects().find(|d| d["id"] == props["device.id"] && !d["id"].is_null());
            let route = device
                .and_then(|d| d["info"]["params"]["Route"].as_array())
                .and_then(|all| all.iter().find(|r| r["direction"] == "Output" && r["device"] == *port));
            let state = route.map_or(&o["info"]["params"]["Props"][0], |r| &r["props"]);
            let name = props["node.name"].as_str()?;
            // PipeWire stores the third power of what volume controls show.
            let level = state["channelVolumes"][0].as_f64().unwrap_or(0.0).cbrt();
            Some(Sink {
                id: o["id"].as_u64()?,
                name: name.into(),
                hdmi: name.to_lowercase().contains("hdmi"),
                plugged: plugged(&props["device.id"], port),
                volume: (level * 100.0).round() as u8,
                muted: state["mute"] == true,
            })
        })
        .collect()
}

fn choose(sinks: &[Sink], wanted: AudioOutput) -> Option<&Sink> {
    let hdmi = |plugged: bool| sinks.iter().find(move |s| s.hdmi && (!plugged || s.plugged == Some(true)));
    let analog = || {
        let usable = sinks.iter().find(|s| !s.hdmi && s.plugged != Some(false));
        usable.or_else(|| sinks.iter().find(|s| !s.hdmi))
    };
    match wanted {
        AudioOutput::Auto => hdmi(true).or_else(analog),
        AudioOutput::Hdmi => hdmi(true).or_else(|| hdmi(false)),
        AudioOutput::Analog => analog(),
    }
}

/// Arguments for `wpctl` that bring the sound to the settings, and the output in use.
pub fn sound_changes(dump: &Value, settings: &Settings) -> (Vec<[String; 3]>, Option<AudioOutput>) {
    let sinks = sinks(dump);
    let mut commands = Vec::new();
    // An output without a plug refuses both. It starts silent, see 60-flk.conf of WirePlumber.
    for sink in sinks.iter().filter(|s| s.plugged != Some(false)) {
        if sink.muted != settings.muted {
            commands.push(["set-mute".into(), sink.id.to_string(), u8::from(settings.muted).to_string()]);
        }
        if sink.volume != settings.volume {
            commands.push(["set-volume".into(), sink.id.to_string(), format!("{}%", settings.volume)]);
        }
    }
    let chosen = choose(&sinks, settings.audio_output);
    let default = dump
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["metadata"].as_array())
        .flatten()
        .find(|m| m["key"] == "default.audio.sink")
        .and_then(|m| m["value"]["name"].as_str());
    if let Some(sink) = chosen.filter(|s| Some(s.name.as_str()) != default) {
        commands.push(["set-default".into(), sink.id.to_string(), String::new()]);
    }
    let kind = |s: &Sink| if s.hdmi { AudioOutput::Hdmi } else { AudioOutput::Analog };
    (commands, chosen.map(kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use serde_json::json;

    fn settings(conf: &str, on: bool) -> Settings {
        Settings::new(&Config::parse(conf), on)
    }
    fn monitor() -> Value {
        let mode = |w, h, r| json!({"width": w, "height": h, "refresh": r});
        json!([
            {"name": "DP-1", "active": false},
            {"name": "HDMI-A-1", "active": true, "power": true, "transform": "normal", "make": "Unknown", "model": "TV 40",
             "current_workspace": "1", "current_mode": mode(1920, 1080, 60000),
             "modes": [mode(1920, 1080, 60000), mode(1920, 1080, 59940), mode(1920, 1080, 50000), mode(3840, 2160, 30000)]}
        ])
    }
    fn changes(outputs: &Value, conf: &str, on: bool) -> (Vec<String>, Option<String>) {
        display_changes(outputs, &settings(conf, on), |_| Some("1920x1080".into()))
    }

    #[test]
    fn a_display_counts_only_while_it_is_active() {
        assert!(has_display(&monitor()));
        assert_eq!(first_display(&monitor()), Some("HDMI-A-1"));
        assert!(!has_display(&json!([{"name": "HDMI-A-1", "active": false}])));
        assert!(!has_display(&Value::Null));
    }

    #[test]
    fn a_display_that_fits_is_left_alone() {
        assert_eq!(changes(&monitor(), "", true), (vec![], None));
        assert_eq!(changes(&monitor(), "DISPLAY_RESOLUTION=1920x1080", true), (vec![], None));
        assert_eq!(changes(&json!([]), "DISPLAY_ROTATION=90", true), (vec![], None));
    }

    #[test]
    fn changes_only_what_differs() {
        let one = |conf, on| changes(&monitor(), conf, on).0;
        assert_eq!(one("DISPLAY_ROTATION=90", true), ["output HDMI-A-1 transform 90"]);
        assert_eq!(
            one("DISPLAY_RESOLUTION=1920x1080@50", true),
            ["output HDMI-A-1 mode 1920x1080@50.000Hz"]
        );
        assert_eq!(
            one("DISPLAY_RESOLUTION=3840x2160", true),
            ["output HDMI-A-1 mode 3840x2160@30.000Hz"]
        );
        assert_eq!(one("", false), ["output HDMI-A-1 power off"]);
        assert_eq!(one("DISPLAY_OFF_METHOD=black", false), ["workspace black"]);
        assert_eq!(one("DISPLAY_OFF_METHOD=cec", false), [""; 0]);
        let mut dark = monitor();
        dark[1]["power"] = false.into();
        dark[1]["current_workspace"] = "black".into();
        assert_eq!(changes(&dark, "", true).0, ["output HDMI-A-1 power on", "workspace 1"]);
    }

    #[test]
    fn an_impossible_resolution_is_reported_and_changes_nothing() {
        let (commands, error) = changes(&monitor(), "DISPLAY_RESOLUTION=3840x2160@60", true);
        assert_eq!(commands, [""; 0]);
        assert_eq!(error.unwrap(), "The display does not offer 3840x2160@60");
    }

    #[test]
    fn without_a_resolution_the_display_returns_to_its_own() {
        let mut outputs = monitor();
        for (width, height, refresh) in [(3840, 2160, 30000), (1920, 1080, 50000)] {
            outputs[1]["current_mode"] = json!({"width": width, "height": height, "refresh": refresh});
            assert_eq!(changes(&outputs, "", true).0, ["output HDMI-A-1 mode 1920x1080@60.000Hz"]);
        }
    }

    #[test]
    fn describes_the_display() {
        let d = describe_display(&monitor()).unwrap();
        assert_eq!((d.name.as_str(), d.resolution.as_str(), d.refresh_hz), ("TV 40", "1920x1080", 60));
        assert_eq!(d.modes, ["1920x1080@60", "1920x1080@50", "3840x2160@30"]);
        assert_eq!(describe_display(&json!([])), None);
    }

    /// Shortened answer of the test device.
    fn sound(hdmi: &str, default: &str) -> Value {
        let sink = |id, name, port, volume: f64, mute| {
            json!({"id": id, "info": {
                "props": {"media.class": "Audio/Sink", "node.name": name, "device.id": 48, "card.profile.device": port},
                "params": {"Props": [{"volume": 1.0, "mute": mute, "channelVolumes": [volume, volume]}, {"params": []}]}
            }})
        };
        json!([
            {"id": 48, "info": {"props": {"media.class": "Audio/Device"}, "params": {"EnumRoute": [
                {"direction": "Output", "available": hdmi, "devices": [2]},
                {"direction": "Output", "available": "no", "devices": [3]},
                {"direction": "Input", "available": "no", "devices": [5]},
                {"direction": "Output", "available": "unknown", "devices": [5]}
            ]}}},
            sink(57, "alsa_output.HiFi__HDMI1__sink", 2, 1.0, false),
            sink(56, "alsa_output.HiFi__Headphones__sink", 3, 1.0, false),
            sink(58, "alsa_output.HiFi__Speaker__sink", 5, 0.063997, true),
            {"id": 30, "metadata": [{"key": "default.audio.sink", "value": {"name": default}}]}
        ])
    }
    const SPEAKER: &str = "alsa_output.HiFi__Speaker__sink";

    #[test]
    fn sound_follows_the_monitor() {
        let run = |hdmi, conf| sound_changes(&sound(hdmi, SPEAKER), &settings(conf, true));
        assert_eq!(run("no", "VOLUME=40"), (vec![], Some(AudioOutput::Analog)));
        let (commands, output) = run("yes", "VOLUME=40");
        assert_eq!(output, Some(AudioOutput::Hdmi));
        assert_eq!(
            commands.iter().map(|c| c.join(" ").trim().to_string()).collect::<Vec<_>>(),
            ["set-mute 57 1", "set-volume 57 40%", "set-default 57"]
        );
        assert_eq!(run("yes", "VOLUME=40\nAUDIO_OUTPUT=analog").1, Some(AudioOutput::Analog));
        assert_eq!(run("no", "VOLUME=40\nAUDIO_OUTPUT=hdmi").1, Some(AudioOutput::Hdmi));
    }

    #[test]
    fn the_state_of_the_active_port_counts() {
        let mut dump = sound("no", SPEAKER);
        dump[0]["info"]["params"]["Route"] = json!([
            {"direction": "Input", "device": 5, "props": {"mute": false, "channelVolumes": [1.0]}},
            {"direction": "Output", "device": 5, "props": {"mute": false, "channelVolumes": [0.342996, 0.342996]}}
        ]);
        let run = |conf| sound_changes(&dump, &settings(conf, true)).0;
        assert_eq!(run("VOLUME=70\nMUTED=false"), Vec::<[String; 3]>::new());
        assert_eq!(run("VOLUME=70\nMUTED=true"), [["set-mute", "58", "1"].map(String::from)]);
    }

    #[test]
    fn sound_is_switched_on_and_off() {
        let run = |conf| sound_changes(&sound("no", SPEAKER), &settings(conf, true)).0;
        assert_eq!(run("VOLUME=40\nMUTED=false"), [["set-mute", "58", "0"].map(String::from)]);
        assert_eq!(run("VOLUME=100"), [["set-volume", "58", "100%"].map(String::from)]);
        assert_eq!(sound_changes(&Value::Null, &settings("", true)), (vec![], None));
    }
}
