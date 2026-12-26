//! Resilience utilities for Redis Pub/Sub and broadcast channels.
//!
//! Provides retry logic with exponential backoff for Redis operations,
//! backpressure tracking for broadcast channels, a lightweight circuit breaker,
//! and graceful degradation patterns when downstream services are unavailable.

use rand::Rng;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Tracks broadcast channel backpressure events (frames dropped due to full buffer).
#[derive(Debug, Default)]
pub struct BroadcastBackpressure {
    /// Number of frames dropped because sender would block (buffer full).
    dropped_frames: AtomicUsize,
    /// Total frames attempted to send.
    total_attempts: AtomicUsize,
}

impl BroadcastBackpressure {
    /// Record a frame send attempt. Callers MUST call this once per send
    /// before calling [`Self::record_dropped`] if the send fails.
    pub fn record_attempt(&self) {
        self.total_attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a dropped frame (broadcast buffer was full).
    ///
    /// This does NOT increment `total_attempts`: the corresponding
    /// [`Self::record_attempt`] call already accounted for the attempt.
    pub fn record_dropped(&self) {
        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Get the current drop rate as a percentage (0–10000 = 0–100.00%).
    ///
    /// Uses `max(total_attempts, dropped_frames)` defensively so a caller that
    /// only records drops still reports a bounded rate rather than 0%.
    pub fn drop_rate_x100(&self) -> u64 {
        let total = self.total_attempts.load(Ordering::Relaxed);
        let dropped = self.dropped_frames.load(Ordering::Relaxed);
        let denominator = total.max(dropped);
        if denominator == 0 {
            return 0;
        }
        (dropped as u64 * 10000) / (denominator as u64)
    }

    /// Reset all counters to zero.
    pub fn reset(&self) {
        self.dropped_frames.store(0, Ordering::Relaxed);
        self.total_attempts.store(0, Ordering::Relaxed);
    }
}

/// Hard upper bound on retry attempts to prevent unbounded loops or overflow.
const MAX_RETRY_ATTEMPTS: u32 = 32;

/// Retry configuration with exponential backoff for transient failures.
#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// Maximum number of attempts.
    pub max_retries: u32,
    /// Base delay between retries (doubles each attempt).
    pub base_delay_ms: u64,
    /// Maximum jitter to add (prevents thundering herd).
    pub max_jitter_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 100,
            max_jitter_ms: 50,
        }
    }
}

impl RetryConfig {
    /// Calculate the delay for a given attempt number (0-based).
    fn delay_for_attempt(&self, attempt: u32) -> Duration {
        // Cap exponential growth at 2^8 = 256x and saturate on multiplication.
        let shift = attempt.min(8);
        let base = self
            .base_delay_ms
            .saturating_mul(1u64 << shift);
        // Guard against empty ranges: `max_jitter_ms == 0` or `base == 0`
        // must never panic in `gen_range(0..0)`.
        let upper = self.max_jitter_ms.min(base).max(1);
        let jitter = rand::thread_rng().gen_range(0..upper);
        Duration::from_millis(base.saturating_add(jitter))
    }

