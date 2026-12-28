//! GitHub Actions OIDC identity token exchange.

use crate::GitHubError;
use crate::client::encode_uri_component;
use serde::Deserialize;
use std::time::Duration;

pub const DEFAULT_ANTHROPIC_AUDIENCE: &str = "https://api.anthropic.com";

#[derive(Debug, Clone, Default)]
pub struct OidcEnv {
    pub request_url: Option<String>,
    pub request_token: Option<String>,
}

impl OidcEnv {
    pub fn from_pairs(request_url: Option<&str>, request_token: Option<&str>) -> Self {
        Self {
            request_url: request_url.filter(|s| !s.is_empty()).map(ToOwned::to_owned),
            request_token: request_token.filter(|s| !s.is_empty()).map(ToOwned::to_owned),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.request_url.as_deref().is_some_and(|s| !s.is_empty())
            && self.request_token.as_deref().is_some_and(|s| !s.is_empty())
    }
}

#[derive(Debug, Deserialize)]
struct OidcTokenResponse {
    value: Option<String>,
}

/// Requests a short-lived GitHub Actions OIDC JWT scoped to `audience`.
pub async fn actions_identity_token(
    http: &reqwest::Client,
    env: &OidcEnv,
    audience: &str,
) -> Result<Option<String>, GitHubError> {
    let (Some(request_url), Some(request_token)) = (
        env.request_url.as_deref().filter(|s| !s.is_empty()),
        env.request_token.as_deref().filter(|s| !s.is_empty()),
    ) else {
        return Ok(None);
    };

    let sep = if request_url.contains('?') { '&' } else { '?' };
    let url = format!("{request_url}{sep}audience={}", encode_uri_component(audience));
    let response = http
        .get(&url)
        .header("authorization", format!("Bearer {request_token}"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| GitHubError::Transport(e.to_string()))?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(GitHubError::Oidc(format!(
            "centinela: OIDC token request failed with {status}"
        )));
    }

    let parsed: OidcTokenResponse = response
        .json()
        .await
        .map_err(|e| GitHubError::Oidc(format!("centinela: invalid OIDC token response: {e}")))?;
    Ok(parsed.value)
}
