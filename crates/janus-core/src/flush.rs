//! Getting finished files safely onto the disk, quickly.
//!
//! A new file must reach the disk before it replaces the old one, but waiting
//! for the disk once per file makes small files very slow. Instead:
//!
//! 1. [`stage`] is called on every file after its last write;
//! 2. [`barrier`] waits until everything staged on that volume is on disk;
//! 3. only then are the files renamed into place.
//!
//! Threads that reach the barrier together share one wait.
//!
//! On Linux this is used only on ext4, XFS, Btrfs and F2FS, where flushing the
//! whole volume is known to reach the disk. Network folders and FUSE drives may
//! report success without that guarantee, so there every file is flushed alone.
//! Files of 1 MB and more are flushed alone too, and Windows flushes every file alone.

use std::fs::File;
use std::io;

/// Files from this size up are flushed alone on Linux: flushing the volume could
/// also wait for a lot of unrelated data.
pub const SMALL: u64 = 1 << 20;

/// Prepare one file. It is safe only after [`barrier`].
pub fn stage(file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    { if group::shared(file)? { Ok(()) } else { file.sync_all() } }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // Hands the data to the drive; the barrier empties the drive's cache.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    file.sync_all()
}

/// Wait until every file staged on the volume holding `file` is on disk.
/// `file` must be one of them, still open since it was written.
pub fn barrier(file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    { if group::shared(file)? { group::wait(file) } else { Ok(()) } }
    #[cfg(target_os = "macos")]
    { file.sync_all() }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    { let _ = file; Ok(()) }
}

/// Does one barrier cover both files?
pub fn same_volume(a: &File, b: &File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.dev() == b.dev())
    }
    #[cfg(not(unix))]
    { let _ = (a, b); true }
}

/// Flush a single file, sharing the wait with other threads doing the same.
pub fn file(file: &File) -> io::Result<()> {
    stage(file)?;
    barrier(file)
}

#[cfg(target_os = "linux")]
mod group {
    use parking_lot::{Condvar, Mutex};
    use std::collections::HashMap;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;

    #[derive(Default)]
    struct State { started: u64, done: u64, failed: u64, running: bool }

    /// One entry per volume, so the map stays tiny.
    type Volumes = HashMap<u64, Arc<(Mutex<State>, Condvar)>>;
    static VOLUMES: Mutex<Option<Volumes>> = Mutex::new(None);

    /// Is this file left for the shared wait?
    pub fn shared(file: &File) -> io::Result<bool> {
        Ok(file.metadata()?.len() < super::SMALL && supported(file))
    }

    fn supported(file: &File) -> bool {
        let mut st = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        let st = unsafe {
            if libc::fstatfs(file.as_raw_fd(), st.as_mut_ptr()) != 0 { return false; }
            st.assume_init()
        };
        // ext2/3/4, XFS, Btrfs, F2FS
        matches!(st.f_type as u32, 0xEF53 | 0x5846_5342 | 0x9123_683E | 0xF2F5_2010)
    }

    pub fn wait(file: &File) -> io::Result<()> {
        let dev = file.metadata()?.dev();
        let v = VOLUMES.lock().get_or_insert_with(HashMap::new).entry(dev).or_default().clone();
        let (state, changed) = &*v;
        let mut s = state.lock();
        // A flush already running may have missed this file: wait for the next.
        let need = s.started + 1;
        while s.done < need {
            if s.running { changed.wait(&mut s); continue; }
            s.running = true;
            s.started += 1;
            let round = s.started;
            drop(s);
            let ok = unsafe { libc::syncfs(file.as_raw_fd()) } == 0;
            s = state.lock();
            s.running = false;
            s.done = round;
            if !ok { s.failed = round; }
            changed.notify_all();
        }
        let failed = s.failed >= need;
        drop(s);
        // Ask about this file alone, so the error reaches the right one.
        if failed { file.sync_all() } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    #[test]
    fn many_threads_share_the_barrier() {
        let d = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            for t in 0..16 {
                let p = d.path().join(t.to_string());
                s.spawn(move || for _ in 0..20 {
                    let mut f = std::fs::File::create(&p).unwrap();
                    f.write_all(b"data").unwrap();
                    super::file(&f).unwrap();
                });
            }
        });
    }
}
