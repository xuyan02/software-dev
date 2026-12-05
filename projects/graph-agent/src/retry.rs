//! Transport-level retry policy shared by every [`ModelGateway`] implementation.
//!
//! Retrying is not part of any provider's wire format: it is what the runtime
//! requires of *every* gateway so that a rate limit, a 5xx, a dropped
//! connection or a body that fails to decode cannot end a run. It used to live
//! inside `OpenAiCompatibleModel::complete`, so a second gateway (a scripted
//! model, a decorator that logs or meters, another vendor) either copied the
//! classification or silently had no bound at all - and an unbounded 429 was a
//! run that never ended.
//!
//! The helpers here are the policy; the loop that decides which failure is
//! retryable stays in the provider, because only it knows whether the failure
//! it just saw is transient.
//!
//! [`ModelGateway`]: crate::ModelGateway

use std::time::Duration;

/// How many times a `429` is retried before it is reported as a failure.
///
/// A rate limit is not a terminal answer, but it is not unbounded work either:
/// thirty retries with exponential backoff cover minutes of waiting, and after
/// that a 429 is a permanent condition the provider is stating
/// (`insufficient_quota`, a limiter that is misconfigured) rather than a wait.
pub const MAX_RATE_LIMIT_RETRIES: u32 = 30;

/// Longest single wait a `429` may ask for.
///
/// `Retry-After` is the provider's number, and providers give it in units of
/// quota windows - `3600` is an ordinary answer. Thirty retries of that is
/// about thirty hours, which is "the run never ends" again, so the wait is
/// capped: a longer window is indistinguishable from `insufficient_quota`
/// arriving, and the retry budget above is what bounds the whole call.
pub const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(60);

/// Shortest wait between two rate-limited attempts.
///
/// `Retry-After: 0` is a legal answer, and sleeping zero turns the loop into a
/// busy retry against a provider that is refusing.
pub const MIN_RATE_LIMIT_DELAY: Duration = Duration::from_millis(250);

/// Exponential backoff for the `attempt`-th transient failure.
pub fn backoff(attempt: u32) -> Duration {
    let millis = 250u64.saturating_mul(1u64 << attempt.min(7)).min(60_000);
    Duration::from_millis(millis)
}

/// Sleep for the backoff of the `attempt`-th transient failure.
pub async fn sleep_backoff(attempt: u32) {
    tokio::time::sleep(backoff(attempt)).await;
}

/// The wait before retrying a `429`, from the provider's `Retry-After` when it
/// sent one and from the exponential backoff otherwise.
///
/// The result is clamped into [`MIN_RATE_LIMIT_DELAY`]..=[`MAX_RATE_LIMIT_DELAY`].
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
