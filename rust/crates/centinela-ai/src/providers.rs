//! Zero-SDK HTTP LLM adapters (`anthropic`, `anthropic-wif`, `openai`, `gemini`)
//! with header-only auth, real Anthropic SSE streaming, explicit timeouts, and provider-safe schemas.

use centinela_core::config::{RETIRED_AI_PROVIDER, retired_provider_message};
use centinela_github::client::encode_uri_component;
use centinela_github::oidc::{DEFAULT_ANTHROPIC_AUDIENCE, OidcEnv, actions_identity_token};
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;
use thiserror::Error;

pub const ANTHROPIC_API: &str = "https://api.anthropic.com/v1";
pub const OPENAI_API: &str = "https://api.openai.com/v1";
pub const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const REQUEST_TIMEOUT_SECS: u64 = 8 * 60;
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// What OpenAI recommends reserving for a reasoning model, whose reasoning counts as output.
const REASONING_MIN_OUTPUT_TOKENS: usize = 25_000;
/// About what a model writes within `REQUEST_TIMEOUT_SECS`, since answers are not streamed.
const REASONING_MAX_OUTPUT_TOKENS: usize = 32_000;
/// Synthetic id prefix for Gemini tool calls that arrive without one.
const GEMINI_CALL_PREFIX: &str = "gemini-call-";
/// Content block holding a Responses turn's raw output items, replayed verbatim on the next call.
const OPENAI_ITEMS: &str = "openai_items";

pub use centinela_core::config::AI_PROVIDERS;

#[derive(Debug, Error)]
pub enum AiError {
    #[error("centinela: no AI provider credentials configured")]
    NotConfigured,
    #[error("centinela: {0}")]
    UnsupportedProvider(String),
    #[error("{0}")]
    Api(String),
    #[error("centinela: transport error: {0}")]
    Transport(String),
    #[error("centinela: decode error: {0}")]
    Decode(String),
    #[error("centinela: Anthropic stream error: {0}")]
    Stream(String),
    /// The provider gave up on a call it still reports usage for.
    #[error("{message}")]
    Failed { message: String, usage: TokenUsage },
}

