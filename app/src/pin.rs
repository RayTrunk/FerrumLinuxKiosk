//! PIN for the settings screen. Only a salted hash is stored.
use crate::config::replace_file;
use anyhow::{ensure, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const ROUNDS: u32 = 300_000;
const ATTEMPTS: u32 = 5;
const LOCK_TIME: Duration = Duration::from_secs(5 * 60);

#[derive(Serialize, Deserialize)]
struct Stored {
    salt: String,
    hash: String,
    rounds: NonZeroU32,
    /// Kept on disk, so that switching the device off and on gives no new attempts.
    failures: u32,
}

#[derive(Debug, PartialEq)]
pub enum Check {
    Right,
    /// Attempts that are left.
    Wrong(u32),
    /// Seconds until the next attempt.
    Locked(u64),
}

pub struct PinLock {
    path: PathBuf,
    stored: Option<Stored>,
    locked_until: Option<Instant>,
}

pub fn is_valid(pin: &str) -> bool {
    (4..=8).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

impl PinLock {
    pub fn load(path: PathBuf) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let stored: Option<Stored> = serde_json::from_str(&text).ok();
        let locked = stored.as_ref().is_some_and(|s| s.failures >= ATTEMPTS);
        PinLock {
            path,
            stored,
            locked_until: locked.then(|| Instant::now() + LOCK_TIME),
        }
    }

    pub fn is_set(&self) -> bool {
        self.stored.is_some()
    }

    pub fn set(&mut self, pin: &str) -> Result<()> {
        self.store(pin, NonZeroU32::new(ROUNDS).expect("not zero"))
    }

    fn store(&mut self, pin: &str, rounds: NonZeroU32) -> Result<()> {
        ensure!(is_valid(pin), "the PIN must have 4 to 8 digits");
        let (mut salt, mut hash) = ([0; 16], [0; 32]);
        ensure!(SystemRandom::new().fill(&mut salt).is_ok(), "no random numbers");
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, &salt, pin.as_bytes(), &mut hash);
        self.stored = Some(Stored {
            salt: BASE64_STANDARD.encode(salt),
            hash: BASE64_STANDARD.encode(hash),
            rounds,
            failures: 0,
        });
        self.locked_until = None;
        self.save()
    }

    fn save(&self) -> Result<()> {
        if let Some(stored) = &self.stored {
            replace_file(&self.path, &serde_json::to_string(stored)?)?;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn check(&mut self, pin: &str) -> Check {
        self.check_at(pin, Instant::now())
    }

    fn check_at(&mut self, pin: &str, now: Instant) -> Check {
        let Some(stored) = &mut self.stored else {
            return Check::Wrong(0);
        };
        if let Some(until) = self.locked_until {
            if now < until {
                return Check::Locked((until - now).as_secs() + 1);
            }
            self.locked_until = None;
            stored.failures = 0;
        }
        let decode = |text: &str| BASE64_STANDARD.decode(text).unwrap_or_default();
        let (salt, hash) = (decode(&stored.salt), decode(&stored.hash));
        let right = pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256, stored.rounds, &salt, pin.as_bytes(), &hash).is_ok();
        let before = stored.failures;
        stored.failures = if right { 0 } else { before + 1 };
        let failures = stored.failures;
        if failures != before {
            if let Err(error) = self.save() {
                eprintln!("[flk] Saving the failed attempts: {error:#}");
            }
        }
        if right {
            return Check::Right;
        }
        if failures >= ATTEMPTS {
            self.locked_until = Some(now + LOCK_TIME);
            return Check::Locked(LOCK_TIME.as_secs());
        }
        Check::Wrong(ATTEMPTS - failures)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(name: &str) -> PinLock {
        let path = std::env::temp_dir().join(format!("flk-pin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut pin = PinLock::load(path);
        assert!(!pin.is_set());
        pin.store("0123", NonZeroU32::new(10).unwrap()).unwrap();
        pin
    }

    #[test]
    fn accepts_only_4_to_8_digits() {
        for (text, valid) in [
            ("0123", true),
            ("12345678", true),
            ("123", false),
            ("123456789", false),
            ("12a4", false),
            ("", false),
        ] {
            assert_eq!(is_valid(text), valid, "{text}");
        }
        assert!(pin("digits").set("12").is_err());
    }

    #[test]
    fn stores_neither_the_pin_nor_the_right_to_read_it() {
        let p = pin("file");
        assert!(!std::fs::read_to_string(&p.path).unwrap().contains("0123"));
        assert_eq!(std::fs::metadata(&p.path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(PinLock::load(p.path.clone()).check("0123"), Check::Right);
    }

    #[test]
    fn locks_for_5_minutes_after_5_wrong_attempts() {
        let (mut p, start) = (pin("lock"), Instant::now());
        for left in [4, 3, 2, 1] {
            assert_eq!(p.check_at("9999", start), Check::Wrong(left));
        }
        assert_eq!(p.check_at("9999", start), Check::Locked(300));
        assert!(matches!(p.check_at("0123", start + Duration::from_secs(299)), Check::Locked(_)));
        assert_eq!(p.check_at("0123", start + Duration::from_secs(301)), Check::Right);
        assert_eq!(p.check_at("9999", start), Check::Wrong(4), "a success gives all attempts back");
    }

    #[test]
    fn a_restart_does_not_give_new_attempts() {
        let mut p = pin("restart");
        for _ in 0..3 {
            p.check("9999");
        }
        let mut p = PinLock::load(p.path.clone());
        assert_eq!(p.check("9999"), Check::Wrong(1));
        p.check("9999");
        assert!(matches!(PinLock::load(p.path.clone()).check("0123"), Check::Locked(_)));
    }
}
