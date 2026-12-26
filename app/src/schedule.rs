//! Dark hours: the daily window in which the display is off.
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// Minutes after midnight.
    pub start: u16,
    pub end: u16,
    /// Days on which the window starts, 0 is Monday. Empty means every day.
    pub days: Vec<u8>,
}

/// Local time as the schedule needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    /// 0 is Monday.
    pub day: u8,
    pub minute: u16,
}

impl Moment {
    pub fn now() -> Self {
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        unsafe {
            let seconds = libc::time(std::ptr::null_mut());
            libc::localtime_r(&seconds, &mut local);
        }
        Moment {
            day: ((local.tm_wday + 6) % 7) as u8,
            minute: (local.tm_hour * 60 + local.tm_min) as u16,
        }
    }
}

/// Reads `22:00`.
pub fn minutes(text: &str) -> Option<u16> {
    let (hour, minute) = text.split_once(':')?;
    let digits = |s: &str| (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let number = |s: &str| s.parse::<u16>().ok().filter(|_| digits(s));
    let (hour, minute) = (number(hour)?, number(minute)?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

/// Reads `0,1,2`. Invalid entries are left out.
pub fn days(text: &str) -> Vec<u8> {
    text.split(',').filter_map(|d| d.trim().parse().ok()).filter(|d| *d < 7).collect()
}

impl Schedule {
    /// `{"dark_start": "22:00", "dark_end": "06:00", "days": [0, 1]}`, `days` may be missing or null.
    pub fn from_json(value: &Value) -> Option<Self> {
        let time = |key: &str| minutes(value[key].as_str()?);
        let days = match &value["days"] {
            Value::Null => vec![],
            days => days
                .as_array()?
                .iter()
                .map(|d| d.as_u64().filter(|d| *d < 7).map(|d| d as u8))
                .collect::<Option<_>>()?,
        };
        Some(Schedule {
            start: time("dark_start")?,
            end: time("dark_end")?,
            days,
        })
    }

    pub fn is_dark(&self, now: Moment) -> bool {
        let (start, end) = (self.start, self.end);
        let early = now.minute < end;
        let dark = if start <= end {
            start <= now.minute && early
        } else {
            now.minute >= start || early
        };
        // The early hours belong to the window that opened the evening before.
        let opened = if start > end && early { (now.day + 6) % 7 } else { now.day };
        dark && (self.days.is_empty() || self.days.contains(&opened))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(day: u8, time: &str) -> Moment {
        Moment {
            day,
            minute: minutes(time).unwrap(),
        }
    }

    #[test]
    fn an_overnight_window_belongs_to_the_day_it_starts() {
        let friday = Schedule::from_json(&json!({"dark_start": "22:00", "dark_end": "06:00", "days": [4]})).unwrap();
        for (now, dark) in [
            (at(4, "21:59"), false),
            (at(4, "23:00"), true),
            (at(5, "02:00"), true),
            (at(5, "06:00"), false),
            (at(5, "23:00"), false),
            (at(4, "02:00"), false),
        ] {
            assert_eq!(friday.is_dark(now), dark, "{now:?}");
        }
    }

    #[test]
    fn a_window_within_a_day_and_an_empty_one() {
        let noon = Schedule::from_json(&json!({"dark_start": "12:00", "dark_end": "13:00"})).unwrap();
        assert!(noon.is_dark(at(6, "12:00")));
        assert!(!noon.is_dark(at(6, "13:00")));
        let empty = Schedule::from_json(&json!({"dark_start": "12:00", "dark_end": "12:00", "days": null})).unwrap();
        assert!(!empty.is_dark(at(0, "12:00")));
        assert!(!empty.is_dark(at(0, "01:00")));
    }

    #[test]
    fn rejects_invalid_times_and_days() {
        for text in ["24:00", "12:60", "12", "", "+1:00", "1:2:3", "012:00"] {
            assert_eq!(minutes(text), None, "{text}");
        }
        for days in [json!([7]), json!([-1]), json!("0"), json!([1.5]), json!([true])] {
            assert_eq!(
                Schedule::from_json(&json!({"dark_start": "22:00", "dark_end": "06:00", "days": days})),
                None
            );
        }
        assert_eq!(Schedule::from_json(&json!({"dark_start": "22:00"})), None);
        assert_eq!(days("0, 6,7,x"), [0, 6]);
    }
}
