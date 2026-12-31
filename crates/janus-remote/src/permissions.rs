//! Host-side share configuration and permission enforcement.
//!
//! Nothing is shared by default. The host explicitly adds shares, each mapped to
//! a real root directory and an access level. All remote path access is resolved
//! through [`Shares::resolve`], which enforces that the final path stays inside
//! the share root (blocking `..`, absolute paths and symlink/junction escapes).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use janus_core::pathsafe::{safe_join, PathError};

/// Access level for a share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

/// A single shared folder exposed to paired peers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Share {
    /// Logical name the peer sees (never the real path).
    pub name: String,
    /// Real root directory on the host disk.
    pub root: PathBuf,
    pub access: Access,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Shares {
    shares: BTreeMap<String, Share>,
}

#[derive(Debug, thiserror::Error)]
pub enum PermError {
    #[error("no such share: {0}")]
    NoShare(String),
    #[error("share is read-only: {0}")]
    ReadOnly(String),
    #[error("unsafe path: {0}")]
    UnsafePath(#[from] PathError),
    #[error("resolved path escapes the share root")]
    Escape,
    #[error("symlink/junction escape blocked: {0}")]
    SymlinkEscape(String),
}

impl Shares {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: &str, root: PathBuf, access: Access) {
        self.shares.insert(
            name.to_string(),
            Share {
                name: name.to_string(),
                root,
                access,
            },
        );
    }

    pub fn remove(&mut self, name: &str) {
        self.shares.remove(name);
    }

    pub fn list(&self) -> Vec<Share> {
        self.shares.values().cloned().collect()
    }

    pub fn get(&self, name: &str) -> Option<&Share> {
        self.shares.get(name)
    }

    /// Resolve a (share, rel) request to a real path, enforcing all safety rules.
    ///
    /// * `rel` is validated and joined with [`safe_join`] (blocks `..`, absolute,
    ///   reserved names, illegal chars).
    /// * The canonicalized result must remain within the canonicalized share root
    ///   (blocks symlink/junction escapes that point outside the share).
    /// * When `for_write` is true, the share must be ReadWrite.
    pub fn resolve(&self, share: &str, rel: &str, for_write: bool) -> Result<PathBuf, PermError> {
        let s = self.shares.get(share).ok_or_else(|| PermError::NoShare(share.to_string()))?;
        if for_write && s.access == Access::ReadOnly {
            return Err(PermError::ReadOnly(share.to_string()));
        }
        let joined = safe_join(&s.root, rel)?;
        if joined == s.root {
            return Err(PermError::Escape); // never operate on the share root itself
        }

        // Symlink/junction defense: if the target (or its nearest existing
        // ancestor) canonicalizes outside the share root, reject it.
        let root_canon = s.root.canonicalize().unwrap_or_else(|_| s.root.clone());
        let check = nearest_existing(&joined);
        if let Ok(canon) = check.canonicalize() {
            if !canon.starts_with(&root_canon) {
                return Err(PermError::SymlinkEscape(rel.to_string()));
            }
        }
        Ok(joined)
    }
}

/// Walk up from `p` to the nearest ancestor that exists on disk, so we can
/// canonicalize and range-check even for not-yet-created destination files.
fn nearest_existing(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    loop {
        if cur.exists() {
            return cur;
        }
        match cur.parent() {
            Some(parent) => cur = parent.to_path_buf(),
            None => return cur,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unknown_share_rejected() {
        let s = Shares::new();
        assert!(matches!(s.resolve("nope", "a.txt", false), Err(PermError::NoShare(_))));
    }

    #[test]
    fn read_only_blocks_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Shares::new();
        s.add("docs", dir.path().to_path_buf(), Access::ReadOnly);
        assert!(s.resolve("docs", "a.txt", false).is_ok());
        assert!(matches!(s.resolve("docs", "a.txt", true), Err(PermError::ReadOnly(_))));
    }

    #[test]
    fn traversal_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Shares::new();
        s.add("docs", dir.path().to_path_buf(), Access::ReadWrite);
        assert!(s.resolve("docs", "../escape", false).is_err());
        assert!(s.resolve("docs", "/etc/passwd", false).is_err());
    }

    #[test]
    fn symlink_escape_blocked() {
        let base = tempfile::tempdir().unwrap();
        let share_root = base.path().join("share");
        let outside = base.path().join("outside");
        fs::create_dir_all(&share_root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"top secret").unwrap();
        // create a symlink inside the share that points outside
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, share_root.join("link")).unwrap();

        let mut s = Shares::new();
        s.add("docs", share_root.clone(), Access::ReadWrite);
        #[cfg(unix)]
        {
            let r = s.resolve("docs", "link/secret.txt", false);
            assert!(matches!(r, Err(PermError::SymlinkEscape(_))), "got {r:?}");
        }
    }

    #[test]
    fn valid_path_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Shares::new();
        s.add("docs", dir.path().to_path_buf(), Access::ReadWrite);
        let p = s.resolve("docs", "sub/a.txt", true).unwrap();
        assert!(p.starts_with(dir.path()));
    }
}
