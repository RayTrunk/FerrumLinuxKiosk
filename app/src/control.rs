//! Which setting applies: the stored one, or a command that holds until something changes. No I/O.
use crate::config::{Config, Power};
use crate::schedule::Moment;
use crate::settings::{check, percent, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, PartialEq)]
pub enum Command {
    Volume(u8),
    VolumeBy(i16),
    Mute(bool),
    Display(bool),
    Reload,
    RestartBrowser,
    Identify(u64),
    Update,
    UpdateApp,
    Logs,
    History,
    Ping,
    Reboot,
    SetPin(String),
    Screenshot,
}

impl Command {
    pub fn parse(message: &Value) -> Result<Self, String> {
        let number = |key: &str, default: u64, range: std::ops::RangeInclusive<u64>| match &message[key] {
            Value::Null => Ok(default),
            value => value.as_u64().filter(|v| range.contains(v)).ok_or(format!(
                "{key} must be a number from {} to {}",
                range.start(),
                range.end()
            )),
        };
        Ok(match message["action"].as_str().unwrap_or("").trim() {
            "set_volume" => Self::Volume(percent(&message["value"]).map_err(|why| format!("value {why}"))?),
            "volume_up" => Self::VolumeBy(number("step", 5, 1..=100)? as i16),
            "volume_down" => Self::VolumeBy(-(number("step", 5, 1..=100)? as i16)),
            "mute" => Self::Mute(true),
            "unmute" => Self::Mute(false),
            "display_on" => Self::Display(true),
            "display_off" => Self::Display(false),
            "reload" => Self::Reload,
            "restart_browser" => Self::RestartBrowser,
            "identify" => Self::Identify(number("seconds", 30, 1..=600)?),
            "update_now" => match &message["scope"] {
                Value::Null => Self::Update,
                scope if scope == "system" || scope == "browser" => Self::Update,
                scope if scope == "app" => Self::UpdateApp,
                scope => return Err(format!("unknown scope: {scope}")),
            },
            "logs" => Self::Logs,
            "history" => Self::History,
            "ping" => Self::Ping,
            "reboot" => Self::Reboot,
            "screenshot" => Self::Screenshot,
            "set_pin" => {
                let pin = message["pin"].as_str().filter(|p| crate::pin::is_valid(p));
                Self::SetPin(pin.ok_or("pin must have 4 to 8 digits")?.into())
            }
            action => return Err(format!("unknown action: {action}")),
        })
    }
}

/// Survives a restart of the agent but not of the device.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    volume: Option<u8>,
    muted: Option<bool>,
    display: Option<bool>,
    /// What setting and schedule asked for last, to notice when the schedule switches.
    planned: Option<bool>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Source {
    /// The broker resends the last message on every connection. Only what is new in it counts,
    /// otherwise it would undo changes made on the device.
    Resent,
    /// Somebody has just sent it.
    Server,
    Local,
}

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Keys of `flk.conf` that have a new value.
    pub changed: Vec<String>,
    pub rejected: BTreeMap<String, String>,
    pub ignored: Vec<String>,
}

#[derive(Clone)]
pub struct Core {
    pub values: BTreeMap<String, String>,
    /// The fields the server sent last.
    pub server: Map<String, Value>,
    pub overrides: Overrides,
}

impl Core {
    pub fn new(values: HashMap<String, String>, server: Map<String, Value>, overrides: Overrides) -> Self {
        let mut values: BTreeMap<_, _> = values.into_iter().collect();
        // Before version 0.2 the weekdays were only in the copy of the server's message.
        if !values.contains_key("DARK_DAYS") {
            if let Some(Ok(Some(entries))) = server.get("schedule").map(|s| check("schedule", s)) {
                let days = entries.into_iter().filter(|(key, _)| *key == "DARK_DAYS");
                values.extend(days.map(|(key, days)| (key.into(), days)));
            }
        }
        Core { values, server, overrides }
    }

