//! Connects the device to a server with a code of six digits, see server/api/pairing.py.
//!
//! The certificate of the server is not checked here, the code proves who it is.
use anyhow::{bail, ensure, Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use ring::{aead, hkdf, hmac};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error, SignatureScheme};
use serde::Deserialize;
use serde_json::{json, Value};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// Shorter than the settings screen waits for an answer.
const PATIENCE: Duration = Duration::from_secs(10);
const MAX_ANSWER: u64 = 64 * 1024;

/// How the device reaches the broker from now on.
#[derive(Debug, PartialEq, Deserialize)]
pub struct Access {
    #[serde(skip)]
    pub host: String,
    pub port: u16,
    pub tenant: String,
    /// The name in the certificate. The address of the server may change.
    pub name: String,
    pub password: String,
    pub ca: String,
}

/// Address of the website as somebody types it, for example `flk.example.com` or `192.168.1.5:8443`.
#[derive(Debug, PartialEq)]
struct Address {
    tls: bool,
    host: String,
    port: u16,
}

impl Address {
    fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let (tls, rest) = match text.split_once("://") {
            Some(("https", rest)) => (true, rest),
            Some(("http", rest)) => (false, rest),
            Some(_) => bail!("the address of the server is invalid"),
            None => (true, text),
        };
        let place = rest.split('/').next().unwrap_or("");
        let (host, port) = match place.rsplit_once(':') {
            // An IPv6 address contains colons itself.
            Some((host, port)) if !port.ends_with(']') => (host, port.parse().context("the port is invalid")?),
            _ => (place, if tls { 443 } else { 80 }),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let valid = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b));
        ensure!(valid, "the address of the server is invalid");
        Ok(Address {
            tls,
            host: host.into(),
            port,
        })
    }
}

#[derive(Debug)]
struct Anybody;

impl ServerCertVerifier for Anybody {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crate::mqtt::crypto().signature_verification_algorithms.supported_schemes()
    }
}

async fn exchange(mut stream: impl AsyncRead + AsyncWrite + Unpin, request: &str) -> Result<String> {
    stream.write_all(request.as_bytes()).await?;
    let mut answer = Vec::new();
    // Some servers close the connection without ending TLS properly.
    let _ = stream.take(MAX_ANSWER).read_to_end(&mut answer).await;
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

async fn post(to: &Address, path: &str, body: &Value) -> Result<Value> {
    let body = body.to_string();
    let host = if to.host.contains(':') {
        format!("[{}]", to.host)
    } else {
        to.host.clone()
    };
    // HTTP/1.0, so that the answer comes in one piece.
    let request = format!(
        "POST /api/v1/pair/{path} HTTP/1.0\r\nHost: {host}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        to.port,
        body.len()
    );
    let stream = TcpStream::connect((to.host.as_str(), to.port))
        .await
        .context("the server cannot be reached")?;
    let answer = if to.tls {
        let provider = Arc::new(crate::mqtt::crypto());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anybody))
            .with_no_client_auth();
        let name = ServerName::try_from(to.host.clone())?;
        let stream = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, stream).await;
        exchange(stream.context("the server does not use HTTPS here")?, &request).await?
    } else {
        exchange(stream, &request).await?
    };
    let (head, body) = answer.split_once("\r\n\r\n").context("this is not an FLK server")?;
    let status = head.split(' ').nth(1).unwrap_or("");
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    match status {
        "200" => Ok(body),
        "403" => bail!("the code is wrong or not valid any more"),
        _ => bail!("this is not an FLK server"),
    }
}

struct Length;

impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        32
    }
}

fn derive(key: &[u8], purpose: &str) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    // Without a salt HKDF uses zeros.
    hkdf::Salt::new(hkdf::HKDF_SHA256, &[0; 32])
        .extract(key)
        .expand(&[b"flk pairing ", purpose.as_bytes()], Length)
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| anyhow::anyhow!("no key"))?;
    Ok(out)
}

fn open(key: &[u8], device_id: &str, mut sealed: Vec<u8>) -> Result<Access> {
    let wrong = |_| anyhow::anyhow!("the server does not know the code");
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &derive(key, "server")?).map_err(wrong)?;
    let nonce = aead::Nonce::assume_unique_for_key([0; 12]);
    let text = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::from(device_id.as_bytes()), &mut sealed)
        .map_err(wrong)?;
    Ok(serde_json::from_slice(text)?)
}

async fn talk(address: Address, code: &str, device_id: &str) -> Result<Access> {
    let (side, message) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.as_bytes()),
        &Identity::new(b"flk-device"),
        &Identity::new(b"flk-server"),
    );
    let bytes = |answer: &Value, field: &str| -> Result<Vec<u8>> {
        BASE64_STANDARD
            .decode(answer[field].as_str().unwrap_or(""))
            .context("this is not an FLK server")
    };
    let first = json!({"device_id": device_id, "message": BASE64_STANDARD.encode(message)});
    let answer = post(&address, "start", &first).await?;
    let key = side
        .finish(&bytes(&answer, "message")?)
        .ok()
        .context("the answer of the server is invalid")?;
    let proof = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &derive(&key, "device")?), device_id.as_bytes());
    let second = json!({"pairing": answer["pairing"], "proof": BASE64_STANDARD.encode(proof)});
    let answer = post(&address, "finish", &second).await?;
    let access = open(&key, device_id, bytes(&answer, "sealed")?)?;
    Ok(Access {
        host: address.host,
        ..access
    })
}

pub async fn pair(server: &str, code: &str, device_id: &str) -> Result<Access> {
    let address = Address::parse(server)?;
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    ensure!(
        code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "the code must have 6 digits"
    );
    tokio::time::timeout(PATIENCE, talk(address, &code, device_id))
        .await
        .context("the server does not answer")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_typed_addresses() {
        let address = |text: &str| Address::parse(text).map(|a| (a.tls, a.host, a.port)).ok();
        assert_eq!(address("flk.example.com"), Some((true, "flk.example.com".into(), 443)));
        assert_eq!(address(" 192.168.1.5:8443 "), Some((true, "192.168.1.5".into(), 8443)));
        assert_eq!(
            address("https://flk.example.com:8443/x"),
            Some((true, "flk.example.com".into(), 8443))
        );
        assert_eq!(address("http://localhost"), Some((false, "localhost".into(), 80)));
        assert_eq!(address("[fd00::5]:8443"), Some((true, "fd00::5".into(), 8443)));
        assert_eq!(address("[fd00::5]"), Some((true, "fd00::5".into(), 443)));
        for wrong in ["", "https://", "ftp://x", "a b", "x:99999", "x\r\nHost: y", "x'y", "user@x"] {
            assert_eq!(address(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn keys_match_the_server() {
        // From server/api/pairing.py: derive(bytes(range(32)), b"device").hex()
        let key: Vec<u8> = (0..32).collect();
        let hex: String = derive(&key, "device").unwrap().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "b038f1f7562856f1b583a9f4ece806e24a7d29b489125df5d46d9413f8f1bbb4");
    }
}
