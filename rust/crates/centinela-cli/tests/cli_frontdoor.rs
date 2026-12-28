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
fn unported_subcommand_delegates_to_node_and_preserves_exit_code() {
    let help = Command::new(bin_path())
        .args(["check-config", "--help"])
        .current_dir(repo_root())
        .output()
        .expect("check-config --help");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("centinela check-config"));

    let missing = Command::new(bin_path())
        .args(["check-config", "does-not-exist.json"])
        .current_dir(repo_root())
        .output()
        .expect("check-config missing");
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("config file not found"));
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
}