    pub fn apply(&mut self, message: &Map<String, Value>, source: Source) -> Outcome {
        let mut outcome = Outcome::default();
        let known = if source == Source::Local {
            None
        } else {
            Some(std::mem::take(&mut self.server))
        };
        // A message with a number is new unless it is the one that has been applied last.
        let is_new = match (message.get("id"), &known) {
            (Some(id), Some(known)) => known.get("id") != Some(id),
            _ => source != Source::Resent,
        };
        for (name, value) in message {
            if name == "id" {
                self.server.insert(name.clone(), value.clone());
                continue;
            }
            let entries = match check(name, value) {
                Ok(Some(entries)) => entries,
                Ok(None) => {
                    outcome.ignored.push(name.clone());
                    continue;
                }
                Err(why) => {
                    outcome.rejected.insert(name.clone(), why.into());
                    continue;
                }
            };
            if let Some(known) = &known {
                self.server.insert(name.clone(), value.clone());
                if !is_new && known.get(name) == Some(value) {
                    continue;
                }
            }
            match name.as_str() {
                "volume" => self.overrides.volume = None,
                "muted" => self.overrides.muted = None,
                "display_power" | "schedule" => self.overrides.display = None,
                _ => {}
            }
            for (key, text) in entries {
                if self.values.insert(key.into(), text.clone()).as_ref() != Some(&text) {
                    outcome.changed.push(key.into());
                }
            }
        }
        outcome
    }

    pub fn config(&self) -> Config {
        let mut config = Config::from_values(&self.values.clone().into_iter().collect());
        config.volume = self.overrides.volume.unwrap_or(config.volume);
        config.muted = self.overrides.muted.unwrap_or(config.muted);
        config
    }

    /// Whether the display should be on. A switch of the schedule ends an earlier command.
    pub fn display_on(&mut self, now: Moment) -> bool {
        let config = self.config();
        let planned = match config.power {
            Power::On => true,
            Power::Off => false,
            Power::Schedule => !config.schedule.is_dark(now),
        };
        if self.overrides.planned.is_some_and(|before| before != planned) {
            self.overrides.display = None;
        }
        self.overrides.planned = Some(planned);
        self.overrides.display.unwrap_or(planned)
    }

    pub fn settings(&mut self, now: Moment) -> Settings {
        let on = self.display_on(now);
        Settings::new(&self.config(), on)
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.overrides.volume = Some(volume);
    }

    pub fn change_volume(&mut self, by: i16) -> u8 {
        let volume = (i16::from(self.config().volume) + by).clamp(0, 100) as u8;
        self.set_volume(volume);
        volume
    }

    pub fn mute(&mut self, muted: bool) {
        self.overrides.muted = Some(muted);
    }

