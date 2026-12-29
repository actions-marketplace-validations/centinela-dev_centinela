use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use centinela_core::run_event::build_run_event;
use centinela_server::oidc::{JwksFuture, JwksSource, OidcSettings, OidcVerifier};
use centinela_server::storage::Store;
use centinela_server::{AppState, ServerConfig, build_router};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents};
use ring::{hmac, signature::KeyPair};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tower::ServiceExt;

const AUDIENCE: &str = "https://centinela.test";
const MINUTE: i64 = 60;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// A key made only for these tests; nothing trusts it.
static TEST_KEY: LazyLock<RsaKeyPair> = LazyLock::new(|| {
    RsaKeyPair::from_pkcs8(include_bytes!("fixtures/test-only-rsa-private-key.pk8")).unwrap()
});

fn public_key() -> RsaPublicKeyComponents<Vec<u8>> {
    TEST_KEY.public_key().into()
}

/// Stands in for GitHub: serves the test key as `key-1`, then `key-2` once rotated.
#[derive(Clone, Default)]
struct FakeGithub {
    rotated: Arc<AtomicBool>,
    down: Arc<AtomicBool>,
    fetches: Arc<AtomicUsize>,
}

impl FakeGithub {
    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

impl JwksSource for FakeGithub {
    fn fetch(&self) -> JwksFuture<'_> {
        Box::pin(async {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            // Lets other requests run while the download is in progress.
            tokio::task::yield_now().await;
            if self.down.load(Ordering::SeqCst) {
                tokio::time::sleep(DOWNLOAD_TIMEOUT).await;
                return Err("down for the test".to_owned());
            }
            let kid = if self.rotated.load(Ordering::SeqCst) { "key-2" } else { "key-1" };
            let RsaPublicKeyComponents { n, e } = public_key();
            let key = json!({
                "kty": "RSA", "alg": "RS256", "use": "sig", "kid": kid,
                "n": URL_SAFE_NO_PAD.encode(n), "e": URL_SAFE_NO_PAD.encode(e),
            });
            Ok(json!({ "keys": [key] }).to_string().into_bytes())
        })
    }
}

fn app(github: &FakeGithub, api_token: Option<&str>) -> Router {
    let settings = OidcSettings { audience: AUDIENCE.to_owned(), owner_ids: [42].into() };
    let config = ServerConfig { api_token: api_token.map(str::to_owned), webhook_secret: None };
    let state = AppState::new(Store::open_in_memory().unwrap(), config)
        .with_oidc(OidcVerifier::new(settings, github.clone()));
    build_router(Arc::new(state))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn claims() -> Value {
    json!({
        "iss": "https://token.actions.githubusercontent.com",
        "aud": AUDIENCE,
        "sub": "repo:octo-org/octo-repo:ref:refs/heads/main",
        "repository_id": "1001",
        "repository_owner_id": "42",
        "iat": now(),
        "nbf": now() - 10 * MINUTE,
        "exp": now() + 5 * MINUTE,
    })
}

fn claims_with(name: &str, value: impl Into<Value>) -> Value {
    let mut claims = claims();
    claims[name] = value.into();
    claims
}

fn signing_input(header: &Value, claims: &Value) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    format!("{}.{}", part(header), part(claims))
}

fn with_signature(input: String, signature: &[u8]) -> String {
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

fn sign_as(kid: &str, claims: &Value) -> String {
    let input = signing_input(&json!({ "alg": "RS256", "typ": "JWT", "kid": kid }), claims);
    let mut signature = vec![0; TEST_KEY.public().modulus_len()];
    TEST_KEY
        .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut signature)
        .unwrap();
    with_signature(input, &signature)
}

fn sign(claims: &Value) -> String {
    sign_as("key-1", claims)
}

