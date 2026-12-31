//! Executing a [`SyncPlan`] against the local filesystem with safe, atomic writes.
//!
//! Safety properties:
//! * Every copy writes to a temporary file **on the destination volume** and is
//!   then atomically renamed into place, so a crash never leaves a half-written
//!   file at the real path.
//! * The source modified-time is preserved on the destination.
//! * A locked/unreadable/failed file is recorded as an error and skipped; it
//!   never aborts the rest of the run.
//! * Deletions (mirror extras, two-way propagated deletes) go to the OS
//!   Trash/Recycle Bin, never an unrecoverable unlink.

use crate::model::*;
use crate::pathsafe::safe_join;
use crate::progress::{Progress, RunControl};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A per-file failure during execution.
#[derive(Clone, Debug)]
pub struct ExecError {
    pub rel: String,
    pub message: String,
}

/// Summary returned when a run finishes (or is cancelled).
#[derive(Clone, Debug, Default)]
pub struct ExecReport {
    pub copied: u64,
    pub deleted: u64,
    pub dirs_created: u64,
    pub bytes: u64,
    pub errors: Vec<ExecError>,
    pub cancelled: bool,
}

/// Resolve the (source_root, dest_root) for an action given the two panel roots.
fn roots_for<'a>(
    dir: Direction,
    left: &'a Path,
    right: &'a Path,
) -> (&'a Path, &'a Path) {
    match dir {
        Direction::LeftToRight => (left, right),
        Direction::RightToLeft => (right, left),
    }
}

/// Files at or above this size are copied by fewer workers, so big sequential
/// transfers do not fight each other for the disk.
const LARGE_FILE: u64 = 64 * 1024 * 1024;
const SMALL_WORKERS: usize = 8;
const LARGE_WORKERS: usize = 2;

/// Each worker writes this much before it waits for the disk.
const BATCH_FILES: usize = 256;
const BATCH_BYTES: u64 = 32 * 1024 * 1024;

/// A finished copy still under its temporary name.
struct Staged<'a> {
    action: &'a Action,
    tmp: NamedTemp,
    dst: PathBuf,
    bytes: u64,
}

/// Wait for the disk once for the whole batch, then move each file into place.
/// The old version of a file is replaced only after the new one is on disk.
fn commit(batch: &mut Vec<Staged>, last: &mut Option<fs::File>, progress: &Progress, report: &parking_lot::Mutex<&mut ExecReport>) {
    let Some(file) = last.take() else { return };
    let flushed = crate::flush::barrier(&file).map_err(|e| e.to_string());
    drop(file);
    for s in batch.drain(..) {
        let moved = flushed.clone().and_then(|()| {
            replace(&s.tmp.path, &s.dst).map_err(|e| e.to_string())?;
            s.tmp.close();
            Ok(())
        });
        match moved {
            Ok(()) => {
                progress.inc_file();
                let mut r = report.lock();
                r.copied += 1;
                r.bytes += s.bytes;
            }
            Err(e) => {
                progress.sub_bytes(s.bytes);
                progress.inc_error();
                report.lock().errors.push(ExecError { rel: s.action.rel.clone(), message: format!("copy failed: {e}") });
            }
        }
    }
}

/// Copy a single file to a temporary name on the destination volume. Reports
/// bytes as they are written. [`commit`] makes it final.
fn copy_to_temp(src: &Path, dst: &Path, control: &RunControl, progress: &Progress) -> io::Result<(NamedTemp, fs::File, u64)> {
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let mut reader = fs::File::open(src)?;
    let before = reader.metadata()?;
    let (tmp, mut file) = tempfile_in(dir)?;
    let mut buf = vec![0u8; (before.len() as usize).clamp(4096, 1024 * 1024)];
    let mut total = 0u64;
    let result = (|| -> io::Result<()> {
        loop {
            if !control.wait_if_paused() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let n = match reader.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => r?,
            };
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            total += n as u64;
            progress.add_bytes(n as u64);
        }
        let after = fs::metadata(src)?;
        if total != before.len() || after.len() != before.len() || after.modified().ok() != before.modified().ok() {
            return Err(io::Error::other("file changed while it was being copied; compare again"));
        }
        file.set_times(fs::FileTimes::new().set_modified(before.modified()?))?;
        crate::flush::stage(&file)
    })();
    if let Err(e) = result {
        progress.sub_bytes(total);
        return Err(e);
    }
    let _ = fs::set_permissions(&tmp.path, before.permissions());
    Ok((tmp, file, total))
}

/// Atomically move `from` over `to`. `fs::rename` replaces existing files on
/// every supported OS; the old file is never removed first, so a failure keeps it.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if let Ok(m) = fs::metadata(to) {
        let mut p = m.permissions();
        if p.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = fs::set_permissions(to, p);
        }
    }
    fs::rename(from, to)
}

/// A minimal named temp file living next to the destination (no external crate
/// needed at runtime; `tempfile` is only a dev-dependency).
struct NamedTemp {
    path: PathBuf,
    persisted: bool,
}

