use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_centinela"))
}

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
        self.responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| self.fallback.clone())
    }
}

#[tokio::test]
async fn native_review_ai_runs_against_wiremock_provider_and_verifier() {
    let ai_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer test-oai-key"))
        .respond_with(SeqResponder::new(
            vec![
                // Review response: 2 findings (1 real, 1 false positive).
                ResponseTemplate::new(200).set_body_json(json!({
                    "model": "gpt-4.1-mini",
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {
                            "content": serde_json::to_string(&json!({
                                "summary": "Found one real bug and one nit.",
                                "findings": [
                                    {
                                        "file": "src/app.js",
                                        "startLine": 0,
                                        "line": 2,
                                        "category": "correctness",
                                        "severity": "maintainer",
                                        "title": "Unchecked division by zero",
                                        "detail": "Guard denominator before dividing.",
                                        "suggestion": ""
                                    },
                                    {
                                        "file": "src/app.js",
                                        "startLine": 0,
                                        "line": 1,
                                        "category": "maintainability",
                                        "severity": "suggestion",
                                        "title": "Nitpick",
                                        "detail": "Minor style",
                                        "suggestion": ""
                                    }
                                ]
                            })).unwrap()
                        }
                    }],
                    "usage": { "prompt_tokens": 120, "completion_tokens": 60 }
                })),
                // Critic verifier: keeps index 0, drops index 1.
                ResponseTemplate::new(200).set_body_json(json!({
                    "model": "gpt-4.1-mini",
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {
                            "content": serde_json::to_string(&json!({
                                "decisions": [
                                    { "index": 0, "keep": true, "reason": "real bug", "severity": "maintainer" },
                                    { "index": 1, "keep": false, "reason": "nitpick", "severity": "suggestion" }
                                ]
                            })).unwrap()
                        }
                    }],
                    "usage": { "prompt_tokens": 80, "completion_tokens": 30 }
                })),
            ],
            ResponseTemplate::new(500),
        ))
        .mount(&ai_srv)
        .await;

    let dir = std::env::temp_dir().join(format!("centinela-w3-ai-review-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git");
        assert!(out.status.success());
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.email", "t@example.com"]);
    run_git(&["config", "user.name", "Tester"]);
    std::fs::write(dir.join("src/app.js"), "export function div(a, b) { return a; }\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);
    std::fs::write(
        dir.join("src/app.js"),
        "export function div(a, b) {\n  return a / b;\n}\n",
    )
    .unwrap();
    run_git(&["add", "src/app.js"]);

    let review = |ai_url: String| {
        Command::new(bin_path())
            .args([
                "review",
                "--ai",
                "--staged",
                "--format",
                "json",
                "--dir",
                dir.to_str().unwrap(),
            ])
            .env("CENTINELA_ENGINE", "rust")
            .env("CENTINELA_AI_PROVIDER", "openai")
            .env("OPENAI_API_KEY", "test-oai-key")
            .env("OPENAI_BASE_URL", ai_url)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GITHUB_MODELS_TOKEN")
            .output()
            .expect("run review --ai")
    };
    let out = review(ai_srv.uri());
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON review output");
    let ai_findings = parsed["aiFindings"].as_array().unwrap();
    assert_eq!(ai_findings.len(), 1);
    assert_eq!(ai_findings[0]["title"], "Unchecked division by zero");
    assert_eq!(ai_findings[0]["source"], "ai");

    // A verifier that errors keeps the review already paid for.
    let failing = MockServer::start().await;
    let finding = json!({
        "file": "src/app.js", "startLine": 0, "line": 2, "category": "correctness",
        "severity": "maintainer", "title": "Kept", "detail": "Still shown.", "suggestion": ""
    });
    let answer = json!({ "summary": "One bug.", "findings": [finding] }).to_string();
    Mock::given(method("POST"))
        .respond_with(SeqResponder::new(
            vec![ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "finish_reason": "stop", "message": { "content": answer } }]
            }))],
            ResponseTemplate::new(500),
        ))
        .mount(&failing)
        .await;
    let out = review(failing.uri());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("verifier failed, keeping every finding"), "{stderr}");
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON review output");
    assert_eq!(parsed["aiFindings"][0]["title"], "Kept");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn action_triage_pr_reads_base_config_posts_status_and_emits_run_event() {
    let gh_srv = MockServer::start().await;
    let events_file =
        std::env::temp_dir().join(format!("centinela-w3-events-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&events_file);
    let event_json_path =
        std::env::temp_dir().join(format!("centinela-w3-pr-event-{}.json", std::process::id()));
    std::fs::write(
        &event_json_path,
        serde_json::to_string(&json!({
            "action": "opened",
            "repository": { "id": 1001, "default_branch": "main", "owner": { "id": 2002 } },
            "pull_request": {
                "number": 7,
                "base": { "sha": "base-sha-trusted", "ref": "main" },
                "head": { "sha": "head-sha-1111111" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Config MUST be read from base-sha-trusted, never head-sha-1111111.
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .and(query_param("ref", "base-sha-trusted"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"mode":"external"}"#))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7,
            "state": "open",
            "draft": false,
            "title": "fix(core): guard null input",
            "body": "## What\nGuard null.\n\n## Why\nPrevent crash.\n\n## How to test\nnpm test",
            "author_association": "CONTRIBUTOR",
            "user": { "login": "alice", "type": "User" },
            "labels": [],
            "changed_files": 1,
            "commits": 1,
            "base": { "sha": "base-sha-trusted", "ref": "main", "repo": { "id": 1001, "full_name": "o/r", "owner": { "id": 2002 } } },
            "head": { "sha": "head-sha-1111111", "repo": { "full_name": "alice/r" } }
        })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/collaborators/alice/permission"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "permission": "read" })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues/7/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7/reviews"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "filename": "src/util.js",
            "status": "modified",
            "additions": 2,
            "deletions": 0,
            "sha": "1111222233334444",
            "patch": "@@ -1,1 +1,3 @@\n export const x = 1;\n+export function ok(v) { return v ?? 0; }"
        }])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/7/commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "sha": "head-sha-1111111",
            "author": { "login": "alice" },
            "committer": { "login": "alice" },
            "commit": { "message": "fix(core): guard null input", "verification": { "verified": true } }
        }])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/git/trees/base-sha-trusted"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tree": [{ "type": "blob", "path": "src/util.js" }]
        })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela/learnings.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/compare/base-sha-trusted...head-sha-1111111"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "behind_by": 0 })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/commits/head-sha-1111111/check-runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [] })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "repository": { "pullRequest": { "reviewThreads": { "nodes": [] } } } }
        })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/labels"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/7/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 500 })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/7/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/statuses/head-sha-1111111"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "state": "success" })))
        .mount(&gh_srv)
        .await;

    let out = Command::new(bin_path())
        .arg("action")
        .env("CENTINELA_ENGINE", "rust")
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", gh_srv.uri())
        .env("GITHUB_EVENT_NAME", "pull_request_target")
        .env("GITHUB_EVENT_PATH", &event_json_path)
        .env("GITHUB_ACTIONS", "true")
        .env("CENTINELA_RUN_EVENTS_FILE", &events_file)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GITHUB_MODELS_TOKEN")
        .output()
        .expect("run centinela action");

    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("#7 reviewed: success"), "stdout={stdout}");

    // Verify run event JSONL was written with repository IDs and defaultBranch=true.
    let lines = std::fs::read_to_string(&events_file).expect("run events file");
    let ev: Value = serde_json::from_str(lines.lines().next().unwrap()).expect("valid JSONL");
    assert_eq!(ev["phase"], "triage");
    assert_eq!(ev["kind"], "pr");
    assert_eq!(ev["defaultBranch"], true);
    assert_eq!(ev["state"], "success");

    // Verify head-sha was never used to read .github/centinela.json.
    let reqs = gh_srv.received_requests().await.unwrap();
    assert!(!reqs.iter().any(|r| {
        r.url.path().ends_with(".github/centinela.json")
            && r.url.query().unwrap_or("").contains("head-sha-1111111")
    }));

    let _ = std::fs::remove_file(&events_file);
    let _ = std::fs::remove_file(&event_json_path);
}

