//! Connection to the management server.
use crate::agent::Event;
use anyhow::{Context, Result};
use rumqttc::{AsyncClient, Event as Happening, LastWill, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;

/// Debian's list of certificate authorities, for servers with a public certificate.
const SYSTEM_CA: &str = "/etc/ssl/certs/ca-certificates.crt";
const MAX_PACKET: usize = 1024 * 1024;

#[derive(Clone)]
pub struct Broker {
    client: AsyncClient,
    base: String,
    pub online: bool,
}

impl Broker {
    pub fn publish(&self, topic: &str, message: &Value, retain: bool) {
        let topic = format!("{}/{topic}", self.base);
        if let Err(error) = self.client.try_publish(topic, QoS::AtLeastOnce, retain, message.to_string()) {
            eprintln!("[flk] Sending a message: {error}");
        }
    }
}

/// `None` when no server is configured.
pub fn connect(values: &BTreeMap<String, String>, id: &str, certs: &Path, events: mpsc::Sender<Event>) -> Result<Option<Broker>> {
    let get = |key: &str| values.get(key).map_or("", String::as_str);
    let host = get("MQTT_HOST");
    if host.is_empty() || host.ends_with(".invalid") {
        println!("[flk] No server is configured (MQTT_HOST)");
        return Ok(None);
    }
    let tenant = Some(get("TENANT_ID")).filter(|t| !t.is_empty()).unwrap_or("default");
    let base = format!("flk/{tenant}/{id}");
    let mut options = MqttOptions::new(id, host, get("MQTT_PORT").parse().unwrap_or(8883));
    options.set_keep_alive(Duration::from_secs(30));
    options.set_max_packet_size(MAX_PACKET, MAX_PACKET);
    let farewell = json!({"online": false, "device_id": id}).to_string();
    options.set_last_will(LastWill::new(format!("{base}/state"), farewell, QoS::AtLeastOnce, true));
    if let Ok(token) = std::fs::read_to_string(certs.join("mqtt-token.txt")) {
        options.set_credentials(id, token.trim());
    }
    if get("MQTT_TLS") != "false" {
        // The alternative, aws-lc, needs CMake and a second C library to build the static program.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let own = certs.join("ca.crt");
        let ca = if own.exists() { own.as_path() } else { Path::new(SYSTEM_CA) };
        let ca = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
        let key_pair = std::fs::read(certs.join("client.crt"))
            .ok()
            .zip(std::fs::read(certs.join("client.key")).ok());
        options.set_transport(Transport::tls_with_config(TlsConfiguration::Simple {
            ca,
            alpn: None,
            client_auth: key_pair,
        }));
    }

    let (client, mut connection) = AsyncClient::new(options, 64);
    let broker = Broker {
        client: client.clone(),
        base: base.clone(),
        online: false,
    };
    let host = host.to_string();
    tokio::spawn(async move {
        let (mut wait, mut last_error) = (2, String::new());
        loop {
            match connection.poll().await {
                Ok(Happening::Incoming(Packet::ConnAck(_))) => {
                    println!("[flk] Connected to {host} as {base}");
                    (wait, last_error) = (2, String::new());
                    for topic in ["config", "cmd"] {
                        let _ = client.try_subscribe(format!("{base}/{topic}"), QoS::AtLeastOnce);
                    }
                    let _ = events.send(Event::Online(true)).await;
                }
                Ok(Happening::Incoming(Packet::Publish(message))) => {
                    let topic = message.topic.rsplit('/').next().unwrap_or("").to_string();
                    // A stored "reboot" would otherwise run again after every start.
                    if topic == "cmd" && message.retain {
                        continue;
                    }
                    let (payload, resent) = (message.payload.to_vec(), message.retain);
                    let _ = events.send(Event::Message { topic, payload, resent }).await;
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = events.send(Event::Online(false)).await;
                    let error = error.to_string();
                    if error != last_error {
                        eprintln!("[flk] No connection to {host}: {error}");
                        last_error = error;
                    }
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    wait = (wait * 2).min(60);
                }
            }
        }
    });
    Ok(Some(broker))
}
