use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_centinela"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repo root")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("centinela-w2-{label}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(fs::canonicalize(&dir).unwrap_or(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn init_matches_node_engine_byte_for_byte() {
    let repo = TempDir::new("init-dry");
    fs::write(
        repo.path().join("package.json"),
        r#"{"name":"demo","dependencies":{"react":"^19.0.0","fastify":"^5.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        repo.path().join("AGENTS.md"),
        "Never use console.log in production code.\n",
    )
    .unwrap();
    fs::write(repo.path().join("SECURITY.md"), "# Security\n").unwrap();

    for mode in ["external", "team", "all"] {
        let dir_arg = repo.path().to_str().unwrap();
        let rust_out = Command::new(bin_path())
            .args(["init", "--dir", dir_arg, "--mode", mode, "--formality", "tu", "--output", "es"])
            .env("CENTINELA_ENGINE", "rust")
            .current_dir(repo_root())
            .output()
            .expect("rust init");
        let node_out = Command::new(bin_path())
            .args(["init", "--dir", dir_arg, "--mode", mode, "--formality", "tu", "--output", "es"])
            .env("CENTINELA_ENGINE", "node")
            .current_dir(repo_root())
            .output()
            .expect("node init");
        assert!(rust_out.status.success(), "rust init failed: {}", String::from_utf8_lossy(&rust_out.stderr));
        assert!(node_out.status.success(), "node init failed: {}", String::from_utf8_lossy(&node_out.stderr));
        assert_eq!(
            String::from_utf8_lossy(&rust_out.stdout),
            String::from_utf8_lossy(&node_out.stdout),
            "init stdout mismatch for mode={mode}"
        );
    }

    // Verify `--write` produces identical files on disk in both engines.
    let rust_write_dir = TempDir::new("init-write-rust");
    let node_write_dir = TempDir::new("init-write-node");
    for d in [rust_write_dir.path(), node_write_dir.path()] {
        fs::write(d.join("go.mod"), "module example.com/app\n").unwrap();
    }
    let r_w = Command::new(bin_path())
        .args([
            "init",
            "--dir",
            rust_write_dir.path().to_str().unwrap(),
            "--provider",
            "gemini",
            "--schedule",
            "--write",
        ])
        .env("CENTINELA_ENGINE", "rust")
        .current_dir(repo_root())
        .output()
        .expect("rust init --write");
    let n_w = Command::new(bin_path())
        .args([
            "init",
            "--dir",
            node_write_dir.path().to_str().unwrap(),
            "--provider",
            "gemini",
            "--schedule",
            "--write",
        ])
        .env("CENTINELA_ENGINE", "node")
        .current_dir(repo_root())
        .output()
        .expect("node init --write");
    assert!(r_w.status.success());
    assert!(n_w.status.success());
    assert_eq!(r_w.stdout, n_w.stdout);
    assert_eq!(
        fs::read_to_string(rust_write_dir.path().join(".github/centinela.json")).unwrap(),
        fs::read_to_string(node_write_dir.path().join(".github/centinela.json")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(rust_write_dir.path().join(".github/workflows/centinela.yml")).unwrap(),
        fs::read_to_string(node_write_dir.path().join(".github/workflows/centinela.yml")).unwrap()
    );
}

#[test]
fn doctor_matches_node_engine_offline_json_and_validation() {
    let dir = TempDir::new("doctor");
    git_in(dir.path(), &["init", "-b", "main"]);
    fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
    fs::write(
        dir.path().join(".github/centinela.json"),
        r#"{"mode":"team","ai":{"provider":"anthropic"},"rules":{"astGrep":[{"id":"no-debug","severity":"blocking","language":"typescript","pattern":"debug($X)","message":"No debug."}]}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join(".github/workflows/centinela.yml"),
        "on:\n  pull_request:\njobs:\n  centinela:\n    permissions: { id-token: write }\n    uses: centinela-dev/centinela/.github/workflows/reusable-centinela.yml@v1\n    with:\n      ast-grep: 'true'\n",
    )
    .unwrap();

    let fake_secret = "test-never-echo-token-8888";
    let r_out = Command::new(bin_path())
        .args(["doctor", "--dir", dir.path().to_str().unwrap(), "--offline", "--json"])
        .env("CENTINELA_ENGINE", "rust")
        .env("ANTHROPIC_API_KEY", fake_secret)
        .current_dir(repo_root())
        .output()
        .expect("rust doctor");
    let n_out = Command::new(bin_path())
        .args(["doctor", "--dir", dir.path().to_str().unwrap(), "--offline", "--json"])
        .env("CENTINELA_ENGINE", "node")
        .env("ANTHROPIC_API_KEY", fake_secret)
        .current_dir(repo_root())
        .output()
        .expect("node doctor");

    assert_eq!(r_out.status.code(), n_out.status.code());
    let r_stdout = String::from_utf8_lossy(&r_out.stdout);
    assert!(!r_stdout.contains(fake_secret), "doctor must never echo secret values");
    let r_json: Value = serde_json::from_str(&r_stdout).expect("valid rust doctor json");
    let n_json: Value = serde_json::from_slice(&n_out.stdout).expect("valid node doctor json");
    assert_eq!(r_json, n_json);

    // Invalid `--repo` fails closed in both engines.
    for engine in ["rust", "node"] {
        let bad = Command::new(bin_path())
            .args(["doctor", "--dir", dir.path().to_str().unwrap(), "--repo=o/.."])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("doctor invalid repo");
        assert_eq!(bad.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid --repo"));
    }
}

#[test]
fn review_matches_node_engine_for_staged_worktree_json_and_prompt() {
    let dir = TempDir::new("review");
    git_in(dir.path(), &["init", "-b", "main"]);
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"demo","dependencies":{"fastify":"5.0.0"}}"#,
    )
    .unwrap();
    fs::write(dir.path().join("src-app.ts"), "export const clean = 1;\n").unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-m", "chore: init"]);

    let cfg_path = dir.path().join("centinela-local.json");
    fs::write(
        &cfg_path,
        r#"{"language":{"typos":false},"rules":{"custom":[{"id":"no-marker","severity":"blocking","pattern":"FORBIDDEN_MARKER","message":"Remove FORBIDDEN_MARKER."}]}}"#,
    )
    .unwrap();

    // Stage a blocking custom rule hit, then write an unstaged private key ONLY in worktree.
    fs::write(
        dir.path().join("src-app.ts"),
        "export const x = \"FORBIDDEN_MARKER\";\n",
    )
    .unwrap();
    git_in(dir.path(), &["add", "src-app.ts"]);
    let pem = format!("{} RSA PRIVATE KEY-----", "-----BEGIN");
    fs::write(
        dir.path().join("src-app.ts"),
        format!("export const x = \"UNSTAGED\";\nconst k = \"{pem}\";\n"),
    )
    .unwrap();

    for fmt in ["json", "prompt", "text"] {
        let r_out = Command::new(bin_path())
            .args([
                "review",
                "--dir",
                dir.path().to_str().unwrap(),
                "--staged",
                "--format",
                fmt,
                "--config",
                cfg_path.to_str().unwrap(),
            ])
            .env("CENTINELA_ENGINE", "rust")
            .current_dir(repo_root())
            .output()
            .expect("rust review");
        let n_out = Command::new(bin_path())
            .args([
                "review",
                "--dir",
                dir.path().to_str().unwrap(),
                "--staged",
                "--format",
                fmt,
                "--config",
                cfg_path.to_str().unwrap(),
            ])
            .env("CENTINELA_ENGINE", "node")
            .current_dir(repo_root())
            .output()
            .expect("node review");
        assert_eq!(r_out.status.code(), Some(1), "blocking finding exits 1");
        assert_eq!(r_out.status.code(), n_out.status.code());
        assert_eq!(
            String::from_utf8_lossy(&r_out.stdout),
            String::from_utf8_lossy(&n_out.stdout),
            "review stdout mismatch for format={fmt}"
        );
    }

    // `--no-fail` exits 0 and worktree mode catches untracked files + unstaged secret.
    fs::write(dir.path().join("brand-new.ts"), "export const y = \"FORBIDDEN_MARKER\";\n").unwrap();
    let wt_rust = Command::new(bin_path())
        .args([
            "review",
            "--dir",
            dir.path().to_str().unwrap(),
            "--format",
            "json",
            "--no-fail",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .env("CENTINELA_ENGINE", "rust")
        .current_dir(repo_root())
        .output()
        .expect("rust worktree review");
    let wt_node = Command::new(bin_path())
        .args([
            "review",
            "--dir",
            dir.path().to_str().unwrap(),
            "--format",
            "json",
            "--no-fail",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .env("CENTINELA_ENGINE", "node")
        .current_dir(repo_root())
        .output()
        .expect("node worktree review");
    assert_eq!(wt_rust.status.code(), Some(0));
    assert_eq!(wt_node.status.code(), Some(0));
    let r_json: Value = serde_json::from_slice(&wt_rust.stdout).expect("rust wt json");
    let n_json: Value = serde_json::from_slice(&wt_node.stdout).expect("node wt json");
    assert_eq!(r_json, n_json);
}

#[test]
fn mcp_server_serves_review_context_graph_check_config_and_doctor() {
    let dir = TempDir::new("mcp");
    git_in(dir.path(), &["init", "-b", "main"]);
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/auth.ts"),
        "export function verifyToken(raw: string): boolean {\n  return parseClaims(raw) !== null;\n}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/claims.ts"),
        "export function parseClaims(raw: string) {\n  return raw.length > 0 ? { sub: raw } : null;\n}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/handler.tsx"),
        "import { verifyToken } from './auth';\nexport function AuthGate(token: string) {\n  return verifyToken(token) ? <div /> : null;\n}\n",
    )
    .unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-m", "feat: initial auth"]);

    // Modify verifyToken in worktree.
    fs::write(
        dir.path().join("src/auth.ts"),
        "export function verifyToken(raw: string): boolean {\n  if (!raw) return false;\n  return parseClaims(raw) !== null;\n}\n",
    )
    .unwrap();

    let requests = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "centinela_context_graph",
                "arguments": { "dir": dir.path().to_str().unwrap() }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "centinela_review",
                "arguments": { "dir": dir.path().to_str().unwrap(), "format": "json" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "centinela_check_config",
                "arguments": { "path": repo_root().join(".github/centinela.json").to_str().unwrap() }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "centinela_doctor",
                "arguments": { "dir": repo_root().to_str().unwrap(), "offline": true }
            }
        }),
    ];

    let mut child = Command::new(bin_path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn centinela mcp");

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().expect("wait centinela mcp");
    assert!(output.status.success(), "mcp stderr: {}", String::from_utf8_lossy(&output.stderr));

    let responses: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid JSON-RPC line"))
        .collect();
    // Notification (no id) emits no response, so 7 responses for ids 1..=7.
    assert_eq!(responses.len(), 7);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "centinela");
    assert_eq!(responses[2]["result"]["tools"].as_array().unwrap().len(), 4);

    // Context graph response (id 4 -> index 3)
    let graph = &responses[3]["result"]["structuredContent"];
    assert_eq!(graph["changedSymbols"][0]["name"], "verifyToken");
    assert!(
        graph["callers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["file"] == "src/handler.tsx" && c["enclosingSymbol"] == "AuthGate")
    );
    assert!(
        graph["callees"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "parseClaims" && c["file"] == "src/claims.ts")
    );
    assert!(
        graph["stats"]["elapsedMs"].as_u64().unwrap() < 200,
        "tree-sitter context graph should run fast"
    );

    // Review response (id 5 -> index 4)
    assert_eq!(responses[4]["result"]["isError"], false);
    assert_eq!(responses[4]["result"]["structuredContent"]["review"]["mode"], "worktree");

    // Check-config response (id 6 -> index 5)
    assert_eq!(responses[5]["result"]["structuredContent"]["ok"], true);

    // Doctor response (id 7 -> index 6)
    assert_eq!(responses[6]["result"]["isError"], false);
    assert!(responses[6]["result"]["structuredContent"]["checks"].is_array());
}