    pub fn switch_display(&mut self, on: bool, now: Moment) {
        self.display_on(now);
        self.overrides.display = Some(on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_shell;
    use serde_json::json;

    const NOON: Moment = Moment { day: 0, minute: 720 };
    const NIGHT: Moment = Moment { day: 0, minute: 1400 };

    fn core(conf: &str) -> Core {
        Core::new(parse_shell(conf), Map::new(), Overrides::default())
    }
    fn apply(core: &mut Core, source: Source, message: Value) -> Outcome {
        core.apply(message.as_object().unwrap(), source)
    }

    #[test]
    fn stores_valid_fields_and_names_the_others() {
        let mut c = core("ROOM=lobby");
        let out = apply(
            &mut c,
            Source::Server,
            json!({"rotation": 90, "volume": 101, "wifi": 1, "debug_inspector": true, "muted": true}),
        );
        assert_eq!(out.changed, ["MUTED", "DISPLAY_ROTATION"]);
        assert_eq!(out.rejected.keys().collect::<Vec<_>>(), ["volume", "wifi"]);
        assert_eq!(out.ignored, ["debug_inspector"]);
        assert_eq!(c.values["ROOM"], "lobby");
        assert_eq!(c.config().rotation, 90);
        assert_eq!(c.server.len(), 2, "rejected fields are not remembered");
    }

    #[test]
    fn a_repeated_message_does_not_undo_a_local_change() {
        let mut c = core("");
        let message = json!({"rotation": 90, "volume": 30});
        apply(&mut c, Source::Resent, message.clone());
        apply(&mut c, Source::Local, json!({"rotation": 180}));
        assert_eq!(apply(&mut c, Source::Resent, message).changed.len(), 0);
        assert_eq!(c.config().rotation, 180);
        assert_eq!(
            apply(&mut c, Source::Resent, json!({"rotation": 0, "volume": 30})).changed,
            ["DISPLAY_ROTATION"]
        );
    }

    #[test]
    fn a_new_message_counts_even_if_it_says_the_same() {
        let mut c = core("");
        apply(&mut c, Source::Server, json!({"volume": 30}));
        apply(&mut c, Source::Local, json!({"volume": 80}));
        assert_eq!(apply(&mut c, Source::Server, json!({"volume": 30})).changed, ["VOLUME"]);
        // While the device was away, a different message came in between.
        apply(&mut c, Source::Server, json!({"rotation": 90}));
        apply(&mut c, Source::Local, json!({"volume": 80}));
        assert_eq!(apply(&mut c, Source::Resent, json!({"volume": 30})).changed, ["VOLUME"]);
    }

    #[test]
    fn the_number_of_a_message_tells_whether_it_is_new() {
        let mut c = core("");
        assert_eq!(apply(&mut c, Source::Server, json!({"id": "a", "volume": 30})).rejected, [].into());
        apply(&mut c, Source::Local, json!({"volume": 80}));
        assert!(apply(&mut c, Source::Resent, json!({"id": "a", "volume": 30})).changed.is_empty());
        // Sent while the device was away, with the same value as before.
        assert_eq!(apply(&mut c, Source::Resent, json!({"id": "b", "volume": 30})).changed, ["VOLUME"]);
    }

    #[test]
    fn a_sound_command_holds_until_the_setting_changes() {
        let mut c = core("VOLUME=40\nMUTED=true");
        apply(&mut c, Source::Resent, json!({"volume": 40, "muted": true}));
        assert_eq!(c.change_volume(25), 65);
        assert_eq!(c.change_volume(100), 100);
        assert_eq!(c.change_volume(-5), 95);
        c.mute(false);
        apply(&mut c, Source::Resent, json!({"volume": 40, "muted": true}));
        assert_eq!((c.config().volume, c.config().muted), (95, false));
        apply(&mut c, Source::Resent, json!({"volume": 50, "muted": true}));
        assert_eq!((c.config().volume, c.config().muted), (50, false));
        apply(&mut c, Source::Local, json!({"muted": true}));
        assert!(c.config().muted, "a local setting counts even if it has the stored value");
    }

    #[test]
    fn a_display_command_holds_until_the_schedule_switches() {
        let mut c = core("DISPLAY_POWER=schedule\nDARK_START=22:00\nDARK_END=06:00");
        c.switch_display(false, NOON);
        assert!(!c.display_on(NOON));
        assert!(!c.display_on(NIGHT));
        assert!(c.display_on(NOON));
        c.switch_display(false, NOON);
        apply(&mut c, Source::Resent, json!({"display_power": "on"}));
        assert!(c.display_on(NOON));
    }

    #[test]
    fn commands_survive_a_restart_of_the_agent() {
        let mut c = core("DISPLAY_POWER=schedule");
        c.switch_display(false, NOON);
        c.set_volume(7);
        let saved = serde_json::to_string(&c.overrides).unwrap();
        let restart = || {
            Core::new(
                parse_shell("DISPLAY_POWER=schedule"),
                Map::new(),
                serde_json::from_str(&saved).unwrap(),
            )
        };
        assert_eq!((restart().display_on(NOON), restart().config().volume), (false, 7));
        let mut later = restart();
        assert!(!later.display_on(NIGHT));
        assert!(later.display_on(NOON), "the schedule has switched in the meantime");
    }

    #[test]
    fn weekdays_move_from_the_old_cache_into_the_configuration() {
        let server = json!({"schedule": {"dark_start": "22:00", "dark_end": "06:00", "days": [5]}});
        let c = Core::new(HashMap::new(), server.as_object().unwrap().clone(), Overrides::default());
        assert_eq!(c.config().schedule.days, [5]);
    }

    #[test]
    fn reads_commands() {
        let parse = |v: Value| Command::parse(&v);
        assert_eq!(parse(json!({"action": "set_volume", "value": 30})), Ok(Command::Volume(30)));
        assert_eq!(parse(json!({"action": "volume_down"})), Ok(Command::VolumeBy(-5)));
        assert_eq!(parse(json!({"action": "volume_up", "step": 10})), Ok(Command::VolumeBy(10)));
        assert_eq!(parse(json!({"action": "identify"})), Ok(Command::Identify(30)));
        assert_eq!(parse(json!({"action": "update_now", "scope": "browser"})), Ok(Command::Update));
        assert_eq!(parse(json!({"action": "update_now", "scope": "app"})), Ok(Command::UpdateApp));
        for wrong in [
            json!({"action": "set_volume"}),
            json!({"action": "set_volume", "value": 101}),
            json!({"action": "volume_up", "step": 0}),
            json!({"action": "identify", "seconds": "x"}),
            json!({"action": "update_now", "scope": "other"}),
            json!({"action": "rm -rf /"}),
            json!({"action": 1}),
            json!({"action": "set_pin", "pin": 1234}),
            json!({"action": "set_pin", "pin": "12"}),
            json!({}),
        ] {
            assert!(parse(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