impl AiError {
    /// What the failed call cost, when the provider said so.
    pub fn usage(&self) -> Option<&TokenUsage> {
        match self {
            Self::Failed { usage, .. } => Some(usage),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    AnthropicWif,
    Anthropic,
    OpenAi,
    Gemini,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AnthropicWif => "anthropic-wif",
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "anthropic-wif" => Some(Self::AnthropicWif),
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::OpenAi),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProviderCapabilities {
    pub max_input_tokens: usize,
    pub max_output_tokens: Option<usize>,
    pub supports_caching: bool,
    pub supports_effort: bool,
    pub supports_tools: bool,
    pub cache_read_multiplier: f64,
    pub default_model: &'static str,
    pub default_fast_model: &'static str,
}

pub fn provider_capabilities(provider: ProviderKind) -> ProviderCapabilities {
    match provider {
        ProviderKind::AnthropicWif | ProviderKind::Anthropic => ProviderCapabilities {
            max_input_tokens: 180_000,
            max_output_tokens: None,
            supports_caching: true,
            supports_effort: true,
            supports_tools: true,
            cache_read_multiplier: 0.1,
            default_model: "claude-opus-5-5",
            default_fast_model: "claude-sonnet-5-5",
        },
        ProviderKind::OpenAi => ProviderCapabilities {
            max_input_tokens: 120_000,
            max_output_tokens: Some(16_384),
            supports_caching: false,
            supports_effort: false,
            supports_tools: true,
            cache_read_multiplier: 0.5,
            default_model: "gpt-6.2-sol",
            default_fast_model: "gpt-6-luna",
        },
        ProviderKind::Gemini => ProviderCapabilities {
            max_input_tokens: 180_000,
            max_output_tokens: Some(65_536),
            supports_caching: false,
            supports_effort: false,
            supports_tools: true,
            cache_read_multiplier: 0.25,
            default_model: "gemini-3.8-flash",
            default_fast_model: "gemini-3.5-flash-lite",
        },
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProviderEnv {
    pub centinela_ai_provider: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub anthropic_base_url: Option<String>,
    pub anthropic_federation_rule_id: Option<String>,
    pub anthropic_organization_id: Option<String>,
    pub anthropic_service_account_id: Option<String>,
    pub anthropic_workspace_id: Option<String>,
    pub anthropic_identity_token: Option<String>,
    pub anthropic_identity_token_file: Option<String>,
    pub actions_id_token_request_url: Option<String>,
    pub actions_id_token_request_token: Option<String>,
    pub openai_api_key: Option<String>,
    pub openai_base_url: Option<String>,
    pub gemini_api_key: Option<String>,
    pub gemini_base_url: Option<String>,
    pub github_models_token: Option<String>,
}

impl ProviderEnv {
    pub fn from_map(map: &HashMap<String, String>) -> Self {
        let get = |k: &str| map.get(k).filter(|v| !v.is_empty()).cloned();
        Self {
            centinela_ai_provider: get("CENTINELA_AI_PROVIDER"),
            anthropic_api_key: get("ANTHROPIC_API_KEY"),
            anthropic_base_url: get("ANTHROPIC_BASE_URL"),
            anthropic_federation_rule_id: get("ANTHROPIC_FEDERATION_RULE_ID"),
            anthropic_organization_id: get("ANTHROPIC_ORGANIZATION_ID"),
            anthropic_service_account_id: get("ANTHROPIC_SERVICE_ACCOUNT_ID"),
            anthropic_workspace_id: get("ANTHROPIC_WORKSPACE_ID"),
            anthropic_identity_token: get("ANTHROPIC_IDENTITY_TOKEN"),
            anthropic_identity_token_file: get("ANTHROPIC_IDENTITY_TOKEN_FILE"),
            actions_id_token_request_url: get("ACTIONS_ID_TOKEN_REQUEST_URL"),
            actions_id_token_request_token: get("ACTIONS_ID_TOKEN_REQUEST_TOKEN"),
            openai_api_key: get("OPENAI_API_KEY"),
            openai_base_url: get("OPENAI_BASE_URL"),
            gemini_api_key: get("GEMINI_API_KEY"),
            gemini_base_url: get("GEMINI_BASE_URL"),
            github_models_token: get("GITHUB_MODELS_TOKEN"),
        }
    }

    pub fn from_process_env() -> Self {
        // `vars()` panics when any variable is not valid Unicode, even an unused one.
        let map: HashMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        Self::from_map(&map)
    }

    fn has_wif(&self) -> bool {
        self.anthropic_federation_rule_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
            && self
                .anthropic_organization_id
                .as_deref()
                .is_some_and(|s| !s.is_empty())
            && (self
                .actions_id_token_request_url
                .as_deref()
                .is_some_and(|s| !s.is_empty())
                || self
                    .anthropic_identity_token
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
                || self
                    .anthropic_identity_token_file
                    .as_deref()
                    .is_some_and(|s| !s.is_empty()))
    }
}

/// Returns the raw `CENTINELA_AI_PROVIDER` value when set to an unknown provider, else `None`.
pub fn invalid_provider_setting(env: &ProviderEnv) -> Option<String> {
    let raw = env.centinela_ai_provider.as_deref()?;
    let norm = raw.trim().to_ascii_lowercase();
    if !norm.is_empty() && !AI_PROVIDERS.contains(&norm.as_str()) {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Resolves the active AI provider from config pin, env override, and available credentials.
pub fn resolve_provider(env: &ProviderEnv, config_provider: Option<&str>) -> Option<ProviderKind> {
    let pinned = config_provider
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto");
    let env_prov = env
        .centinela_ai_provider
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let configured = pinned.map(ToOwned::to_owned).or(env_prov);

    let has_wif = env.has_wif();
    if let Some(ref choice) = configured
        && choice != "auto"
    {
        return match choice.as_str() {
            "anthropic" => {
                if has_wif {
                    Some(ProviderKind::AnthropicWif)
                } else if env.anthropic_api_key.as_deref().is_some_and(|s| !s.is_empty()) {
                    Some(ProviderKind::Anthropic)
                } else {
                    None
                }
            }
            "openai" => env
                .openai_api_key
                .as_deref()
                .is_some_and(|s| !s.is_empty())
                .then_some(ProviderKind::OpenAi),
            "gemini" => env
                .gemini_api_key
                .as_deref()
                .is_some_and(|s| !s.is_empty())
                .then_some(ProviderKind::Gemini),
            _ => None,
        };
    }

    if has_wif {
        return Some(ProviderKind::AnthropicWif);
    }
    if env.anthropic_api_key.as_deref().is_some_and(|s| !s.is_empty()) {
        return Some(ProviderKind::Anthropic);
    }
    if env.gemini_api_key.as_deref().is_some_and(|s| !s.is_empty()) {
        return Some(ProviderKind::Gemini);
    }
    if env.openai_api_key.as_deref().is_some_and(|s| !s.is_empty()) {
        return Some(ProviderKind::OpenAi);
    }
    None
}

/// Why the settings cannot work when they still rely on the retired `github-models` provider.
pub fn retired_provider_setting(
    env: &ProviderEnv,
    config_provider: Option<&str>,
) -> Option<String> {
    let pinned = config_provider
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto");
    if let Some(pin) = pinned {
        return (pin == RETIRED_AI_PROVIDER)
            .then(|| retired_provider_message("ai.provider \"github-models\""));
    }
    let from_env = env.centinela_ai_provider.as_deref().unwrap_or("").trim();
    if from_env.eq_ignore_ascii_case(RETIRED_AI_PROVIDER) {
        return Some(retired_provider_message("CENTINELA_AI_PROVIDER \"github-models\""));
    }
    let auto = from_env.is_empty() || from_env.eq_ignore_ascii_case("auto");
    let has_token = env.github_models_token.as_deref().is_some_and(|s| !s.is_empty());
    (auto && has_token && resolve_provider(env, None).is_none())
        .then(|| retired_provider_message("GITHUB_MODELS_TOKEN as the only AI credential"))
}

pub fn ai_configured(env: &ProviderEnv, config_provider: Option<&str>) -> bool {
    resolve_provider(env, config_provider).is_some()
}

fn fast_tier_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)sonnet|haiku|mini|flash|nano|lite|luna").expect("fast tier re"))
}

/// GPT-5.6 and later reason, take every `ai.effort` value and bill cache writes on their own.
pub fn is_gpt_5_6_or_later(model: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)gpt-(\d+)(?:\.(\d+))?").expect("gpt version re"));
    re.captures(model).is_some_and(|caps| {
        let part = |i| caps.get(i).and_then(|m| m.as_str().parse::<u32>().ok()).unwrap_or(0);
        (part(1), part(2)) >= (5, 6)
    })
}

/// The output limit a call that asks for `requested` tokens is sent with.
pub fn output_token_limit(
    provider: ProviderKind,
    model: &str,
    responses_api: bool,
    requested: usize,
) -> usize {
    if responses_api && is_gpt_5_6_or_later(model) {
        return requested.clamp(REASONING_MIN_OUTPUT_TOKENS, REASONING_MAX_OUTPUT_TOKENS);
    }
    provider_capabilities(provider)
        .max_output_tokens
        .map_or(requested, |cap| requested.min(cap))
}

/// OpenAI itself, regional hosts included; compatible servers may only offer chat completions.
fn is_openai_url(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|url| {
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h == "api.openai.com" || h.ends_with(".api.openai.com"))
    })
}

/// No redirects: neither credentials nor the diff may reach another host.
fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

fn matches_provider_model(name: &str, provider: ProviderKind) -> bool {
    let lower = name.to_ascii_lowercase();
    match provider {
        ProviderKind::Anthropic | ProviderKind::AnthropicWif => lower.starts_with("claude-"),
        ProviderKind::Gemini => lower.starts_with("gemini-"),
        ProviderKind::OpenAi => !lower.starts_with("claude-") && !lower.starts_with("gemini-"),
    }
}

/// Resolves a model name for the active provider, remapping foreign prefixes while preserving tier.
pub fn resolve_model_for_provider(
    requested: Option<&str>,
    provider: Option<ProviderKind>,
    tier: Option<&str>,
) -> String {
    let caps = provider_capabilities(provider.unwrap_or(ProviderKind::Anthropic));
    let name = requested.unwrap_or("").trim();
    let inferred_tier = tier.unwrap_or_else(|| {
        if fast_tier_re().is_match(name) {
            "fast"
        } else {
            "deep"
        }
    });
    let fallback = if inferred_tier == "fast" {
        caps.default_fast_model
    } else {
        caps.default_model
    };
    if name.is_empty() {
        return fallback.to_owned();
    }
    let Some(prov) = provider else {
        return name.to_owned();
    };
    if matches_provider_model(name, prov) {
        name.to_owned()
    } else {
        fallback.to_owned()
    }
}

const GEMINI_SCHEMA_KEYS: &[&str] = &[
    "type",
    "format",
    "description",
    "nullable",
    "enum",
    "items",
    "properties",
    "required",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
];

/// Sanitizes a JSON Schema to Gemini's OpenAPI Schema subset, rewriting nullable unions.
pub fn sanitize_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                if !GEMINI_SCHEMA_KEYS.contains(&key.as_str()) {
                    continue;
                }
                if key == "type"
                    && let Some(arr) = value.as_array()
                {
                    let has_null = arr.iter().any(|t| t.as_str() == Some("null"));
                    let first_non_null = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|t| *t != "null")
                        .unwrap_or("string");
                    out.insert("type".to_owned(), Value::String(first_non_null.to_owned()));
                    if has_null {
                        out.insert("nullable".to_owned(), Value::Bool(true));
                    }
                    continue;
                }
                if key == "properties"
                    && let Some(props) = value.as_object()
                {
                    let mut cleaned = Map::new();
                    for (pk, pv) in props {
                        cleaned.insert(pk.clone(), sanitize_gemini_schema(pv));
                    }
                    out.insert("properties".to_owned(), Value::Object(cleaned));
                    continue;
                }
                out.insert(key.clone(), sanitize_gemini_schema(value));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Ensures OpenAI strict `json_schema` compatibility (`additionalProperties: false`, complete `required`).
