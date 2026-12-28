use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use centinela_core::run_event::build_run_event;
use centinela_server::auth::sign_github_payload;
use centinela_server::storage::Store;
use centinela_server::{AppState, ServerConfig, build_router};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn response_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    (status, body)
}

fn sample_run_event(number: u64, head_sha: &str, phase: &str) -> Value {
    build_run_event(&json!({
        "phase": phase,
        "kind": "pr",
        "number": number,
        "headSha": head_sha,
        "repository": { "id": 1001, "ownerId": 42 },
        "defaultBranch": true,
        "engine": { "version": "1.16.3", "rules": "deadbeef" },
        "author": { "association": "CONTRIBUTOR", "maintainer": false },
        "language": "en",
        "mode": "review",
        "profile": "default",
        "state": "failure",
        "outcome": "ok",
        "approved": false,
        "status": ["waiting-on-author"],
        "findings": [
            { "id": "secret-token", "severity": "blocking", "isNew": true },
            { "id": "large-diff", "severity": "suggestion", "isNew": false }
        ],
        "resolved": 1,
        "size": { "label": "M", "lines": 120 },
        "usage": [
            {
                "model": "gemini-3.8-flash",
                "provider": "gemini",
                "usage": { "input": 100000, "output": 10000 }
            }
        ],
        "startedAt": 1_796_000_000_000_i64,
        "endedAt": 1_796_000_002_500_i64
    }))
    .expect("valid sample run event")
}

#[tokio::test]
async fn healthz_returns_ok_and_version() {
    let state = Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig::default(),
    ));
    let app = build_router(state);

    let (status, body) = response_json(
        app.oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn events_ingest_deduplicates_rejects_extra_fields_and_summarizes() {
    let state = Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig {
            api_token: Some("test-api-token".to_owned()),
            webhook_secret: None,
        },
    ));
    let app = build_router(state);

    let ev1 = sample_run_event(10, "abcdef1234567", "ai-review");

    // Rejects missing bearer token.
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("content-type", "application/json")
                    .body(Body::from(ev1.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");

    // Accepts valid run event.
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer test-api-token")
                    .header("content-type", "application/json")
                    .body(Body::from(ev1.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["accepted"], true);
    assert_eq!(body["deduplicated"], false);

    // Deduplicates identical replay.
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer test-api-token")
                    .header("content-type", "application/json")
                    .body(Body::from(ev1.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accepted"], true);
    assert_eq!(body["deduplicated"], true);

    // Rejects payload containing code/prose/login leakage fields.
    let mut leaked = ev1.clone();
    leaked
        .as_object_mut()
        .unwrap()
        .insert("diff".to_owned(), json!("+const secret = 1;"));
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer test-api-token")
                    .header("content-type", "application/json")
                    .body(Body::from(leaked.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid-event");

    // Ingest second distinct run and verify aggregated summary.
    let ev2 = sample_run_event(11, "1234567abcdef", "triage");
    let (status, _) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer test-api-token")
                    .header("content-type", "application/json")
                    .body(Body::from(ev2.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, summary) = response_json(
        app.clone()
            .oneshot(
                Request::get("/v1/events/summary?repository_id=1001")
                    .header("authorization", "Bearer test-api-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["totalRuns"], 2);
    assert_eq!(summary["totalDurationMs"], 5000);
    assert_eq!(summary["byPhase"]["ai-review"], 1);
    assert_eq!(summary["byPhase"]["triage"], 1);
    assert_eq!(summary["counts"]["blocking"], 2);
    assert_eq!(summary["counts"]["suggestion"], 2);
    assert_eq!(summary["counts"]["resolved"], 2);
    assert_eq!(summary["topRules"][0]["id"], "large-diff");
    assert_eq!(summary["topRules"][0]["count"], 2);
}

#[tokio::test]
async fn check_config_validates_and_rejects_bad_configs() {
    let state = Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig::default(),
    ));
    let app = build_router(state);

    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/check-config")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"language":{"output":"es","formality":"tu"}}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["config"]["language"]["output"], "es");
    assert_eq!(body["config"]["language"]["formality"], "tu");

    let (status, body) = response_json(
        app.oneshot(
            Request::post("/v1/check-config")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mode":"bogus-mode"}"#))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid-config");
}

#[tokio::test]
async fn github_webhook_fails_closed_on_missing_secret_or_bad_signature() {
    // Without secret configured -> 503 fail-closed.
    let unconfigured = build_router(Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig::default(),
    )));
    let payload = br#"{"action":"opened","repository":{"id":7,"owner":{"id":3}},"pull_request":{"number":9}}"#;
    let (status, body) = response_json(
        unconfigured
            .oneshot(
                Request::post("/webhooks/github")
                    .header("x-github-event", "pull_request")
                    .body(Body::from(payload.as_slice()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "webhook-unconfigured");

    // With secret configured -> rejects bad signature, accepts valid HMAC-SHA256, deduplicates delivery.
    let secret = "whsec-unit-test-secret";
    let app = build_router(Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig {
            api_token: None,
            webhook_secret: Some(secret.to_owned()),
        },
    )));

    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/webhooks/github")
                    .header("x-github-event", "pull_request")
                    .header("x-hub-signature-256", "sha256=0000000000000000000000000000000000000000000000000000000000000000")
                    .body(Body::from(payload.as_slice()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid-signature");

    let sig = sign_github_payload(secret, payload);
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/webhooks/github")
                    .header("x-github-event", "pull_request")
                    .header("x-github-delivery", "delivery-123")
                    .header("x-hub-signature-256", &sig)
                    .body(Body::from(payload.as_slice()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["accepted"], true);
    assert_eq!(body["deduplicated"], false);
    assert_eq!(body["deliveryId"], "delivery-123");

    // Duplicate delivery ID deduplicates cleanly.
    let (status, body) = response_json(
        app.oneshot(
            Request::post("/webhooks/github")
                .header("x-github-event", "pull_request")
                .header("x-github-delivery", "delivery-123")
                .header("x-hub-signature-256", &sig)
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["deduplicated"], true);
}