    /// Execute an async closure with retry and exponential backoff.
    pub async fn execute_async<F, Fut, T>(&self, mut f: F) -> Result<T, String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, String>>,
    {
        let max_retries = self.max_retries.min(MAX_RETRY_ATTEMPTS);
        let mut last_err = None;
        for attempt in 0..=max_retries {
            match f().await {
                Ok(val) => return Ok(val),
                Err(err) => {
                    tracing::debug!(attempt, error = %err, "retryable operation failed");
                    last_err = Some(err);
                    if attempt < max_retries {
                        tokio::time::sleep(self.delay_for_attempt(attempt)).await;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "all retries exhausted".into()))
    }
}

/// Circuit breaker state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// Requests are allowed and failures are counted.
    Closed,
    /// Requests are rejected until the cooldown elapses.
    Open,
    /// A single probe request is allowed to test recovery.
    HalfOpen,
}

#[derive(Debug)]
struct CircuitInner {
    state: CircuitState,
    consecutive_failures: u32,
    opened_at: Option<Instant>,
    probe_in_flight: bool,
}

/// Lightweight, thread-safe circuit breaker with Closed / Open / HalfOpen states.
#[derive(Debug)]
pub struct CircuitBreaker {
    failure_threshold: u32,
    open_cooldown: Duration,
    inner: Mutex<CircuitInner>,
}

impl CircuitBreaker {
    /// Creates a circuit breaker that opens after `failure_threshold` consecutive
    /// failures and remains open for `open_cooldown` before allowing a half-open probe.
    pub fn new(failure_threshold: u32, open_cooldown: Duration) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            open_cooldown,
            inner: Mutex::new(CircuitInner {
                state: CircuitState::Closed,
                consecutive_failures: 0,
                opened_at: None,
                probe_in_flight: false,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CircuitInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns the current effective state, transitioning `Open -> HalfOpen`
    /// once the cooldown has elapsed.
    pub fn state(&self) -> CircuitState {
        let mut inner = self.lock();
        if let (CircuitState::Open, Some(opened_at)) = (inner.state, inner.opened_at) {
            if opened_at.elapsed() >= self.open_cooldown {
                inner.state = CircuitState::HalfOpen;
                inner.probe_in_flight = false;
            }
        }
        inner.state
    }

    /// Returns `true` if a request may proceed. In `HalfOpen` only a single
    /// probe request is admitted until it succeeds or fails.
    pub fn allow_request(&self) -> bool {
        let mut inner = self.lock();
        match inner.state {
            CircuitState::Closed => true,
            CircuitState::Open => {
                if inner
                    .opened_at
                    .map(|opened_at| opened_at.elapsed() >= self.open_cooldown)
                    .unwrap_or(true)
                {
                    inner.state = CircuitState::HalfOpen;
                    inner.probe_in_flight = true;
                    true
                } else {
                    false
                }
            }
            CircuitState::HalfOpen => {
                if inner.probe_in_flight {
                    false
                } else {
                    inner.probe_in_flight = true;
                    true
                }
            }
        }
    }

    /// Records a successful call; resets the breaker to `Closed`.
    pub fn record_success(&self) {
        let mut inner = self.lock();
        inner.state = CircuitState::Closed;
        inner.consecutive_failures = 0;
        inner.opened_at = None;
        inner.probe_in_flight = false;
    }

    /// Records a failed call; opens the breaker when the threshold is reached
    /// or immediately re-opens it from `HalfOpen`.
    pub fn record_failure(&self) {
        let mut inner = self.lock();
        match inner.state {
            CircuitState::Closed => {
                inner.consecutive_failures = inner.consecutive_failures.saturating_add(1);
                if inner.consecutive_failures >= self.failure_threshold {
                    inner.state = CircuitState::Open;
                    inner.opened_at = Some(Instant::now());
                    inner.probe_in_flight = false;
                }
            }
            CircuitState::HalfOpen => {
                inner.state = CircuitState::Open;
                inner.opened_at = Some(Instant::now());
                inner.probe_in_flight = false;
            }
            CircuitState::Open => {
                inner.opened_at = Some(Instant::now());
                inner.probe_in_flight = false;
            }
        }
    }

    /// Forces the breaker back to `Closed` and clears failure counters.
    pub fn reset(&self) {
        self.record_success();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_does_not_panic_with_zero_jitter_or_zero_base() {
        let zero_jitter = RetryConfig {
            max_retries: 2,
            base_delay_ms: 100,
            max_jitter_ms: 0,
        };
        assert_eq!(zero_jitter.delay_for_attempt(0), Duration::from_millis(100));
        assert_eq!(zero_jitter.delay_for_attempt(3), Duration::from_millis(800));

        let zero_base = RetryConfig {
            max_retries: 2,
            base_delay_ms: 0,
            max_jitter_ms: 0,
        };
        assert_eq!(zero_base.delay_for_attempt(0), Duration::from_millis(0));

        let both_zero = RetryConfig {
            max_retries: 0,
            base_delay_ms: 0,
            max_jitter_ms: 50,
        };
        assert_eq!(both_zero.delay_for_attempt(0), Duration::from_millis(0));

        // Extreme attempt numbers saturate instead of overflowing or panicking.
        let huge = RetryConfig {
            max_retries: 1,
            base_delay_ms: u64::MAX,
            max_jitter_ms: 10,
        };
        let delay = huge.delay_for_attempt(u32::MAX);
        assert_eq!(delay.as_millis(), u128::from(u64::MAX));
    }

    #[tokio::test]
    async fn retry_execute_async_handles_zero_delay_configs() {
        let cfg = RetryConfig {
            max_retries: 2,
            base_delay_ms: 0,
            max_jitter_ms: 0,
        };
        let result = cfg
            .execute_async(|| async { Ok::<_, String>("ok") })
            .await;
        assert_eq!(result.unwrap(), "ok");
    }

    #[test]
    fn broadcast_backpressure_does_not_double_count_attempts() {
        let bp = BroadcastBackpressure::default();
        for _ in 0..4 {
            bp.record_attempt();
        }
        bp.record_dropped();
        // 1 dropped out of 4 attempts = 25.00% = 2500 x100
        assert_eq!(bp.drop_rate_x100(), 2500);

        // A failed send recorded as attempt + dropped must count once.
        let single = BroadcastBackpressure::default();
        single.record_attempt();
        single.record_dropped();
        assert_eq!(single.drop_rate_x100(), 10_000);

        single.reset();
        assert_eq!(single.drop_rate_x100(), 0);

        let drops_only = BroadcastBackpressure::default();
        drops_only.record_dropped();
        assert_eq!(drops_only.drop_rate_x100(), 10_000);
    }

    #[test]
    fn circuit_breaker_opens_after_threshold_and_recovers_via_half_open() {
        let breaker = CircuitBreaker::new(3, Duration::from_millis(30));
        assert_eq!(breaker.state(), CircuitState::Closed);
        assert!(breaker.allow_request());

        breaker.record_failure();
        breaker.record_failure();
        assert_eq!(breaker.state(), CircuitState::Closed);
        assert!(breaker.allow_request());

        breaker.record_failure();
        assert_eq!(breaker.state(), CircuitState::Open);
        assert!(!breaker.allow_request());

        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(breaker.state(), CircuitState::HalfOpen);
        assert!(breaker.allow_request(), "first half-open probe is allowed");
        assert!(
            !breaker.allow_request(),
            "only one half-open probe is admitted at a time"
        );

        breaker.record_success();
        assert_eq!(breaker.state(), CircuitState::Closed);
        assert!(breaker.allow_request());
    }

    #[test]
    fn circuit_breaker_reopens_on_half_open_failure() {
        let breaker = CircuitBreaker::new(1, Duration::from_millis(20));
        breaker.record_failure();
        assert_eq!(breaker.state(), CircuitState::Open);

        std::thread::sleep(Duration::from_millis(30));
        assert!(breaker.allow_request());
        assert_eq!(breaker.state(), CircuitState::HalfOpen);

        breaker.record_failure();
        assert_eq!(breaker.state(), CircuitState::Open);
        assert!(!breaker.allow_request());

        breaker.reset();
        assert_eq!(breaker.state(), CircuitState::Closed);
    }
}
