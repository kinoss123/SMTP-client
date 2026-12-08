use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// Token-Bucket Rate Limiter to prevent tripping Gmail SMTP sending limits (TV6).
pub struct TokenBucketRateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    state: Mutex<BucketState>,
}

struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucketRateLimiter {
    pub fn new(requests_per_minute: u32) -> Self {
        let rpm = requests_per_minute.max(1) as f64;
        Self {
            capacity: rpm.clamp(1.0, 10.0),
            refill_per_sec: rpm / 60.0,
            state: Mutex::new(BucketState {
                tokens: rpm.clamp(1.0, 10.0),
                last_refill: Instant::now(),
            }),
        }
    }

    /// Waits until at least 1 token is available, then consumes it.
    pub async fn acquire(&self) {
        loop {
            let wait_duration = {
                let mut st = self.state.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(st.last_refill).as_secs_f64();
                st.tokens = (st.tokens + elapsed * self.refill_per_sec).min(self.capacity);
                st.last_refill = now;

                if st.tokens >= 1.0 {
                    st.tokens -= 1.0;
                    None
                } else {
                    let needed = 1.0 - st.tokens;
                    let secs = needed / self.refill_per_sec;
                    Some(Duration::from_secs_f64(secs.max(0.05)))
                }
            };

            match wait_duration {
                None => return,
                Some(d) => tokio::time::sleep(d).await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn allows_burst_within_capacity() {
        let limiter = TokenBucketRateLimiter::new(60);
        limiter.acquire().await;
        limiter.acquire().await;
    }
}
