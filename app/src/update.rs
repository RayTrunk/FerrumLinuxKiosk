//! `flk update`: fetches a newer version of FLK, checks its signature and unpacks it. Switching to it
//! and back is the task of the script `flk-app`, which also works if a new version does not start.
use crate::config::parse_shell;
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{digest, signature};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DEFAULT_URL: &str = "https://github.com/RayTrunk/FerrumLinuxKiosk/releases/latest/download/";
const MANIFEST: &str = "flk-update.json";
const LARGEST: u64 = 200 * 1024 * 1024;

pub struct Options {
    /// Folder on a server that holds the manifest, its signature and the package.
    pub url: String,
    /// Public key as PEM.
    pub key: PathBuf,
    /// Holds one folder per version.
    pub app: PathBuf,
    pub installed: String,
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

impl Options {
    pub fn device() -> Self {
        let conf = std::env::var("FLK_CONF").unwrap_or(crate::config::CONF_PATH.into());
        let values = parse_shell(&std::fs::read_to_string(conf).unwrap_or_default());
        Options {
            url: values.get("APP_UPDATE_URL").cloned().unwrap_or(DEFAULT_URL.into()),
            key: "/usr/share/flk/update-key.pem".into(),
            app: "/data/flk/app".into(),
            installed: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Three numbers such as 0.5.0, nothing else.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = version
        .split('.')
        .map(|p| p.parse().ok().filter(|n: &u32| n.to_string() == p))
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

/// Checks the signature before anything in the manifest is looked at.
fn read_manifest(pem: &str, text: &[u8], sign: &[u8]) -> Result<Manifest> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = STANDARD.decode(body).context("the public key is not readable")?;
    // The standard header of an Ed25519 key, followed by the key itself.
    let key = der
        .strip_prefix(&[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00])
        .context("the public key is not an Ed25519 key")?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(text, sign)
        .ok()
        .context("the signature is wrong")?;
    let manifest: Manifest = serde_json::from_slice(text)?;
    ensure!(numbers(&manifest.version).is_some(), "invalid version");
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    ensure!(
        manifest.file.chars().all(plain) && manifest.file.starts_with("flk-"),
        "invalid file name"
    );
    ensure!(manifest.size <= LARGEST, "the package is too large");
    Ok(manifest)
}

/// curl is part of every device and knows its proxies and certificates.
fn fetch(url: &str, to: &Path, limit: u64) -> Result<()> {
    let run = Command::new("curl")
        .args(["-fsSL", "--proto", "=https,file", "--proto-redir", "=https"])
        .args(["--connect-timeout", "20", "--max-time", "900", "--retry", "2"])
        .args(["--max-filesize", &limit.to_string(), "-o"])
        .args([to.as_os_str(), url.as_ref()])
        .output()?;
    ensure!(run.status.success(), "{url}: {}", String::from_utf8_lossy(&run.stderr).trim());
    ensure!(std::fs::metadata(to)?.len() <= limit, "{url} is too large");
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let (mut file, mut sum) = (std::fs::File::open(path)?, digest::Context::new(&digest::SHA256));
    let mut part = vec![0; 1 << 16];
    loop {
        match file.read(&mut part)? {
            0 => return Ok(sum.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()),
            n => sum.update(&part[..n]),
        }
    }
}

fn run(command: &mut Command) -> Result<String> {
    let out = command.output().with_context(|| format!("{command:?}"))?;
    ensure!(out.status.success(), "{command:?}: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

/// Returns the version that is ready to be used, or why there is none.
pub fn fetch_newer(options: &Options) -> Result<Result<String, &'static str>> {
    if options.url.is_empty() {
        return Ok(Err("app updates are switched off"));
    }
    let Ok(key) = std::fs::read_to_string(&options.key) else {
        return Ok(Err("no public key is installed, so there are no app updates"));
    };
    let new = options.app.join("new");
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    let result = unpack(options, &key, &new);
    let _ = std::fs::remove_dir_all(&new);
    result
}

fn unpack(options: &Options, key: &str, new: &Path) -> Result<Result<String, &'static str>> {
    let base = format!("{}/", options.url.trim_end_matches('/'));
    let (text, sign) = (new.join("manifest"), new.join("signature"));
    fetch(&format!("{base}{MANIFEST}"), &text, 64 * 1024)?;
    fetch(&format!("{base}{MANIFEST}.sig"), &sign, 1024)?;
    let manifest = read_manifest(key, &std::fs::read(text)?, &std::fs::read(sign)?)?;
    if numbers(&manifest.version) <= numbers(&options.installed) {
        return Ok(Err("already up to date"));
    }
    let blocked = std::fs::read_to_string(options.app.join("blocked")).unwrap_or_default();
    if blocked.lines().any(|v| v == manifest.version) {
        return Ok(Err("the newest version did not work on this device"));
    }

    let (package, content) = (new.join("package"), new.join("content"));
    fetch(&format!("{base}{}", manifest.file), &package, manifest.size)?;
    ensure!(sha256(&package)? == manifest.sha256, "the package is damaged");
    std::fs::create_dir(&content)?;
    run(Command::new("tar")
        .arg("-xzf")
        .arg(&package)
        .arg("-C")
        .arg(&content)
        .args(["--no-same-owner"]))?;
    let version = run(Command::new(content.join("flk")).arg("--version"))?;
    if version != manifest.version {
        bail!("the package contains version {version}, not {}", manifest.version);
    }
    let place = options.app.join(&manifest.version);
    let _ = std::fs::remove_dir_all(&place);
    // A power cut must not leave a version that is only there by name.
    run(&mut Command::new("sync"))?;
    std::fs::rename(&content, &place)?;
    run(&mut Command::new("sync"))?;
    Ok(Ok(manifest.version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    struct Shop {
        folder: PathBuf,
        key: Ed25519KeyPair,
    }

    impl Shop {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("flk-update-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(folder.join("app")).unwrap();
            let shop = Shop {
                folder,
                key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
            };
            let mut der = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
            der.extend(shop.key.public_key().as_ref());
            let pem = format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", STANDARD.encode(der));
            std::fs::write(shop.folder.join("key.pem"), pem).unwrap();
            shop
        }
        /// Offers a version. The program in it says that it is `inside`.
        fn offer(&self, version: &str, inside: &str) {
            let content = self.folder.join("content");
            std::fs::create_dir_all(&content).unwrap();
            std::fs::write(content.join("flk"), format!("#!/bin/sh\necho {inside}\n")).unwrap();
            run(Command::new("chmod").arg("+x").arg(content.join("flk"))).unwrap();
            let package = self.folder.join(format!("flk-{version}.tar.gz"));
            run(Command::new("tar").arg("-czf").arg(&package).arg("-C").arg(&content).arg("flk")).unwrap();
            let size = std::fs::metadata(&package).unwrap().len();
            self.sign(&format!(
                r#"{{"version": "{version}", "file": "flk-{version}.tar.gz", "sha256": "{}", "size": {size}}}"#,
                sha256(&package).unwrap()
            ));
        }
        fn sign(&self, text: &str) {
            std::fs::write(self.folder.join(MANIFEST), text).unwrap();
            std::fs::write(self.folder.join(format!("{MANIFEST}.sig")), self.key.sign(text.as_bytes())).unwrap();
        }
        fn options(&self) -> Options {
            Options {
                url: format!("file://{}", self.folder.display()),
                key: self.folder.join("key.pem"),
                app: self.folder.join("app"),
                installed: "0.4.0".into(),
            }
        }
        fn update(&self) -> String {
            let result = match fetch_newer(&self.options()) {
                Ok(Ok(version)) => version,
                Ok(Err(why)) => why.into(),
                Err(error) => format!("{error:#}"),
            };
            assert!(!self.folder.join("app/new").exists(), "nothing is left behind");
            result
        }
        fn versions(&self) -> usize {
            std::fs::read_dir(self.folder.join("app")).unwrap().count()
        }
    }

    #[test]
    fn a_signed_newer_version_is_unpacked() {
        let shop = Shop::new("good");
        shop.offer("0.10.0", "0.10.0");
        assert_eq!(shop.update(), "0.10.0", "10 is more than 4");
        assert!(shop.folder.join("app/0.10.0/flk").exists());
    }

    #[test]
    fn a_wrong_signature_is_rejected() {
        let shop = Shop::new("signature");
        shop.offer("0.5.0", "0.5.0");
        let text = std::fs::read_to_string(shop.folder.join(MANIFEST)).unwrap();
        std::fs::write(shop.folder.join(MANIFEST), text.replace("0.5.0", "0.6.0")).unwrap();
        assert_eq!(shop.update(), "the signature is wrong");
        std::fs::write(shop.folder.join(format!("{MANIFEST}.sig")), "").unwrap();
        assert_eq!(shop.update(), "the signature is wrong");
        assert_eq!(shop.versions(), 0);
    }

    #[test]
    fn a_changed_package_is_rejected() {
        let shop = Shop::new("package");
        shop.offer("0.5.0", "0.5.0");
        let path = shop.folder.join("flk-0.5.0.tar.gz");
        let mut package = std::fs::read(&path).unwrap();
        *package.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &package).unwrap();
        assert_eq!(shop.update(), "the package is damaged");
        package.extend([0; 100]);
        std::fs::write(&path, &package).unwrap();
        assert_ne!(shop.update(), "0.5.0", "larger than announced");
        assert_eq!(shop.versions(), 0);
    }

    #[test]
    fn older_blocked_and_mislabeled_versions_are_refused() {
        let shop = Shop::new("versions");
        for version in ["0.4.0", "0.3.9"] {
            shop.offer(version, version);
            assert_eq!(shop.update(), "already up to date");
        }
        shop.offer("0.5.0", "0.4.0");
        assert_eq!(shop.update(), "the package contains version 0.4.0, not 0.5.0");
        std::fs::write(shop.folder.join("app/blocked"), "0.4.9\n0.5.0\n").unwrap();
        shop.offer("0.5.0", "0.5.0");
        assert_eq!(shop.update(), "the newest version did not work on this device");
    }

    #[test]
    fn a_manifest_cannot_name_other_places() {
        let shop = Shop::new("places");
        for (version, file, why) in [
            ("../../etc", "flk-1.tar.gz", "invalid version"),
            ("0.5", "flk-1.tar.gz", "invalid version"),
            ("0.05.0", "flk-1.tar.gz", "invalid version"),
            ("0.5.0", "flk-/../../x", "invalid file name"),
            ("0.5.0", "?x", "invalid file name"),
        ] {
            shop.sign(&format!(r#"{{"version": "{version}", "file": "{file}", "sha256": "", "size": 1}}"#));
            assert_eq!(shop.update(), why);
        }
    }

    #[test]
    fn without_address_or_key_nothing_happens() {
        let shop = Shop::new("off");
        let off = Options {
            url: String::new(),
            ..shop.options()
        };
        assert!(fetch_newer(&off).unwrap().is_err());
        std::fs::remove_file(shop.folder.join("key.pem")).unwrap();
        assert!(shop.update().starts_with("no public key"));
        let plain = Options {
            url: "http://127.0.0.1:1/".into(),
            key: shop.folder.join(MANIFEST),
            ..shop.options()
        };
        std::fs::write(shop.folder.join(MANIFEST), "").unwrap();
        assert!(format!("{:#}", fetch_newer(&plain).unwrap_err()).contains("rotocol"), "only https");
    }
}
