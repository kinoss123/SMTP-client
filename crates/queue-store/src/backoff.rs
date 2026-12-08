use std::time::Duration;

use rand::Rng;

/// Computes Exponential Backoff with uniform Jitter:
/// `T_delay(k) = min(T_max, T_base * 2^(k - 1)) + Uniform(0, J_max)`
pub fn compute_next_retry_delay(
    attempt_number: i64,
    base_secs: u64,
    max_secs: u64,
    max_jitter_secs: u64,
) -> Duration {
    let shift = attempt_number.saturating_sub(1).clamp(0, 16) as u32;
    let exp = base_secs.saturating_mul(1u64 << shift).min(max_secs);
    let jitter = if max_jitter_secs > 0 {
        rand::thread_rng().gen_range(0..=max_jitter_secs)
    } else {
        0
    };
    Duration::from_secs(exp.saturating_add(jitter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_grows_and_caps() {
        let d1 = compute_next_retry_delay(1, 10, 300, 0);
        let d2 = compute_next_retry_delay(2, 10, 300, 0);
        let d3 = compute_next_retry_delay(3, 10, 300, 0);
        let d10 = compute_next_retry_delay(10, 10, 300, 0);
        assert_eq!(d1, Duration::from_secs(10));
        assert_eq!(d2, Duration::from_secs(20));
        assert_eq!(d3, Duration::from_secs(40));
        assert_eq!(d10, Duration::from_secs(300));
    }

    #[test]
    fn jitter_stays_within_bounds() {
        for _ in 0..20 {
            let d = compute_next_retry_delay(1, 10, 300, 5);
            assert!(d.as_secs() >= 10 && d.as_secs() <= 15);
        }
    }
}