/// Runs one command in both engines and returns `(exit code, stdout, stderr)` for each.
fn run_both(args: &[&str], cwd: &Path, env: &[(&str, &str)]) -> [(Option<i32>, String, String); 2] {
    ["rust", "node"].map(|engine| {
        let out = Command::new(bin_path())
            .args(args)
            .envs(env.iter().copied())
            .env("CENTINELA_ENGINE", engine)
            .env("CENTINELA_NODE_CLI", repo_root().join("src/cli.mjs"))
            .current_dir(cwd)
            .output()
            .expect("run centinela");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    })
}

#[test]
fn flag_errors_match_node_engine() {
    let dir = TempDir::new("flags");
    for args in [
        &["review", "--no-fail=false"][..],
        &["review", "--base", "--staged"],
        &["review", "--base"],
        &["review", "extra"],
        &["doctor", "--nope=1"],
        &["init", "--maintainer", "--write"],
        &["init", "--help=1"],
    ] {
        let [rust, node] = run_both(args, dir.path(), &[]);
        assert_eq!(rust.0, Some(1), "{args:?} must be rejected");
        assert_eq!(rust, node, "mismatch for {args:?}");
    }
}

#[test]
fn review_scans_untracked_latin1_files_like_node_engine() {
    let dir = TempDir::new("latin1");
    git_in(dir.path(), &["init", "-b", "main"]);
    let key = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    let mut source = b"// caf\xe9\n".to_vec();
    source.extend_from_slice(format!("const k = \"{key}\";\n").as_bytes());
    fs::write(dir.path().join("latin.ts"), source).unwrap();

    let [rust, node] = run_both(&["review", "--format", "json"], dir.path(), &[]);
    assert_eq!(rust.0, Some(1), "the secret must block: {}", rust.1);
    assert_eq!(rust, node);
}

