//! Persisted sync state used by two-way mode to distinguish deletions from
//! new files. We store the snapshot captured at the end of the previous
//! successful two-way sync for a given pair of roots.

use crate::model::TreeSnapshot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncState {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub last_sync: TreeSnapshot,
}

/// Deterministic file name for a pair of roots (order-independent).
fn state_key(left: &Path, right: &Path) -> String {
    let mut a = left.to_string_lossy().to_string();
    let mut b = right.to_string_lossy().to_string();
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    let h = blake3::hash(format!("{a}\u{0}{b}").as_bytes());
    format!("janus-state-{}.json", &h.to_hex()[..16])
}

/// Directory where state files live (per-user config dir, created on demand).
pub fn state_dir() -> PathBuf {
    let base = dirs_config();
    let dir = base.join("janus").join("state");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn dirs_config() -> PathBuf {
    // Minimal cross-platform config dir resolution without the `dirs` crate.
    #[cfg(target_os = "windows")]
    {
        if let Ok(p) = std::env::var("APPDATA") {
            return PathBuf::from(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library").join("Application Support");
        }
    }
    if let Ok(p) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(p);
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config");
    }
    std::env::temp_dir()
}

pub fn load(left: &Path, right: &Path) -> Option<SyncState> {
    let path = state_dir().join(state_key(left, right));
    let data = std::fs::read(&path).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn save(state: &SyncState) -> std::io::Result<()> {
    let path = state_dir().join(state_key(&state.left_root, &state.right_root));
    let data = serde_json::to_vec_pretty(state).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    std::fs::write(path, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_order_independent() {
        let a = Path::new("/one");
        let b = Path::new("/two");
        assert_eq!(state_key(a, b), state_key(b, a));
    }

    #[test]
    fn save_and_load_roundtrip() {
        let left = std::env::temp_dir().join("tw_left_test");
        let right = std::env::temp_dir().join("tw_right_test");
        let mut snap = TreeSnapshot::new(left.clone());
        snap.entries.insert("a".into(), crate::model::FileEntry {
            rel: "a".into(), size: 1, mtime: 1, mtime_nanos: 0, is_dir: false, is_symlink: false, hash: None,
        });
        let st = SyncState { left_root: left.clone(), right_root: right.clone(), last_sync: snap };
        save(&st).unwrap();
        let loaded = load(&left, &right).unwrap();
        assert_eq!(loaded.last_sync.entries.len(), 1);
    }
}
