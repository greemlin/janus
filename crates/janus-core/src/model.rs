//! Core data model for Janus: file entries, sync modes, planned actions.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Metadata captured for a single file during a scan.
///
/// Paths are stored as relative, forward-slash normalized strings (the "rel key")
/// so that the two sides of a sync (which may live on different OSes) agree on
/// identity regardless of the native path separator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative path using `/` separators, already Unicode-normalized (NFC).
    pub rel: String,
    /// File size in bytes.
    pub size: u64,
    /// Modified time as whole seconds since the Unix epoch (can be negative pre-1970).
    pub mtime: i64,
    /// Sub-second nanosecond part of the modified time, best effort.
    pub mtime_nanos: u32,
    /// True if this entry is a directory.
    pub is_dir: bool,
    /// True if the original on-disk entry was a symlink (we never follow these).
    pub is_symlink: bool,
    /// Optional BLAKE3 content hash (hex). Only populated when exact comparison is requested.
    pub hash: Option<String>,
}

impl FileEntry {
    pub fn is_file(&self) -> bool {
        !self.is_dir
    }
}

/// A full snapshot of a directory tree keyed by relative path.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TreeSnapshot {
    /// The absolute root that was scanned.
    pub root: PathBuf,
    /// Map of rel-key -> entry. BTreeMap keeps a stable, sorted order for the UI.
    pub entries: BTreeMap<String, FileEntry>,
}

impl TreeSnapshot {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: BTreeMap::new(),
        }
    }

    pub fn file_count(&self) -> usize {
        self.entries.values().filter(|e| e.is_file()).count()
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.values().filter(|e| e.is_file()).map(|e| e.size).sum()
    }
}

/// Which direction data flows for one-way operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// Left panel is the source, right panel is the destination.
    LeftToRight,
    /// Right panel is the source, left panel is the destination.
    RightToLeft,
}

impl Direction {
    pub fn flipped(self) -> Direction {
        match self {
            Direction::LeftToRight => Direction::RightToLeft,
            Direction::RightToLeft => Direction::LeftToRight,
        }
    }
}

/// The three sync modes Janus supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    /// One-way copy of new/different files. Never deletes anything on the destination.
    OneWayUpdate,
    /// Exact mirror. Destination becomes identical to source; extras are sent to Trash/Recycle Bin.
    Mirror,
    /// Two-way. New/changed files flow both ways; conflicts are surfaced, never silently overwritten.
    TwoWay,
}

/// How to decide whether two files differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareOptions {
    /// Allowed difference in mtime (seconds) before two otherwise-identical files are
    /// considered changed. FAT/exFAT have 2s granularity; network shares drift more.
    pub mtime_tolerance_secs: i64,
    /// When true, files whose size+mtime match are additionally verified by BLAKE3 hash,
    /// and files whose size+mtime differ are hashed to avoid needless copies.
    pub exact_content: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mtime_tolerance_secs: 2,
            exact_content: false,
        }
    }
}

/// The kind of action the planner decided on for one relative path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionKind {
    /// Create a directory on the destination.
    CreateDir,
    /// Copy a brand-new file (does not exist on destination).
    CopyNew,
    /// Overwrite an existing, differing file on the destination.
    Overwrite,
    /// Delete a file on the destination (Mirror mode extras).
    Delete,
    /// Delete a directory on the destination (Mirror mode extras).
    DeleteDir,
    /// A two-way conflict the user must resolve; nothing happens until resolved.
    Conflict,
    /// Files are identical; included only for reporting, never executed.
    Skip,
}

/// A single planned action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub rel: String,
    pub kind: ActionKind,
    /// Direction this action moves data (meaningful for copies/overwrites).
    pub direction: Direction,
    /// Size of the payload in bytes (0 for dirs/deletes).
    pub size: u64,
    /// Human-readable reason, shown in the preview.
    pub detail: String,
}

/// The complete preview a user sees before anything runs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncPlan {
    pub mode: SyncMode,
    pub actions: Vec<Action>,
}

impl Default for SyncMode {
    fn default() -> Self {
        SyncMode::OneWayUpdate
    }
}

impl SyncPlan {
    pub fn count(&self, kind: ActionKind) -> usize {
        self.actions.iter().filter(|a| a.kind == kind).count()
    }

    /// Total bytes that will actually be copied (new + overwrite).
    pub fn bytes_to_copy(&self) -> u64 {
        self.actions
            .iter()
            .filter(|a| matches!(a.kind, ActionKind::CopyNew | ActionKind::Overwrite))
            .map(|a| a.size)
            .sum()
    }

    pub fn has_conflicts(&self) -> bool {
        self.actions.iter().any(|a| a.kind == ActionKind::Conflict)
    }

    /// Actions that will actually be executed (excludes Skip and unresolved Conflict).
    pub fn executable(&self) -> impl Iterator<Item = &Action> {
        self.actions
            .iter()
            .filter(|a| !matches!(a.kind, ActionKind::Skip | ActionKind::Conflict))
    }
}
