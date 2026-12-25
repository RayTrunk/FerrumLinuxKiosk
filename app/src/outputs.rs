//! Reads which displays and sound outputs the device has.

/// `outputs` is the answer of `swaymsg -t get_outputs -r`.
pub fn has_display(outputs: &str) -> bool {
    let outputs: serde_json::Value = serde_json::from_str(outputs).unwrap_or_default();
    outputs.as_array().is_some_and(|all| all.iter().any(|o| o["active"] == true))
}

#[derive(Debug, PartialEq)]
pub struct Sink {
    pub id: String,
    pub volume: u8,
    pub muted: bool,
}

/// `status` is the output of `wpctl status`.
pub fn sinks(status: &str) -> Vec<Sink> {
    status
        .lines()
        .take_while(|line| line.trim() != "Video")
        .skip_while(|line| !line.ends_with("Sinks:"))
        .skip(1)
        .take_while(|line| !line.ends_with(':'))
        .filter_map(sink)
        .collect()
}

/// Reads a line such as ` │  *   58. Speakers [vol: 0.40 MUTED]`.
fn sink(line: &str) -> Option<Sink> {
    let (id, rest) = line.trim_start_matches([' ', '│', '*']).split_once(". ")?;
    let state = rest.rsplit_once("[vol: ")?.1.trim_end().strip_suffix(']')?;
    let volume: f32 = state.split(' ').next()?.parse().ok()?;
    Some(Sink {
        id: id.into(),
        volume: (volume * 100.0).round() as u8,
        muted: state.ends_with("MUTED"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_counts_only_while_it_is_active() {
        assert!(has_display(r#"[{"name":"DP-1","active":false},{"name":"HDMI-A-1","active":true}]"#));
        assert!(!has_display(r#"[{"name":"HDMI-A-1","active":false}]"#));
        assert!(!has_display("[]"));
        assert!(!has_display(""));
    }

    #[test]
    fn finds_every_sound_output_but_no_microphone() {
        let status = "Audio
 ├─ Devices:
 │      48. High Definition Audio [alsa]
 │
 ├─ Sinks:
 │      55. High Definition Audio HDMI / DisplayPort 3 Output [vol: 1.00]
 │  *   58. High Definition Audio Speakers [vol: 0.29 MUTED]
 │
 ├─ Sources:
 │  *   59. High Definition Audio Analog Microphone [vol: 1.00]
 │
Video
 ├─ Sinks:
 │      70. Screen [vol: 1.00]
";
        let sink = |id: &str, volume, muted| Sink {
            id: id.into(),
            volume,
            muted,
        };
        assert_eq!(sinks(status), [sink("55", 100, false), sink("58", 29, true)]);
        assert_eq!(sinks(""), []);
    }
}
