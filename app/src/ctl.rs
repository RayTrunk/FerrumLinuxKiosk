//! `flk ctl`: the same settings and commands as over the network, for root on the device.
use crate::wire::{receive, send, Hello, SOCKET};
use anyhow::{bail, Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::{json, Map, Value};
use tokio::io::BufReader;
use tokio::net::UnixStream;

pub const USAGE: &str = "Usage: flk ctl status
       flk ctl set <setting>=<value> ...      for example: volume=30 muted=false rotation=90
       flk ctl connect <server> <code>        for example: flk.example.com 482916, the server shows both
       flk ctl disconnect
       flk ctl <command> [value]              for example: set_volume 30, volume_up 10, mute, unmute,
         display_on, display_off, reload, restart_browser, identify 30, set_pin 0815, update_now, screenshot picture.jpg, logs, history, ping, reboot";

fn value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(json!(text))
}

pub fn request(args: &[String]) -> Result<Hello> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match words[..] {
        ["status"] => Hello::Status,
        ["set", ref pairs @ ..] if !pairs.is_empty() => {
            let mut fields = Map::new();
            for pair in pairs {
                let (name, text) = pair.split_once('=').with_context(|| format!("{pair} has no value\n{USAGE}"))?;
                fields.insert(name.into(), value(text));
            }
            Hello::Config(fields)
        }
        ["connect", server, ref code @ ..] if !code.is_empty() => Hello::Pair {
            server: server.into(),
            code: code.concat(),
        },
        ["disconnect"] => Hello::Unpair,
        ["connect", ..] => bail!(USAGE),
        [action] if !matches!(action, "" | "set" | "help" | "--help" | "-h") => Hello::Command(json!({"action": action})),
        ["screenshot", _] => Hello::Command(json!({"action": "screenshot"})),
        [action, text] => {
            let key = match action {
                "set_volume" => "value",
                "volume_up" | "volume_down" => "step",
                "identify" => "seconds",
                "update_now" => "scope",
                "set_pin" => "pin",
                _ => bail!("{action} takes no value\n{USAGE}"),
            };
            // A PIN may start with zeros.
            let value = if action == "set_pin" { json!(text) } else { value(text) };
            Hello::Command(json!({"action": action, key: value}))
        }
        _ => bail!(USAGE),
    })
}

/// Prints the answer. Returns whether the agent did what was asked.
pub async fn run(args: &[String]) -> Result<bool> {
    let request = request(args)?;
    let stream = UnixStream::connect(SOCKET).await.context("flk-agent is not running")?;
    let (reader, mut writer) = stream.into_split();
    send(&mut writer, &request).await?;
    let answer: Value = receive(&mut BufReader::new(reader)).await?.context("no answer from flk-agent")?;
    if let (Some(image), Some(file)) = (answer["image"].as_str(), args.get(1)) {
        std::fs::write(file, BASE64_STANDARD.decode(image)?).with_context(|| format!("writing {file}"))?;
    }
    match (&request, answer["detail"].as_str()) {
        (Hello::Command(_) | Hello::Pair { .. } | Hello::Unpair, Some(detail)) => println!("{detail}"),
        _ => println!("{}", serde_json::to_string_pretty(&answer)?),
    }
    Ok(answer["ok"] != false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Value> {
        let args: Vec<String> = line.split(' ').map(Into::into).collect();
        Ok(serde_json::to_value(request(&args)?)?)
    }

    #[test]
    fn reads_the_command_line() {
        assert_eq!(parse("status").unwrap(), json!("status"));
        assert_eq!(
            parse("set_pin 0815").unwrap(),
            json!({"command": {"action": "set_pin", "pin": "0815"}})
        );
        assert_eq!(parse("screenshot a.jpg").unwrap(), json!({"command": {"action": "screenshot"}}));
        for line in ["connect 10.0.0.5:8443 482916", "connect 10.0.0.5:8443 482 916"] {
            assert_eq!(parse(line).unwrap(), json!({"pair": {"server": "10.0.0.5:8443", "code": "482916"}}));
        }
        assert_eq!(parse("disconnect").unwrap(), json!("unpair"));
        assert_eq!(parse("mute").unwrap(), json!({"command": {"action": "mute"}}));
        assert_eq!(
            parse("set_volume 30").unwrap(),
            json!({"command": {"action": "set_volume", "value": 30}})
        );
        assert_eq!(
            parse("update_now browser").unwrap(),
            json!({"command": {"action": "update_now", "scope": "browser"}})
        );
        assert_eq!(
            parse("set volume=30 muted=false player_url=https://a.example/?x=1 av1=on").unwrap(),
            json!({"config": {"volume": 30, "muted": false, "player_url": "https://a.example/?x=1", "av1": "on"}})
        );
        for wrong in ["", "set", "set volume", "help", "mute 1", "a b c", "connect", "connect x"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