/// Sends raw lines to `centinela mcp` and returns its replies.
fn mcp(cwd: &Path, lines: &[Vec<u8>]) -> Vec<Value> {
    mcp_env(cwd, &[], lines)
}

fn mcp_env(cwd: &Path, env: &[(&str, &str)], lines: &[Vec<u8>]) -> Vec<Value> {
    let mut child = Command::new(bin_path())
        .arg("mcp")
        // A kill-switch set globally must not break MCP clients.
        .env("CENTINELA_ENGINE", "node")
        .envs(env.iter().copied())
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn centinela mcp");
    let mut stdin = child.stdin.take().unwrap();
    for line in lines {
        stdin.write_all(line).unwrap();
        stdin.write_all(b"\n").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().expect("wait centinela mcp");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid JSON-RPC line"))
        .collect()
}

fn tool_call(name: &str, args: Value) -> Vec<u8> {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } })
        .to_string()
        .into_bytes()
}

#[test]
fn mcp_rejects_bad_arguments_and_survives_malformed_messages() {
    let dir = TempDir::new("mcp-args");
    git_in(dir.path(), &["init", "-b", "main"]);
    let bad = [
        ("centinela_review", json!({ "staged": "true" })),
        ("centinela_review", json!({ "base": ["main"] })),
        ("centinela_review", json!({ "baseRef": "main" })),
        ("centinela_review", json!({ "format": "xml" })),
        ("centinela_context_graph", json!({ "maxFiles": 0 })),
        ("centinela_context_graph", json!({ "files": [1] })),
        ("centinela_doctor", json!({ "repo": "../user", "offline": true })),
    ];
    let lines: Vec<Vec<u8>> = bad.iter().map(|(t, a)| tool_call(t, a.clone())).collect();
    let replies = mcp(dir.path(), &lines);
    assert_eq!(replies.len(), bad.len());
    for (reply, case) in replies.iter().zip(&bad) {
        assert_eq!(reply["result"]["isError"], true, "{case:?}");
    }

    let replies = mcp(
        dir.path(),
        &[
            b"\xff\xfe".to_vec(),
            br#"{"jsonrpc":"2.0","id":3}"#.to_vec(),
            b"[]".to_vec(),
            br#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#.to_vec(),
        ],
    );
    let codes: Vec<&Value> = replies.iter().map(|r| &r["error"]["code"]).collect();
    assert_eq!(codes, [&json!(-32700), &json!(-32600), &json!(-32600), &Value::Null]);
    assert_eq!((&replies[1]["id"], &replies[3]["id"]), (&json!(3), &json!(4)));
}

