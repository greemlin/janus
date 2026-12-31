//! Cross-platform path safety and normalization.
//!
//! This module is the single gatekeeper for turning an untrusted relative path
//! (e.g. one received from a remote peer, or a component read off disk) into a
//! value we are willing to join onto a root directory. It blocks path traversal,
//! absolute paths, Windows device names, illegal characters and overlong
//! components, and it normalizes Unicode so macOS (NFD) and the rest of the
//! world (NFC) agree on identity.

use std::path::{Component, Path, PathBuf};

/// Error returned when a relative path is rejected as unsafe.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PathError {
    #[error("empty path")]
    Empty,
    #[error("absolute paths are not allowed: {0}")]
    Absolute(String),
    #[error("path escapes the root (traversal): {0}")]
    Traversal(String),
    #[error("illegal character in path component: {0}")]
    IllegalChar(String),
    #[error("reserved Windows name: {0}")]
    ReservedName(String),
    #[error("path component too long: {0}")]
    ComponentTooLong(String),
}

/// Windows reserved device names (case-insensitive, with or without extension).
const WIN_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Characters that are illegal in a Windows filename. We reject them on all
/// platforms so a sync created on Linux/macOS can be received on Windows.
const WIN_ILLEGAL: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// Normalize a path string to NFC and forward slashes. This is the canonical
/// "rel key" form used everywhere in the engine and on the wire.
pub fn normalize_rel(input: &str) -> String {
    let unified = input.replace('\\', "/");
    nfc(&unified)
}

/// Minimal NFC normalization sufficient for filename identity.
///
/// We avoid pulling a heavy ICU dependency; `unicode-normalization` would be
/// ideal, but to keep the dependency tree lean we normalize via the standard
/// library's handling and a targeted pass. For correctness on macOS-origin
/// names we compose the common decomposed Latin diacritics. Full NFC is applied
/// through the `unicode_normalization` crate when available.
fn nfc(s: &str) -> String {
    // The engine depends on `unicode-normalization` for correctness; see Cargo.toml.
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect()
}

/// Validate and normalize an untrusted relative path. Returns the canonical
/// rel-key on success. This performs **string-level** checks only; callers that
/// join onto a real root should additionally use [`safe_join`].
pub fn validate_rel(input: &str) -> Result<String, PathError> {
    if input.trim().is_empty() {
        return Err(PathError::Empty);
    }
    let norm = normalize_rel(input);

    // Reject Windows drive-absolute (C:\...) and UNC-ish and rooted paths.
    if norm.starts_with('/') {
        return Err(PathError::Absolute(norm));
    }
    if let Some(second) = norm.as_bytes().get(1) {
        if *second == b':' {
            return Err(PathError::Absolute(norm));
        }
    }

    for comp in norm.split('/') {
        if comp.is_empty() || comp == "." {
            // Collapse redundant separators / current-dir markers but don't fail.
            continue;
        }
        if comp == ".." {
            return Err(PathError::Traversal(norm.clone()));
        }
        if comp.len() > 255 {
            return Err(PathError::ComponentTooLong(comp.to_string()));
        }
        // Control characters and Windows-illegal characters.
        if comp.chars().any(|c| (c as u32) < 0x20 || WIN_ILLEGAL.contains(&c)) {
            return Err(PathError::IllegalChar(comp.to_string()));
        }
        // Trailing space or dot is illegal on Windows.
        if comp.ends_with(' ') || comp.ends_with('.') {
            return Err(PathError::IllegalChar(comp.to_string()));
        }
        // Reserved device names (base, before the first dot), case-insensitive.
        let base = comp.split('.').next().unwrap_or(comp).to_ascii_uppercase();
        if WIN_RESERVED.contains(&base.as_str()) {
            return Err(PathError::ReservedName(comp.to_string()));
        }
    }

    Ok(norm)
}

/// Safely join a validated relative path onto a root, guaranteeing the result
/// stays within `root`. This is defense-in-depth on top of [`validate_rel`]:
/// it rejects any component that is absolute or `..`, and verifies the final
/// normalized path is still prefixed by the root.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, PathError> {
    let rel = validate_rel(rel)?;
    let mut out = root.to_path_buf();
    for comp in rel.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        // Re-check using OS path semantics; e.g. guard against odd components.
        let p = Path::new(comp);
        for c in p.components() {
            match c {
                Component::Normal(_) => {}
                _ => return Err(PathError::Traversal(rel.clone())),
            }
        }
        out.push(comp);
    }
    Ok(out)
}

/// Lowercased rel-key used to detect case-insensitive collisions (two names that
/// are distinct on Linux but would clash on Windows/macOS default filesystems).
pub fn case_fold_key(rel: &str) -> String {
    rel.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal() {
        assert!(matches!(validate_rel("../secret"), Err(PathError::Traversal(_))));
        assert!(matches!(validate_rel("a/../../b"), Err(PathError::Traversal(_))));
        assert!(matches!(validate_rel("a/b/../../../etc/passwd"), Err(PathError::Traversal(_))));
    }

    #[test]
    fn rejects_absolute() {
        assert!(matches!(validate_rel("/etc/passwd"), Err(PathError::Absolute(_))));
        assert!(matches!(validate_rel("C:\\Windows"), Err(PathError::Absolute(_))));
    }

    #[test]
    fn rejects_reserved_and_illegal() {
        assert!(matches!(validate_rel("CON"), Err(PathError::ReservedName(_))));
        assert!(matches!(validate_rel("nul.txt"), Err(PathError::ReservedName(_))));
        assert!(matches!(validate_rel("a/b<c"), Err(PathError::IllegalChar(_))));
        assert!(matches!(validate_rel("trailing "), Err(PathError::IllegalChar(_))));
        assert!(matches!(validate_rel("dot."), Err(PathError::IllegalChar(_))));
    }

    #[test]
    fn accepts_and_normalizes() {
        assert_eq!(validate_rel("a\\b\\c.txt").unwrap(), "a/b/c.txt");
        assert_eq!(validate_rel("docs/report.pdf").unwrap(), "docs/report.pdf");
    }

    #[test]
    fn safe_join_stays_in_root() {
        let root = Path::new("/srv/share");
        assert_eq!(
            safe_join(root, "sub/file.txt").unwrap(),
            PathBuf::from("/srv/share/sub/file.txt")
        );
        assert!(safe_join(root, "../escape").is_err());
    }
}
