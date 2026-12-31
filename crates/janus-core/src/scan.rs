//! Parallel directory scanning into a [`TreeSnapshot`].
//!
//! The scan is deliberately robust: unreadable entries are reported as errors
//! but never cause the whole scan to fail or (critically) be mistaken for
//! deletions downstream. Symlinks are recorded but never followed, which blocks
//! symlink/junction escapes and avoids cycles.

use crate::hash::hash_file;
use crate::model::{FileEntry, TreeSnapshot};
use crate::pathsafe::normalize_rel;
use parking_lot::Mutex;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

/// A single problem encountered while scanning.
#[derive(Clone, Debug)]
pub struct ScanError {
    pub path: PathBuf,
    pub message: String,
}

/// Outcome of a scan: the snapshot plus any non-fatal errors.
#[derive(Clone, Debug)]
pub struct ScanResult {
    pub snapshot: TreeSnapshot,
    pub errors: Vec<ScanError>,
    /// True only if every entry under the root could be read.
    /// When false the snapshot MUST NOT be used to infer deletions (mirror mode),
    /// because a disconnected/unreadable source could otherwise look "empty".
    pub complete: bool,
}

/// Options controlling a scan.
#[derive(Clone, Copy, Debug)]
pub struct ScanOptions {
    /// Compute BLAKE3 hashes for every file during the scan.
    pub hash: bool,
    /// Include hidden files (those whose name starts with `.`). Default true.
    pub include_hidden: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            hash: false,
            include_hidden: true,
        }
    }
}

fn to_unix(mtime: std::time::SystemTime) -> (i64, u32) {
    match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => (-(e.duration().as_secs() as i64), 0),
    }
}

/// True for temporary and partial files that Janus itself creates.
pub fn is_janus_temp(name: &str) -> bool {
    name.starts_with(".janus-tmp-") || (name.starts_with(".janus-") && name.ends_with(".janus-partial"))
}

/// Scan `root` and return a snapshot. The `cancel` flag can abort a long scan.
pub fn scan(root: &Path, opts: ScanOptions, cancel: Arc<AtomicBool>) -> ScanResult {
    let mut snapshot = TreeSnapshot::new(root.to_path_buf());
    let errors = Arc::new(Mutex::new(Vec::<ScanError>::new()));

    // Fatal check: the root must exist and be a readable directory. If not, we
    // return complete=false so mirror mode never deletes based on this.
    let root_meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(e) => {
            return ScanResult {
                snapshot,
                errors: vec![ScanError {
                    path: root.to_path_buf(),
                    message: format!("cannot access source root: {e}"),
                }],
                complete: false,
            };
        }
    };
    if !root_meta.is_dir() {
        return ScanResult {
            snapshot,
            errors: vec![ScanError {
                path: root.to_path_buf(),
                message: "source root is not a directory".into(),
            }],
            complete: false,
        };
    }

    // First pass: walk (single-threaded directory traversal is fast; hashing is
    // the expensive part and is parallelized afterwards).
    let mut raw: Vec<(PathBuf, FileEntry)> = Vec::new();
    let walker = WalkDir::new(root).follow_links(false).into_iter();
    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            return ScanResult {
                snapshot,
                errors: Arc::try_unwrap(errors).map(|m| m.into_inner()).unwrap_or_default(),
                complete: false,
            };
        }
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                let p = e.path().map(|p| p.to_path_buf()).unwrap_or_default();
                errors.lock().push(ScanError {
                    path: p,
                    message: format!("walk error: {e}"),
                });
                continue;
            }
        };
        let path = entry.path();
        if path == root {
            continue;
        }
        let rel = match path.strip_prefix(root) {
            Ok(r) => normalize_rel(&r.to_string_lossy()),
            Err(_) => continue,
        };
        // Janus' own in-flight files are never part of a sync.
        if is_janus_temp(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if !opts.include_hidden
            && rel.split('/').any(|c| c.starts_with('.'))
        {
            continue;
        }
        let ft = entry.file_type();
        let is_symlink = ft.is_symlink();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                errors.lock().push(ScanError {
                    path: path.to_path_buf(),
                    message: format!("stat error: {e}"),
                });
                continue;
            }
        };
        let (mtime, mtime_nanos) = meta
            .modified()
            .map(to_unix)
            .unwrap_or((0, 0));
        let fe = FileEntry {
            rel: rel.clone(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime,
            mtime_nanos,
            is_dir: meta.is_dir(),
            is_symlink,
            hash: None,
        };
        raw.push((path.to_path_buf(), fe));
    }

    // Second pass: parallel hashing when requested.
    if opts.hash {
        raw.par_iter_mut().for_each(|(abs, fe)| {
            if fe.is_file() && !fe.is_symlink {
                match hash_file(abs) {
                    Ok(h) => fe.hash = Some(h),
                    Err(e) => errors.lock().push(ScanError {
                        path: abs.clone(),
                        message: format!("hash error: {e}"),
                    }),
                }
            }
        });
    }

    for (_abs, fe) in raw {
        snapshot.entries.insert(fe.rel.clone(), fe);
    }

    let errors = Arc::try_unwrap(errors).map(|m| m.into_inner()).unwrap_or_default();
    // An unreadable subfolder must never look like "the files were deleted".
    let complete = errors.is_empty();
    ScanResult {
        snapshot,
        errors,
        complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn scan_finds_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("a.txt"), b"a").unwrap();
        fs::write(dir.path().join("sub/b.txt"), b"bb").unwrap();
        let r = scan(dir.path(), ScanOptions::default(), Arc::new(AtomicBool::new(false)));
        assert!(r.complete);
        assert!(r.snapshot.entries.contains_key("a.txt"));
        assert!(r.snapshot.entries.contains_key("sub"));
        assert!(r.snapshot.entries.contains_key("sub/b.txt"));
        assert_eq!(r.snapshot.file_count(), 2);
        assert_eq!(r.snapshot.total_bytes(), 3);
    }

    #[test]
    fn missing_root_is_incomplete_not_empty() {
        let r = scan(
            Path::new("/nonexistent/janus/xyz"),
            ScanOptions::default(),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(!r.complete, "missing root must be reported incomplete");
        assert!(!r.errors.is_empty());
    }

    #[test]
    fn hashing_populates_hash() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"content").unwrap();
        let opts = ScanOptions { hash: true, include_hidden: true };
        let r = scan(dir.path(), opts, Arc::new(AtomicBool::new(false)));
        assert!(r.snapshot.entries["a.txt"].hash.is_some());
    }
}