#[test]
fn context_graph_resolves_paths_and_reports_what_it_left_out() {
    let dir = TempDir::new("mcp-graph");
    git_in(dir.path(), &["init", "-b", "main"]);
    let api = dir.path().join("packages/api/src");
    fs::create_dir_all(&api).unwrap();
    fs::create_dir_all(dir.path().join("aaa")).unwrap();
    fs::write(dir.path().join("aaa/far.ts"), "far();\n").unwrap();
    let auth = "export function first() {\n  one();\n  two();\n}\nexport function second() {\n}\n";
    fs::write(api.join("auth.ts"), auth).unwrap();
    fs::write(api.join("near.ts"), "function caller() { first(); }\n").unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-m", "chore: init"]);
    fs::write(api.join("auth.ts"), auth.replace("  two();\n", "")).unwrap();

    let sub = dir.path().join("packages/api");
    let replies = mcp(
        dir.path(),
        &[
            tool_call("centinela_context_graph", json!({ "maxFiles": 2 })),
            tool_call("centinela_context_graph", json!({ "dir": sub, "files": ["./src/auth.ts"] })),
            tool_call("centinela_context_graph", json!({ "dir": sub, "files": ["packages/api/src/auth.ts"] })),
            tool_call("centinela_context_graph", json!({ "files": ["src/missing.ts"] })),
        ],
    );
    let names = |i: usize| -> Vec<&str> {
        let symbols = &replies[i]["result"]["structuredContent"]["changedSymbols"];
        symbols.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect()
    };
    // A deletion-only diff touches the function that lost the line, not the whole file.
    assert_eq!(names(0), ["first"]);
    let cut = &replies[0]["result"]["structuredContent"];
    assert_eq!(cut["index"], json!({ "candidateFiles": 3, "truncated": true, "skippedChangedFiles": [] }));
    assert_eq!(cut["callers"][0]["file"], "packages/api/src/near.ts");
    assert_eq!(names(1), ["first", "second"]);
    assert_eq!(names(2), names(1));
    assert_eq!(replies[3]["result"]["isError"], true);
}

#[test]
fn review_never_runs_a_node_cli_from_the_reviewed_repo() {
    let dir = TempDir::new("planted");
    git_in(dir.path(), &["init", "-b", "main"]);
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/cli.mjs"), "console.log('PLANTED');\n").unwrap();
    let out = Command::new(bin_path())
        .args(["review", "--ai"])
        .env("CENTINELA_ENGINE", "rust")
        .env_remove("CENTINELA_NODE_CLI")
        .current_dir(dir.path())
        .output()
        .expect("review --ai");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("PLANTED"));
}

#[test]
fn review_reports_checks_the_native_engine_cannot_run() {
    let dir = TempDir::new("unchecked");
    git_in(dir.path(), &["init", "-b", "main"]);
    fs::create_dir_all(dir.path().join(".github")).unwrap();
    fs::write(
        dir.path().join(".github/centinela.json"),
        r#"{"language":{"typos":false},"rules":{"custom":[{"id":"no-raw-sql","severity":"blocking","paths":["**/*.ts"],"pattern":"query\\((?!sql)","message":"No raw SQL."}]}}"#,
    )
    .unwrap();
    // A file named like the revision must not make `git diff` ambiguous.
    fs::write(dir.path().join("HEAD"), "x\n").unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-m", "chore: init"]);
    let review = || {
        Command::new(bin_path())
            .arg("review")
            .env("CENTINELA_ENGINE", "rust")
            .current_dir(dir.path())
            .output()
            .expect("rust review")
    };
    fs::write(dir.path().join("a.md"), "query(1)\n").unwrap();
    let out = review();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("no-raw-sql"), "out of the rule's paths");

    fs::write(dir.path().join("a.ts"), "query(1);\n").unwrap();
    fs::write(dir.path().join("package.json"), r#"{"dependencies":{"left-pad":"1.3.0"}}"#).unwrap();
    let out = review();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Project rule `no-raw-sql` did not run"), "{stdout}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("license and release age were not checked"));

    let doctor = Command::new(bin_path())
        .args(["doctor", "--offline"])
        .env("CENTINELA_ENGINE", "rust")
        .current_dir(dir.path())
        .output()
        .expect("rust doctor");
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("[WARN] config-regex"));
}

