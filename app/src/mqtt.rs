//! Connection to the management server.
use crate::agent::Event;
use anyhow::{Context, Result};
use rumqttc::{AsyncClient, Event as Happening, LastWill, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// Debian's list of certificate authorities, for servers with a public certificate.
const SYSTEM_CA: &str = "/etc/ssl/certs/ca-certificates.crt";
const MAX_PACKET: usize = 1024 * 1024;

#[derive(Clone)]
pub struct Broker {
    client: AsyncClient,
    base: String,
    host: String,
    online: Arc<AtomicBool>,
    connection: AbortHandle,
}

impl Broker {
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    /// Says goodbye and ends the connection.
    pub fn close(self) {
        let id = self.base.rsplit('/').next().unwrap_or("").to_string();
        self.publish("state", &json!({"online": false, "device_id": id}), true);
        let _ = self.client.try_disconnect();
        tokio::spawn(async move {
            // The farewell needs a moment. A new connection is tried after 2 seconds at the earliest.
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.connection.abort();
        });
    }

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
        let _ = crypto().install_default();
        let own = certs.join("ca.crt");
        let ca = if own.exists() { own.as_path() } else { Path::new(SYSTEM_CA) };
        let ca = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
        let key_pair = std::fs::read(certs.join("client.crt"))
            .ok()
            .zip(std::fs::read(certs.join("client.key")).ok());
        options.set_transport(Transport::tls_with_config(match get("MQTT_SERVER_NAME") {
            "" => TlsConfiguration::Simple {
                ca,
                alpn: None,
                client_auth: key_pair,
            },
            name => TlsConfiguration::Rustls(Arc::new(trust(&ca, name)?)),
        }));
    }

    let (client, mut connection) = AsyncClient::new(options, 64);
    let online = Arc::new(AtomicBool::new(false));
    let (is_online, address, topics, sender) = (online.clone(), host.to_string(), base.clone(), client.clone());
    let host = address.clone();
    let connection = tokio::spawn(async move {
        let (mut wait, mut last_error) = (2, String::new());
        loop {
            match connection.poll().await {
                Ok(Happening::Incoming(Packet::ConnAck(_))) => {
                    println!("[flk] Connected to {host} as {base}");
                    (wait, last_error) = (2, String::new());
                    for topic in ["config", "cmd"] {
                        let _ = client.try_subscribe(format!("{base}/{topic}"), QoS::AtLeastOnce);
                    }
                    let _ = {
                        is_online.store(true, Ordering::Relaxed);
                        events.send(Event::Online).await
                    };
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
                    is_online.store(false, Ordering::Relaxed);
                    let _ = events.send(Event::Online).await;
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
    Ok(Some(Broker {
        client: sender,
        base: topics,
        host: address,
        online,
        connection: connection.abort_handle(),
    }))
}

/// The alternative, aws-lc, needs CMake and a second C library to build the static program.
#[allow(deprecated)]
pub fn crypto() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Trusts only this authority and expects `name` in the certificate, whatever the address is.
fn trust(ca: &[u8], name: &str) -> Result<ClientConfig> {
    let provider = Arc::new(crypto());
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca) {
        roots.add(cert.context("reading the certificate of the server")?)?;
    }
    let verifier = FixedName {
        inner: WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?,
        name: ServerName::try_from(name.to_string())?,
    };
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

#[derive(Debug)]
struct FixedName {
    inner: Arc<WebPkiServerVerifier>,
    name: ServerName<'static>,
}

impl ServerCertVerifier for FixedName {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer,
        chain: &[CertificateDer],
        _: &ServerName,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner.verify_server_cert(cert, chain, &self.name, ocsp, now)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