pub fn sanitize_openai_strict_schema(schema: &Value) -> Value {
    match schema {
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_openai_strict_schema).collect()),
        Value::Object(map) => {
            let mut out = map.clone();
            if out.get("type").and_then(Value::as_str) == Some("object")
                && let Some(props) = out.get("properties").and_then(Value::as_object).cloned()
            {
                let req_set: HashSet<String> = out
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut new_props = Map::new();
                let mut all_keys = Vec::with_capacity(props.len());
                for (k, v) in props {
                    all_keys.push(Value::String(k.clone()));
                    let mut child = sanitize_openai_strict_schema(&v);
                    if !req_set.contains(&k)
                        && let Some(obj) = child.as_object_mut()
                        && let Some(t) = obj.get("type").and_then(Value::as_str).map(ToOwned::to_owned)
                    {
                        obj.insert("type".to_owned(), json!([t, "null"]));
                    }
                    new_props.insert(k, child);
                }
                out.insert("properties".to_owned(), Value::Object(new_props));
                out.insert("required".to_owned(), Value::Array(all_keys));
                out.insert("additionalProperties".to_owned(), Value::Bool(false));
            } else if let Some(items) = out.get("items").cloned() {
                out.insert("items".to_owned(), sanitize_openai_strict_schema(&items));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelResponse {
    pub model: String,
    pub stop_reason: String,
    pub content: Vec<Value>,
    pub usage: TokenUsage,
}

impl ModelResponse {
    pub fn first_text(&self) -> Option<&str> {
        self.content
            .iter()
            .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|b| b.get("text").and_then(Value::as_str))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModelRequest {
    pub model: String,
    pub max_tokens: usize,
    pub system: Option<Value>,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub output_schema: Option<Value>,
    pub effort: Option<String>,
    pub betas: Vec<String>,
    pub fallbacks: Option<String>,
}

fn flatten_text(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = val.as_array() {
        return arr
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    String::new()
}

struct SseAccumulator {
    model: String,
    stop_reason: String,
    usage: TokenUsage,
    blocks: BTreeMap<usize, Value>,
    partial_json: HashMap<usize, String>,
}

impl SseAccumulator {
    fn new() -> Self {
        Self {
            model: String::new(),
            stop_reason: "end_turn".to_owned(),
            usage: TokenUsage::default(),
            blocks: BTreeMap::new(),
            partial_json: HashMap::new(),
        }
    }

    fn handle_event(&mut self, raw: &str) -> Result<(), AiError> {
        let data_lines: Vec<&str> = raw
            .lines()
            .filter_map(|line| {
                let stripped = line.strip_prefix("data:")?;
                Some(stripped.trim_start())
            })
            .collect();
        if data_lines.is_empty() {
            return Ok(());
        }
        let payload = data_lines.join("\n");
        if payload == "[DONE]" {
            return Ok(());
        }
        let Ok(evt) = serde_json::from_str::<Value>(&payload) else {
            return Ok(());
        };
        let event_type = evt.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "error" => {
                let msg = evt
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or(&payload);
                return Err(AiError::Stream(msg.to_owned()));
            }
            "message_start" => {
                if let Some(msg) = evt.get("message") {
                    if let Some(m) = msg.get("model").and_then(Value::as_str) {
                        self.model = m.to_owned();
                    }
                    if let Some(u) = msg.get("usage") {
                        if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
                            self.usage.input_tokens = v;
                        }
                        if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
                            self.usage.output_tokens = v;
                        }
                        if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
                            self.usage.cache_read_input_tokens = v;
                        }
                        if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64)
                        {
                            self.usage.cache_creation_input_tokens = v;
                        }
                    }
                }
            }
            "content_block_start" => {
                if let (Some(idx), Some(block)) = (
                    evt.get("index").and_then(Value::as_u64).map(|n| n as usize),
                    evt.get("content_block").cloned(),
                ) {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        self.partial_json.insert(idx, String::new());
                    }
                    self.blocks.insert(idx, block);
                }
            }
            "content_block_delta" => {
                let Some(idx) = evt.get("index").and_then(Value::as_u64).map(|n| n as usize) else {
                    return Ok(());
                };
                let Some(delta) = evt.get("delta") else {
                    return Ok(());
                };
                let dtype = delta.get("type").and_then(Value::as_str).unwrap_or("");
                if dtype == "text_delta"
                    && let Some(text) = delta.get("text").and_then(Value::as_str)
                    && let Some(block) = self.blocks.get_mut(&idx)
                    && let Some(obj) = block.as_object_mut()
                {
                    let prev = obj
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    obj.insert("text".to_owned(), Value::String(format!("{prev}{text}")));
                } else if dtype == "input_json_delta"
                    && let Some(part) = delta.get("partial_json").and_then(Value::as_str)
                {
                    self.partial_json.entry(idx).or_default().push_str(part);
                }
            }
            "message_delta" => {
                if let Some(sr) = evt.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop_reason = sr.to_owned();
                }
                if let Some(out) = evt.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    self.usage.output_tokens = out;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> ModelResponse {
        let mut content = Vec::with_capacity(self.blocks.len());
        for (idx, mut block) in self.blocks {
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                let input = self
                    .partial_json
                    .get(&idx)
                    .filter(|s| !s.is_empty())
                    .map(|raw| serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({})))
                    .or_else(|| block.get("input").cloned())
                    .unwrap_or_else(|| json!({}));
                block = json!({
                    "type": "tool_use",
                    "id": block.get("id").cloned().unwrap_or(Value::Null),
                    "name": block.get("name").cloned().unwrap_or(Value::Null),
                    "input": input,
                });
            }
            content.push(block);
        }
        ModelResponse {
            model: self.model,
            stop_reason: self.stop_reason,
            content,
            usage: self.usage,
        }
    }
}

