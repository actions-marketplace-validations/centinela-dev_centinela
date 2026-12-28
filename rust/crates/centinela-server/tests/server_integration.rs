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

#[tokio::test]
async fn validation_rejects_prose_timestamps_missing_required_keys_and_bad_idempotency_keys() {
    let state = Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig {
            api_token: Some("Case-Test-Token".to_owned()),
            webhook_secret: None,
        },
    ));
    let app = build_router(state);

    // Case-insensitive Bearer auth scheme (RFC 9110) must be accepted.
    let valid = sample_run_event(50, "abcdef1234567", "triage");
    let (status, _) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "BEARER Case-Test-Token")
                    .header("content-type", "application/json")
                    .body(Body::from(valid.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Arbitrary prose containing 'T' must be rejected in `at`.
    let mut bad_at = sample_run_event(51, "abcdef1234567", "triage");
    bad_at["at"] = json!("The login is alice@corp.com");
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer Case-Test-Token")
                    .header("content-type", "application/json")
                    .body(Body::from(bad_at.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid-event");

    // Missing schema-required nullable key (`language`) must be rejected.
    let mut missing_lang = sample_run_event(52, "abcdef1234567", "triage");
    missing_lang.as_object_mut().unwrap().remove("language");
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::post("/v1/events")
                    .header("authorization", "Bearer Case-Test-Token")
                    .header("content-type", "application/json")
                    .body(Body::from(missing_lang.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid-event");

    // Oversized X-Idempotency-Key must be rejected with 400 rather than silently ignored.
    let oversized_key = "k".repeat(129);
    let ev53 = sample_run_event(53, "abcdef1234567", "triage");
    let (status, body) = response_json(
        app.oneshot(
            Request::post("/v1/events")
                .header("authorization", "Bearer Case-Test-Token")
                .header("x-idempotency-key", oversized_key)
                .header("content-type", "application/json")
                .body(Body::from(ev53.to_string()))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid-idempotency-key");
}

#[tokio::test]
async fn summary_survives_extreme_integers_without_overflow() {
    let store = Store::open_in_memory().unwrap();
    let state = Arc::new(AppState::new(store, ServerConfig::default()));
    let app = build_router(state);

    // Two events whose sum exceeds i64::MAX must not trigger SQLite integer overflow 500.
    let mut ev1 = sample_run_event(100, "abcdef1234567", "ai-review");
    ev1["durationMs"] = json!(i64::MAX);
    ev1["usage"]["usd"] = json!(1e308_f64);
    let mut ev2 = sample_run_event(101, "1234567abcdef", "ai-review");
    ev2["durationMs"] = json!(10);
    ev2["usage"]["usd"] = json!(1e308_f64);

    for ev in [&ev1, &ev2] {
        let (status, _) = response_json(
            app.clone()
                .oneshot(
                    Request::post("/v1/events")
                        .header("content-type", "application/json")
                        .body(Body::from(ev.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (status, summary) = response_json(
        app.oneshot(
            Request::get("/v1/events/summary?repository_id=1001")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["totalRuns"], 2);
    assert!(summary["totalDurationMs"].as_i64().unwrap() > 0);
    assert!(summary["totalUsd"].as_f64().is_some());
}
