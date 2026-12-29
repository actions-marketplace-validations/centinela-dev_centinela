//! Self-hostable metadata-only Centinela HTTP server (Axum + bundled SQLite).

pub mod auth;
pub mod oidc;
pub mod startup;
pub mod storage;
pub mod validate;

use crate::auth::{bearer_token, is_loopback_host, verify_bearer_token, verify_github_signature};
use crate::oidc::{OidcError, OidcVerifier, RepositoryIdentity};
use crate::storage::{InsertOutcome, Store, SummaryFilter, WebhookDelivery};
use crate::validate::validate_run_event;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use centinela_core::config::parse_config_with_warn;
use centinela_core::hash::sha256_hex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use std::sync::{Arc, Mutex};

const MAX_API_BODY_BYTES: usize = 256 * 1024;
const MAX_WEBHOOK_BODY_BYTES: usize = 2 * 1024 * 1024;
// Checking a pattern for backtracking can take milliseconds of CPU.
const MAX_CHECKED_CUSTOM_RULES: usize = 100;
const MAX_CONCURRENT_CONFIG_CHECKS: usize = 2;

#[derive(Debug, Clone, Default)]
pub struct ServerConfig {
    pub api_token: Option<String>,
    pub webhook_secret: Option<String>,
}

pub struct AppState {
    pub store: Mutex<Store>,
    pub config: ServerConfig,
    oidc: Option<Arc<OidcVerifier>>,
    config_checks: Arc<Semaphore>,
}

impl AppState {
    pub fn new(store: Store, config: ServerConfig) -> Self {
        Self {
            store: Mutex::new(store),
            config,
            oidc: None,
            config_checks: Arc::new(Semaphore::new(MAX_CONCURRENT_CONFIG_CHECKS)),
        }
    }

    /// Also accepts GitHub Actions OIDC tokens, on `POST /v1/events` only.
    pub fn with_oidc(mut self, verifier: OidcVerifier) -> Self {
        self.oidc = Some(Arc::new(verifier));
        self
    }
}

fn error_response(status: StatusCode, slug: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "error": slug,
            "message": message,
        })),
    )
        .into_response()
}

fn check_api_auth(headers: &HeaderMap, state: &AppState) -> Result<(), Response> {
    let Some(ref expected) = state.config.api_token else {
        // A server with OIDC may be public, so it never falls back to tokenless local access.
        if state.oidc.is_some() {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                "api-token-required",
                "this route needs CENTINELA_API_TOKEN to be configured",
            ));
        }
        // Without a token, a web page open on this machine could post events or read the summary.
        let host = headers.get("host").and_then(|v| v.to_str().ok());
        if is_loopback_host(host) && !headers.contains_key("origin") {
            return Ok(());
        }
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "local-requests-only",
            "without CENTINELA_API_TOKEN, only non-browser requests to a loopback host are accepted",
        ));
    };
    let auth_header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok());
    if verify_bearer_token(expected, auth_header) {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing or invalid bearer token",
        ))
    }
}

/// Authenticates event ingestion. An OIDC token also says which repository the event must be about.
async fn check_ingest_auth(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<RepositoryIdentity>, Response> {
    let Some(oidc) = &state.oidc else {
        return check_api_auth(headers, state).map(|()| None);
    };
    let auth_header = headers.get("authorization").and_then(|v| v.to_str().ok());
    let expected = state.config.api_token.as_deref();
    if expected.is_some_and(|token| verify_bearer_token(token, auth_header)) {
        return Ok(None);
    }
    let verified = match bearer_token(auth_header) {
        Some(token) => oidc.verify(token).await,
        None => Err(OidcError::Invalid("missing bearer token")),
    };
    verified.map(Some).map_err(|err| match err {
        OidcError::Invalid(reason) => {
            error_response(StatusCode::UNAUTHORIZED, "unauthorized", reason)
        }
        OidcError::OwnerNotAllowed => error_response(
            StatusCode::FORBIDDEN,
            "owner-not-allowed",
            "the token's repository owner is not in CENTINELA_OIDC_OWNER_IDS",
        ),
        OidcError::Unavailable => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "oidc-unavailable",
            "GitHub's signing keys are unavailable",
        ),
    })
}