fn event(repository: Value) -> Value {
    build_run_event(&json!({
        "phase": "ai-review", "kind": "pr", "number": 10, "headSha": "abcdef1234567",
        "repository": repository, "defaultBranch": true,
        "engine": { "version": "1.16.3", "rules": "deadbeef" },
        "author": { "association": "CONTRIBUTOR", "maintainer": false },
        "language": "en", "mode": "review", "profile": "default",
        "state": "success", "outcome": "ok", "approved": false,
        "status": [], "findings": [], "resolved": 0,
        "size": { "label": "M", "lines": 120 }, "usage": [],
        "startedAt": 1_796_000_000_000_i64, "endedAt": 1_796_000_002_500_i64
    }))
    .expect("valid run event")
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn post_event(app: &Router, token: &str, repository: Value) -> (StatusCode, Value) {
    let request = Request::post("/v1/events")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(event(repository).to_string()))
        .unwrap();
    send(app, request).await
}

async fn post(app: &Router, token: &str) -> (StatusCode, Value) {
    post_event(app, token, json!({ "id": 1001, "ownerId": 42 })).await
}

#[tokio::test]
async fn a_valid_github_token_can_post_events_of_its_repository() {
    let github = FakeGithub::default();
    let app = app(&github, None);
    assert_eq!(post(&app, &sign(&claims())).await.0, StatusCode::CREATED);

    // Runner and server clocks may differ a little.
    let late = claims_with("exp", now() - MINUTE / 2);
    assert_eq!(post(&app, &sign(&late)).await.0, StatusCode::OK);
    let early = claims_with("iat", now() + MINUTE / 2);
    assert_eq!(post(&app, &sign(&early)).await.0, StatusCode::OK);
    assert_eq!(github.fetches(), 1);
}

