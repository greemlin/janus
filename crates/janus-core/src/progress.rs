//! Live progress reporting and run control (pause / resume / cancel).

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Shared, cheap-to-clone handle used to pause, resume or cancel a running sync.
#[derive(Clone, Default)]
pub struct RunControl {
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl RunControl {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }
    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
    /// Block while paused; returns false if cancelled.
    pub fn wait_if_paused(&self) -> bool {
        while self.is_paused() {
            if self.is_cancelled() {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        !self.is_cancelled()
    }
}

/// Thread-safe counters updated by the executor and read by the UI.
pub struct Progress {
    pub total_files: AtomicU64,
    pub total_bytes: AtomicU64,
    pub done_files: AtomicU64,
    pub done_bytes: AtomicU64,
    pub errors: AtomicU64,
    start: Instant,
    /// Rolling record of the file(s) currently being processed.
    current: Mutex<Vec<String>>,
    /// Smoothed live speed: (last sample time, bytes at that time, bytes/s).
    speed: Mutex<(Instant, u64, f64)>,
}

impl Progress {
    pub fn new(total_files: u64, total_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            total_files: AtomicU64::new(total_files),
            total_bytes: AtomicU64::new(total_bytes),
            done_files: AtomicU64::new(0),
            done_bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            start: Instant::now(),
            current: Mutex::new(Vec::new()),
            speed: Mutex::new((Instant::now(), 0, 0.0)),
        })
    }

    pub fn add_bytes(&self, n: u64) {
        self.done_bytes.fetch_add(n, Ordering::Relaxed);
    }
    pub fn inc_file(&self) {
        self.done_files.fetch_add(1, Ordering::Relaxed);
    }
    pub fn inc_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }
    /// Take back bytes of a failed file so totals stay truthful.
    pub fn sub_bytes(&self, n: u64) {
        self.done_bytes.fetch_sub(n, Ordering::Relaxed);
    }
    pub fn begin(&self, name: &str) {
        self.current.lock().push(name.to_string());
    }
    pub fn end(&self, name: &str) {
        let mut c = self.current.lock();
        if let Some(i) = c.iter().position(|n| n == name) {
            c.swap_remove(i);
        }
    }
    pub fn current(&self) -> Vec<String> {
        self.current.lock().clone()
    }

    /// Live bytes per second, smoothed over the last couple of seconds.
    pub fn throughput_bps(&self) -> f64 {
        let done = self.done_bytes.load(Ordering::Relaxed);
        let mut s = self.speed.lock();
        let dt = s.0.elapsed().as_secs_f64();
        if dt >= 0.25 {
            let now = done.saturating_sub(s.1) as f64 / dt;
            s.2 = if s.2 == 0.0 { now } else { s.2 * 0.7 + now * 0.3 };
            s.0 = Instant::now();
            s.1 = done;
        }
        s.2
    }

    /// Estimated seconds remaining based on the live speed.
    pub fn eta_secs(&self) -> Option<f64> {
        let bps = self.throughput_bps();
        if bps < 1.0 {
            return None;
        }
        let total = self.total_bytes.load(Ordering::Relaxed);
        let done = self.done_bytes.load(Ordering::Relaxed);
        if total <= done {
            return Some(0.0);
        }
        Some((total - done) as f64 / bps)
    }

    pub fn fraction(&self) -> f32 {
        let total = self.total_bytes.load(Ordering::Relaxed);
        if total == 0 {
            // fall back to file count for all-tiny-files runs
            let tf = self.total_files.load(Ordering::Relaxed).max(1);
            return self.done_files.load(Ordering::Relaxed) as f32 / tf as f32;
        }
        (self.done_bytes.load(Ordering::Relaxed) as f32 / total as f32).clamp(0.0, 1.0)
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_pause_cancel() {
        let c = RunControl::new();
        assert!(!c.is_paused());
        c.pause();
        assert!(c.is_paused());
        c.resume();
        assert!(!c.is_paused());
        c.cancel();
        assert!(c.is_cancelled());
    }

    #[test]
    fn progress_fraction_and_throughput() {
        let p = Progress::new(10, 1000);
        p.add_bytes(500);
        p.inc_file();
        assert!((p.fraction() - 0.5).abs() < 0.01);
        assert!(p.throughput_bps() >= 0.0);
    }
}