async fn run_store_blocking<T, F>(state: Arc<AppState>, f: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce(&mut Store) -> Result<T, crate::storage::StorageError> + Send + 'static,
{
    let joined = tokio::task::spawn_blocking(move || {
        let mut store = state.store.lock().map_err(|_| {
            eprintln!("centinela-server: storage lock poisoned");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage-error",
                "internal storage error",
            )
        })?;
        f(&mut store).map_err(|err| {
            eprintln!("centinela-server: storage error: {err}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage-error",
                "internal storage error",
            )
        })
    })
    .await;

    match joined {
        Ok(res) => res,
        Err(err) => {
            eprintln!("centinela-server: storage task join error: {err}");
            Err(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage-error",
                "internal storage error",
            ))
        }
    }
}

async fn healthz(State(state): State<Arc<AppState>>) -> Response {
    let ping = tokio::task::spawn_blocking(move || {
        let store = state.store.lock().map_err(|_| "lock poisoned".to_owned())?;
        store.ping().map_err(|err| err.to_string())
    })
    .await;

    match ping {
        Ok(Ok(())) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
            })),
        )
            .into_response(),
        Ok(Err(err)) => {
            eprintln!("centinela-server: healthz storage check failed: {err}");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage-error",
                "storage unavailable",
            )
        }
        Err(err) => {
            eprintln!("centinela-server: healthz task join failed: {err}");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage-error",
                "storage unavailable",
            )
        }
    }
}

fn parse_idempotency_key(headers: &HeaderMap) -> Result<Option<String>, Response> {
    let Some(raw) = headers.get("x-idempotency-key") else {
        return Ok(None);
    };
    let Ok(text) = raw.to_str() else {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "invalid-idempotency-key",
            "X-Idempotency-Key must be valid UTF-8",
        ));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "invalid-idempotency-key",
            "X-Idempotency-Key must be at most 128 bytes",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

async fn ingest_event(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let identity = match check_ingest_auth(&headers, &state).await {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };

    let idem_key = match parse_idempotency_key(&headers) {
        Ok(key) => key,
        Err(resp) => return resp,
    };

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid-json",
                &format!("invalid JSON body: {err}"),
            );
        }
    };

    let validated = match validate_run_event(&payload) {
        Ok(v) => v,
        Err(msg) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid-event", &msg);
        }
    };
    if let Some(RepositoryIdentity { repository_id, owner_id }) = identity
        && (validated.repository_id, validated.owner_id) != (Some(repository_id), Some(owner_id))
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "repository-mismatch",
            "the event's repository and owner ids must be the ones in the OIDC token",
        );
    }

    match run_store_blocking(state, move |store| {
        store.insert_run_event(&validated, idem_key.as_deref())
    })
    .await
    {
        Ok((_, InsertOutcome::Conflict)) => error_response(
            StatusCode::CONFLICT,
            "idempotency-conflict",
            "X-Idempotency-Key was already used for a different event",
        ),
        Ok((event_key, outcome)) => {
            let inserted = outcome == InsertOutcome::Inserted;
            let status = if inserted {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (
                status,
                Json(json!({
                    "accepted": true,
                    "deduplicated": !inserted,
                    "eventKey": event_key,
                })),
            )
                .into_response()
        }
        Err(resp) => resp,
    }
}

#[derive(Debug, Default, Deserialize)]
struct SummaryQuery {
    repository_id: Option<i64>,
    owner_id: Option<i64>,
    phase: Option<String>,
    kind: Option<String>,
}

async fn events_summary(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SummaryQuery>,
) -> Response {
    if let Err(resp) = check_api_auth(&headers, &state) {
        return resp;
    }

    let filter = SummaryFilter {
        repository_id: query.repository_id,
        owner_id: query.owner_id,
        phase: query.phase,
        kind: query.kind,
    };

    match run_store_blocking(state, move |store| store.summarize_events(&filter)).await {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(resp) => resp,
    }
}

