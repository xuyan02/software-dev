use crate::{Error, Input, Result};
use std::time::{Duration, Instant};

/// The `/api/info` payload: what the sidecar's X server is showing, i.e. the geometry a
/// caller needs to reason about the screenshots it takes (`Input` events use the same
/// coordinates).
///
/// This is the wire contract, and it is also the name and field types the container-side
/// type uses (`src/bin/sidecar.rs`). It is **not** `crate::Screen`: that one is the local
/// spec a caller passes in and also carries the colour depth.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ScreenInfo {
    pub width: u16,
    pub height: u16,
    pub display: String,
}

/// Upper bound of a single `/health` attempt; `wait_ready` never lets one attempt outlast
/// the budget it was given.
const HEALTH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Floor of a single attempt, so a nearly expired budget still sends one request.
const MIN_HEALTH_ATTEMPT: Duration = Duration::from_millis(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub struct SidecarClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl SidecarClient {
    pub fn new(port: u16, token: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client");
        Self {
            http,
            base: format!("http://127.0.0.1:{port}"),
            token,
        }
    }

    /// Wait until the sidecar answers `/health`, for at most `timeout`.
    ///
    /// The caller's budget bounds each attempt as well as the whole loop: a request that
    /// hangs on a forwarded port cannot spend the client-wide timeout and then report
    /// `#timeout` as if the capsule had been given that long.
    pub async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt = remaining.min(HEALTH_ATTEMPT_TIMEOUT);
            let error = match self.health(attempt.max(MIN_HEALTH_ATTEMPT)).await {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::NotReady(format!(
                    "capsule did not answer /health within {timeout:?}: {error}"
                )));
            }
            tokio::time::sleep(RETRY_INTERVAL.min(remaining)).await;
        }
    }

    async fn health(&self, timeout: Duration) -> Result<()> {
        let response = self
            .http
            .get(format!("{}/health", self.base))
            .bearer_auth(&self.token)
            .timeout(timeout)
            .send()
            .await
            .map_err(|error| Error::Backend(error.to_string()))?;
        if !response.status().is_success() {
            return Err(Error::Backend(format!(
                "health returned {}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            )));
        }
        Ok(())
    }

    /// Geometry of the sidecar's display. `create()` reads it once so the
    /// coordinates a caller passes to [`SidecarClient::input`] can be related to
    /// the screenshots it receives; without a reader `/api/info` was a producer
    /// with no consumer.
    pub async fn info(&self) -> Result<ScreenInfo> {
        let response = self
            .http
            .get(format!("{}/api/info", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| Error::Backend(error.to_string()))?;
        if !response.status().is_success() {
            return Err(Error::Backend(format!(
                "info returned {}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            )));
        }
        response
            .json::<ScreenInfo>()
            .await
            .map_err(|error| Error::Backend(error.to_string()))
    }

    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        let response = self
            .http
            .get(format!("{}/api/screenshot", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| Error::Backend(error.to_string()))?;
        if !response.status().is_success() {
            return Err(Error::Backend(format!(
                "screenshot returned {}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            )));
        }
        // The sidecar reports how long the capture and the encode took; they
        // were emitted and never read, so a slow screenshot looked like a slow
        // caller. Logging them keeps a reader on the real path.
        //
        // The two timings are formatted with two decimals (`{capture_ms:.2}`), so
        // parsing them as integers always failed and the fields were logged as
        // `null` - the same "emitted and never read". Parse the format the sidecar
        // writes; `x-frame-bytes` stays an integer.
        let header_f64 = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<f64>().ok())
        };
        let header_u64 = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
        };
        tracing::debug!(
            capture_ms = header_f64("x-capture-ms"),
            encode_ms = header_f64("x-encode-ms"),
            frame_bytes = header_u64("x-frame-bytes"),
            "sidecar screenshot"
        );
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| Error::Backend(error.to_string()))
    }

    pub async fn input(&self, input: &Input) -> Result<()> {
        let response = self
            .http
            .post(format!("{}/api/input", self.base))
            .bearer_auth(&self.token)
            .json(input)
            .send()
            .await
            .map_err(|error| Error::Backend(error.to_string()))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            // A refused input (unsupported key or character) is the caller's
            // mistake, not a capsule failure: the sidecar rejects the whole
            // request before typing anything.
            if status == reqwest::StatusCode::BAD_REQUEST {
                return Err(Error::InvalidRequest(body));
            }
            return Err(Error::Backend(format!("input returned {status}: {body}")));
        }
        Ok(())
    }
}
