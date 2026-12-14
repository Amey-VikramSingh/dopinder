//! HTTP plumbing shared by the cloud brains (Claude, OpenAI-compatible).
//!
//! Cloud APIs fail now and then in ways that pass on their own: rate limits
//! (very common on free tiers), overloaded servers, dropped connections.
//! [`send_with_retries`] waits and tries again for those, and gives up at
//! once on errors that won't change (bad key, bad request).

use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode, header::HeaderMap};
use tracing::warn;

/// Extra attempts after a retryable failure (so up to 3 tries in total).
/// Brains can lower it, e.g. to 0 when a fallback brain is standing by.
pub const DEFAULT_RETRIES: u32 = 2;
/// Never wait longer than this between tries, whatever the server says.
const MAX_WAIT: Duration = Duration::from_secs(30);

/// Why a request failed, kept raw so each brain can word its own message.
pub(crate) enum Failure {
    /// The server answered with an error status.
    Status { status: StatusCode, body: String },
    /// We never got an answer (no connection, timeout...).
    Network(reqwest::Error),
}

/// Send a request and return the response body, retrying errors that
/// usually pass, at most `max_retries` times. `build` makes a fresh request
/// for every attempt (a request can only be sent once). `label` names the
/// service in log messages.
pub(crate) async fn send_with_retries(
    label: &str,
    max_retries: u32,
    build: impl Fn() -> RequestBuilder,
) -> Result<String, Failure> {
    let mut attempt = 0;
    loop {
        let (failure, retryable, wait) = match build().send().await {
            Ok(response) => {
                let status = response.status();
                let wait = retry_after(response.headers());
                let body = response.text().await.map_err(Failure::Network)?;
                if status.is_success() {
                    return Ok(body);
                }
                (Failure::Status { status, body }, is_retryable(status), wait)
            }
            // Retry failed connections, but not timeouts: a request that
            // already ran for minutes would just run for minutes again.
            Err(err) => {
                let retryable = err.is_connect();
                (Failure::Network(err), retryable, None)
            }
        };

        if !retryable || attempt >= max_retries {
            return Err(failure);
        }
        attempt += 1;
        let delay = wait
            .unwrap_or(Duration::from_secs(1 << attempt))
            .min(MAX_WAIT);
        let reason = match &failure {
            Failure::Status { status, .. } => format!("HTTP {status}"),
            Failure::Network(err) => err.to_string(),
        };
        warn!(service = label, attempt, delay_secs = delay.as_secs(), %reason, "request failed; retrying");
        tokio::time::sleep(delay).await;
    }
}

/// Should this HTTP status be retried?
fn is_retryable(status: StatusCode) -> bool {
    // 408 timeout, 429 rate limit, 5xx server trouble (529 = overloaded).
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

/// The `retry-after` header, if the server said how long to wait.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds: u64 = headers
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

/// Placeholder texts from setup instructions (ours and others') that end up
/// saved as the key when an instruction is copied word for word.
pub fn is_placeholder_key(key: &str) -> bool {
    let key = key
        .trim()
        .trim_matches(|c| c == '"' || c == '<' || c == '>')
        .to_lowercase();
    [
        "your-key",
        "your_key",
        "paste-your-key-here",
        "your-api-key",
        "sk-ant-...",
    ]
    .contains(&key.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_errors_that_usually_pass() {
        assert!(is_retryable(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable(StatusCode::from_u16(529).unwrap()));
        assert!(is_retryable(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(!is_retryable(StatusCode::BAD_REQUEST));
        assert!(!is_retryable(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn reads_the_retry_after_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert("retry-after", "7".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(7)));
    }

    #[test]
    fn spots_placeholder_keys() {
        assert!(is_placeholder_key("your-key"));
        assert!(is_placeholder_key("PASTE-YOUR-KEY-HERE"));
        assert!(is_placeholder_key("<your-api-key>"));
        assert!(!is_placeholder_key("sk-ant-api03-abc"));
        assert!(!is_placeholder_key("gsk_abc123"));
    }
}
