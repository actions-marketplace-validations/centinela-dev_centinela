use centinela_github::client::{GitHubClient, with_thread_comments};
use centinela_github::cloud::{CloudReporter, cloud_target, run_reporters};
use centinela_github::event_policy::check_event_policy;
use centinela_github::oidc::{OidcEnv, actions_identity_token};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const REL: &str = ".github/workflows/centinela.yml";
const WORKFLOW: &str = "name: Centinela\non:\n  pull_request_target:\n    types: [opened]\n  issues:\n  schedule:\n    - cron: '23 9 * * *'\n";
const ALL_EVENTS: &[&str] = &["pull_request_target", "issues", "schedule"];

struct SeqResponder {
    responses: Mutex<Vec<ResponseTemplate>>,
    fallback: ResponseTemplate,
}

impl SeqResponder {
    fn new(mut responses: Vec<ResponseTemplate>, fallback: ResponseTemplate) -> Self {
        responses.reverse();
        Self {
            responses: Mutex::new(responses),
            fallback,
        }
    }
}

impl Respond for SeqResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let mut guard = self.responses.lock().unwrap();
        guard.pop().unwrap_or_else(|| self.fallback.clone())
    }
}

fn sample_policy(overrides: Value) -> Value {
    let mut base = json!({
        "id": 1,
        "name": "Allow Centinela events",
        "enforcement": "active",
        "conditions": { "workflow_path": { "include": [REL], "exclude": [] } },
        "rules": [{ "type": "restrict_action_events", "parameters": { "allowed_events": ALL_EVENTS } }],
    });
    if let (Some(b), Some(o)) = (base.as_object_mut(), overrides.as_object()) {
        for (k, v) in o {
            b.insert(k.clone(), v.clone());
        }
    }
    base
}

#[tokio::test]
async fn github_client_rest_pagination_graphql_and_comment_fallback() {
    let server = MockServer::start().await;
    let client = GitHubClient::with_base_url("gh-token", "o/r", "centinela", server.uri()).unwrap();

    // Paginated pull files with Link rel="next".
    let page2_url = format!("{}/repos/o/r/pulls/7/files?per_page=100&page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7/files"))
        .and(query_param("per_page", "100"))
        .and(header("authorization", "Bearer gh-token"))
        .and(header("x-github-api-version", "2022-11-28"))
        .and(header("user-agent", "centinela"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", format!("<{page2_url}>; rel=\"next\""))
                .set_body_json(json!([{ "filename": "a.rs" }])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7/files"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "filename": "b.rs" }])))
        .mount(&server)
        .await;

    let files = client.pull_files(7).await.unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["filename"], "a.rs");
    assert_eq!(files[1]["filename"], "b.rs");

    // Raw file read at base sha.
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .and(query_param("ref", "base-sha-1"))
        .and(header("accept", "application/vnd.github.raw+json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"mode\":\"team\"}"))
        .mount(&server)
        .await;
    let cfg = client.file_at(".github/centinela.json", "base-sha-1").await.unwrap();
    assert_eq!(cfg.as_deref(), Some("{\"mode\":\"team\"}"));

    // Upsert comment: PATCH returns 403 -> falls back to POST.
    Mock::given(method("PATCH"))
        .and(path("/repos/o/r/issues/comments/99"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/7/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 100 })))
        .mount(&server)
        .await;
    let comment_res = client.upsert_comment(7, Some(99), "hello").await.unwrap();
    assert_eq!(comment_res.data["id"], 100);

    // GraphQL review_threads deduplicates root + recent and resolve_review_thread resolves it.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(SeqResponder::new(
            vec![
                ResponseTemplate::new(200).set_body_json(json!({
                    "data": {
                        "repository": {
                            "pullRequest": {
                                "reviewThreads": {
                                    "nodes": [{
                                        "id": "T_1",
                                        "isResolved": false,
                                        "root": { "nodes": [{ "databaseId": 10, "body": "root" }] },
                                        "recent": { "nodes": [
                                            { "databaseId": 10, "body": "root" },
                                            { "databaseId": 11, "body": "reply" }
                                        ] }
                                    }]
                                }
                            }
                        }
                    }
                })),
                ResponseTemplate::new(200).set_body_json(json!({
                    "data": { "resolveReviewThread": { "thread": { "isResolved": true } } }
                })),
            ],
            ResponseTemplate::new(500),
        ))
        .mount(&server)
        .await;

    let resolved = client.resolve_review_thread_for_comment(7, 11).await.unwrap();
    assert!(resolved);

    // Standalone with_thread_comments deduplication check.
    let joined = with_thread_comments(json!({
        "id": "T_2",
        "root": { "nodes": [{ "databaseId": 1, "body": "a" }] },
        "recent": { "nodes": [{ "databaseId": 1, "body": "a" }, { "databaseId": 2, "body": "b" }] }
    }));
    assert_eq!(joined["comments"]["nodes"].as_array().unwrap().len(), 2);

    // Status description is truncated to 140 chars.
    Mock::given(method("POST"))
        .and(path("/repos/o/r/statuses/abc123"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "state": "success" })))
        .mount(&server)
        .await;
    let long_desc = "x".repeat(200);
    client.set_status("abc123", "success", &long_desc).await.unwrap();
    let reqs = server.received_requests().await.unwrap();
    let status_req = reqs
        .iter()
        .find(|r| r.url.path() == "/repos/o/r/statuses/abc123")
        .unwrap();
    let status_body: Value = serde_json::from_slice(&status_req.body).unwrap();
    assert_eq!(status_body["description"].as_str().unwrap().len(), 140);
}