/// Parses an Anthropic SSE byte buffer into a reconstructed `ModelResponse`.
pub fn parse_anthropic_sse_str(raw: &str) -> Result<ModelResponse, AiError> {
    let mut acc = SseAccumulator::new();
    let normalized = raw.replace("\r\n", "\n");
    for part in normalized.split("\n\n") {
        if !part.trim().is_empty() {
            acc.handle_event(part)?;
        }
    }
    Ok(acc.finish())
}

async fn parse_anthropic_sse_response(resp: reqwest::Response) -> Result<ModelResponse, AiError> {
    let is_json = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("application/json"));
    if is_json {
        let data: Value = resp
            .json()
            .await
            .map_err(|e| AiError::Decode(e.to_string()))?;
        return Ok(parse_anthropic_json_response(data));
    }

    let mut acc = SseAccumulator::new();
    // Raw bytes, because a chunk can end inside a character. JSON never holds a bare CR,
    // so dropping them all also handles a CRLF split between two chunks.
    let mut buffer: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| AiError::Transport(e.to_string()))?;
        buffer.extend(bytes.iter().filter(|b| **b != b'\r'));
        while let Some(pos) = buffer.windows(2).position(|w| w == b"\n\n") {
            let event: Vec<u8> = buffer.drain(..pos + 2).collect();
            let part = String::from_utf8_lossy(&event);
            if !part.trim().is_empty() {
                acc.handle_event(part.trim_end_matches('\n'))?;
            }
        }
    }
    let rest = String::from_utf8_lossy(&buffer);
    if !rest.trim().is_empty() {
        acc.handle_event(&rest)?;
    }
    Ok(acc.finish())
}

