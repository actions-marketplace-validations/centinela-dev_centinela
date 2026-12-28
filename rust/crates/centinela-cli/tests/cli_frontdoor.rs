use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_centinela"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repo root")
}

fn run_bridge(payload: Value) -> (bool, Value) {
    let mut child = Command::new(bin_path())
        .arg("bridge")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn centinela bridge");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();

    let output = child.wait_with_output().expect("wait centinela bridge");
    let parsed: Value =
        serde_json::from_slice(&output.stdout).expect("bridge stdout should be valid JSON");
    (output.status.success(), parsed)
}

#[test]
fn version_matches_workspace_version_in_both_engines() {
    let rust_out = Command::new(bin_path())
        .arg("--version")
        .current_dir(repo_root())
        .output()
        .expect("run rust --version");
    assert!(rust_out.status.success());

    let node_out = Command::new(bin_path())
        .arg("--version")
        .env("CENTINELA_ENGINE", "node")
        .current_dir(repo_root())
        .output()
        .expect("run node --version");
    assert!(node_out.status.success());

    assert_eq!(
        String::from_utf8_lossy(&rust_out.stdout).trim(),
        String::from_utf8_lossy(&node_out.stdout).trim()
    );
}

#[test]
fn invalid_engine_env_fails_closed_with_exit_2() {
    let out = Command::new(bin_path())
        .arg("--version")
        .env("CENTINELA_ENGINE", "bogus")
        .output()
        .expect("run with invalid engine");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid CENTINELA_ENGINE"));
}

