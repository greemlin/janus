//! Janus core engine.
//!
//! This crate contains the pure, platform-independent sync logic: scanning,
//! comparison/planning, safe execution, progress reporting and persisted
//! two-way state. It has no GUI and no networking so it can be unit-tested
//! exhaustively and reused by both the local and remote code paths.
//!
//! High-level flow:
//! 1. [`scan::scan`] each root into a [`model::TreeSnapshot`].
//! 2. [`compare::plan_one_way`] / [`compare::plan_two_way`] produce a
//!    [`model::SyncPlan`] (the preview the user approves).
//! 3. [`execute::execute`] applies the plan with atomic writes and live
//!    [`progress::Progress`].

pub mod compare;
pub mod execute;
pub mod flush;
pub mod hash;
pub mod model;
pub mod pathsafe;
pub mod progress;
pub mod scan;
pub mod state;

pub use model::{
    Action, ActionKind, CompareOptions, Direction, FileEntry, SyncMode, SyncPlan, TreeSnapshot,
};
pub use progress::{Progress, RunControl};
pub use scan::{scan, ScanOptions, ScanResult};
