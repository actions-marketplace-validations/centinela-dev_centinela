//! Behavior `centinela action` must keep from `src/centinela.mjs` on its less common paths.

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

async fn route(srv: &MockServer, verb: &str, at: &str, status: u16, body: Value) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(srv)
        .await;
}

/// A repository on `trunk` with the given config, where every write succeeds.
async fn repo(config: Value) -> MockServer {
    let srv = MockServer::start().await;
    route(
        &srv,
        "GET",
        "/repos/o/r",
        200,
        json!({ "default_branch": "trunk" }),
    )
    .await;
    let config_path = "/repos/o/r/contents/.github/centinela.json";
    route(&srv, "GET", config_path, 200, config).await;
    for verb in ["POST", "PATCH", "DELETE"] {
        Mock::given(method(verb))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 1 })))
            .with_priority(9)
            .mount(&srv)
            .await;
    }
    srv
}

fn action(srv: &MockServer, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_centinela"));
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GITHUB_TOKEN", "gh-tok")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_API_URL", srv.uri())
        .env("CENTINELA_BOT_LOGIN", "bot[bot]")
        .arg("action")
        .args(args)
        .envs(envs.iter().copied());
    cmd.output().expect("run centinela action")
}

/// Runs one webhook event, writing its payload to a file named after the test.
fn event(
    srv: &MockServer,
    test: &str,
    name: &str,
    payload: Value,
    envs: &[(&str, &str)],
) -> Output {
    let file = std::env::temp_dir().join(format!("centinela-{test}-{}.json", std::process::id()));
    std::fs::write(&file, payload.to_string()).unwrap();
    let mut all = vec![
        ("GITHUB_EVENT_NAME", name),
        ("GITHUB_EVENT_PATH", file.to_str().unwrap()),
    ];
    all.extend_from_slice(envs);
    let out = action(srv, &[], &all);
    let _ = std::fs::remove_file(&file);
    out
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn writes(srv: &MockServer) -> Vec<Request> {
    let mut all = srv.received_requests().await.unwrap();
    all.retain(|r| r.method.as_str() != "GET" && r.url.path() != "/graphql");
    all
}

fn command_event(body: &str, association: &str) -> Value {
    json!({
        "action": "created",
        "issue": { "number": 5, "pull_request": {}, "user": { "login": "contrib" } },
        "comment": {
            "id": 50,
            "body": body,
            "author_association": association,
            "user": { "login": "someone", "type": "User" }
        }
    })
}

#[tokio::test]
async fn learning_runs_and_the_kill_switch_go_to_the_node_orchestrator() {
    let srv = repo(json!({})).await;
    let cli = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../src/cli.mjs");
    // `echo` stands in for Node, so the output is the command that would have run.
    let node = [
        ("CENTINELA_NODE_BIN", "echo"),
        ("CENTINELA_NODE_CLI", cli.to_str().unwrap()),
    ];

    let learn = action(&srv, &["--learn", "--dry-run"], &node);
    assert!(
        text(&learn).contains("src/centinela.mjs --learn --dry-run"),
        "{}",
        text(&learn)
    );

    let mut killed = node.to_vec();
    killed.push(("CENTINELA_ENGINE", "node"));
    let pr = action(&srv, &["--pr", "3"], &killed);
    assert!(
        text(&pr).contains("src/centinela.mjs --pr 3"),
        "{}",
        text(&pr)
    );

    let comment = command_event("/centinela learn", "OWNER");
    let out = event(&srv, "learn", "issue_comment", comment, &node);
    assert!(text(&out).contains("src/centinela.mjs"), "{}", text(&out));
    assert!(
        writes(&srv).await.is_empty(),
        "Node must start before any write"
    );
}

#[tokio::test]
async fn a_failed_permission_lookup_never_grants_maintainer_commands() {
    let srv = repo(json!({})).await;
    route(
        &srv,
        "GET",
        "/repos/o/r/collaborators/someone/permission",
        500,
        json!({}),
    )
    .await;
    let comment = command_event("/centinela pause", "COLLABORATOR");
    let out = event(&srv, "perm", "issue_comment", comment, &[]);
    assert!(
        text(&out).contains("may not run Centinela commands"),
        "{}",
        text(&out)
    );
    assert!(writes(&srv).await.is_empty());
}

#[tokio::test]
async fn lifecycle_stops_when_the_timeline_is_unreadable_instead_of_reminding_again() {
    let srv = repo(json!({ "lifecycle": { "remindAfterDays": 7 } })).await;
    let waiting = json!([{
        "number": 21,
        "title": "fix: stale",
        "created_at": "2020-01-01T00:00:00Z",
        "author_association": "CONTRIBUTOR",
        "user": { "login": "contrib", "type": "User" },
        "labels": [{ "name": "status: waiting-on-author" }]
    }]);
    route(&srv, "GET", "/repos/o/r/issues", 200, waiting).await;
    route(&srv, "GET", "/repos/o/r/issues/21/timeline", 502, json!({})).await;
    let out = action(&srv, &["--lifecycle"], &[]);
    assert!(!out.status.success());
    assert!(
        !writes(&srv)
            .await
            .iter()
            .any(|r| r.url.path().contains("/comments"))
    );
}

#[tokio::test]
async fn the_daily_pass_reviews_items_opened_before_centinela() {
    let srv = repo(json!({})).await;
    let issue = json!({
        "number": 30,
        "state": "open",
        "title": "bug",
        "body": "",
        "author_association": "FIRST_TIMER",
        "user": { "login": "contrib", "type": "User" },
        "labels": [{ "name": "bug" }]
    });
    Mock::given(method("GET"))
        .and(path("/repos/o/r/issues"))
        .and(query_param("sort", "created"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue])))
        .mount(&srv)
        .await;
    route(&srv, "GET", "/repos/o/r/issues", 200, json!([])).await;
    route(&srv, "GET", "/repos/o/r/issues/30", 200, issue.clone()).await;
    route(&srv, "GET", "/repos/o/r/issues/30/comments", 200, json!([])).await;
    let tree = json!({ "tree": [{ "type": "blob", "path": "CONTRIBUTING.md" }] });
    route(&srv, "GET", "/repos/o/r/git/trees/trunk", 200, tree).await;

    let out = action(&srv, &["--lifecycle"], &[]);
    assert!(text(&out).contains("backfill: 1 item(s)"), "{}", text(&out));
    let sent = writes(&srv).await;
    let comment = sent
        .iter()
        .find(|r| r.url.path() == "/repos/o/r/issues/30/comments")
        .expect("review comment");
    assert!(String::from_utf8_lossy(&comment.body).contains("CONTRIBUTING.md"));
}