#[tokio::test]
async fn oidc_requests_token_with_audience_and_bearer_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/token"))
        .and(query_param("v", "1"))
        .and(query_param("audience", "https://api.anthropic.com"))
        .and(header("authorization", "Bearer req-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": "jwt-123" })))
        .mount(&server)
        .await;

    let http = reqwest::Client::new();
    let env = OidcEnv::from_pairs(Some(&format!("{}/token?v=1", server.uri())), Some("req-tok"));
    let tok = actions_identity_token(&http, &env, "https://api.anthropic.com")
        .await
        .unwrap();
    assert_eq!(tok.as_deref(), Some("jwt-123"));
}

#[tokio::test]
async fn cloud_reporter_full_contract_over_wiremock() {
    // 1. Off unless URL is set.
    assert!(CloudReporter::from_env(None, OidcEnv::default()).is_none());
    assert!(CloudReporter::from_env(Some("   "), OidcEnv::default()).is_none());

    // 2. Unsafe URLs and credentials rejected before any request, without echoing secret.
    for bad in ["http://cloud.test", "cloud.test", "ftp://cloud.test"] {
        let err = cloud_target(bad).unwrap_err().to_string();
        assert!(err.contains("https URL"), "{bad}: {err}");
    }
    let cred_err = cloud_target("https://user:s3cret@cloud.test")
        .unwrap_err()
        .to_string();
    assert!(!cred_err.contains("s3cret"));
    assert!(cred_err.contains("credentials"));

    // 3. Path preservation and origin audience.
    for base in ["https://cloud.test/centinela", "https://cloud.test/centinela/"] {
        let target = cloud_target(base).unwrap();
        assert_eq!(target.endpoint.as_str(), "https://cloud.test/centinela/v1/events");
        assert_eq!(target.audience, "https://cloud.test");
    }
    assert_eq!(
        cloud_target("http://localhost:8787/x").unwrap().audience,
        "http://localhost:8787"
    );

    // 4. Successful delivery with minted OIDC token for the Cloud origin.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oidc"))
        .and(query_param("v", "1"))
        .and(query_param("audience", server.uri()))
        .and(header("authorization", "Bearer req-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": "signed-id" })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/base/v1/events"))
        .and(header("authorization", "Bearer signed-id"))
        .and(header("content-type", "application/json"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "status": "stored" })))
        .mount(&server)
        .await;

    let oidc = OidcEnv::from_pairs(Some(&format!("{}/oidc?v=1", server.uri())), Some("req-tok"));
    let reporter = CloudReporter::from_env(Some(&format!(" {}/base ", server.uri())), oidc.clone())
        .unwrap();
    reporter.report(&json!({ "schema": 1, "number": 9 })).await.unwrap();

    // Missing id-token permission is explained clearly.
    let no_oidc = CloudReporter::from_env(Some(&server.uri()), OidcEnv::default()).unwrap();
    let err = no_oidc.report(&json!({})).await.unwrap_err().to_string();
    assert!(err.contains("id-token"), "{err}");

    // 5. Refused delivery names safe reason without echoing arbitrary server text.
    let refuse_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oidc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": "tok" })))
        .mount(&refuse_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/events"))
        .respond_with(SeqResponder::new(
            vec![
                ResponseTemplate::new(403).set_body_json(json!({ "error": "owner-not-enrolled" })),
                ResponseTemplate::new(400).set_body_json(json!({ "error": "::error::x" })),
                ResponseTemplate::new(404).set_body_string("<html>"),
                ResponseTemplate::new(302).insert_header("location", "https://evil.example"),
            ],
            ResponseTemplate::new(201),
        ))
        .mount(&refuse_server)
        .await;
    let r_oidc = OidcEnv::from_pairs(Some(&format!("{}/oidc?v=1", refuse_server.uri())), Some("t"));
    let r = CloudReporter::from_env(Some(&refuse_server.uri()), r_oidc).unwrap();
    assert_eq!(
        r.report(&json!({})).await.unwrap_err().to_string(),
        "Centinela Cloud answered 403 (owner-not-enrolled)"
    );
    assert_eq!(
        r.report(&json!({})).await.unwrap_err().to_string(),
        "Centinela Cloud answered 400"
    );
    assert_eq!(
        r.report(&json!({})).await.unwrap_err().to_string(),
        "Centinela Cloud answered 404"
    );
    // Redirect is never followed and fails as a non-retryable answer.
    assert_eq!(
        r.report(&json!({})).await.unwrap_err().to_string(),
        "Centinela Cloud answered 302"
    );

    // 6. Retry-After seconds, HTTP-date, over-limit cap, and outage single-wait behavior.
    let retry_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oidc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": "tok" })))
        .mount(&retry_server)
        .await;
    let future_date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(6));
    Mock::given(method("POST"))
        .and(path("/v1/events"))
        .respond_with(SeqResponder::new(
            vec![
                ResponseTemplate::new(503)
                    .insert_header("retry-after", "5")
                    .set_body_json(json!({ "error": "unavailable" })),
                ResponseTemplate::new(429).insert_header("retry-after", "10"),
                ResponseTemplate::new(201),
                // Next call: HTTP date Retry-After.
                ResponseTemplate::new(503).insert_header("retry-after", future_date),
                ResponseTemplate::new(201),
                // Next calls: over-limit retry-after (30s) marks down without waiting,
                // second event fails immediately without waiting, third recovers.
                ResponseTemplate::new(503)
                    .insert_header("retry-after", "30")
                    .set_body_json(json!({ "error": "unavailable" })),
                ResponseTemplate::new(503).set_body_json(json!({ "error": "unavailable" })),
                ResponseTemplate::new(201),
            ],
            ResponseTemplate::new(201),
        ))
        .mount(&retry_server)
        .await;

    let rt_oidc = OidcEnv::from_pairs(Some(&format!("{}/oidc?v=1", retry_server.uri())), Some("t"));
    let rt = CloudReporter::from_env(Some(&retry_server.uri()), rt_oidc).unwrap();

    let waits = Arc::new(Mutex::new(Vec::<u64>::new()));
    let w1 = waits.clone();
    rt.report_with(&json!({ "n": 1 }), || 0, move |ms| {
        w1.lock().unwrap().push(ms);
        async {}
    })
    .await
    .unwrap();
    assert_eq!(*waits.lock().unwrap(), vec![5_000, 10_000]);

    waits.lock().unwrap().clear();
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let w2 = waits.clone();
    rt.report_with(&json!({ "n": 2 }), move || now_ms, move |ms| {
        w2.lock().unwrap().push(ms);
        async {}
    })
    .await
    .unwrap();
    {
        let recorded = waits.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0] > 4_000 && recorded[0] <= 7_000, "{:?}", recorded);
    }

    waits.lock().unwrap().clear();
    let w3 = waits.clone();
    let e1 = rt
        .report_with(&json!({ "n": 3 }), || 0, move |ms| {
            w3.lock().unwrap().push(ms);
            async {}
        })
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(e1, "Centinela Cloud answered 503 (unavailable)");
    let w4 = waits.clone();
    let e2 = rt
        .report_with(&json!({ "n": 4 }), || 0, move |ms| {
            w4.lock().unwrap().push(ms);
            async {}
        })
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(e2, "Centinela Cloud answered 503 (unavailable)");
    assert!(waits.lock().unwrap().is_empty());
    rt.report_with(&json!({ "n": 5 }), || 0, |_| async {}).await.unwrap();

    // 7. Failing reporter does not skip other reporters.
    let seen = Arc::new(Mutex::new(Vec::<u64>::new()));
    let seen_clone = seen.clone();
    type BoxedReporter = Box<
        dyn FnOnce(Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>>>>,
    >;
    let reporters: Vec<BoxedReporter> = vec![
        Box::new(|_| Box::pin(async { Err("disk full".to_owned()) })),
        Box::new(move |ev| {
            let s = seen_clone.clone();
            Box::pin(async move {
                s.lock().unwrap().push(ev["number"].as_u64().unwrap());
                Ok(())
            })
        }),
    ];
    let err = run_reporters(reporters, &json!({ "number": 9 }))
        .await
        .unwrap_err();
    assert_eq!(err, "disk full");
    assert_eq!(*seen.lock().unwrap(), vec![9]);
}

