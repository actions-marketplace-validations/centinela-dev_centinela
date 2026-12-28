//! npm registry metadata for newly added dependencies, matching `registryInfo` in `src/lib/enrich.mjs`.

use crate::client::encode_uri_component;
use centinela_core::time_util::parse_iso8601_ms;
use serde_json::Value;
use std::time::Duration;

pub const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryInfo {
    pub license: Option<String>,
    pub age_days: Option<i64>,
}

/// License and age of one published version; both stay `None` when the registry cannot answer.
pub async fn registry_info(
    http: &reqwest::Client,
    registry: &str,
    name: &str,
    version: &str,
    now_ms: i64,
) -> RegistryInfo {
    // Dependency names come from the contributor, so nothing in them may reshape the URL.
    let url = format!("{registry}/{}", encode_uri_component(name));
    let request = http.get(url).timeout(Duration::from_secs(10)).send();
    let Ok(response) = request.await else {
        return RegistryInfo::default();
    };
    if !response.status().is_success() {
        return RegistryInfo::default();
    }
    let Ok(doc) = response.json::<Value>().await else {
        return RegistryInfo::default();
    };
    let license = doc
        .get("versions")
        .and_then(|v| v.get(version))
        .and_then(|m| m.get("license"))
        .and_then(|l| l.as_str().or_else(|| l.get("type").and_then(Value::as_str)));
    let published = doc
        .get("time")
        .and_then(|t| t.get(version))
        .and_then(Value::as_str)
        .and_then(parse_iso8601_ms);
    RegistryInfo {
        license: license.map(ToOwned::to_owned),
        age_days: published.map(|at| (now_ms - at).div_euclid(DAY_MS)),
    }
}
