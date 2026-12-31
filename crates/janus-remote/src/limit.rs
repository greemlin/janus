//! Bandwidth limits. A [`Bucket`] spaces out chunks so the average stays at the
//! chosen rate; every stream of a computer shares the same bucket.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// One direction. A rate of 0 means unlimited. Safe to change at any time.
#[derive(Default)]
pub struct Bucket {
    rate: AtomicU64,
    next: parking_lot::Mutex<Option<Instant>>,
}

impl Bucket {
    /// Set the limit in bytes per second.
    pub fn set(&self, bytes_per_sec: u64) {
        if self.rate.swap(bytes_per_sec, Ordering::Relaxed) != bytes_per_sec {
            *self.next.lock() = None;
        }
    }
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }
    /// Wait until `n` more bytes are allowed.
    pub async fn take(&self, n: u64) {
        loop {
            let rate = self.rate();
            if rate == 0 { return; }
            let wait = {
                let mut next = self.next.lock();
                let now = Instant::now();
                match *next {
                    Some(t) if t > now => t - now,
                    _ => {
                        *next = Some(now + Duration::from_secs_f64(n as f64 / rate as f64));
                        return;
                    }
                }
            };
            // Short naps, so a changed limit takes effect immediately.
            tokio::time::sleep(wait.min(Duration::from_millis(100))).await;
        }
    }
}

/// This computer's own limits.
#[derive(Default)]
pub struct Limits {
    pub up: Bucket,
    pub down: Bucket,
}
