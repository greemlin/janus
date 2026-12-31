//! Persistent device identity based on an Ed25519 keypair.
//!
//! The public key *is* the stable device id. It is used to mutually
//! authenticate peers (each side signs a random challenge during the handshake)
//! and to pin trust after pairing.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A device's long-lived identity.
#[derive(Clone)]
pub struct Identity {
    signing: SigningKey,
}

/// Short, human-comparable fingerprint of a device id (first bytes, hex).
pub fn fingerprint(id: &DeviceId) -> String {
    let hex = id.to_hex();
    // groups of 4 for readability, first 16 hex chars
    hex.as_bytes()[..16]
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join("-")
}

/// A device id is a 32-byte Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub [u8; 32]);

impl DeviceId {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
    pub fn from_hex(s: &str) -> Option<DeviceId> {
        if s.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(DeviceId(out))
    }
    pub fn verifying_key(&self) -> Option<VerifyingKey> {
        VerifyingKey::from_bytes(&self.0).ok()
    }
}

impl std::fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceId({})", fingerprint(self))
    }
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    secret: [u8; 32],
}

impl Identity {
    /// Generate a brand-new random identity.
    pub fn generate() -> Self {
        let signing = SigningKey::generate(&mut OsRng);
        Self { signing }
    }

    pub fn device_id(&self) -> DeviceId {
        DeviceId(self.signing.verifying_key().to_bytes())
    }

    pub fn sign(&self, msg: &[u8]) -> Signature {
        self.signing.sign(msg)
    }

    /// Verify a signature made by `id` over `msg`.
    pub fn verify(id: &DeviceId, msg: &[u8], sig: &Signature) -> bool {
        match id.verifying_key() {
            Some(vk) => vk.verify(msg, sig).is_ok(),
            None => false,
        }
    }

    /// Load the identity from `path`, creating and persisting a new one if absent.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        if let Ok(data) = std::fs::read(path) {
            if let Ok(stored) = serde_json::from_slice::<StoredIdentity>(&data) {
                let signing = SigningKey::from_bytes(&stored.secret);
                return Ok(Self { signing });
            }
        }
        let id = Self::generate();
        id.save(path)?;
        Ok(id)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            secret: self.signing.to_bytes(),
        };
        std::fs::write(path, serde_json::to_vec(&stored)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

/// Default location for the device identity file.
pub fn default_identity_path() -> PathBuf {
    super::config_dir().join("device_identity.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate();
        let did = id.device_id();
        let sig = id.sign(b"challenge");
        assert!(Identity::verify(&did, b"challenge", &sig));
        assert!(!Identity::verify(&did, b"other", &sig));
    }

    #[test]
    fn device_id_hex_roundtrip() {
        let id = Identity::generate();
        let did = id.device_id();
        let hex = did.to_hex();
        assert_eq!(DeviceId::from_hex(&hex).unwrap(), did);
    }

    #[test]
    fn persistence_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("id.json");
        let a = Identity::load_or_create(&p).unwrap();
        let b = Identity::load_or_create(&p).unwrap();
        assert_eq!(a.device_id(), b.device_id());
    }
}
