//! Centinela Cloud run-event reporter authenticated by GitHub Actions OIDC.

use crate::GitHubError;
use crate::oidc::{OidcEnv, actions_identity_token};
use regex::Regex;
use reqwest::redirect::Policy;
use serde_json::Value;
use std::future::Future;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const ATTEMPTS: usize = 3;
const RETRY_MS: u64 = 2_000;
const MAX_RETRY_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTarget {
    pub endpoint: Url,
    pub audience: String,
}

/// Validates a Centinela Cloud base URL and resolves its ingest endpoint and OIDC audience.
pub fn cloud_target(base_url: &str) -> Result<CloudTarget, GitHubError> {
    let url = Url::parse(base_url).map_err(|_| {
        GitHubError::Cloud("Centinela Cloud needs an https URL".to_owned())
    })?;
    let host = url.host_str().unwrap_or("");
    let local = url.scheme() == "http" && matches!(host, "localhost" | "127.0.0.1");
    if url.scheme() != "https" && !local {
        return Err(GitHubError::Cloud(
            "Centinela Cloud needs an https URL".to_owned(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(GitHubError::Cloud(
            "Centinela Cloud URL must not carry credentials".to_owned(),
        ));
    }

    let mut base_href = url.as_str().to_owned();
    if !base_href.ends_with('/') {
        base_href.push('/');
    }
    let normalized = Url::parse(&base_href)
        .map_err(|_| GitHubError::Cloud("Centinela Cloud needs an https URL".to_owned()))?;
    let endpoint = normalized
        .join("v1/events")
        .map_err(|_| GitHubError::Cloud("Centinela Cloud needs an https URL".to_owned()))?;
    let audience = url.origin().ascii_serialization();
    Ok(CloudTarget { endpoint, audience })
}

fn is_temporary_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 502 | 503 | 504)
}

fn safe_reason_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z-]{1,40}$").expect("valid reason regex"))
}

/// Parses a `Retry-After` header in integer/float seconds or HTTP-date form into milliseconds.
pub fn asked_ms(value: Option<&str>, now_ms: i64) -> u64 {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if let Ok(seconds) = raw.parse::<f64>()
        && seconds.is_finite()
    {
        let ms = (seconds * 1_000.0).round();
        return if ms > 0.0 { ms as u64 } else { 0 };
    }
    if let Ok(parsed) = httpdate::parse_http_date(raw)
        && let Ok(dur) = parsed.duration_since(UNIX_EPOCH)
    {
        let target_ms = dur.as_millis() as i64;
        let delta = target_ms - now_ms;
        return if delta > 0 { delta as u64 } else { 0 };
    }
    0
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct DeliveryFailure {
    error: GitHubError,
    retry_ms: Option<u64>,
}

async fn deliver(
    http: &reqwest::Client,
    endpoint: &Url,
    token: &str,
    body: &str,
    now_ms: i64,
) -> Option<DeliveryFailure> {
    let response = match http
        .post(endpoint.clone())
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.to_owned())
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return Some(DeliveryFailure {
                error: GitHubError::Transport(err.to_string()),
                retry_ms: Some(RETRY_MS),
            });
        }
    };

    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return None;
    }

    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let err_code = response
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_default();
    let reason = if safe_reason_re().is_match(&err_code) {
        format!(" ({err_code})")
    } else {
        String::new()
    };

    let retry_ms = if is_temporary_status(status) {
        let asked = asked_ms(retry_after.as_deref(), now_ms);
        Some(if asked > 0 { asked } else { RETRY_MS })
    } else {
        None
    };

    Some(DeliveryFailure {
        error: GitHubError::Cloud(format!("Centinela Cloud answered {status}{reason}")),
        retry_ms,
    })
}

/// Stateful run-event reporter for `CENTINELA_CLOUD_URL`.
pub struct CloudReporter {
    base_url: String,
    oidc: OidcEnv,
    http: reqwest::Client,
    down: AtomicBool,
}

impl CloudReporter {
    /// Creates a reporter when `base_url` is non-empty after trimming, otherwise `None`.
    pub fn from_env(base_url: Option<&str>, oidc: OidcEnv) -> Option<Self> {
        let trimmed = base_url?.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Redirects are disabled so the OIDC bearer token is never forwarded to another host.
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .build()
            .expect("cloud reqwest client");
        Some(Self {
            base_url: trimmed.to_owned(),
            oidc,
            http,
            down: AtomicBool::new(false),
        })
    }

    pub async fn report(&self, event: &Value) -> Result<(), GitHubError> {
        self.report_with(event, current_epoch_ms, |ms| async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        })
        .await
    }

    pub async fn report_with<N, W, Fut>(
        &self,
        event: &Value,
        now: N,
        mut wait: W,
    ) -> Result<(), GitHubError>
    where
        N: Fn() -> i64,
        W: FnMut(u64) -> Fut,
        Fut: Future<Output = ()>,
    {
        let target = cloud_target(&self.base_url)?;
        let token = actions_identity_token(&self.http, &self.oidc, &target.audience)
            .await?
            .ok_or_else(|| {
                GitHubError::Cloud(
                    "Centinela Cloud needs the id-token: write permission".to_owned(),
                )
            })?;
        let body = serde_json::to_string(event)
            .map_err(|e| GitHubError::Cloud(format!("failed to serialize run event: {e}")))?;

        let mut left = if self.down.load(Ordering::Relaxed) {
            0
        } else {
            ATTEMPTS - 1
        };

        loop {
            let failure = deliver(&self.http, &target.endpoint, &token, &body, now()).await;
            let is_temp = failure.as_ref().is_some_and(|f| f.retry_ms.is_some());
            self.down.store(is_temp, Ordering::Relaxed);
            let Some(failure) = failure else {
                return Ok(());
            };
            let retry_ms = failure.retry_ms.unwrap_or(0);
            if !is_temp || left == 0 || retry_ms > MAX_RETRY_MS {
                return Err(failure.error);
            }
            left -= 1;
            wait(retry_ms).await;
        }
    }
}

/// Runs every configured reporter against `event` so one failure never skips the others.
pub async fn run_reporters<F, Fut>(
    reporters: Vec<F>,
    event: &Value,
) -> Result<(), String>
where
    F: FnOnce(Value) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut first_err: Option<String> = None;
    for reporter in reporters {
        if let Err(err) = reporter(event.clone()).await
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}
