//! JSON function parity bridge contract for cross-runtime verification against `src/lib/*`.

use crate::hash::{review_key, rules_version, sha256_hex};
use crate::language::detect_language;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
pub struct BridgeRequest {
    pub op: String,
    #[serde(default)]
    pub input: Value,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct BridgeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BridgeResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Sha256Input {
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesVersionInput {
    sources: Vec<String>,
    config: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewKeyInput {
    rules_version: String,
    kind: String,
    #[serde(default)]
    head_sha: String,
    title: Option<String>,
    body: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct DetectLanguageInput {
    texts: Vec<String>,
}

/// Dispatches pure `centinela-core` bridge operations. Returns `None` for ops owned by other crates.
pub fn dispatch_core(req: &BridgeRequest) -> Option<BridgeResponse> {
    match req.op.as_str() {
        "ping" => Some(BridgeResponse::ok(json!({
            "engine": "rust",
            "version": env!("CARGO_PKG_VERSION"),
        }))),
        "sha256" => {
            let input: Sha256Input = match serde_json::from_value(req.input.clone()) {
                Ok(v) => v,
                Err(e) => return Some(BridgeResponse::err(e.to_string())),
            };
            Some(BridgeResponse::ok(json!(sha256_hex(&input.value))))
        }
        "rules_version" => {
            let input: RulesVersionInput = match serde_json::from_value(req.input.clone()) {
                Ok(v) => v,
                Err(e) => return Some(BridgeResponse::err(e.to_string())),
            };
            let refs: Vec<&str> = input.sources.iter().map(String::as_str).collect();
            match rules_version(&refs, &input.config) {
                Ok(hash) => Some(BridgeResponse::ok(json!(hash))),
                Err(e) => Some(BridgeResponse::err(e.to_string())),
            }
        }
        "review_key" => {
            let input: ReviewKeyInput = match serde_json::from_value(req.input.clone()) {
                Ok(v) => v,
                Err(e) => return Some(BridgeResponse::err(e.to_string())),
            };
            match review_key(
                &input.rules_version,
                &input.kind,
                &input.head_sha,
                input.title.as_deref(),
                input.body.as_deref(),
                &input.labels,
            ) {
                Ok(key) => Some(BridgeResponse::ok(json!(key))),
                Err(e) => Some(BridgeResponse::err(e.to_string())),
            }
        }
        "detect_language" => {
            let input: DetectLanguageInput = match serde_json::from_value(req.input.clone()) {
                Ok(v) => v,
                Err(e) => return Some(BridgeResponse::err(e.to_string())),
            };
            let refs: Vec<&str> = input.texts.iter().map(String::as_str).collect();
            Some(BridgeResponse::ok(json!(detect_language(&refs))))
        }
        _ => None,
    }
}
