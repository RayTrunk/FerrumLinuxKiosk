//! Messages between the agent, the session and `flk ctl`: one line of JSON each over a local socket.
use crate::config::AudioOutput;
use crate::outputs::Display;
use crate::settings::Settings;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const SOCKET: &str = "/run/flk/agent.sock";
/// A screenshot has up to 512 KB and is encoded as text.
const LIMIT: u64 = 1024 * 1024;

/// The first message of every client.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hello {
    Session,
    Status,
    Config(serde_json::Map<String, Value>),
    Command(Value),
    Pair { server: String, code: String },
    Unpair,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToSession {
    Settings {
        seq: u64,
        settings: Settings,
    },
    Do {
        id: u64,
        task: Task,
    },
    /// Answer to a request of the settings screen.
    Answer {
        id: u64,
        answer: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    Reload,
    RestartBrowser,
    Identify(u64),
    Screenshot,
}

/// What the settings screen asks for. Everything but the first three needs the PIN.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Open,
    Unlock {
        pin: String,
    },
    Close,
    State,
    /// With `trial` the old settings return unless `Keep(true)` follows.
    Config {
        fields: serde_json::Map<String, Value>,
        trial: bool,
    },
    Keep(bool),
    Command(Value),
    /// Connects to a server with the code that it shows.
    Pair {
        server: String,
        code: String,
    },
    Unpair,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToAgent {
    Request {
        id: u64,
        request: Request,
    },
    Status(Box<Status>),
    Done {
        id: u64,
        error: Option<String>,
        /// JPEG in Base64.
        #[serde(default)]
        image: Option<String>,
    },
    /// Somebody pressed a volume key.
    Key(String),
    /// Something for the event log.
    Note(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// The settings with this number have been applied.
    pub applied: u64,
    pub error: Option<String>,
    pub page_state: String,
    pub page_error: Option<String>,
    pub browser_version: String,
    pub display: Option<Display>,
    pub audio_output: Option<AudioOutput>,
    pub touch: bool,
    pub keyboard_visible: bool,
}

pub async fn send(writer: &mut (impl AsyncWrite + Unpin), message: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    Ok(())
}

/// `None` when the other side has closed the connection.
pub async fn receive<T: serde::de::DeserializeOwned>(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<T>> {
    let mut line = Vec::new();
    if reader.take(LIMIT).read_until(b'\n', &mut line).await? == 0 {
        return Ok(None);
    }
    ensure!(line.ends_with(b"\n"), "message is incomplete or too long");
    Ok(Some(serde_json::from_slice(&line)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_survive_the_way() {
        let mut line = Vec::new();
        let first = ToAgent::Key("volume_up".into());
        let second = ToAgent::Status(Box::new(Status {
            page_error: Some("two\nlines".into()),
            ..Status::default()
        }));
        send(&mut line, &first).await.unwrap();
        send(&mut line, &second).await.unwrap();
        let mut reader = &line[..];
        assert_eq!(receive(&mut reader).await.unwrap(), Some(first));
        assert_eq!(receive(&mut reader).await.unwrap(), Some(second));
        assert_eq!(receive::<ToAgent>(&mut reader).await.unwrap(), None);
    }

    #[tokio::test]
    async fn broken_and_endless_messages_are_refused() {
        assert!(receive::<Hello>(&mut &b"\"session\""[..]).await.is_err());
        assert!(receive::<Hello>(&mut &b"nonsense\n"[..]).await.is_err());
        let endless = vec![b'x'; LIMIT as usize + 1];
        assert!(receive::<Hello>(&mut &endless[..]).await.is_err());
    }
}
