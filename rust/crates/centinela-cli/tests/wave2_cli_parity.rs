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
            "github-models",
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
            "github-models",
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
        r#"{"mode":"team","ai":{"provider":"anthropic"},"rules":{"astGrep":[{"id":"no-eval","severity":"blocking","language":"typescript","pattern":"eval($X)","message":"No eval."}]}}"#,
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
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }),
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
}
