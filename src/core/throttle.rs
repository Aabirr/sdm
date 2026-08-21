use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Throttle {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug)]
struct Inner {
    bytes_per_sec: u64,
    tokens: u64,
    last_refill: Instant,
}

impl Throttle {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                bytes_per_sec,
                tokens: bytes_per_sec,
                last_refill: Instant::now(),
            })),
        }
    }

    pub fn wait(&self, bytes: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.bytes_per_sec == 0 {
            return;
        }

        loop {
            inner.refill();
            if inner.tokens >= bytes {
                inner.tokens -= bytes;
                return;
            }
            let deficit = bytes - inner.tokens;
            let wait_time = Duration::from_secs_f64(deficit as f64 / inner.bytes_per_sec as f64);
            drop(inner);
            thread::sleep(wait_time);
            inner = self.inner.lock().unwrap();
        }
    }
}

impl Inner {
    fn refill(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill);
        let new_tokens = (elapsed.as_secs_f64() * self.bytes_per_sec as f64) as u64;
        if new_tokens > 0 {
            self.tokens = self.tokens.saturating_add(new_tokens).min(self.bytes_per_sec * 2);
            self.last_refill = now;
        }
    }
}