#[tokio::test]
async fn event_policy_covers_all_wiremock_contracts() {
    // 1. Workflow without pull_request_target is skipped without API calls.
    let server = MockServer::start().await;
    let client = GitHubClient::with_base_url("tok", "o/r", "centinela", server.uri()).unwrap();
    assert!(check_event_policy(&client, REL, "on:\n  pull_request:\n").await.is_none());
    assert!(server.received_requests().await.unwrap().is_empty());

    // 2. Private repository passes with a single repo metadata call.
    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "o/r",
            "visibility": "private"
        })))
        .mount(&server)
        .await;
    let priv_res = check_event_policy(&client, REL, WORKFLOW).await.unwrap();
    assert_eq!(priv_res.status, "ok");

    // 3. Public repo: active policy without inline rules triggers detail fetch and passes.
    let s2 = MockServer::start().await;
    let c2 = GitHubClient::with_base_url("tok", "o/r", "centinela", s2.uri()).unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "o/r",
            "visibility": "public"
        })))
        .mount(&s2)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/policies"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "policies": [{ "id": 1, "name": "Allow Centinela events", "enforcement": "active" }]
        })))
        .mount(&s2)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/policies/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_policy(json!({}))))
        .mount(&s2)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/workflows/centinela.yml/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "workflow_runs": [
                { "status": "in_progress" },
                { "status": "completed", "conclusion": "startup_failure", "created_at": "2026-12-17T19:51:56Z" }
            ]
        })))
        .mount(&s2)
        .await;
    let ok_res = check_event_policy(&c2, REL, WORKFLOW).await.unwrap();
    assert_eq!(ok_res.status, "ok", "{}", ok_res.detail);
    assert!(ok_res.detail.contains("o/r is public and policy \"Allow Centinela events\" allows pull_request_target"));
    assert!(ok_res.detail.contains("ended in startup_failure; if GitHub blocked it"));
    assert!(ok_res.detail.ends_with("Organization policies were not checked."));

    // 4. Narrow policy missing `schedule` warns, and control characters in policy name are escaped.
    let s3 = MockServer::start().await;
    let c3 = GitHubClient::with_base_url("tok", "o/r", "centinela", s3.uri()).unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "o/r",
            "visibility": "public"
        })))
        .mount(&s3)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/policies"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "policies": [
                sample_policy(json!({ "name": "x\n✔ ok\u{001b}[2K" })),
                sample_policy(json!({
                    "id": 2,
                    "name": "Org",
                    "conditions": {},
                    "rules": [{ "type": "restrict_action_events", "parameters": { "allowed_events": ["pull_request_target", "issues"] } }]
                }))
            ]
        })))
        .mount(&s3)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/workflows/centinela.yml/runs"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&s3)
        .await;
    let warn_res = check_event_policy(&c3, REL, WORKFLOW).await.unwrap();
    assert_eq!(warn_res.status, "warn");
    assert!(warn_res.detail.contains("policy \"Org\" does not list `schedule`"));
    assert!(!warn_res.detail.contains('\n'));
    assert!(!warn_res.detail.contains('\u{001b}'));

    // 5. Fail-closed on 403 policies and 500 runs.
    let s4 = MockServer::start().await;
    let c4 = GitHubClient::with_base_url("tok", "o/r", "centinela", s4.uri()).unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "o/r",
            "visibility": "public"
        })))
        .mount(&s4)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/policies"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&s4)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/actions/workflows/centinela.yml/runs"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&s4)
        .await;
    let err_res = check_event_policy(&c4, REL, WORKFLOW).await.unwrap();
    assert_eq!(err_res.status, "warn");
    assert!(err_res.detail.contains("HTTP 403; reading them needs admin access"));
    assert!(err_res.detail.contains("Recent runs not checked (GitHub answered HTTP 500)"));
}

#[tokio::test]
async fn enterprise_server_threads_use_the_graphql_endpoint_beside_rest() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "repository": { "pullRequest": { "reviewThreads": { "nodes": [{
                    "id": "T1", "isResolved": false,
                    "root": { "nodes": [] }, "recent": { "nodes": [] }
                }] } } },
                "resolveReviewThread": { "thread": { "isResolved": true } }
            }
        })))
        .mount(&srv)
        .await;
    let base = format!("{}/api/v3", srv.uri());
    let client = GitHubClient::with_base_url("tok", "o/r", "centinela", base).unwrap();
    assert_eq!(client.review_threads(7).await.unwrap().len(), 1);
    assert!(client.resolve_review_thread("T1").await.unwrap());
}
