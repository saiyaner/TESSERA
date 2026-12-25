//! Resilience utilities for Redis Pub/Sub and broadcast channels.
//!
//! Provides retry logic with exponential backoff for Redis operations,
//! backpressure tracking for broadcast channels, and graceful degradation
//! patterns when downstream services are unavailable.

use rand::Rng;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Tracks broadcast channel backpressure events (frames dropped due to full buffer).
#[derive(Debug, Default)]
pub struct BroadcastBackpressure {
    /// Number of frames dropped because sender would block (buffer full).
    dropped_frames: AtomicUsize,
    /// Total frames attempted to send.
    total_attempts: AtomicUsize,
}

impl BroadcastBackpressure {
    /// Record a successful frame send attempt.
    pub fn record_attempt(&self) {
        self.total_attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a dropped frame (broadcast buffer was full).
    pub fn record_dropped(&self) {
        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        self.total_attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// Get the current drop rate as a percentage (0–10000 = 0–100.00%).
    pub fn drop_rate_x100(&self) -> u64 {
        let total = self.total_attempts.load(Ordering::Relaxed);
        if total == 0 {
            return 0;
        }
        let dropped = self.dropped_frames.load(Ordering::Relaxed);
        (dropped as u64 * 10000) / (total as u64)
    }

    /// Reset all counters to zero.
    pub fn reset(&self) {
        self.dropped_frames.store(0, Ordering::Relaxed);
        self.total_attempts.store(0, Ordering::Relaxed);
    }
}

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
    fn delay_for_attempt(&self, attempt: u32) -> std::time::Duration {
        let base = self.base_delay_ms * (1u64 << attempt.min(8)); // Cap at 2^8 = 256x
        let jitter = rand::thread_rng().gen_range(0..self.max_jitter_ms.min(base));
        std::time::Duration::from_millis(base.saturating_add(jitter))
    }

    /// Execute an async closure with retry and exponential backoff.
    pub async fn execute_async<F, Fut, T>(&self, mut f: F) -> Result<T, String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, String>>,
    {
        let mut last_err = None;
        for attempt in 0..=self.max_retries {
            match f().await {
                Ok(val) => return Ok(val),
                Err(err) => {
                    tracing::debug!(attempt, error = %err, "retryable operation failed");
                    last_err = Some(err);
                    if attempt < self.max_retries {
                        tokio::time::sleep(self.delay_for_attempt(attempt)).await;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "all retries exhausted".into()))
    }
}