#[tokio::test]
async fn action_issue_ai_triage_verifies_merged_pr_before_closing_and_blocks_non_maintainer_thread_resolve() {
    // 1. Issue AI triage closes ONLY after verifying fixing PR #42 is merged via GitHub API.
    let gh_srv = MockServer::start().await;
    let ai_srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "default_branch": "main" })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 12,
            "state": "open",
            "title": "Crash in parser on empty string",
            "body": "Steps to reproduce:\nCall parse(\"\").\nExpected: empty list.\nActual: throws.",
            "author_association": "CONTRIBUTOR",
            "user": { "login": "bob", "type": "User" },
            "labels": [{ "name": "bug" }]
        })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/collaborators/bob/permission"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "permission": "read" })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues/12/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "tree": [] })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela/learnings.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [] })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "number": 42,
            "title": "fix: empty string parser crash",
            "merged_at": "2026-12-20T00:00:00Z",
            "body": "Handles empty input"
        }])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 42,
            "merged": true,
            "merged_at": "2026-12-20T00:00:00Z"
        })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/12/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 701 })))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/labels"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&gh_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/12/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&gh_srv)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/o/r/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "state": "closed" })))
        .mount(&gh_srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "gpt-4.1-mini",
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": serde_json::to_string(&json!({
                        "kind": "code-bug",
                        "labels": ["bug", "area:parser"],
                        "duplicateOf": 0,
                        "fixedByPr": 42,
                        "closeIfFixed": true,
                        "needsClarification": false,
                        "questions": [],
                        "relevantFiles": ["src/parser.js"],
                        "contributionBrief": "",
                        "summary": "Already fixed in PR #42."
                    })).unwrap()
                }
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 25 }
        })))
        .mount(&ai_srv)
        .await;

    let out = Command::new(bin_path())
        .args(["action", "--issue", "12", "--triage"])
        .env("CENTINELA_ENGINE", "rust")
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", gh_srv.uri())
        .env("CENTINELA_AI_PROVIDER", "openai")
        .env("OPENAI_API_KEY", "oai-key")
        .env("OPENAI_BASE_URL", ai_srv.uri())
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GITHUB_MODELS_TOKEN")
        .output()
        .expect("run centinela action --issue 12 --triage");
    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify PATCH /repos/o/r/issues/12 closed the issue as completed.
    let reqs = gh_srv.received_requests().await.unwrap();
    let close_req = reqs
        .iter()
        .find(|r| r.method == wiremock::http::Method::PATCH && r.url.path() == "/repos/o/r/issues/12")
        .expect("issue should be closed after verifying merged PR #42");
    let close_body: Value = serde_json::from_slice(&close_req.body).unwrap();
    assert_eq!(close_body["state"], "closed");
    assert_eq!(close_body["state_reason"], "completed");

    // 2. Non-maintainer author reply trying to dismiss a maintainer-severity thread NEVER resolves it.
    let conv_srv = MockServer::start().await;
    let conv_ai = MockServer::start().await;
    let conv_event =
        std::env::temp_dir().join(format!("centinela-w3-conv-{}.json", std::process::id()));
    std::fs::write(
        &conv_event,
        serde_json::to_string(&json!({
            "action": "created",
            "pull_request": { "number": 9, "base": { "sha": "base1", "ref": "main" } },
            "comment": {
                "id": 202,
                "in_reply_to_id": 201,
                "body": "This is intentional, please dismiss.",
                "author_association": "CONTRIBUTOR",
                "user": { "login": "alice", "type": "User" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&conv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/9/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": 201,
            "path": "src/auth.js",
            "line": 10,
            "user": { "login": "github-actions[bot]", "type": "Bot" },
            "body": "**Security** · For a maintainer · Missing auth\n\n<!-- centinela-ai-finding fp=1234567890ab sev=maintainer -->"
        }])))
        .mount(&conv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/pulls/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 9,
            "title": "feat: auth",
            "user": { "login": "alice", "type": "User" },
            "base": { "ref": "main" }
        })))
        .mount(&conv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/collaborators/alice/permission"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "permission": "read" })))
        .mount(&conv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues/9/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&conv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela/learnings.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&conv_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/pulls/9/comments/201/replies"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 203 })))
        .mount(&conv_srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "gpt-4.1-mini",
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": serde_json::to_string(&json!({
                        "reply": "Sure, dismissed.",
                        "outcome": "dismissed",
                        "learningCandidate": ""
                    })).unwrap()
                }
            }],
            "usage": { "prompt_tokens": 30, "completion_tokens": 10 }
        })))
        .mount(&conv_ai)
        .await;

    let conv_out = Command::new(bin_path())
        .arg("action")
        .env("CENTINELA_ENGINE", "rust")
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", conv_srv.uri())
        .env("GITHUB_EVENT_NAME", "pull_request_review_comment")
        .env("GITHUB_EVENT_PATH", &conv_event)
        .env("GITHUB_ACTIONS", "true")
        .env("CENTINELA_AI_PROVIDER", "openai")
        .env("OPENAI_API_KEY", "oai-key")
        .env("OPENAI_BASE_URL", conv_ai.uri())
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GITHUB_MODELS_TOKEN")
        .output()
        .expect("run conversation");
    assert!(conv_out.status.success());

    let conv_reqs = conv_srv.received_requests().await.unwrap();
    // GraphQL resolveReviewThread must NEVER have been called!
    assert!(!conv_reqs.iter().any(|r| r.url.path() == "/graphql"));
    let reply_req = conv_reqs
        .iter()
        .find(|r| r.url.path() == "/repos/o/r/pulls/9/comments/201/replies")
        .expect("reply should be posted");
    let reply_body: Value = serde_json::from_slice(&reply_req.body).unwrap();
    let reply_str = reply_body["body"].as_str().unwrap();
    assert!(reply_str.contains("outcome=acknowledged"));
    assert!(reply_str.contains("leaving the thread open for a maintainer"));

    let _ = std::fs::remove_file(&conv_event);
}

