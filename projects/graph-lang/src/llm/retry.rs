//! Transport-level retry policy shared by model gateways.
//!
//! Retrying is not part of any provider's wire format: every gateway needs
//! the same bounded behaviour for rate limits, transient failures and
//! undecodable responses. The provider decides which failure it saw; this
//! module decides how long to wait.

use std::time::Duration;

/// How many rate-limit responses (`429`) are retried before the call fails.
pub const MAX_RATE_LIMIT_RETRIES: u32 = 300;

/// Longest single wait a `429` may ask for.
pub const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(60);

/// Shortest wait between two rate-limited attempts.
pub const MIN_RATE_LIMIT_DELAY: Duration = Duration::from_millis(250);

/// Exponential backoff for the `attempt`-th transient failure.
pub fn backoff(attempt: u32) -> Duration {
    let millis = 250u64.saturating_mul(1u64 << attempt.min(7)).min(60_000);
    Duration::from_millis(millis)
}

pub async fn sleep_backoff(attempt: u32) {
    tokio::time::sleep(backoff(attempt)).await;
}

/// The wait before retrying a `429`, from `Retry-After` when present and the
/// exponential backoff otherwise, clamped to a useful range.
pub fn rate_limit_delay(attempt: u32, headers: &reqwest::header::HeaderMap) -> Duration {
    retry_after_delay(headers)
        .unwrap_or_else(|| backoff(attempt))
        .max(MIN_RATE_LIMIT_DELAY)
        .min(MAX_RATE_LIMIT_DELAY)
}

fn retry_after_delay(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(value).expect("a header"));
        headers
    }

    #[test]
    fn backoff_grows_and_is_bounded() {
        assert_eq!(backoff(0), Duration::from_millis(250));
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(20), Duration::from_secs(32));
    }

    #[test]
    fn retry_after_is_honoured_but_bounded() {
        assert_eq!(rate_limit_delay(0, &headers("2")), Duration::from_secs(2));
        assert_eq!(rate_limit_delay(0, &headers("3600")), MAX_RATE_LIMIT_DELAY);
        assert_eq!(rate_limit_delay(0, &headers("0")), MIN_RATE_LIMIT_DELAY);
    }

    #[test]
    fn a_missing_retry_after_falls_back_to_backoff() {
        assert_eq!(rate_limit_delay(0, &HeaderMap::new()), backoff(0));
    }
}