async fn check_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = check_api_auth(&headers, &state) {
        return resp;
    }

    let raw = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid-config",
                "configuration payload must be valid UTF-8 JSON",
            );
        }
    };

    let custom_rules = serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|config| config.pointer("/rules/custom")?.as_array().map(Vec::len))
        .unwrap_or(0);
    if custom_rules > MAX_CHECKED_CUSTOM_RULES {
        return error_response(
            StatusCode::BAD_REQUEST,
            "too-many-rules",
            &format!("rules.custom has {custom_rules} rules; this endpoint checks at most {MAX_CHECKED_CUSTOM_RULES}"),
        );
    }

    let raw = raw.to_owned();
    let permit = state.config_checks.clone().acquire_owned().await;
    let checked = tokio::task::spawn_blocking(move || {
        // Held by the check itself: it keeps running when the client disconnects.
        let _permit = permit;
        let mut warnings = Vec::new();
        parse_config_with_warn(&raw, &mut |w| warnings.push(w)).map(|config| (config, warnings))
    })
    .await;
    let checked = match checked {
        Ok(result) => result,
        Err(err) => {
            eprintln!("centinela-server: config check failed: {err}");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "config-check-failed",
                "internal error while checking the configuration",
            );
        }
    };
    match checked {
        Ok((resolved, warnings)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "warnings": warnings,
                "config": resolved,
            })),
        )
            .into_response(),
        Err(err) => error_response(StatusCode::BAD_REQUEST, "invalid-config", &err),
    }
}

/// Keeps a GitHub event or action name and drops anything else, so no caller text is stored.
fn slug(value: &str) -> Option<String> {
    let valid = (1..=64).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    valid.then(|| value.to_owned())
}

async fn github_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(ref secret) = state.config.webhook_secret else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook-unconfigured",
            "CENTINELA_WEBHOOK_SECRET is not configured",
        );
    };

    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    if !verify_github_signature(secret, signature, &body) {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "invalid-signature",
            "missing or invalid X-Hub-Signature-256 signature",
        );
    }

    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| slug(s.trim()))
        .unwrap_or_else(|| "unknown".to_owned());

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid-json",
                &format!("invalid webhook JSON: {err}"),
            );
        }
    };

    let delivery_id = headers
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| sha256_hex(&String::from_utf8_lossy(&body)));

    // Persist only immutable numeric identifiers and event type; never store diffs, prose, or logins.
    let action = payload
        .get("action")
        .and_then(Value::as_str)
        // For repository_dispatch the action is a name the caller chose.
        .filter(|_| event != "repository_dispatch")
        .and_then(slug);
    let repository_id = payload
        .pointer("/repository/id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    let owner_id = payload
        .pointer("/repository/owner/id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    let item_number = payload
        .pointer("/pull_request/number")
        .or_else(|| payload.pointer("/issue/number"))
        .and_then(Value::as_i64)
        .filter(|n| *n > 0);

    let delivery = WebhookDelivery {
        delivery_id: delivery_id.clone(),
        event: event.clone(),
        action: action.clone(),
        repository_id,
        owner_id,
        item_number,
    };

    match run_store_blocking(state, move |store| store.record_webhook_delivery(&delivery)).await {
        Ok(inserted) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "accepted": true,
                "deduplicated": !inserted,
                "deliveryId": delivery_id,
                "event": event,
                "action": action,
            })),
        )
            .into_response(),
        Err(resp) => resp,
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let api_routes = Router::new()
        .route("/v1/events", post(ingest_event))
        .route("/v1/events/summary", get(events_summary))
        .route("/v1/check-config", post(check_config))
        .layer(DefaultBodyLimit::max(MAX_API_BODY_BYTES));

    let webhook_routes = Router::new()
        .route("/webhooks/github", post(github_webhook))
        .layer(DefaultBodyLimit::max(MAX_WEBHOOK_BODY_BYTES));

    Router::new()
        .route("/healthz", get(healthz))
        .merge(api_routes)
        .merge(webhook_routes)
        .with_state(state)
}
