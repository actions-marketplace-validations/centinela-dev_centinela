use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use centinela_core::run_event::build_run_event;
use centinela_server::auth::sign_github_payload;
use centinela_server::storage::{Store, SummaryFilter};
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
                    .header("host", "localhost")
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
                .header("host", "localhost")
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
                        .header("host", "localhost")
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
                .header("host", "localhost")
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

fn open_app(webhook_secret: Option<&str>) -> axum::Router {
    build_router(Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        ServerConfig {
            api_token: None,
            webhook_secret: webhook_secret.map(str::to_owned),
        },
    )))
}

async fn send(app: &axum::Router, mut request: Request<Body>) -> (StatusCode, Value) {
    let host = "127.0.0.1:8787".parse().unwrap();
    request.headers_mut().entry("host").or_insert(host);
    response_json(app.clone().oneshot(request).await.unwrap()).await
}

fn post_event(event: &Value, key: Option<&str>) -> Request<Body> {
    let mut request = Request::post("/v1/events");
    if let Some(key) = key {
        request = request.header("x-idempotency-key", key);
    }
    request.body(Body::from(event.to_string())).unwrap()
}

#[tokio::test]
async fn an_idempotency_key_belongs_to_one_repository_and_one_payload() {
    let app = open_app(None);
    let first = sample_run_event(10, "abcdef1234567", "triage");
    let mut other_repo = first.clone();
    other_repo["repository"]["id"] = json!(2002);

    assert_eq!(send(&app, post_event(&first, Some("k"))).await.0, StatusCode::CREATED);
    assert_eq!(send(&app, post_event(&other_repo, Some("k"))).await.0, StatusCode::CREATED);

    let (status, body) = send(&app, post_event(&first, Some("k"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deduplicated"], true);

    let mut other_model = first.clone();
    other_model["usage"]["models"] = json!(["gpt-6-luna"]);
    for changed in [sample_run_event(11, "abcdef1234567", "triage"), other_model] {
        let (status, body) = send(&app, post_event(&changed, Some("k"))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "idempotency-conflict");
    }

    let summary = Request::get("/v1/events/summary?repository_id=2002");
    let (_, summary) = send(&app, summary.body(Body::empty()).unwrap()).await;
    assert_eq!(summary["totalRuns"], 1);
}

#[tokio::test]
async fn the_total_cost_is_unknown_when_a_run_has_no_known_price() {
    let app = open_app(None);
    let get_summary = || Request::get("/v1/events/summary").body(Body::empty()).unwrap();

    let mut without_ai = sample_run_event(1, "abcdef1234567", "triage");
    without_ai["usage"] = Value::Null;
    send(&app, post_event(&without_ai, None)).await;
    send(&app, post_event(&sample_run_event(2, "abcdef1234567", "ai-review"), None)).await;
    let (_, summary) = send(&app, get_summary()).await;
    assert!(summary["totalUsd"].as_f64().unwrap() > 0.0);
    assert_eq!(summary["unpricedRuns"], 0);

    let mut unpriced = sample_run_event(3, "abcdef1234567", "ai-review");
    unpriced["usage"]["usd"] = Value::Null;
    send(&app, post_event(&unpriced, None)).await;
    let (_, summary) = send(&app, get_summary()).await;
    assert_eq!(summary["totalUsd"], Value::Null);
    assert_eq!(summary["unpricedRuns"], 1);
}

#[tokio::test]
async fn check_config_limits_how_many_patterns_it_analyzes() {
    let app = open_app(None);
    let config = |count: usize| {
        let rule = json!({ "id": "r", "severity": "suggestion", "message": "m", "pattern": "a?" });
        let body = json!({ "rules": { "custom": vec![rule; count] } }).to_string();
        Request::post("/v1/check-config").body(Body::from(body)).unwrap()
    };

    assert_eq!(send(&app, config(100)).await.0, StatusCode::OK);
    let (status, body) = send(&app, config(101)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "too-many-rules");
}

#[tokio::test]
async fn a_webhook_keeps_no_text_the_caller_chose() {
    let app = open_app(Some("whsec"));
    for (event, action, kept) in [
        ("pull_request", "review_requested", json!("review_requested")),
        ("pull_request", "alice said hello", Value::Null),
        ("repository_dispatch", "deploy_for_alice", Value::Null),
    ] {
        let payload = json!({ "action": action }).to_string();
        let request = Request::post("/webhooks/github")
            .header("x-github-event", event)
            .header("x-github-delivery", action)
            .header("x-hub-signature-256", sign_github_payload("whsec", payload.as_bytes()))
            .body(Body::from(payload))
            .unwrap();
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["event"], event);
        assert_eq!(body["action"], kept, "{event} {action}");
    }
}

#[tokio::test]
async fn a_slow_config_check_does_not_hold_up_other_requests() {
    let app = open_app(None);
    let pattern = "a?".repeat(400);
    let rule = json!({ "id": "r", "severity": "suggestion", "message": "m", "pattern": pattern });
    let config = json!({ "rules": { "custom": vec![rule; 10] } }).to_string();

    // One runtime thread: a check on it would finish before /healthz could answer.
    tokio::select! {
        biased;
        _ = send(&app, Request::post("/v1/check-config").body(Body::from(config)).unwrap()) => {
            panic!("the config check ran on the async thread");
        }
        (status, _) = send(&app, Request::get("/healthz").body(Body::empty()).unwrap()) => {
            assert_eq!(status, StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn without_a_token_the_api_ignores_requests_from_web_pages() {
    let event = sample_run_event(1, "abcdef1234567", "triage").to_string();
    let post = |host: &str, origin: Option<&str>, token: Option<&str>| {
        let mut request = Request::post("/v1/events").header("host", host);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::from(event.clone())).unwrap()
    };

    let app = open_app(None);
    for request in [
        post("127.0.0.1:8787", Some("https://evil.test"), None),
        post("evil.test:8787", None, None),
    ] {
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "local-requests-only");
    }
    for path in ["/v1/events/summary", "/v1/check-config"] {
        let method = if path.ends_with("summary") { "GET" } else { "POST" };
        let request = Request::builder().method(method).uri(path).header("host", "evil.test");
        let (status, _) = send(&app, request.body(Body::from("{}")).unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let health = Request::get("/healthz").header("host", "evil.test");
    assert_eq!(send(&app, health.body(Body::empty()).unwrap()).await.0, StatusCode::OK);

    let config = ServerConfig { api_token: Some("t".to_owned()), webhook_secret: None };
    let with_token = build_router(Arc::new(AppState::new(Store::open_in_memory().unwrap(), config)));
    let request = post("centinela.example", Some("https://dash.example"), Some("t"));
    assert_eq!(send(&with_token, request).await.0, StatusCode::CREATED);
}

#[cfg(unix)]
#[test]
fn sigterm_shuts_down_server_gracefully() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct ServerGuard {
        child: Option<Child>,
        tmp_dir: PathBuf,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.tmp_dir);
        }
    }

    let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = probe.local_addr().unwrap();
    drop(probe);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!(
        "centinela-sigterm-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("events.db");

    let child = Command::new(env!("CARGO_BIN_EXE_centinela-server"))
        .env_remove("CENTINELA_API_TOKEN")
        .env_remove("CENTINELA_OIDC_OWNER_IDS")
        .env_remove("CENTINELA_PUBLIC_URL")
        .env_remove("CENTINELA_WEBHOOK_SECRET")
        .env("CENTINELA_SERVER_ADDR", addr.to_string())
        .env("CENTINELA_DB_PATH", &db_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn centinela-server");
    let mut guard = ServerGuard {
        child: Some(child),
        tmp_dir,
    };

    let read_stderr = |child: &mut Child| -> String {
        let mut buf = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut buf);
        }
        buf
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Some(status) = guard
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .expect("poll child during startup")
        {
            let stderr = read_stderr(guard.child.as_mut().unwrap());
            panic!("centinela-server exited early with {status:?}: {stderr}");
        }
        if let Ok(mut stream) = TcpStream::connect(addr) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let req = format!("GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            if stream.write_all(req.as_bytes()).is_ok() {
                let mut resp = String::new();
                if stream.read_to_string(&mut resp).is_ok() && resp.contains("200 OK") {
                    ready = true;
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "centinela-server did not become ready on {addr}");

    // Commit a WAL write before SIGTERM so shutdown and reopen verify real event persistence.
    let body = sample_run_event(77, "abcdef1234567", "ai-review").to_string();
    let mut post_stream = TcpStream::connect(addr).expect("connect for event write");
    let _ = post_stream.set_read_timeout(Some(Duration::from_secs(2)));
    let post_req = format!(
        "POST /v1/events HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    post_stream
        .write_all(post_req.as_bytes())
        .expect("write POST /v1/events");
    let mut post_resp = String::new();
    post_stream
        .read_to_string(&mut post_resp)
        .expect("read POST /v1/events response");
    assert!(
        post_resp.contains("201 Created"),
        "expected 201 Created before SIGTERM, got: {post_resp}"
    );

    let pid = guard.child.as_ref().unwrap().id();
    let kill_status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(kill_status.success());

    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = guard
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .expect("poll child")
        {
            break status;
        }
        if Instant::now() >= exit_deadline {
            panic!("centinela-server did not exit cleanly after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut exited = guard.child.take().unwrap();
    let stderr = read_stderr(&mut exited);
    assert!(
        status.success(),
        "expected exit 0 on SIGTERM, got {status:?}: {stderr}"
    );

    // Verify SQLite WAL reopens cleanly and retains the committed event after graceful shutdown.
    let reopened = Store::open_file(&db_path).expect("reopen sqlite after SIGTERM");
    reopened.ping().expect("ping reopened sqlite");
    let summary = reopened
        .summarize_events(&SummaryFilter::default())
        .expect("summarize reopened sqlite");
    assert_eq!(summary.total_runs, 1);
}