impl NamedTemp {
    /// The file has been moved into place; there is nothing left to remove.
    fn close(mut self) {
        self.persisted = true;
    }
}

impl Drop for NamedTemp {
    fn drop(&mut self) {
        if !self.persisted {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn tempfile_in(dir: &Path) -> io::Result<(NamedTemp, fs::File)> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!(".janus-tmp-{pid}-{nanos}-{seq}");
    let path = dir.join(name);
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok((NamedTemp { path, persisted: false }, file))
}

/// Execute a plan. `left_root` and `right_root` are the two panel roots.
///
/// The returned report lists every error. Progress is updated live via `progress`.
pub fn execute(
    plan: &SyncPlan,
    left_root: &Path,
    right_root: &Path,
    control: RunControl,
    progress: Arc<Progress>,
) -> ExecReport {
    let mut report = ExecReport::default();

    // Directories first (so files have parents), then files, then deletes.
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut deletes = Vec::new();
    for a in plan.executable() {
        match a.kind {
            ActionKind::CreateDir => dirs.push(a),
            ActionKind::CopyNew | ActionKind::Overwrite => files.push(a),
            ActionKind::Delete | ActionKind::DeleteDir => deletes.push(a),
            _ => {}
        }
    }

    for a in dirs {
        if !control.wait_if_paused() {
            report.cancelled = true;
            return report;
        }
        let (_src, dst_root) = roots_for(a.direction, left_root, right_root);
        match safe_join(dst_root, &a.rel) {
            Ok(dst) => match fs::create_dir_all(&dst) {
                Ok(()) => {
                    report.dirs_created += 1;
                    progress.inc_file();
                }
                Err(e) => {
                    report.errors.push(ExecError { rel: a.rel.clone(), message: format!("create dir: {e}") });
                    progress.inc_error();
                }
            },
            Err(e) => {
                report.errors.push(ExecError { rel: a.rel.clone(), message: format!("unsafe path: {e}") });
                progress.inc_error();
            }
        }
    }

    let (large, small): (Vec<&Action>, Vec<&Action>) = files.into_iter().partition(|a| a.size >= LARGE_FILE);
    let shared = parking_lot::Mutex::new(&mut report);
    for (batch, workers) in [(small, SMALL_WORKERS), (large, LARGE_WORKERS)] {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers.min(batch.len()) {
                scope.spawn(|| {
                    let mut staged: Vec<Staged> = Vec::new();
                    let mut last = None; // newest staged file, kept open for the barrier
                    let mut waiting = 0u64;
                    loop {
                        // Leave nothing half done while paused or after Cancel.
                        if control.is_paused() || control.is_cancelled() || staged.len() >= BATCH_FILES || waiting >= BATCH_BYTES {
                            commit(&mut staged, &mut last, &progress, &shared);
                            waiting = 0;
                        }
                        if !control.wait_if_paused() { break; }
                        let Some(a) = batch.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { break };
                        progress.begin(&a.rel);
                        let (src_root, dst_root) = roots_for(a.direction, left_root, right_root);
                        let res = safe_join(src_root, &a.rel)
                            .and_then(|s| safe_join(dst_root, &a.rel).map(|d| (s, d)))
                            .map_err(|e| format!("unsafe path: {e}"))
                            .and_then(|(s, d)| copy_to_temp(&s, &d, &control, &progress).map(|t| (t, d)).map_err(|e| format!("copy failed: {e}")));
                        progress.end(&a.rel);
                        match res {
                            Ok(((tmp, file, bytes), dst)) => {
                                // A disk mounted inside the folder needs a barrier of its own.
                                if last.as_ref().is_some_and(|l| !crate::flush::same_volume(l, &file)) {
                                    commit(&mut staged, &mut last, &progress, &shared);
                                    waiting = 0;
                                }
                                // The barrier needs a file that is still waiting for it.
                                if last.is_none() || bytes < crate::flush::SMALL { last = Some(file); }
                                waiting += bytes;
                                staged.push(Staged { action: a, tmp, dst, bytes });
                            }
                            Err(_) if control.is_cancelled() => break,
                            Err(message) => {
                                progress.inc_error();
                                shared.lock().errors.push(ExecError { rel: a.rel.clone(), message });
                            }
                        }
                    }
                    commit(&mut staged, &mut last, &progress, &shared);
                });
            }
        });
    }
    drop(shared);
    if control.is_cancelled() {
        report.cancelled = true;
        return report;
    }
    // If any copy failed, keep the extras: deleting is only safe after a clean copy.
    if !report.errors.is_empty() && !deletes.is_empty() {
        report.errors.push(ExecError {
            rel: String::new(),
            message: format!("{} deletion(s) skipped because some files could not be copied", deletes.len()),
        });
        return report;
    }