#[tokio::test]
async fn the_ai_triage_label_runs_ai_and_is_removed_even_when_the_model_fails() {
    let srv = repo(json!({})).await;
    let issue = json!({
        "number": 12,
        "state": "open",
        "title": "Crash on start",
        "body": "It crashes.",
        "author_association": "OWNER",
        "user": { "login": "maint", "type": "User" },
        "labels": [{ "name": "centinela: triage" }]
    });
    route(&srv, "GET", "/repos/o/r/issues/12", 200, issue).await;
    route(&srv, "GET", "/repos/o/r/issues/12/comments", 200, json!([])).await;
    route(&srv, "POST", "/chat/completions", 500, json!({})).await;
    let defaults: Value =
        serde_json::from_str(include_str!("../../../../src/defaults.json")).unwrap();
    let label = defaults["labels"]["aiTriage"]["name"].as_str().unwrap();
    let payload = json!({
        "action": "labeled",
        "issue": { "number": 12 },
        "label": { "name": label }
    });
    let envs = [("OPENAI_API_KEY", "k"), ("OPENAI_BASE_URL", &srv.uri())];
    let out = event(&srv, "label", "issues", payload, &envs);
    assert!(out.status.success(), "{}", text(&out));
    let sent = writes(&srv).await;
    assert!(
        sent.iter().any(|r| r.url.path() == "/chat/completions"),
        "{}",
        text(&out)
    );
    assert!(
        sent.iter().any(|r| r.method.as_str() == "DELETE"),
        "{}",
        text(&out)
    );
}

