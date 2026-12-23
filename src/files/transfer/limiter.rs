//! A speed limit shared by all transfers in one direction.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Limiter {
    /// Bytes per second; 0 = no limit.
    rate: AtomicU64,
    /// When the bytes let through so far are paid for.
    paid: Mutex<Option<Instant>>,
}

impl Limiter {
    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
        *self.paid.lock().unwrap() = None;
    }
    /// The largest piece to move at once, so that a low limit stays smooth.
    pub fn piece(&self, max: usize) -> usize {
        match self.rate.load(Ordering::Relaxed) {
            0 => max,
            r => ((r / 8) as usize).clamp(512, max.max(512)).min(max),
        }
    }
    pub async fn take(&self, bytes: usize) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || bytes == 0 {
            return;
        }
        let until = {
            let mut p = self.paid.lock().unwrap();
            let now = Instant::now();
            // No saving up while nothing was moving.
            let from = p.map_or(now, |t| t.max(now));
            let next = from + Duration::from_secs_f64(bytes as f64 / rate as f64);
            *p = Some(next);
            next
        };
        tokio::time::sleep_until(until.into()).await;
    }
}