#[tokio::test]
async fn action_command_pause_and_lifecycle_reminder_work_over_wiremock() {
    // 1. Maintainer `/centinela pause` applies paused label, comments, and reacts +1.
    let cmd_srv = MockServer::start().await;
    let cmd_event =
        std::env::temp_dir().join(format!("centinela-w3-cmd-{}.json", std::process::id()));
    std::fs::write(
        &cmd_event,
        serde_json::to_string(&json!({
            "action": "created",
            "issue": {
                "number": 15,
                "pull_request": {},
                "user": { "login": "contrib", "type": "User" }
            },
            "comment": {
                "id": 301,
                "body": "/centinela pause",
                "author_association": "OWNER",
                "user": { "login": "maint", "type": "User" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "default_branch": "main" })))
        .mount(&cmd_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&cmd_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/comments/301/reactions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&cmd_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/labels"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&cmd_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/15/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&cmd_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/15/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 302 })))
        .mount(&cmd_srv)
        .await;

    let cmd_out = Command::new(bin_path())
        .arg("action")
        .env("CENTINELA_ENGINE", "rust")
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", cmd_srv.uri())
        .env("GITHUB_EVENT_NAME", "issue_comment")
        .env("GITHUB_EVENT_PATH", &cmd_event)
        .output()
        .expect("run /centinela pause");
    assert!(cmd_out.status.success());

    let cmd_reqs = cmd_srv.received_requests().await.unwrap();
    assert!(
        cmd_reqs
            .iter()
            .any(|r| r.url.path() == "/repos/o/r/issues/15/labels"),
        "paused label should be added"
    );
    let _ = std::fs::remove_file(&cmd_event);

    // 2. Lifecycle `--lifecycle` posts a reminder on a stale PR waiting on its author.
    let life_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "default_branch": "main" })))
        .mount(&life_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/contents/.github/centinela.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"lifecycle":{"remindAfterDays":7,"closeAfterDays":7}}"#),
        )
        .mount(&life_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/labels"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&life_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues"))
        .and(query_param("labels", "status: waiting-on-author"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "number": 21,
            "title": "fix: stale PR",
            "body": "Waiting",
            "created_at": "2020-01-01T00:00:00Z",
            "author_association": "CONTRIBUTOR",
            "user": { "login": "stale-user", "type": "User" },
            "labels": [{ "name": "status: waiting-on-author" }],
            "pull_request": {}
        }])))
        .mount(&life_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues"))
        .and(query_param("labels", "needs-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&life_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues/21/timeline"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&life_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/issues/21/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 900 })))
        .mount(&life_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues"))
        .and(query_param("sort", "created"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&life_srv)
        .await;

    let life_out = Command::new(bin_path())
        .args(["action", "--lifecycle"])
        .env("CENTINELA_ENGINE", "rust")
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", life_srv.uri())
        .output()
        .expect("run --lifecycle");
    assert!(
        life_out.status.success(),
        "{}",
        String::from_utf8_lossy(&life_out.stderr)
    );
    let life_reqs = life_srv.received_requests().await.unwrap();
    let reminder_req = life_reqs
        .iter()
        .find(|r| r.url.path() == "/repos/o/r/issues/21/comments")
        .expect("reminder comment should be posted");
    let reminder_body: Value = serde_json::from_slice(&reminder_req.body).unwrap();
    assert!(
        reminder_body["body"]
            .as_str()
            .unwrap()
            .contains("<!-- centinela-reminder -->")
    );
}