/// Triages one small PR and returns its status, comment and labels payloads.
async fn triage_pr(ci: &str, thread_severity: &str) -> [String; 3] {
    let srv = repo(json!({ "learnings": { "shared": "o/shared" } })).await;
    let pr = json!({
        "number": 7,
        "state": "open",
        "title": "fix(core): guard null input",
        "body": "",
        "author_association": "CONTRIBUTOR",
        "user": { "login": "contrib", "type": "User" },
        "labels": [],
        "changed_files": 1,
        "commits": 1,
        "base": { "sha": "base1", "ref": "trunk", "repo": { "full_name": "o/r" } },
        "head": { "sha": "head1", "repo": { "full_name": "contrib/r" } }
    });
    route(&srv, "GET", "/repos/o/r/pulls/7", 200, pr).await;
    let permission = json!({ "permission": "read" });
    route(
        &srv,
        "GET",
        "/repos/o/r/collaborators/contrib/permission",
        200,
        permission,
    )
    .await;
    let commits =
        json!([{ "sha": "head1", "commit": { "message": "fix(core): guard null input" } }]);
    route(&srv, "GET", "/repos/o/r/pulls/7/commits", 200, commits).await;
    for list in ["issues/7/comments", "pulls/7/reviews", "pulls"] {
        route(&srv, "GET", &format!("/repos/o/r/{list}"), 200, json!([])).await;
    }
    let files = json!([{
        "filename": "src/util.js",
        "status": "modified",
        "additions": 1,
        "deletions": 0,
        "patch": "@@ -1,1 +1,2 @@\n export const x = 1;\n+export const y = 2;"
    }]);
    route(&srv, "GET", "/repos/o/r/pulls/7/files", 200, files).await;
    route(
        &srv,
        "GET",
        "/repos/o/r/git/trees/base1",
        200,
        json!({ "tree": [] }),
    )
    .await;
    let shared = json!({
        "version": 1,
        "learnings": [],
        "suppressions": [{ "id": "s1", "ruleId": "tests", "reason": "covered elsewhere" }]
    });
    route(
        &srv,
        "GET",
        "/repos/o/shared/contents/learnings/global.json",
        200,
        shared,
    )
    .await;
    let checks = json!({ "check_runs": [{
        "id": 9, "name": "unit", "status": "completed", "conclusion": ci,
        "html_url": null, "output": { "title": "1 failure", "summary": null }
    }] });
    route(
        &srv,
        "GET",
        "/repos/o/r/commits/head1/check-runs",
        200,
        checks,
    )
    .await;
    let notes = json!([{
        "path": "src/util.js", "start_line": 4,
        "message": "expected 2 to be 3", "annotation_level": "failure"
    }]);
    route(
        &srv,
        "GET",
        "/repos/o/r/check-runs/9/annotations",
        200,
        notes,
    )
    .await;
    let finding = json!({
        "databaseId": 1,
        "body": format!("Bug <!-- centinela-ai-finding fp=abc123 sev={thread_severity} -->"),
        "author": { "login": "bot" }
    });
    let threads = json!({ "data": { "repository": { "pullRequest": { "reviewThreads": { "nodes": [{
        "id": "T1", "isResolved": false, "isOutdated": false, "path": "src/util.js", "line": 1,
        "root": { "nodes": [finding] }, "recent": { "nodes": [finding] }
    }] } } } } });
    route(&srv, "POST", "/graphql", 200, threads).await;

    let out = action(&srv, &["--pr", "7"], &[]);
    assert!(out.status.success(), "{}", text(&out));
    let sent = writes(&srv).await;
    ["statuses/head1", "issues/7/comments", "issues/7/labels"].map(|at| {
        let request = sent.iter().find(|r| r.url.path().ends_with(at));
        request.map_or_else(String::new, |r| {
            String::from_utf8_lossy(&r.body).into_owned()
        })
    })
}

#[tokio::test]
async fn pr_triage_uses_shared_learnings_and_ci_annotations() {
    let [status, comment, _] = triage_pr("failure", "suggestion").await;
    assert!(comment.contains("expected 2 to be 3"), "{comment}");
    assert!(
        !comment.contains("without touching tests"),
        "shared suppression ignored: {comment}"
    );
    assert!(status.contains("\"success\""), "{status}\n{comment}");
}

#[tokio::test]
async fn an_open_maintainer_thread_keeps_the_pr_waiting_on_its_author() {
    let [_, _, open] = triage_pr("success", "maintainer").await;
    assert!(open.contains("status: waiting-on-author"), "{open}");
    assert!(!open.contains("status: ready-for-maintainer"), "{open}");
    let [_, _, minor] = triage_pr("success", "suggestion").await;
    assert!(!minor.contains("status: waiting-on-author"), "{minor}");
    assert!(minor.contains("status: ready-for-maintainer"), "{minor}");
}

#[tokio::test]
async fn an_issue_conversation_reads_rules_from_the_default_branch() {
    let srv = repo(json!({})).await;
    let issue = json!({ "number": 5, "title": "Help", "user": { "login": "someone" } });
    route(&srv, "GET", "/repos/o/r/issues/5", 200, issue).await;
    let permission = json!({ "permission": "write" });
    route(
        &srv,
        "GET",
        "/repos/o/r/collaborators/someone/permission",
        200,
        permission,
    )
    .await;
    let mut comment = command_event("@centinela why is this needed?", "MEMBER");
    comment["issue"]
        .as_object_mut()
        .unwrap()
        .remove("pull_request");
    let reply = json!({ "reply": "Because.", "outcome": "clarified", "learningCandidate": "" });
    let completion = json!({ "model": "m", "choices": [{
        "finish_reason": "stop", "message": { "content": reply.to_string() }
    }] });
    route(&srv, "POST", "/chat/completions", 200, completion).await;
    let envs = [("OPENAI_API_KEY", "k"), ("OPENAI_BASE_URL", &srv.uri())];
    let out = event(&srv, "talk", "issue_comment", comment, &envs);
    assert!(out.status.success(), "{}", text(&out));
    let seen = srv.received_requests().await.unwrap();
    let learnings = seen
        .iter()
        .find(|r| r.url.path().ends_with("learnings.json"))
        .expect("learnings are read");
    assert_eq!(learnings.url.query(), Some("ref=trunk"));
}
