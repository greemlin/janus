//! Janus remote sync layer.
//!
//! Provides secure peer-to-peer syncing between two machines running the same
//! app. Design:
//! * [`identity`] — persistent Ed25519 device identity (public key = device id).
//! * [`pairing`] — one-time pairing codes (rate-limited, expiring) + trust store.
//! * [`permissions`] — host-side shares with per-folder read-only/read-write
//!   access and strict path-escape enforcement.
//! * [`protocol`] — transport-agnostic wire messages + framing.
//! * [`session`] — host request handler and client API, with mutual auth.
//! * [`transport`] — encrypted QUIC transport.
//! * [`sync`] — runs a whole plan against a remote share, with reconnects.
//! * [`limit`] — upload and download bandwidth limits.
//! * [`discovery`] — mDNS LAN discovery.

pub mod discovery;
pub mod identity;
pub mod limit;
pub mod pairing;
pub mod permissions;
pub mod protocol;
pub mod session;
pub mod sync;
pub mod transport;

use std::path::PathBuf;

/// Per-user configuration directory for Janus (identity, trust store, state).
pub fn config_dir() -> PathBuf {
    let base = {
        #[cfg(target_os = "windows")]
        {
            std::env::var("APPDATA").map(PathBuf::from).ok()
        }
        #[cfg(target_os = "macos")]
        {
            std::env::var("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support")).ok()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).ok()
                .or_else(|| std::env::var("HOME").map(|h| PathBuf::from(h).join(".config")).ok())
        }
    }
    .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Janus");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