fn parse_anthropic_json_response(data: Value) -> ModelResponse {
    let u = data.get("usage");
    ModelResponse {
        model: data
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        stop_reason: data
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_owned(),
        content: data
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        usage: TokenUsage {
            input_tokens: u
                .and_then(|v| v.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: u
                .and_then(|v| v.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_read_input_tokens: u
                .and_then(|v| v.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_creation_input_tokens: u
                .and_then(|v| v.get("cache_creation_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        },
    }
}

/// The id Gemini gave a call, which its response must carry back.
fn gemini_call_id(id: Option<&Value>) -> Option<&str> {
    id.and_then(Value::as_str)
        .filter(|id| !id.starts_with(GEMINI_CALL_PREFIX))
}

fn block_type(block: &Value) -> &str {
    block.get("type").and_then(Value::as_str).unwrap_or("")
}

/// Converts Anthropic-style messages to Responses API input items.
fn responses_input(messages: &[Value]) -> Vec<Value> {
    let mut input = Vec::new();
    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = msg.get("content");
        let blocks = content.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        if let Some(items) = blocks
            .iter()
            .find(|b| block_type(b) == OPENAI_ITEMS)
            .and_then(|b| b.get("items"))
            .and_then(Value::as_array)
        {
            input.extend(items.iter().cloned());
            continue;
        }
        let text = flatten_text(content);
        if !text.is_empty() {
            input.push(json!({ "role": role, "content": text }));
        }
        for block in blocks {
            match block_type(block) {
                "tool_use" => input.push(json!({
                    "type": "function_call",
                    "call_id": block.get("id").cloned().unwrap_or(Value::Null),
                    "name": block.get("name").cloned().unwrap_or(Value::Null),
                    "arguments": block.get("input").map_or_else(|| "{}".to_owned(), Value::to_string),
                })),
                "tool_result" => input.push(json!({
                    "type": "function_call_output",
                    "call_id": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                    "output": block.get("content").map_or_else(String::new, |v| {
                        v.as_str().map_or_else(|| v.to_string(), ToOwned::to_owned)
                    }),
                })),
                _ => {}
            }
        }
    }
    input
}

fn responses_usage(data: &Value) -> TokenUsage {
    let tokens = |path: &str| data.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    let cached = tokens("/usage/input_tokens_details/cached_tokens");
    let written = tokens("/usage/input_tokens_details/cache_write_tokens");
    TokenUsage {
        // `input_tokens` counts cache reads and writes too.
        input_tokens: tokens("/usage/input_tokens").saturating_sub(cached + written),
        output_tokens: tokens("/usage/output_tokens"),
        cache_read_input_tokens: cached,
        cache_creation_input_tokens: written,
    }
}

fn parse_openai_responses(data: &Value, requested_model: &str) -> Result<ModelResponse, AiError> {
    let status = data.get("status").and_then(Value::as_str).unwrap_or("");
    if !matches!(status, "completed" | "incomplete") {
        let code = data.pointer("/error/code").and_then(Value::as_str).unwrap_or("no code");
        let message = data.pointer("/error/message").and_then(Value::as_str).unwrap_or("no message");
        return Err(AiError::Failed {
            message: format!(
                "centinela: openai response ended with status \"{status}\": {code}: {message}"
            ),
            usage: responses_usage(data),
        });
    }

    let items = data
        .get("output")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut answer = String::new();
    let mut commentary = String::new();
    let mut tool_uses = Vec::new();
    let mut refused = false;
    for item in items {
        match block_type(item) {
            "message" => {
                // Preambles before a tool call are not part of the answer.
                let text = if item.get("phase").and_then(Value::as_str) == Some("commentary") {
                    &mut commentary
                } else {
                    &mut answer
                };
                for part in item.get("content").and_then(Value::as_array).into_iter().flatten() {
                    match block_type(part) {
                        "output_text" => {
                            text.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
                        }
                        "refusal" => refused = true,
                        _ => {}
                    }
                }
            }
            "function_call" => {
                let args = item.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                tool_uses.push(json!({
                    "type": "tool_use",
                    "id": item.get("call_id").cloned().unwrap_or(Value::Null),
                    "name": item.get("name").cloned().unwrap_or(Value::Null),
                    "input": serde_json::from_str::<Value>(args).unwrap_or_else(|_| json!({})),
                }));
            }
            _ => {}
        }
    }

    let incomplete = data
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str);
    let stop_reason = if refused || incomplete == Some("content_filter") {
        "refusal"
    } else if status == "incomplete" {
        "max_tokens"
    } else if !tool_uses.is_empty() {
        "tool_use"
    } else {
        "end_turn"
    };

    let text = if answer.is_empty() { commentary } else { answer };
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(json!({ "type": "text", "text": text }));
    }
    if !tool_uses.is_empty() {
        content.extend(tool_uses);
        // Reasoning models need their reasoning items back together with the tool results.
        content.push(json!({ "type": OPENAI_ITEMS, "items": items }));
    }

    Ok(ModelResponse {
        model: data
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(requested_model)
            .to_owned(),
        stop_reason: stop_reason.to_owned(),
        content,
        usage: responses_usage(data),
    })
}

#[derive(Debug, Clone)]
pub enum ModelAuth {
    ApiKey(String),
    AnthropicWif { access_token: String },
}

/// Exchanges an OIDC JWT for a short-lived Anthropic access token (RFC 7523 jwt-bearer grant).
async fn exchange_identity_token(
    http: &reqwest::Client,
    root: &str,
    env: &ProviderEnv,
    jwt: &str,
) -> Result<String, AiError> {
    let url = reqwest::Url::parse(root)
        .map_err(|_| AiError::Api("centinela: invalid ANTHROPIC_BASE_URL".to_owned()))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return Err(AiError::Api(
            "centinela: refusing to send an identity token over a non-https URL".to_owned(),
        ));
    }
    let mut body = Map::new();
    for (key, value) in [
        (
            "grant_type",
            Some("urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ),
        ("assertion", Some(jwt)),
        (
            "federation_rule_id",
            env.anthropic_federation_rule_id.as_deref(),
        ),
        ("organization_id", env.anthropic_organization_id.as_deref()),
        (
            "service_account_id",
            env.anthropic_service_account_id.as_deref(),
        ),
        ("workspace_id", env.anthropic_workspace_id.as_deref()),
    ] {
        if let Some(v) = value {
            body.insert(key.to_owned(), json!(v));
        }
    }
    let resp = http
        .post(format!("{root}/v1/oauth/token"))
        .header(
            "anthropic-beta",
            format!("{OAUTH_BETA},oidc-federation-2026-04-01"),
        )
        .timeout(Duration::from_secs(20))
        .json(&body)
        .send()
        .await
        .map_err(|e| AiError::Transport(e.to_string()))?;
    let status = resp.status().as_u16();
    let data: Value = resp.json().await.unwrap_or(Value::Null);
    // Only the RFC 6749 error code is safe to log: the rest of the body may echo the assertion.
    data.get("access_token")
        .and_then(Value::as_str)
        .filter(|t| (200..300).contains(&status) && !t.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            let code = data
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no access token");
            AiError::Api(format!(
                "centinela: Anthropic token exchange failed with {status}: {code}"
            ))
        })
}

#[derive(Debug, Clone)]
pub struct ModelClient {
    provider: ProviderKind,
    base_url: String,
    auth: ModelAuth,
    http: reqwest::Client,
    timeout: Duration,
    responses_api: bool,
}

impl ModelClient {
    pub fn new(provider: ProviderKind, base_url: impl Into<String>, auth: ModelAuth) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        Self {
            provider,
            responses_api: provider == ProviderKind::OpenAi && is_openai_url(&base_url),
            base_url,
            auth,
            http: http_client().expect("ai reqwest client"),
            timeout: Duration::from_secs(REQUEST_TIMEOUT_SECS),
        }
    }

    /// Overrides the API chosen from the base URL.
    pub fn with_responses_api(mut self, on: bool) -> Self {
        self.responses_api = on;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Instantiates a provider client from environment variables and config pin.
    /// For `anthropic-wif`, mints a fresh GitHub Actions OIDC JWT when no token file is set.
    pub async fn from_env(
        env: &ProviderEnv,
        config_provider: Option<&str>,
    ) -> Result<Self, AiError> {
        if let Some(message) = retired_provider_setting(env, config_provider) {
            return Err(AiError::UnsupportedProvider(message));
        }
        let provider = resolve_provider(env, config_provider).ok_or(AiError::NotConfigured)?;
        match provider {
            ProviderKind::Anthropic => Ok(Self::new(
                ProviderKind::Anthropic,
                env.anthropic_base_url.as_deref().unwrap_or(ANTHROPIC_API),
                ModelAuth::ApiKey(env.anthropic_api_key.clone().unwrap_or_default()),
            )),
            ProviderKind::AnthropicWif => {
                let http = http_client().map_err(|e| AiError::Transport(e.to_string()))?;
                let jwt = if let Some(path) = env
                    .anthropic_identity_token_file
                    .as_deref()
                    .filter(|s| !s.is_empty())
                {
                    std::fs::read_to_string(path)
                        .map_err(|e| AiError::Api(format!("centinela: failed reading identity token file: {e}")))?
                        .trim()
                        .to_owned()
                } else if env.actions_id_token_request_url.is_some()
                    && env.actions_id_token_request_token.is_some()
                {
                    let oidc = OidcEnv::from_pairs(
                        env.actions_id_token_request_url.as_deref(),
                        env.actions_id_token_request_token.as_deref(),
                    );
                    actions_identity_token(&http, &oidc, DEFAULT_ANTHROPIC_AUDIENCE)
                        .await
                        .map_err(|e| AiError::Api(e.to_string()))?
                        .ok_or(AiError::NotConfigured)?
                } else {
                    env.anthropic_identity_token
                        .clone()
                        .filter(|s| !s.is_empty())
                        .ok_or(AiError::NotConfigured)?
                };
                let base = env.anthropic_base_url.as_deref().unwrap_or(ANTHROPIC_API);
                let base = base.trim_end_matches('/');
                // Like the SDK, accept a base URL without `/v1`.
                let root = base.strip_suffix("/v1").unwrap_or(base);
                let access_token = exchange_identity_token(&http, root, env, &jwt).await?;
                Ok(Self {
                    provider: ProviderKind::AnthropicWif,
                    base_url: format!("{root}/v1"),
                    auth: ModelAuth::AnthropicWif { access_token },
                    http,
                    timeout: Duration::from_secs(REQUEST_TIMEOUT_SECS),
                    responses_api: false,
                })
            }
            ProviderKind::OpenAi => Ok(Self::new(
                ProviderKind::OpenAi,
                env.openai_base_url.as_deref().unwrap_or(OPENAI_API),
                ModelAuth::ApiKey(env.openai_api_key.clone().unwrap_or_default()),
            )),
            ProviderKind::Gemini => Ok(Self::new(
                ProviderKind::Gemini,
                env.gemini_base_url.as_deref().unwrap_or(GEMINI_API),
                ModelAuth::ApiKey(env.gemini_api_key.clone().unwrap_or_default()),
            )),
        }
    }

    pub fn provider(&self) -> ProviderKind {
        self.provider
    }

    pub fn capabilities(&self) -> ProviderCapabilities {
        provider_capabilities(self.provider)
    }

    pub async fn create(&self, req: &ModelRequest) -> Result<ModelResponse, AiError> {
        match self.provider {
            ProviderKind::Anthropic | ProviderKind::AnthropicWif => {
                self.anthropic_request(req, false).await
            }
            ProviderKind::OpenAi => self.openai_request(req).await,
            ProviderKind::Gemini => self.gemini_request(req).await,
        }
    }

    pub async fn stream(&self, req: &ModelRequest) -> Result<ModelResponse, AiError> {
        match self.provider {
            ProviderKind::Anthropic | ProviderKind::AnthropicWif => {
                self.anthropic_request(req, true).await
            }
            ProviderKind::OpenAi => self.openai_request(req).await,
            ProviderKind::Gemini => self.gemini_request(req).await,
        }
    }

    /// Exact Anthropic input token count, or `Ok(None)` for providers without a count endpoint.
    pub async fn count_tokens(
        &self,
        model: &str,
        system: Option<&Value>,
        messages: &[Value],
    ) -> Result<Option<u64>, AiError> {
        if !matches!(
            self.provider,
            ProviderKind::Anthropic | ProviderKind::AnthropicWif
        ) {
            return Ok(None);
        }
        let mut payload = Map::new();
        payload.insert("model".to_owned(), Value::String(model.to_owned()));
        if let Some(sys) = system {
            payload.insert("system".to_owned(), sys.clone());
        }
        payload.insert("messages".to_owned(), Value::Array(messages.to_vec()));

        let resp = self
            .build_anthropic_post("/messages/count_tokens", &Value::Object(payload), &[])
            .send()
            .await
            .map_err(|e| AiError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let text = resp.text().await.unwrap_or_default();
            return Err(AiError::Api(format!(
                "centinela: Anthropic API /messages/count_tokens failed with {status}: {text}"
            )));
        }
        let data: Value = resp
            .json()
            .await
            .map_err(|e| AiError::Decode(e.to_string()))?;
        Ok(data.get("input_tokens").and_then(Value::as_u64))
    }

    fn build_anthropic_post(
        &self,
        endpoint: &str,
        body: &Value,
        betas: &[String],
    ) -> reqwest::RequestBuilder {
        let mut builder = self
            .http
            .post(format!("{}{}", self.base_url, endpoint))
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .timeout(self.timeout);

        let mut betas = betas.to_vec();
        match &self.auth {
            ModelAuth::ApiKey(key) => {
                builder = builder.header("x-api-key", key);
            }
            ModelAuth::AnthropicWif { access_token } => {
                builder = builder.header("authorization", format!("Bearer {access_token}"));
                betas.push(OAUTH_BETA.to_owned());
            }
        }
        if !betas.is_empty() {
            builder = builder.header("anthropic-beta", betas.join(","));
        }
        builder.json(body)
    }

    async fn anthropic_request(
        &self,
        req: &ModelRequest,
        stream: bool,
    ) -> Result<ModelResponse, AiError> {
        let mut payload = Map::new();
        payload.insert("model".to_owned(), Value::String(req.model.clone()));
        payload.insert("max_tokens".to_owned(), json!(req.max_tokens));
        if let Some(sys) = &req.system {
            payload.insert("system".to_owned(), sys.clone());
        }
        payload.insert("messages".to_owned(), Value::Array(req.messages.clone()));
        if !req.tools.is_empty() {
            payload.insert("tools".to_owned(), Value::Array(req.tools.clone()));
        }
        if req.output_schema.is_some() || req.effort.is_some() {
            let mut oc = Map::new();
            if let Some(effort) = &req.effort {
                oc.insert("effort".to_owned(), Value::String(effort.clone()));
            }
            if let Some(schema) = &req.output_schema {
                oc.insert(
                    "format".to_owned(),
                    json!({ "type": "json_schema", "schema": schema }),
                );
            }
            payload.insert("output_config".to_owned(), Value::Object(oc));
        }
        if stream {
            payload.insert("stream".to_owned(), Value::Bool(true));
        }
        if self.provider == ProviderKind::AnthropicWif
            && let Some(fallbacks) = &req.fallbacks
        {
            payload.insert("fallbacks".to_owned(), json!(fallbacks));
        }

        let resp = self
            .build_anthropic_post("/messages", &Value::Object(payload), &req.betas)
            .send()
            .await
            .map_err(|e| AiError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let text = resp.text().await.unwrap_or_default();
            return Err(AiError::Api(format!(
                "centinela: Anthropic API /messages failed with {status}: {text}"
            )));
        }
        if stream {
            parse_anthropic_sse_response(resp).await
        } else {
            let data: Value = resp
                .json()
                .await
                .map_err(|e| AiError::Decode(e.to_string()))?;
            Ok(parse_anthropic_json_response(data))
        }
    }

    pub fn uses_responses_api(&self) -> bool {
        self.responses_api
    }

    async fn openai_request(&self, req: &ModelRequest) -> Result<ModelResponse, AiError> {
        if self.responses_api {
            self.openai_responses_request(req).await
        } else {
            self.openai_chat_request(req).await
        }
    }

    async fn openai_post(&self, path: &str, body: Map<String, Value>) -> Result<Value, AiError> {
        let key = match &self.auth {
            ModelAuth::ApiKey(k) => k.as_str(),
            ModelAuth::AnthropicWif { access_token } => access_token.as_str(),
        };
        let resp = self
            .http
            .post(format!("{}/{path}", self.base_url))
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .json(&Value::Object(body))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| AiError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let text = resp.text().await.unwrap_or_default();
            return Err(AiError::Api(format!(
                "centinela: {} API failed with {status}: {text}",
                self.provider.as_str()
            )));
        }
        resp.json()
            .await
            .map_err(|e| AiError::Decode(e.to_string()))
    }

    async fn openai_responses_request(
        &self,
        req: &ModelRequest,
    ) -> Result<ModelResponse, AiError> {
        let model = resolve_model_for_provider(Some(&req.model), Some(self.provider), None);
        let max_out = output_token_limit(self.provider, &model, true, req.max_tokens);
        let mut body = Map::new();
        body.insert("model".to_owned(), Value::String(model.clone()));
        body.insert("store".to_owned(), Value::Bool(false));
        if let Some(effort) = &req.effort
            && is_gpt_5_6_or_later(&model)
        {
            body.insert("reasoning".to_owned(), json!({ "effort": effort }));
        }
        let instructions = flatten_text(req.system.as_ref());
        if !instructions.is_empty() {
            body.insert("instructions".to_owned(), Value::String(instructions));
        }
        body.insert("input".to_owned(), Value::Array(responses_input(&req.messages)));
        body.insert("max_output_tokens".to_owned(), json!(max_out));
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.get("name").cloned().unwrap_or(Value::Null),
                        "description": t.get("description").cloned().unwrap_or(Value::Null),
                        "parameters": t.get("input_schema").cloned().unwrap_or_else(|| json!({})),
                        // Responses defaults to strict, which rejects optional parameters.
                        "strict": false,
                    })
                })
                .collect();
            body.insert("tools".to_owned(), Value::Array(tools));
        }
        if let Some(schema) = &req.output_schema {
            body.insert(
                "text".to_owned(),
                json!({
                    "format": {
                        "type": "json_schema",
                        "name": "centinela_output",
                        "strict": true,
                        "schema": sanitize_openai_strict_schema(schema),
                    }
                }),
            );
        }
        let data = self.openai_post("responses", body).await?;
        parse_openai_responses(&data, &model)
    }

    async fn openai_chat_request(&self, req: &ModelRequest) -> Result<ModelResponse, AiError> {
        let caps = self.capabilities();
        let model = resolve_model_for_provider(Some(&req.model), Some(self.provider), None);

        let mut msgs = Vec::new();
        let sys_text = flatten_text(req.system.as_ref());
        if !sys_text.is_empty() {
            msgs.push(json!({ "role": "system", "content": sys_text }));
        }
        for msg in &req.messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let Some(content) = msg.get("content") else {
                continue;
            };
            if let Some(s) = content.as_str() {
                msgs.push(json!({ "role": role, "content": s }));
                continue;
            }
            let Some(arr) = content.as_array() else {
                continue;
            };
            if role == "assistant" {
                let text = flatten_text(Some(content));
                let tool_calls: Vec<Value> = arr
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    .map(|b| {
                        let args = serde_json::to_string(
                            b.get("input").unwrap_or(&json!({})),
                        )
                        .unwrap_or_else(|_| "{}".to_owned());
                        json!({
                            "id": b.get("id").cloned().unwrap_or(Value::Null),
                            "type": "function",
                            "function": {
                                "name": b.get("name").cloned().unwrap_or(Value::Null),
                                "arguments": args,
                            }
                        })
                    })
                    .collect();
                let mut item = Map::new();
                item.insert("role".to_owned(), Value::String("assistant".to_owned()));
                item.insert(
                    "content".to_owned(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text)
                    },
                );
                if !tool_calls.is_empty() {
                    item.insert("tool_calls".to_owned(), Value::Array(tool_calls));
                }
                msgs.push(Value::Object(item));
            } else {
                let tool_results: Vec<&Value> = arr
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                    .collect();
                if !tool_results.is_empty() {
                    for tr in tool_results {
                        let c = tr.get("content").map_or_else(String::new, |v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| v.to_string())
                        });
                        msgs.push(json!({
                            "role": "tool",
                            "tool_call_id": tr.get("tool_use_id").cloned().unwrap_or(Value::Null),
                            "content": c,
                        }));
                    }
                } else {
                    msgs.push(json!({ "role": role, "content": flatten_text(Some(content)) }));
                }
            }
        }

        let max_out = caps
            .max_output_tokens
            .map_or(req.max_tokens, |cap| req.max_tokens.min(cap));
        let mut body = Map::new();
        body.insert("model".to_owned(), Value::String(model.clone()));
        body.insert("messages".to_owned(), Value::Array(msgs));
        body.insert("max_completion_tokens".to_owned(), json!(max_out));

        if !req.tools.is_empty() && caps.supports_tools {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.get("name").cloned().unwrap_or(Value::Null),
                            "description": t.get("description").cloned().unwrap_or(Value::Null),
                            "parameters": t.get("input_schema").cloned().unwrap_or_else(|| json!({})),
                        }
                    })
                })
                .collect();
            body.insert("tools".to_owned(), Value::Array(tools));
            // Over chat completions this model rejects tools at any other effort.
            if model.starts_with("gpt-6-luna") {
                body.insert("reasoning_effort".to_owned(), json!("none"));
            }
        }
        if let Some(schema) = &req.output_schema {
            body.insert(
                "response_format".to_owned(),
                json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": "centinela_output",
                        "strict": true,
                        "schema": sanitize_openai_strict_schema(schema),
                    }
                }),
            );
        }

        let data = self.openai_post("chat/completions", body).await?;
        let choice = data.pointer("/choices/0");
        let message = choice.and_then(|c| c.get("message"));
        let mut content = Vec::new();
        if let Some(text) = message
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            content.push(json!({ "type": "text", "text": text }));
        }
        if let Some(tcs) = message
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
        {
            for tc in tcs {
                let args_str = tc
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                let input = serde_json::from_str::<Value>(args_str).unwrap_or_else(|_| json!({}));
                content.push(json!({
                    "type": "tool_use",
                    "id": tc.get("id").cloned().unwrap_or(Value::Null),
                    "name": tc.pointer("/function/name").cloned().unwrap_or(Value::Null),
                    "input": input,
                }));
            }
        }
        let has_refusal = message
            .and_then(|m| m.get("refusal"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let finish_reason = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let stop_reason = if has_refusal {
            "refusal"
        } else {
            match finish_reason {
                "tool_calls" => "tool_use",
                "length" => "max_tokens",
                "content_filter" => "refusal",
                _ => "end_turn",
            }
        };
        let prompt_tokens = data
            .pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cached_tokens = data
            .pointer("/usage/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let written_tokens = data
            .pointer("/usage/prompt_tokens_details/cache_write_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let completion_tokens = data
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        Ok(ModelResponse {
            model: data
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&model)
                .to_owned(),
            stop_reason: stop_reason.to_owned(),
            content,
            usage: TokenUsage {
                input_tokens: prompt_tokens.saturating_sub(cached_tokens + written_tokens),
                output_tokens: completion_tokens,
                cache_read_input_tokens: cached_tokens,
                cache_creation_input_tokens: written_tokens,
            },
        })
    }

    async fn gemini_request(&self, req: &ModelRequest) -> Result<ModelResponse, AiError> {
        let caps = self.capabilities();
        let model = resolve_model_for_provider(Some(&req.model), Some(ProviderKind::Gemini), None);
        // Header-only auth (`x-goog-api-key`), never query string.
        let endpoint = format!(
            "{}/models/{}:generateContent",
            self.base_url,
            encode_uri_component(&model)
        );
        let mut tool_names: HashMap<String, String> = HashMap::new();
        let mut contents = Vec::new();
        for msg in &req.messages {
            let role = if msg.get("role").and_then(Value::as_str) == Some("assistant") {
                "model"
            } else {
                "user"
            };
            let Some(content) = msg.get("content") else {
                continue;
            };
            if let Some(s) = content.as_str() {
                contents.push(json!({ "role": role, "parts": [{ "text": s }] }));
                continue;
            }
            let Some(arr) = content.as_array() else {
                continue;
            };
            let mut parts = Vec::new();
            for block in arr {
                let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
                if btype == "text"
                    && let Some(t) = block.get("text").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    parts.push(json!({ "text": t }));
                } else if btype == "tool_use" {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if let Some(id) = block.get("id").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        tool_names.insert(id.to_owned(), name.clone());
                    }
                    let mut call = json!({
                        "name": name,
                        "args": block.get("input").cloned().unwrap_or_else(|| json!({})),
                    });
                    if let Some(id) = gemini_call_id(block.get("id")) {
                        call["id"] = json!(id);
                    }
                    let mut part = Map::new();
                    part.insert("functionCall".to_owned(), call);
                    if let Some(sig) = block.get("thoughtSignature") {
                        part.insert("thoughtSignature".to_owned(), sig.clone());
                    }
                    parts.push(Value::Object(part));
                } else if btype == "tool_result" {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| {
                            block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .and_then(|id| tool_names.get(id).cloned())
                        })
                        .unwrap_or_else(|| "tool".to_owned());
                    let output = block.get("content").map_or_else(String::new, |v| {
                        v.as_str()
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| v.to_string())
                    });
                    let mut response = json!({ "name": name, "response": { "output": output } });
                    if let Some(id) = gemini_call_id(block.get("tool_use_id")) {
                        response["id"] = json!(id);
                    }
                    parts.push(json!({ "functionResponse": response }));
                }
            }
            if !parts.is_empty() {
                contents.push(json!({ "role": role, "parts": parts }));
            }
        }

        let max_out = caps
            .max_output_tokens
            .map_or(req.max_tokens, |cap| req.max_tokens.min(cap));
        let mut gen_cfg = Map::new();
        gen_cfg.insert("maxOutputTokens".to_owned(), json!(max_out));
        if let Some(schema) = &req.output_schema {
            gen_cfg.insert(
                "responseMimeType".to_owned(),
                Value::String("application/json".to_owned()),
            );
            gen_cfg.insert("responseSchema".to_owned(), sanitize_gemini_schema(schema));
        }

        let mut body = Map::new();
        let sys_text = flatten_text(req.system.as_ref());
        if !sys_text.is_empty() {
            body.insert(
                "systemInstruction".to_owned(),
                json!({ "parts": [{ "text": sys_text }] }),
            );
        }
        body.insert("contents".to_owned(), Value::Array(contents));
        body.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
        if !req.tools.is_empty() {
            let decls: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.get("name").cloned().unwrap_or(Value::Null),
                        "description": t.get("description").cloned().unwrap_or(Value::Null),
                        "parameters": sanitize_gemini_schema(
                            t.get("input_schema").unwrap_or(&json!({}))
                        ),
                    })
                })
                .collect();
            body.insert(
                "tools".to_owned(),
                json!([{ "functionDeclarations": decls }]),
            );
        }

        let key = match &self.auth {
            ModelAuth::ApiKey(k) => k.as_str(),
            ModelAuth::AnthropicWif { access_token } => access_token.as_str(),
        };
        let resp = self
            .http
            .post(&endpoint)
            .header("x-goog-api-key", key)
            .header("content-type", "application/json")
            .json(&Value::Object(body))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| AiError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let text = resp.text().await.unwrap_or_default();
            return Err(AiError::Api(format!(
                "centinela: Gemini API failed with {status}: {text}"
            )));
        }
        let data: Value = resp
            .json()
            .await
            .map_err(|e| AiError::Decode(e.to_string()))?;
        let candidate = data.pointer("/candidates/0");
        let parts = candidate
            .and_then(|c| c.pointer("/content/parts"))
            .and_then(Value::as_array);
        let mut content = Vec::new();
        let mut tool_idx = 0usize;
        if let Some(parts) = parts {
            for part in parts {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(text) = part.get("text").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    content.push(json!({ "type": "text", "text": text }));
                } else if let Some(fc) = part.get("functionCall") {
                    tool_idx += 1;
                    let mut block = Map::new();
                    block.insert("type".to_owned(), Value::String("tool_use".to_owned()));
                    let id = fc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map_or_else(|| format!("{GEMINI_CALL_PREFIX}{tool_idx}"), ToOwned::to_owned);
                    block.insert("id".to_owned(), Value::String(id));
                    block.insert(
                        "name".to_owned(),
                        fc.get("name").cloned().unwrap_or(Value::Null),
                    );
                    block.insert(
                        "input".to_owned(),
                        fc.get("args").cloned().unwrap_or_else(|| json!({})),
                    );
                    if let Some(sig) = part.get("thoughtSignature") {
                        block.insert("thoughtSignature".to_owned(), sig.clone());
                    }
                    content.push(Value::Object(block));
                }
            }
        }
        let has_tools = content
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"));
        let finish = candidate
            .and_then(|c| c.get("finishReason"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let blocked = data
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
            || matches!(
                finish,
                "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII"
            );
        let stop_reason = if has_tools {
            "tool_use"
        } else if blocked {
            "refusal"
        } else if finish == "MAX_TOKENS" {
            "max_tokens"
        } else {
            "end_turn"
        };
        let prompt_tokens = data
            .pointer("/usageMetadata/promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cached_tokens = data
            .pointer("/usageMetadata/cachedContentTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let candidates_tokens = data
            .pointer("/usageMetadata/candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thoughts_tokens = data
            .pointer("/usageMetadata/thoughtsTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        Ok(ModelResponse {
            model,
            stop_reason: stop_reason.to_owned(),
            content,
            usage: TokenUsage {
                input_tokens: prompt_tokens.saturating_sub(cached_tokens),
                output_tokens: candidates_tokens + thoughts_tokens,
                cache_read_input_tokens: cached_tokens,
                cache_creation_input_tokens: 0,
            },
        })
    }
}