#[tokio::test]
async fn a_token_that_github_did_not_sign_is_rejected() {
    let app = app(&FakeGithub::default(), None);
    let rs256 = json!({ "alg": "RS256", "kid": "key-1" });
    let other_claims = sign(&claims_with("repository_id", "7"));
    let borrowed = other_claims.rsplit_once('.').unwrap().1;
    let none = signing_input(&json!({ "alg": "none", "kid": "key-1" }), &claims());
    let hs256 = signing_input(&json!({ "alg": "HS256", "kid": "key-1" }), &claims());
    let modulus = hmac::Key::new(hmac::HMAC_SHA256, &public_key().n);
    let hmac_tag = hmac::sign(&modulus, hs256.as_bytes());
    // The RSA signature is genuine here, so only the pinned algorithm can refuse it.
    let relabeled = {
        let input = signing_input(&json!({ "alg": "RS512", "kid": "key-1" }), &claims());
        let mut signature = vec![0; TEST_KEY.public().modulus_len()];
        let rng = SystemRandom::new();
        TEST_KEY.sign(&RSA_PKCS1_SHA256, &rng, input.as_bytes(), &mut signature).unwrap();
        with_signature(input, &signature)
    };

    for (case, token) in [
        ("another token's signature", format!("{}.{borrowed}", signing_input(&rs256, &claims()))),
        ("empty signature", format!("{}.", signing_input(&rs256, &claims()))),
        ("alg none", format!("{none}.")),
        ("HS256 with the public key", with_signature(hs256, hmac_tag.as_ref())),
        ("another alg label", relabeled),
        ("extra part", format!("{}.x", sign(&claims()))),
        ("not a JWT", "a.b.c".to_owned()),
        ("empty", String::new()),
    ] {
        let (status, body) = post(&app, &token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{case}");
        assert_eq!(body["error"], "unauthorized", "{case}");
    }
}

#[tokio::test]
async fn a_signed_token_with_wrong_claims_is_rejected() {
    let app = app(&FakeGithub::default(), None);
    for (name, value) in [
        ("iss", json!("https://token.actions.githubusercontent.com.evil.test")),
        ("aud", json!("https://api.anthropic.com")),
        ("aud", json!("https://centinela.test/")),
        ("aud", json!([AUDIENCE, "https://other.test"])),
        ("exp", json!(now() - 2 * MINUTE)),
        ("nbf", json!(now() + 2 * MINUTE)),
        ("iat", json!(now() + 2 * MINUTE)),
        ("exp", Value::Null),
        ("repository_id", Value::Null),
        ("repository_id", json!("0")),
    ] {
        let (status, body) = post(&app, &sign(&claims_with(name, value.clone()))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name} {value}");
        assert_eq!(body["error"], "unauthorized", "{name} {value}");
    }

    let (status, body) = post(&app, &sign(&claims_with("repository_owner_id", "43"))).await;
    assert_eq!((status, &body["error"]), (StatusCode::FORBIDDEN, &json!("owner-not-allowed")));
}

#[tokio::test]
async fn a_repository_cannot_report_for_another_one() {
    let app = app(&FakeGithub::default(), None);
    let token = sign(&claims());
    for repository in [
        json!({ "id": 1002, "ownerId": 42 }),
        json!({ "id": 1001, "ownerId": 43 }),
        Value::Null,
    ] {
        let (status, body) = post_event(&app, &token, repository.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{repository}");
        assert_eq!(body["error"], "repository-mismatch", "{repository}");
    }
}

/// Posts all tokens at once and returns the statuses.
async fn post_together(app: &Router, tokens: Vec<String>) -> Vec<StatusCode> {
    let requests = tokens.into_iter().map(|token| {
        let app = app.clone();
        tokio::spawn(async move { post(&app, &token).await.0 })
    });
    let mut statuses = Vec::new();
    for request in requests.collect::<Vec<_>>() {
        statuses.push(request.await.unwrap());
    }
    statuses
}

fn forged_tokens() -> Vec<String> {
    (0..20).map(|i| sign_as(&format!("forged-{i}"), &claims())).collect()
}

/// Moves the paused clock, running whatever is due on the way.
async fn wait_secs(secs: u64) {
    tokio::time::sleep(Duration::from_secs(secs)).await;
}

#[tokio::test(start_paused = true)]
async fn unknown_keys_refetch_at_a_limited_rate_and_find_a_rotated_key() {
    let github = FakeGithub::default();
    let app = app(&github, None);
    assert_eq!(post(&app, &sign(&claims())).await.0, StatusCode::CREATED);

    // Only the request that downloaded the keys knows that its key does not exist.
    wait_secs(31).await;
    let statuses = post_together(&app, forged_tokens()).await;
    let count = |wanted| statuses.iter().filter(|status| **status == wanted).count();
    assert_eq!(count(StatusCode::UNAUTHORIZED), 1);
    assert_eq!(count(StatusCode::SERVICE_UNAVAILABLE), 19);
    assert_eq!(github.fetches(), 2);

    github.rotated.store(true, Ordering::SeqCst);
    let rotated = sign_as("key-2", &claims());
    assert_eq!(post(&app, &rotated).await.0, StatusCode::SERVICE_UNAVAILABLE);
    wait_secs(31).await;
    assert_eq!(post(&app, &rotated).await.0, StatusCode::OK);
    assert_eq!(github.fetches(), 3);

    // A key GitHub withdrew stops working.
    wait_secs(31).await;
    assert_eq!(post(&app, &sign(&claims())).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test(start_paused = true)]
async fn a_failed_first_download_is_retried_soon_but_not_by_every_request() {
    let github = FakeGithub::default();
    let app = app(&github, None);
    let token = sign(&claims());
    github.down.store(true, Ordering::SeqCst);

    let (status, body) = post(&app, &token).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "oidc-unavailable");
    let started = tokio::time::Instant::now();
    let statuses = post_together(&app, forged_tokens()).await;
    assert_eq!(statuses, [StatusCode::SERVICE_UNAVAILABLE; 20]);
    assert_eq!(github.fetches(), 1);

    // Requests that waited for a download that failed do not start their own.
    wait_secs(2).await;
    assert_eq!(post_together(&app, forged_tokens()).await, [StatusCode::SERVICE_UNAVAILABLE; 20]);
    assert_eq!(github.fetches(), 2);
    assert!(started.elapsed() < Duration::from_secs(2) + 2 * DOWNLOAD_TIMEOUT);

    // The reporters try again after 2 s.
    github.down.store(false, Ordering::SeqCst);
    wait_secs(2).await;
    assert_eq!(post(&app, &token).await.0, StatusCode::CREATED);
}

#[tokio::test(start_paused = true)]
async fn keys_are_renewed_early_and_never_used_past_their_maximum_age() {
    let github = FakeGithub::default();
    let app = app(&github, None);
    let token = sign(&claims());
    assert_eq!(post(&app, &token).await.0, StatusCode::CREATED);

    // A failing early renewal neither rejects nor delays a token whose key is still valid.
    github.down.store(true, Ordering::SeqCst);
    wait_secs(31 * 60).await;
    let started = tokio::time::Instant::now();
    assert_eq!(post_together(&app, vec![token.clone(); 20]).await, [StatusCode::OK; 20]);
    assert!(started.elapsed() < Duration::from_secs(1));
    wait_secs(7).await;
    assert_eq!(github.fetches(), 2);

    github.down.store(false, Ordering::SeqCst);
    assert_eq!(post(&app, &token).await.0, StatusCode::OK);
    wait_secs(1).await;
    assert_eq!(github.fetches(), 3);

    // The renewal succeeded, so the maximum age counts from it.
    github.down.store(true, Ordering::SeqCst);
    wait_secs(59 * 60).await;
    assert_eq!(post(&app, &token).await.0, StatusCode::OK);
    wait_secs(2 * 60).await;
    assert_eq!(post(&app, &token).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_client_that_disconnects_does_not_cancel_the_key_download() {
    let github = FakeGithub::default();
    let app = app(&github, None);
    let token = sign(&claims());
    let mut request = Box::pin(post(&app, &token));
    // The first poll reaches the download; dropping the request then is a disconnect.
    let first_poll = std::future::poll_fn(|cx| Poll::Ready(request.as_mut().poll(cx))).await;
    assert!(first_poll.is_pending());
    drop(request);

    assert_eq!(post(&app, &token).await.0, StatusCode::CREATED);
    assert_eq!(github.fetches(), 1);
}

#[tokio::test]
async fn the_static_token_still_works_and_oidc_opens_no_other_route() {
    let github = FakeGithub::default();
    let oidc_token = sign(&claims());
    let summary = |token: Option<&str>| {
        let request = Request::get("/v1/events/summary").header("host", "127.0.0.1:8787");
        let request = match token {
            Some(token) => request.header("authorization", format!("Bearer {token}")),
            None => request,
        };
        request.body(Body::empty()).unwrap()
    };
    let check_config = |token: &str| {
        let request = Request::post("/v1/check-config").header("host", "127.0.0.1:8787");
        let request = request.header("authorization", format!("Bearer {token}"));
        request.body(Body::from("{}")).unwrap()
    };

    let both = app(&github, Some("static-token"));
    assert_eq!(post(&both, "static-token").await.0, StatusCode::CREATED);
    assert_eq!(github.fetches(), 0);
    assert_eq!(post(&both, &oidc_token).await.0, StatusCode::OK);
    assert_eq!(send(&both, summary(Some("static-token"))).await.0, StatusCode::OK);
    assert_eq!(send(&both, check_config("static-token")).await.0, StatusCode::OK);
    assert_eq!(send(&both, summary(Some(&oidc_token))).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&both, check_config(&oidc_token)).await.0, StatusCode::UNAUTHORIZED);

    // Without a static token a loopback request is refused too: a proxy may have sent it.
    let only_oidc = app(&github, None);
    for request in [summary(None), summary(Some(&oidc_token)), check_config(&oidc_token)] {
        let (status, body) = send(&only_oidc, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "api-token-required");
    }
    let no_token = Request::post("/v1/events").header("host", "127.0.0.1:8787");
    let no_token = no_token.body(Body::from(event(Value::Null).to_string())).unwrap();
    assert_eq!(send(&only_oidc, no_token).await.0, StatusCode::UNAUTHORIZED);
}
