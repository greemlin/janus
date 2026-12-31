//! One-time pairing by code, with rate limiting, code expiry, and a persistent
//! store of trusted (paired) devices.
//!
//! Flow:
//! 1. Host calls [`PairingManager::start`] to generate a short code that is
//!    shown to the user and read out to the other device.
//! 2. Client connects and both run SPAKE2 with the code; the code is never sent.
//! 3. Host checks the proof and calls [`PairingManager::finish`]; on success both
//!    sides record each other as trusted. The code is single-use and expires.
//! Repeated wrong codes from the same peer are rate-limited.

use crate::identity::DeviceId;
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A trusted device recorded after successful pairing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: DeviceId,
    pub name: String,
    /// Unix seconds when paired.
    pub paired_at: i64,
}

/// Persistent list of paired devices.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TrustStore {
    devices: BTreeMap<String, TrustedDevice>, // keyed by hex device id
}

impl TrustStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self).unwrap())
    }

    pub fn trust(&mut self, dev: TrustedDevice) {
        self.devices.insert(dev.id.to_hex(), dev);
    }

    pub fn revoke(&mut self, id: &DeviceId) -> bool {
        self.devices.remove(&id.to_hex()).is_some()
    }

    pub fn is_trusted(&self, id: &DeviceId) -> bool {
        self.devices.contains_key(&id.to_hex())
    }

    pub fn list(&self) -> Vec<TrustedDevice> {
        self.devices.values().cloned().collect()
    }
}

/// Configuration for pairing security.
#[derive(Clone, Copy, Debug)]
pub struct PairingConfig {
    pub code_ttl: Duration,
    pub max_attempts: u32,
    /// Lockout window after too many failed attempts.
    pub lockout: Duration,
}

impl Default for PairingConfig {
    fn default() -> Self {
        Self {
            code_ttl: Duration::from_secs(120),
            max_attempts: 5,
            lockout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PairError {
    #[error("no active pairing code")]
    NoActiveCode,
    #[error("pairing code expired")]
    Expired,
    #[error("incorrect pairing code")]
    Incorrect,
    #[error("too many attempts; locked out")]
    RateLimited,
}

struct ActiveCode {
    code: String,
    created: Instant,
}

/// Manages the host-side pairing lifecycle.
pub struct PairingManager {
    cfg: PairingConfig,
    active: Mutex<Option<ActiveCode>>,
    attempts: Mutex<u32>,
    locked_until: Mutex<Option<Instant>>,
}

impl PairingManager {
    pub fn new(cfg: PairingConfig) -> Self {
        Self {
            cfg,
            active: Mutex::new(None),
            attempts: Mutex::new(0),
            locked_until: Mutex::new(None),
        }
    }

    /// Generate a fresh 8-digit pairing code (grouped as XXXX-XXXX for display).
    pub fn start(&self) -> String {
        let mut rng = rand::thread_rng();
        let n: u32 = rng.gen_range(0..100_000_000);
        let code = format!("{n:08}");
        *self.active.lock() = Some(ActiveCode {
            code: code.clone(),
            created: Instant::now(),
        });
        *self.attempts.lock() = 0;
        code
    }

    /// Human-friendly form of a code.
    pub fn display(code: &str) -> String {
        if code.len() == 8 {
            format!("{}-{}", &code[..4], &code[4..])
        } else {
            code.to_string()
        }
    }

    pub fn has_active_code(&self) -> bool {
        self.active.lock().is_some()
    }

    /// The current code, if pairing is possible right now.
    pub fn current(&self) -> Result<String, PairError> {
        if self.locked_until.lock().is_some_and(|t| Instant::now() < t) {
            return Err(PairError::RateLimited);
        }
        let mut active = self.active.lock();
        let ac = active.as_ref().ok_or(PairError::NoActiveCode)?;
        if ac.created.elapsed() > self.cfg.code_ttl {
            *active = None;
            return Err(PairError::Expired);
        }
        Ok(ac.code.clone())
    }

    /// Record the outcome of an attempt made against `code`. A correct code is
    /// used up; too many wrong ones cancel the code and lock pairing.
    pub fn finish(&self, code: &str, correct: bool) -> Result<(), PairError> {
        if self.current()? != code {
            return Err(PairError::NoActiveCode);
        }
        let mut active = self.active.lock();
        let mut attempts = self.attempts.lock();
        if active.as_ref().map(|a| a.code.as_str()) != Some(code) {
            return Err(PairError::NoActiveCode);
        }
        if correct {
            *active = None;
            *attempts = 0;
            return Ok(());
        }
        *attempts += 1;
        if *attempts >= self.cfg.max_attempts {
            *self.locked_until.lock() = Some(Instant::now() + self.cfg.lockout);
            *attempts = 0;
            *active = None;
            return Err(PairError::RateLimited);
        }
        Err(PairError::Incorrect)
    }

    /// Compare a typed code directly (local use and tests).
    pub fn try_pair(&self, presented: &str) -> Result<(), PairError> {
        let code = self.current()?;
        self.finish(&code, normalize_code(presented) == code)
    }
}

/// Keep only the digits, so `1234-5678` and `12345678` are the same code.
pub fn normalize_code(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Hosts this device has paired with (kept apart from who may access us).
pub fn default_known_hosts_path() -> PathBuf {
    super::config_dir().join("known_hosts.json")
}

/// Default location of the trust store.
pub fn default_trust_path() -> PathBuf {
    super::config_dir().join("trusted_devices.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast_cfg() -> PairingConfig {
        PairingConfig {
            code_ttl: Duration::from_millis(100),
            max_attempts: 3,
            lockout: Duration::from_millis(200),
        }
    }

    #[test]
    fn correct_code_pairs_once() {
        let m = PairingManager::new(PairingConfig::default());
        let code = m.start();
        assert!(m.try_pair(&code).is_ok());
        // single use
        assert_eq!(m.try_pair(&code), Err(PairError::NoActiveCode));
    }

    #[test]
    fn accepts_grouped_input() {
        let m = PairingManager::new(PairingConfig::default());
        let code = m.start();
        let grouped = PairingManager::display(&code);
        assert!(m.try_pair(&grouped).is_ok());
    }

    #[test]
    fn wrong_code_rejected_and_rate_limited() {
        let m = PairingManager::new(fast_cfg());
        m.start();
        assert_eq!(m.try_pair("00000000"), Err(PairError::Incorrect));
        assert_eq!(m.try_pair("00000000"), Err(PairError::Incorrect));
        // third wrong attempt triggers lockout
        assert_eq!(m.try_pair("00000000"), Err(PairError::RateLimited));
        // locked out now
        assert_eq!(m.try_pair("00000000"), Err(PairError::RateLimited));
    }

    #[test]
    fn code_expires() {
        let m = PairingManager::new(fast_cfg());
        let code = m.start();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(m.try_pair(&code), Err(PairError::Expired));
    }

    #[test]
    fn trust_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("trust.json");
        let mut ts = TrustStore::default();
        let id = crate::identity::Identity::generate().device_id();
        ts.trust(TrustedDevice { id, name: "Mac".into(), paired_at: 1 });
        ts.save(&p).unwrap();
        let loaded = TrustStore::load(&p);
        assert!(loaded.is_trusted(&id));
        let mut loaded = loaded;
        assert!(loaded.revoke(&id));
        assert!(!loaded.is_trusted(&id));
    }
}