    // Deletes last: files before directories (deepest dirs already sorted by planner).
    for a in deletes {
        if !control.wait_if_paused() {
            report.cancelled = true;
            return report;
        }
        let (_src, dst_root) = roots_for(a.direction, left_root, right_root);
        let target = match safe_join(dst_root, &a.rel) {
            Ok(p) => p,
            Err(e) => {
                report.errors.push(ExecError { rel: a.rel.clone(), message: format!("unsafe path: {e}") });
                progress.inc_error();
                continue;
            }
        };
        if !target.exists() {
            continue;
        }
        match trash::delete(&target) {
            Ok(()) => {
                report.deleted += 1;
                progress.inc_file();
            }
            Err(e) => {
                report.errors.push(ExecError { rel: a.rel.clone(), message: format!("trash failed: {e}") });
                progress.inc_error();
            }
        }
    }

    report.cancelled = control.is_cancelled();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::plan_one_way;
    use crate::scan::{scan, ScanOptions};
    use std::sync::atomic::AtomicBool;

    fn rescan(p: &Path) -> TreeSnapshot {
        scan(p, ScanOptions::default(), Arc::new(AtomicBool::new(false))).snapshot
    }

    #[test]
    fn one_way_copies_new_files() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::create_dir_all(src.path().join("sub")).unwrap();
        fs::write(src.path().join("a.txt"), b"hello").unwrap();
        fs::write(src.path().join("sub/b.txt"), b"world!!").unwrap();

        let s = rescan(src.path());
        let d = rescan(dst.path());
        let plan = plan_one_way(&s, &d, Direction::LeftToRight, SyncMode::OneWayUpdate, &CompareOptions::default());
        let prog = Progress::new(plan.actions.len() as u64, plan.bytes_to_copy());
        let report = execute(&plan, src.path(), dst.path(), RunControl::new(), prog);
        assert_eq!(report.errors.len(), 0);
        assert_eq!(fs::read(dst.path().join("a.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(dst.path().join("sub/b.txt")).unwrap(), b"world!!");
    }

    #[test]
    fn mirror_sends_extras_to_trash() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::write(src.path().join("keep.txt"), b"k").unwrap();
        fs::write(dst.path().join("keep.txt"), b"k").unwrap();
        fs::write(dst.path().join("extra.txt"), b"e").unwrap();

        let s = rescan(src.path());
        let d = rescan(dst.path());
        let plan = plan_one_way(&s, &d, Direction::LeftToRight, SyncMode::Mirror, &CompareOptions::default());
        let prog = Progress::new(plan.actions.len() as u64, plan.bytes_to_copy());
        let report = execute(&plan, src.path(), dst.path(), RunControl::new(), prog);
        // extra.txt should no longer be at destination (moved to trash).
        assert!(!dst.path().join("extra.txt").exists());
        assert!(dst.path().join("keep.txt").exists());
        assert_eq!(report.deleted, 1);
    }

    #[test]
    fn preserves_mtime() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::write(src.path().join("a.txt"), b"hello").unwrap();
        let t = filetime::FileTime::from_unix_time(1_600_000_000, 0);
        filetime::set_file_mtime(src.path().join("a.txt"), t).unwrap();

        let s = rescan(src.path());
        let d = rescan(dst.path());
        let plan = plan_one_way(&s, &d, Direction::LeftToRight, SyncMode::OneWayUpdate, &CompareOptions::default());
        let prog = Progress::new(1, 5);
        execute(&plan, src.path(), dst.path(), RunControl::new(), prog);
        let meta = fs::metadata(dst.path().join("a.txt")).unwrap();
        let got = filetime::FileTime::from_last_modification_time(&meta);
        assert_eq!(got.unix_seconds(), 1_600_000_000);
    }

    #[test]
    fn batches_are_complete_and_leave_no_temporary_files() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            fs::write(src.path().join(i.to_string()), format!("new {i}")).unwrap();
            if i % 3 == 0 { fs::write(dst.path().join(i.to_string()), "old version").unwrap(); }
        }
        // One file cannot be replaced: a folder of that name is in the way.
        fs::create_dir_all(dst.path().join("sub")).unwrap();
        let (s, d) = (rescan(src.path()), rescan(dst.path()));
        let plan = plan_one_way(&s, &d, Direction::LeftToRight, SyncMode::OneWayUpdate, &CompareOptions { exact_content: true, ..Default::default() });
        let n = plan.executable().count() as u64;
        fs::remove_file(dst.path().join("0")).unwrap();
        fs::create_dir_all(dst.path().join("0/in-the-way")).unwrap();
        let r = execute(&plan, src.path(), dst.path(), RunControl::new(), Progress::new(1, 1));
        assert_eq!((r.copied, r.errors.len()), (n - 1, 1));
        for i in 1..3000 {
            if plan.executable().any(|a| a.rel == i.to_string()) { assert_eq!(fs::read_to_string(dst.path().join(i.to_string())).unwrap(), format!("new {i}")); }
        }
        assert!(!fs::read_dir(dst.path()).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".janus-tmp")));
    }
}