#[test]
fn native_check_config_matches_node_engine_across_cases() {
    for engine in ["rust", "node"] {
        let help = Command::new(bin_path())
            .args(["check-config", "--help"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config --help");
        assert!(help.status.success(), "{engine}: --help should succeed");
        assert_eq!(
            String::from_utf8_lossy(&help.stdout).trim(),
            "Usage:\n  centinela check-config [path]   Validate .github/centinela.json (or a given file)"
        );

        let missing = Command::new(bin_path())
            .args(["check-config", "does-not-exist.json"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config missing");
        assert_eq!(missing.status.code(), Some(1), "{engine}: missing file exit 1");
        assert_eq!(
            String::from_utf8_lossy(&missing.stderr).trim(),
            "centinela: config file not found: does-not-exist.json"
        );

        let dir = Command::new(bin_path())
            .args(["check-config", "src"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config dir");
        assert_eq!(dir.status.code(), Some(1), "{engine}: directory exit 1");
        assert_eq!(
            String::from_utf8_lossy(&dir.stderr).trim(),
            "centinela: not a config file: src"
        );

        let extra_arg = Command::new(bin_path())
            .args(["check-config", "a.json", "b.json"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config extra positional");
        assert_eq!(extra_arg.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&extra_arg.stderr).trim(),
            "centinela check-config: expected at most one config file path"
        );

        let unknown_flag = Command::new(bin_path())
            .args(["check-config", "--bogus"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config unknown flag");
        assert_eq!(unknown_flag.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&unknown_flag.stderr).contains("centinela check-config:"),
            "{engine}: unknown flag prefix"
        );

        let valid = Command::new(bin_path())
            .args(["check-config", ".github/centinela.json"])
            .env("CENTINELA_ENGINE", engine)
            .current_dir(repo_root())
            .output()
            .expect("check-config valid repo config");
        assert!(
            valid.status.success(),
            "{engine}: repo config failed: {}",
            String::from_utf8_lossy(&valid.stderr)
        );
        assert!(
            String::from_utf8_lossy(&valid.stdout).starts_with("OK .github/centinela.json (mode="),
            "{engine}: stdout={}",
            String::from_utf8_lossy(&valid.stdout)
        );
    }

    // Exact stdout parity on repo config between native Rust and Node engines.
    let rust_ok = Command::new(bin_path())
        .args(["check-config", ".github/centinela.json"])
        .env("CENTINELA_ENGINE", "rust")
        .current_dir(repo_root())
        .output()
        .expect("rust valid");
    let node_ok = Command::new(bin_path())
        .args(["check-config", ".github/centinela.json"])
        .env("CENTINELA_ENGINE", "node")
        .current_dir(repo_root())
        .output()
        .expect("node valid");
    assert_eq!(rust_ok.stdout, node_ok.stdout);
}

#[test]
fn native_check_config_rejects_invalid_and_warns_on_redos() {
    let dir = std::env::temp_dir().join(format!("centinela-check-cfg-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    let bad_path = dir.join("bad.json");
    std::fs::write(&bad_path, r#"{"unknownKey": true}"#).unwrap();
    let bad = Command::new(bin_path())
        .args(["check-config", bad_path.to_str().unwrap()])
        .env("CENTINELA_ENGINE", "rust")
        .output()
        .expect("bad config");
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains(r#"unknown config key "unknownKey""#)
    );

    let warn_path = dir.join("warn.json");
    std::fs::write(
        &warn_path,
        r#"{"rules":{"custom":[{"id":"slow","severity":"suggestion","message":"avoid","pattern":"(a+)+$"}]}}"#,
    )
    .unwrap();
    let warned = Command::new(bin_path())
        .args(["check-config", warn_path.to_str().unwrap()])
        .env("CENTINELA_ENGINE", "rust")
        .output()
        .expect("warn config");
    assert!(warned.status.success());
    let stdout = String::from_utf8_lossy(&warned.stdout);
    assert!(stdout.contains("rules.custom[0].pattern may stall the review"));
    assert!(stdout.contains("OK "));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn node_engine_kill_switch_and_native_ai_review_error_parity() {
    let help = Command::new(bin_path())
        .args(["doctor", "--help"])
        .env("CENTINELA_ENGINE", "node")
        .current_dir(repo_root())
        .output()
        .expect("doctor --help via node");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("centinela doctor"));

    // Create a tiny git repo with a staged file so `--ai` exercises credential checks natively.
    let dir = std::env::temp_dir().join(format!("centinela-ai-cred-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    std::fs::write(dir.join("app.js"), "export const a = 1;\n").unwrap();
    run_git(&["add", "app.js"]);
    run_git(&["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("app.js"), "export const a = 2;\n").unwrap();
    run_git(&["add", "app.js"]);

    let ai_rust = Command::new(bin_path())
        .args(["review", "--ai", "--staged", "--dir", dir.to_str().unwrap()])
        .env("CENTINELA_ENGINE", "rust")
        // Node prints the same error, so make it unavailable.
        .env("CENTINELA_NODE_BIN", "centinela-no-such-node")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GITHUB_MODELS_TOKEN")
        .env_remove("ANTHROPIC_FEDERATION_RULE_ID")
        .env_remove("ANTHROPIC_ORGANIZATION_ID")
        .output()
        .expect("review --ai native");
    assert!(!ai_rust.status.success());
    let stderr = String::from_utf8_lossy(&ai_rust.stderr);
    assert!(
        stderr.contains("centinela review --ai: no AI provider credentials configured"),
        "stderr={stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bridge_dispatches_core_and_ai_operations() {
    let (ok, ping) = run_bridge(json!({ "op": "ping" }));
    assert!(ok);
    assert_eq!(ping["ok"], true);
    assert_eq!(ping["result"]["engine"], "rust");

    let (ok, lang) = run_bridge(json!({
        "op": "detect_language",
        "input": { "texts": ["¿Cómo está el código?", "También pasos"] }
    }));
    assert!(ok);
    assert_eq!(lang["result"], "es");

    let (ok, cost) = run_bridge(json!({
        "op": "estimate_cost_usd",
        "input": {
            "model": "gemini-3.8-flash",
            "provider": "gemini",
            "usage": { "input": 1_000_000, "output": 0, "cacheRead": 0 },
            "now": 1_798_761_600_000i64
        }
    }));
    assert!(ok);
    assert_eq!(cost["result"]["usd"], 1.5);

    let (ok, err) = run_bridge(json!({ "op": "nonexistent" }));
    assert!(!ok);
    assert_eq!(err["ok"], false);

    // Empty stdin must fail closed with non-zero exit status and JSON error.
    let mut empty = Command::new(bin_path())
        .arg("bridge")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bridge empty stdin");
    drop(empty.stdin.take());
    let empty_out = empty.wait_with_output().expect("wait bridge empty stdin");
    assert!(!empty_out.status.success());
    let empty_json: Value = serde_json::from_slice(&empty_out.stdout).expect("valid error JSON");
    assert_eq!(empty_json["ok"], false);
}