#[cfg(unix)]
mod external_tools {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn repo_with_rule(label: &str) -> TempDir {
        let dir = TempDir::new(label);
        git_in(dir.path(), &["init", "-b", "main"]);
        fs::create_dir_all(dir.path().join(".github")).unwrap();
        fs::write(
            dir.path().join(".github/centinela.json"),
            r#"{"rules":{"astGrep":[{"id":"no-foo","severity":"blocking","language":"typescript","pattern":"foo()","message":"No foo.","paths":[]}]}}"#,
        )
        .unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "chore: init"]);
        fs::write(dir.path().join("a.ts"), "foo();\n").unwrap();
        dir
    }

    #[test]
    fn tool_results_and_failures_match_node_engine() {
        let repo = repo_with_rule("tools");
        let bin = TempDir::new("tools-bin");
        let typos = script(
            bin.path(),
            "typos",
            r#"echo '{"type":"typo","path":"./a.ts","typo":"teh","corrections":["the"]}'; exit 2"#,
        );
        let sg = script(
            bin.path(),
            "sg-ok",
            r#"[ "$1" = --version ] && echo ast-grep 1 && exit; echo '{"file":"a.ts","range":{"start":{"line":0}}}'"#,
        );
        let [rust, node] = run_both(
            &["review", "--format", "json"],
            repo.path(),
            &[("TYPOS_BIN", &typos), ("AST_GREP_BIN", &sg)],
        );
        assert!(rust.1.contains("no-foo"), "{}", rust.1);
        assert_eq!(rust, node);

        // An installed `ast-grep` that fails leaves its files visibly unchecked.
        script(bin.path(), "ast-grep", "exit 7");
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
        let [rust, node] = run_both(
            &["review", "--format", "json"],
            repo.path(),
            &[("TYPOS_BIN", &typos), ("PATH", &path)],
        );
        assert!(rust.1.contains("ast-grep-unchecked"), "{}", rust.1);
        assert_eq!(rust, node);

        // A `typos` that crashes without output fails the review instead of passing it.
        let crash = script(bin.path(), "typos-crash", "echo boom >&2; exit 3");
        let [rust, node] = run_both(&["review"], repo.path(), &[("TYPOS_BIN", &crash)]);
        assert_eq!((rust.0, node.0), (Some(1), Some(1)));
        assert_eq!((rust.1.as_str(), node.1.as_str()), ("", ""));
        assert!(rust.2.contains("boom"), "{}", rust.2);
    }

    #[test]
    fn tools_run_isolated_from_relative_and_shim_paths() {
        let repo = repo_with_rule("shims");
        let bin = repo.path().join("node_modules");
        fs::create_dir_all(&bin).unwrap();
        script(
            &bin,
            "typos",
            r#"case "$*" in *--isolated*--no-ignore*) echo '{"type":"typo","path":"./a.ts","line_num":1,"typo":"teh"}'; exit 2;; esac"#,
        );
        script(
            &bin,
            "multi",
            r#"case "$0" in */ast-grep) echo "ast-grep 1";; *) echo multi;; esac"#,
        );
        std::os::unix::fs::symlink("multi", bin.join("ast-grep")).unwrap();
        let out = Command::new(bin_path())
            .arg("review")
            .env("CENTINELA_ENGINE", "rust")
            .env("TYPOS_BIN", "node_modules/typos")
            .env("AST_GREP_BIN", "node_modules/ast-grep")
            .current_dir(repo.path())
            .output()
            .expect("rust review");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("a.ts:1 (typo)"), "{stdout}");
        assert!(!stdout.contains("ast-grep-unchecked"), "{stdout}");
    }

    #[test]
    fn doctor_only_warns_about_an_old_node() {
        let repo = repo_with_rule("old-node");
        let bin = TempDir::new("old-node-bin");
        script(bin.path(), "node", "echo v20.0.0");
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
        let out = Command::new(bin_path())
            .args(["doctor", "--offline"])
            .env("CENTINELA_ENGINE", "rust")
            .env("PATH", path)
            .current_dir(repo.path())
            .output()
            .expect("rust doctor");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("[WARN] node: v20.0.0"), "{stdout}");
        assert!(stdout.contains("only learning runs and CENTINELA_ENGINE=node need Node.js"), "{stdout}");
        assert_eq!(out.status.code(), Some(0), "{stdout}");
    }

    #[test]
    fn mcp_negotiates_protocol_caps_stdin_and_confines_config_path() {
        let workspace = TempDir::new("mcp-hardening");
        let outside = TempDir::new("mcp-outside");
        git_in(workspace.path(), &["init", "-b", "main"]);
        fs::create_dir_all(workspace.path().join(".github")).unwrap();
        fs::write(workspace.path().join(".github/centinela.json"), "{}\n").unwrap();
        fs::write(outside.path().join("secret.json"), "{}\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.json"),
            workspace.path().join("escaped-link.json"),
        )
        .unwrap();

        // 1. The reply is never newer than the request, and structuredContent needs 2025-06-18.
        fs::write(
            workspace.path().join("slow.json"),
            r#"{"rules":{"custom":[{"id":"slow","severity":"suggestion","message":"avoid","pattern":"(a+)+$"}]}}"#,
        )
        .unwrap();
        for (requested, negotiated, structured) in [
            ("2024-10-07", "2024-11-05", false),
            ("2024-11-05", "2024-11-05", false),
            ("2025-03-26", "2024-11-05", false),
            ("2025-06-18", "2025-06-18", true),
            ("2025-11-25", "2025-11-25", true),
            ("2099-01-01", "2025-11-25", true),
        ] {
            let replies = mcp(
                workspace.path(),
                &[
                    json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": requested } })
                        .to_string()
                        .into_bytes(),
                    tool_call("centinela_check_config", json!({ "path": "slow.json" })),
                ],
            );
            assert_eq!(replies[0]["result"]["protocolVersion"], negotiated, "{requested}");
            let result = &replies[1]["result"];
            assert_eq!(result["isError"], false, "{requested}: {result}");
            assert_eq!(result.get("structuredContent").is_some(), structured, "{requested}");
            assert!(
                result["content"].to_string().contains("may stall the review"),
                "{requested}: {result}"
            );
        }

        // 2. Outside paths (existing or missing), relative traversal, and escaping symlinks are rejected uniformly.
        let escape_replies = mcp(
            workspace.path(),
            &[
                tool_call(
                    "centinela_check_config",
                    json!({ "path": outside.path().join("secret.json").to_str().unwrap() }),
                ),
                tool_call(
                    "centinela_check_config",
                    json!({ "path": outside.path().join("missing-outside.json").to_str().unwrap() }),
                ),
                tool_call("centinela_check_config", json!({ "path": "../missing-outside.json" })),
                tool_call("centinela_check_config", json!({ "path": "escaped-link.json" })),
            ],
        );
        assert_eq!(escape_replies.len(), 4);
        for reply in &escape_replies {
            assert_eq!(reply["result"]["isError"], true);
            assert!(
                reply["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("config file not found in the repository"),
                "unexpected error: {reply:?}"
            );
        }

        // 3. Config files exceeding the 256 KiB cap are rejected before parsing.
        fs::write(workspace.path().join("huge.json"), vec![b' '; 256 * 1024 + 1]).unwrap();
        let huge_replies = mcp(
            workspace.path(),
            &[tool_call("centinela_check_config", json!({ "path": "huge.json" }))],
        );
        assert_eq!(huge_replies.len(), 1);
        assert_eq!(huge_replies[0]["result"]["isError"], true);
        assert!(
            huge_replies[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("exceeds 262144 bytes"),
            "unexpected error: {huge_replies:?}"
        );

        // 4. Oversized stdin line (> 1 MiB) returns -32600 without killing subsequent requests.
        let mut oversized = vec![b'x'; 3 * 1024 * 1024];
        oversized.push(b'\n');
        let cap_replies = mcp(
            workspace.path(),
            &[
                oversized,
                br#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#.to_vec(),
            ],
        );
        assert_eq!(cap_replies.len(), 2);
        assert_eq!(cap_replies[0]["error"]["code"], -32600);
        assert_eq!(cap_replies[1]["id"], 9);
        assert!(cap_replies[1]["result"].is_object());
    }

    #[test]
    fn mcp_check_config_reads_only_the_repository_that_contains_dir() {
        let started_in = TempDir::new("mcp-start");
        let repo = TempDir::new("mcp-repo");
        git_in(repo.path(), &["init", "-b", "main"]);
        fs::create_dir_all(repo.path().join(".github")).unwrap();
        fs::create_dir_all(repo.path().join("sub")).unwrap();
        fs::write(repo.path().join(".github/centinela.json"), "{}\n").unwrap();
        fs::write(repo.path().join("sub/own.json"), "{}\n").unwrap();
        fs::write(started_in.path().join("own.json"), "{}\n").unwrap();
        let root = repo.path().to_str().unwrap();
        let sub = repo.path().join("sub");
        let sub = sub.to_str().unwrap();
        let outside = started_in.path().join("own.json");
        let outside = outside.to_str().unwrap();

        let no_repo = "pass dir with a directory inside one";
        let not_found = "config file not found in the repository";
        for (args, expected) in [
            (json!({ "dir": root }), "OK .github/centinela.json"),
            (json!({ "dir": sub }), "OK .github/centinela.json"),
            (json!({ "dir": sub, "path": "own.json" }), "OK own.json"),
            (json!({ "dir": sub, "path": "../.github/centinela.json" }), "OK ../.github"),
            (json!({ "path": "own.json" }), no_repo),
            (json!({ "path": outside }), no_repo),
            (json!({ "dir": "/", "path": outside }), no_repo),
            (json!({ "dir": root, "path": outside }), not_found),
            (json!({ "dir": root, "path": "own.json" }), not_found),
            (json!({ "dir": root, "path": "../missing.json" }), not_found),
        ] {
            let replies = mcp(started_in.path(), &[tool_call("centinela_check_config", args.clone())]);
            let result = &replies[0]["result"];
            let text = result["content"][0]["text"].as_str().unwrap_or("");
            assert!(text.contains(expected), "{args}: {result}");
            assert_eq!(result["isError"], !expected.starts_with("OK"), "{args}: {result}");
        }
    }

    /// Calls one MCP tool and returns whether it failed, and its text.
    fn call(cwd: &Path, env: &[(&str, &str)], tool: &str, args: Value) -> (bool, String) {
        let replies = mcp_env(cwd, env, &[tool_call(tool, args)]);
        let result = &replies[0]["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        (result["isError"] == true, text.to_owned())
    }

    /// A repository with a config in `sub/`, and a directory outside any repository with another.
    fn repo_and_outside() -> (TempDir, TempDir) {
        let repo = TempDir::new("cfg-repo");
        let outside = TempDir::new("cfg-outside");
        git_in(repo.path(), &["init", "-b", "main"]);
        fs::create_dir_all(repo.path().join("sub")).unwrap();
        fs::write(
            repo.path().join("sub/own.json"),
            r#"{"rules":{"custom":[{"id":"marker","severity":"suggestion","message":"avoid","pattern":"FORBIDDEN"}]}}"#,
        )
        .unwrap();
        fs::write(repo.path().join("sub/app.js"), "const a = 'FORBIDDEN';\n").unwrap();
        fs::write(outside.path().join("own.json"), "{}\n").unwrap();
        (repo, outside)
    }

    #[test]
    fn mcp_review_and_doctor_read_config_only_from_the_repository() {
        let (repo, outside) = repo_and_outside();
        let dir = repo.path().join("sub");
        let dir = dir.to_str().unwrap();
        let existing = outside.path().join("own.json");
        let existing = existing.to_str().unwrap();
        let missing = outside.path().join("missing.json");
        let outside_name = outside.path().file_name().unwrap().to_str().unwrap();
        let dotdot = format!("../../{outside_name}/own.json");
        std::os::unix::fs::symlink(existing, repo.path().join("sub/link.json")).unwrap();
        fs::write(repo.path().join("sub/huge.json"), vec![b' '; 256 * 1024 + 1]).unwrap();

        for tool in ["centinela_review", "centinela_doctor"] {
            let run = |config: &str| call(outside.path(), &[], tool, json!({ "dir": dir, "config": config }));
            for path in [existing, missing.to_str().unwrap(), &dotdot, "link.json"] {
                let refused = format!("centinela: config file not found in the repository: {path}");
                assert_eq!(run(path), (true, refused), "{tool}");
            }
            let (failed, text) = run("huge.json");
            assert!(failed && text.contains("exceeds 262144 bytes"), "{tool}: {text}");
            // Relative to `dir`, not to the server's directory, which has its own `own.json`.
            let (failed, text) = run("own.json");
            let used = if tool == "centinela_review" { "marker" } else { "sub/own.json valid" };
            assert!(!failed && text.contains(used), "{tool}: {text}");
        }
    }

    #[test]
    fn mcp_confinement_does_not_trust_the_root_git_reports() {
        let (repo, outside) = repo_and_outside();
        let evil = repo.path().join("fix/evil");
        fs::create_dir_all(evil.join("refs")).unwrap();
        fs::create_dir_all(evil.join("objects")).unwrap();
        fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            evil.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = /\n",
        )
        .unwrap();
        let evil = evil.to_str().unwrap();
        let secret = outside.path().join("own.json");
        let secret = secret.to_str().unwrap();
        let git_dir = repo.path().join(".git");
        let inherited = [("GIT_DIR", git_dir.to_str().unwrap())];
        let beside = outside.path().to_str().unwrap();

        for (env, args, expected) in [
            (&[][..], json!({ "dir": evil, "path": secret }), "not found in the repository"),
            (&inherited[..], json!({ "dir": "/", "path": secret }), "no git repository contains"),
            (&inherited[..], json!({ "dir": beside, "path": "own.json" }), "no git repository contains"),
        ] {
            let (failed, text) = call(repo.path(), env, "centinela_check_config", args.clone());
            assert!(failed && text.contains(expected), "{args}: {text}");
        }
        for tool in ["centinela_review", "centinela_doctor"] {
            let (failed, text) = call(repo.path(), &[], tool, json!({ "dir": evil, "config": secret }));
            assert!(failed && text.contains("not found in the repository"), "{tool}: {text}");
        }

        // Finding the root needs no git, so a broken git is not reported as a missing repository.
        let args = json!({ "dir": repo.path().to_str().unwrap(), "path": "sub/own.json" });
        let (failed, text) = call(repo.path(), &[("PATH", "")], "centinela_check_config", args);
        assert!(!failed, "{text}");
    }

    #[test]
    fn mcp_root_skips_invalid_git_entries() {
        let (repo, outside) = repo_and_outside();
        let sub = repo.path().join("sub");
        fs::create_dir_all(sub.join(".git")).unwrap();
        fs::create_dir_all(sub.join("deeper")).unwrap();
        fs::write(sub.join("deeper/.git"), "not a pointer\n").unwrap();
        fs::create_dir_all(outside.path().join(".git")).unwrap();
        fs::write(repo.path().join("top.json"), "{}\n").unwrap();
        for tool in ["centinela_review", "centinela_doctor"] {
            let args = json!({ "dir": sub, "config": "../top.json" });
            let (failed, text) = call(repo.path(), &[], tool, args);
            assert!(!failed, "{tool}: {text}");
        }
        let args = json!({ "dir": sub.join("deeper"), "path": "../../top.json" });
        let (failed, text) = call(repo.path(), &[], "centinela_check_config", args);
        assert!(!failed, "{text}");
        let args = json!({ "dir": outside.path(), "path": "own.json" });
        let (failed, text) = call(repo.path(), &[], "centinela_check_config", args.clone());
        assert!(failed && text.contains("no git repository contains"), "{text}");

        // A linked worktree or submodule has a `.git` file instead.
        fs::remove_dir(outside.path().join(".git")).unwrap();
        fs::write(outside.path().join(".git"), "gitdir: elsewhere\n").unwrap();
        let (failed, text) = call(repo.path(), &[], "centinela_check_config", args);
        assert!(!failed, "{text}");
    }

    /// The status and detail of the `config` check in a doctor report.
    fn config_check(report: &str) -> (String, String) {
        let report: Value = serde_json::from_str(report).expect("doctor report");
        let checks = report["checks"].as_array().expect("checks");
        assert!(checks.iter().any(|c| c["name"] == "workflow"), "not a full report: {report}");
        let config = checks.iter().find(|c| c["name"] == "config").expect("config check");
        let text = |key: &str| config[key].as_str().unwrap_or_default().to_owned();
        (text("status"), text("detail"))
    }

    #[test]
    fn mcp_root_is_the_one_git_would_find() {
        let (repo, outside) = repo_and_outside();
        fs::create_dir_all(repo.path().join(".github")).unwrap();
        fs::copy(repo.path().join("sub/own.json"), repo.path().join(".github/centinela.json")).unwrap();
        let sub = repo.path().join("sub");
        let git = sub.join(".git");
        for (head, dirs) in [("ref: refs/heads/main\n", false), ("junk\n", true)] {
            fs::create_dir_all(&git).unwrap();
            fs::write(git.join("HEAD"), head).unwrap();
            if dirs {
                fs::create_dir_all(git.join("objects")).unwrap();
                fs::create_dir_all(git.join("refs")).unwrap();
            }
            let (failed, text) = call(repo.path(), &[], "centinela_review", json!({ "dir": sub }));
            assert!(!failed && text.contains("marker"), "{head}: {text}");
            let (_, text) = call(repo.path(), &[], "centinela_doctor", json!({ "dir": sub }));
            assert_eq!(config_check(&text).0, "ok", "{head}: {text}");
            fs::remove_dir_all(&git).unwrap();
        }

        // Every form of `HEAD` git accepts marks a root.
        let at = outside.path();
        fs::create_dir_all(at.join(".git/objects")).unwrap();
        fs::create_dir_all(at.join(".git/refs")).unwrap();
        let head = at.join(".git/HEAD");
        let args = json!({ "dir": at, "path": "own.json" });
        for id in ["a".repeat(40), "b".repeat(64)] {
            fs::write(&head, id).unwrap();
            let (failed, text) = call(at, &[], "centinela_check_config", args.clone());
            assert!(!failed, "{text}");
        }
        fs::remove_file(&head).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", &head).unwrap();
        let (failed, text) = call(at, &[], "centinela_check_config", args);
        assert!(!failed, "{text}");
    }

    #[test]
    fn mcp_review_and_doctor_confine_the_default_config() {
        let (repo, outside) = repo_and_outside();
        let dir = repo.path();
        let dot = dir.join(".github");
        let file = dot.join("centinela.json");
        fs::write(outside.path().join("centinela.json"), r#"{"leaked":1}"#).unwrap();
        let run = |tool: &str, at: &Path| call(outside.path(), &[], tool, json!({ "dir": at }));
        let refused = "centinela: config file not found in the repository: .github/centinela.json";
        // Review refuses to run; doctor still reports, with the refusal as its config check.
        let failed_check = |detail: &str| ("fail".to_owned(), detail.to_owned());
        let assert_refused = |case: &str| {
            assert_eq!(run("centinela_review", dir), (true, refused.to_owned()), "{case}");
            let (failed, text) = run("centinela_doctor", dir);
            assert!(!failed && !text.contains("leaked"), "{case}: {text}");
            assert_eq!(config_check(&text), failed_check(refused), "{case}");
        };

        for (case, target) in [
            ("outside", outside.path().join("centinela.json")),
            ("dangling", dir.join("nowhere.json")),
        ] {
            fs::create_dir_all(&dot).unwrap();
            std::os::unix::fs::symlink(target, &file).unwrap();
            assert_refused(case);
            fs::remove_file(&file).unwrap();
        }
        fs::remove_dir(&dot).unwrap();
        for (case, target) in [("outside .github", outside.path()), ("dangling .github", &dir.join("nowhere"))] {
            std::os::unix::fs::symlink(target, &dot).unwrap();
            assert_refused(case);
            fs::remove_file(&dot).unwrap();
        }

        fs::create_dir_all(&dot).unwrap();
        fs::write(&file, vec![b' '; 256 * 1024 + 1]).unwrap();
        let too_big = "centinela: config file exceeds 262144 bytes: .github/centinela.json";
        assert_eq!(run("centinela_review", dir), (true, too_big.to_owned()));
        assert_eq!(config_check(&run("centinela_doctor", dir).1), failed_check(too_big));
        fs::create_dir_all(outside.path().join(".github")).unwrap();
        fs::write(outside.path().join(".github/centinela.json"), "{}\n").unwrap();
        let (status, detail) = config_check(&run("centinela_doctor", outside.path()).1);
        assert!(status == "fail" && detail.contains("no git repository contains"), "{detail}");
        fs::copy(dir.join("sub/own.json"), &file).unwrap();
        let (failed, text) = run("centinela_review", dir);
        assert!(!failed && text.contains("marker"), "{text}");
        let (failed, text) = run("centinela_doctor", dir);
        assert!(!failed && text.contains(".github/centinela.json valid"), "{text}");
    }

    #[test]
    fn mcp_without_a_config_never_reads_one_from_the_root_git_reports() {
        let outer = TempDir::new("cfg-outer");
        let repo = outer.path().join("repo");
        let evil = repo.join("fix/evil");
        fs::create_dir_all(outer.path().join(".github")).unwrap();
        fs::write(outer.path().join(".github/centinela.json"), r#"{"leaked":1}"#).unwrap();
        fs::create_dir_all(evil.join("refs")).unwrap();
        fs::create_dir_all(evil.join("objects")).unwrap();
        git_in(&repo, &["init", "-b", "main"]);
        fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let worktree = outer.path().to_str().unwrap();
        fs::write(
            evil.join("config"),
            format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = {worktree}\n"),
        )
        .unwrap();
        for tool in ["centinela_review", "centinela_doctor"] {
            let (_, text) = call(&repo, &[], tool, json!({ "dir": evil }));
            assert!(!text.contains("leaked"), "{tool}: {text}");
        }

        // Doctor keeps working outside any repository.
        let plain = TempDir::new("cfg-plain");
        let (failed, text) = call(&repo, &[], "centinela_doctor", json!({ "dir": plain.path() }));
        assert!(!failed && text.contains("using built-in defaults"), "{text}");
    }

    #[test]
    fn cli_config_flag_still_accepts_a_file_outside_the_repository() {
        let (repo, outside) = repo_and_outside();
        let config = outside.path().join("own.json");
        for args in [&["review"][..], &["doctor", "--offline"][..]] {
            let out = Command::new(bin_path())
                .args(args)
                .arg("--config")
                .arg(&config)
                .env("CENTINELA_ENGINE", "rust")
                .current_dir(repo.path())
                .output()
                .expect("run centinela");
            assert!(out.status.success(), "{args:?}: {out:?}");
        }
    }

    #[test]
    fn config_linked_to_a_device_is_rejected_without_reading_it() {
        let dir = TempDir::new("device-config");
        git_in(dir.path(), &["init", "-b", "main"]);
        fs::create_dir_all(dir.path().join(".github")).unwrap();
        std::os::unix::fs::symlink("/dev/stdin", dir.path().join(".github/centinela.json")).unwrap();
        let replies = mcp(
            dir.path(),
            &[
                tool_call("centinela_review", json!({})),
                br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#.to_vec(),
            ],
        );
        assert_eq!(replies.len(), 2, "the next request was swallowed: {replies:?}");
        assert_eq!(replies[0]["result"]["isError"], true);
    }
}

#[test]
fn retired_github_models_provider_is_rejected() {
    let dir = TempDir::new("retired-provider");
    git_in(dir.path(), &["init", "-b", "main"]);
    git_in(dir.path(), &["commit", "--allow-empty", "-m", "init"]);
    fs::write(dir.path().join("app.js"), "export const a = 1;\n").unwrap();
    git_in(dir.path(), &["add", "app.js"]);
    let at = dir.path().to_str().unwrap();
    let config = dir.path().join(".github/centinela.json");
    fs::create_dir_all(dir.path().join(".github")).unwrap();
    // No Node, so nothing can fall back to the engine that still accepts it.
    let run = |args: &[&str], envs: &[(&str, &str)]| {
        let out = Command::new(bin_path())
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("CENTINELA_NODE_BIN", "centinela-no-such-node")
            .envs(envs.iter().copied())
            .output()
            .expect("run centinela");
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8_lossy(&text).into_owned())
    };
    let review = ["review", "--ai", "--staged", "--dir", at];
    let doctor = ["doctor", "--dir", at, "--offline"];
    let init = ["init", "--dir", at, "--provider", "github-models"];
    let supported = "supported providers: auto, anthropic, openai, gemini";

    let token = ("GITHUB_MODELS_TOKEN", "t");
    let selected = [("CENTINELA_AI_PROVIDER", "github-models"), ("OPENAI_API_KEY", "k")];
    for (args, envs) in [
        (&init[..], &[][..]),
        (&review, &[token]),
        (&review, &selected),
        (&doctor, &[token]),
        (&doctor, &selected),
    ] {
        let (ok, text) = run(args, envs);
        assert!(!ok && text.contains(supported), "{args:?} {envs:?}: {text}");
    }

    fs::write(&config, r#"{"ai":{"provider":"github-models"}}"#).unwrap();
    let check_config = ["check-config", config.to_str().unwrap()];
    for args in [&check_config[..], &review, &doctor] {
        let (ok, text) = run(args, &[token, ("OPENAI_API_KEY", "k")]);
        assert!(!ok && text.contains(supported), "{args:?}: {text}");
    }
}
