//! Native `centinela doctor` environment and repository diagnostics matching `src/cli-doctor.mjs`.

use centinela_core::config::{AI_PROVIDERS, parse_config_with_warn, resolve_config};
use centinela_core::event_policy::{policy_covers_workflow, strip_yaml_comments, workflow_events};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::OnceLock;

pub const EVENT_POLICY_DOCS: &str =
    "https://github.com/centinela-dev/centinela#public-repositories-allow-pull_request_target";

const DOCTOR_USAGE: &str =
    "Usage:\n  centinela doctor [--dir .] [--config <path>] [--repo owner/name] [--offline] [--json]";

const NODE_FLOOR: &str = ">=26.13.1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub version: String,
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

fn check(name: &str, status: &str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name: name.into(),
        status: status.into(),
        detail: detail.into(),
    }
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?").unwrap());
    let caps = re.captures(raw)?;
    let maj = caps[1].parse().ok()?;
    let min = caps.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let pat = caps.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    Some((maj, min, pat))
}

fn semver_gte(current: &str, minimum: &str) -> bool {
    match (parse_semver(current), parse_semver(minimum)) {
        (Some(a), Some(b)) => a >= b,
        _ => false,
    }
}

struct ProbeResult {
    ok: bool,
    output: String,
}

fn probe_binary(bin: &str, args: &[&str], cwd: Option<&Path>, env: &HashMap<String, String>) -> ProbeResult {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(env);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    match cmd.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let first_line = stdout
                .lines()
                .next()
                .unwrap_or("")
                .trim_end_matches('\r')
                .to_owned();
            ProbeResult {
                ok: out.status.success(),
                output: first_line,
            }
        }
        Err(_) => ProbeResult {
            ok: false,
            output: String::new(),
        },
    }
}

fn invalid_provider_setting(env: &HashMap<String, String>) -> Option<String> {
    let raw = env.get("CENTINELA_AI_PROVIDER")?;
    let norm = raw.trim().to_lowercase();
    if !norm.is_empty() && !AI_PROVIDERS.contains(&norm.as_str()) {
        Some(raw.clone())
    } else {
        None
    }
}

fn resolve_provider(env: &HashMap<String, String>, config: &Value) -> Option<&'static str> {
    let has = |k: &str| env.get(k).is_some_and(|v| !v.is_empty());
    let pinned = config
        .pointer("/ai/provider")
        .and_then(Value::as_str)
        .filter(|&p| p != "auto");
    let env_prov = env
        .get("CENTINELA_AI_PROVIDER")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let configured = pinned
        .map(str::to_owned)
        .or(env_prov)
        .unwrap_or_else(|| "auto".into());
    let has_wif = has("ANTHROPIC_FEDERATION_RULE_ID")
        && has("ANTHROPIC_ORGANIZATION_ID")
        && (has("ACTIONS_ID_TOKEN_REQUEST_URL")
            || has("ANTHROPIC_IDENTITY_TOKEN")
            || has("ANTHROPIC_IDENTITY_TOKEN_FILE"));

    if configured != "auto" {
        return match configured.as_str() {
            "anthropic" => {
                if has_wif {
                    Some("anthropic-wif")
                } else if has("ANTHROPIC_API_KEY") {
                    Some("anthropic")
                } else {
                    None
                }
            }
            "openai" => has("OPENAI_API_KEY").then_some("openai"),
            "gemini" => has("GEMINI_API_KEY").then_some("gemini"),
            "github-models" => has("GITHUB_MODELS_TOKEN").then_some("github-models"),
            _ => None,
        };
    }
    if has_wif {
        return Some("anthropic-wif");
    }
    if has("ANTHROPIC_API_KEY") {
        return Some("anthropic");
    }
    if has("GEMINI_API_KEY") {
        return Some("gemini");
    }
    if has("OPENAI_API_KEY") {
        return Some("openai");
    }
    if has("GITHUB_MODELS_TOKEN") {
        return Some("github-models");
    }
    None
}

struct WorkflowInspect {
    rel: String,
    text: String,
}

fn check_workflow_file(root: &Path, config: &Value) -> (DoctorCheck, Option<WorkflowInspect>) {
    static USES_REUSABLE: OnceLock<Regex> = OnceLock::new();
    static ID_TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static WRITE_ALL_RE: OnceLock<Regex> = OnceLock::new();
    static PRT_RE: OnceLock<Regex> = OnceLock::new();
    static MODELS_READ_RE: OnceLock<Regex> = OnceLock::new();
    static AST_QUOTED_RE: OnceLock<Regex> = OnceLock::new();
    static AST_UNQUOTED_RE: OnceLock<Regex> = OnceLock::new();

    let uses_reusable_re = USES_REUSABLE
        .get_or_init(|| Regex::new(r"(?:^|\s)uses\s*:\s*\S*reusable-centinela\.yml\b").unwrap());
    let id_token_re = ID_TOKEN_RE
        .get_or_init(|| Regex::new(r"(?m)(?:^|[\s,{])id-token\s*:\s*write(?:[\s,}]|$)").unwrap());
    let write_all_re = WRITE_ALL_RE
        .get_or_init(|| Regex::new(r"(?m)(?:^|\s)permissions\s*:\s*write-all(?:\s|$)").unwrap());
    let prt_re = PRT_RE.get_or_init(|| Regex::new(r"\bpull_request_target\b").unwrap());
    let models_read_re =
        MODELS_READ_RE.get_or_init(|| Regex::new(r"(?:^|\s)models\s*:\s*read(?:\s|$)").unwrap());
    let ast_quoted_re = AST_QUOTED_RE
        .get_or_init(|| Regex::new(r#"(?i)(?:^|\s)ast-grep\s*:\s*['"]true['"](?:\s|$)"#).unwrap());
    let ast_unquoted_re = AST_UNQUOTED_RE
        .get_or_init(|| Regex::new(r"(?i)(?:^|\s)ast-grep\s*:\s*true(?:\s|$)").unwrap());

    let wf_dir = root.join(".github/workflows");
    let mut wf_path: Option<PathBuf> = None;
    for name in ["centinela.yml", "centinela.yaml"] {
        let candidate = wf_dir.join(name);
        match fs::metadata(&candidate) {
            Ok(meta) if meta.is_file() => {
                wf_path = Some(candidate);
                break;
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return (
                    check("workflow", "fail", format!("could not inspect {name}: {err}")),
                    None,
                );
            }
        }
    }
    let Some(path) = wf_path else {
        return (
            check(
                "workflow",
                "warn",
                "No .github/workflows/centinela.yml found (run `centinela init --write` to scaffold one).",
            ),
            None,
        );
    };
    let raw_text = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) => {
            return (
                check("workflow", "fail", format!("could not read workflow: {err}")),
                None,
            );
        }
    };
    let text = strip_yaml_comments(&raw_text);
    let rel = path
        .strip_prefix(root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");

    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let uses_reusable = uses_reusable_re.is_match(&text);
    let grants_id_token = id_token_re.is_match(&text) || write_all_re.is_match(&text);
    if uses_reusable && !grants_id_token {
        errors.push(
            "calls reusable-centinela.yml without `id-token: write` permission (Actions will reject startup)",
        );
    }
    if config.get("mode").and_then(Value::as_str) == Some("team") && prt_re.is_match(&text) {
        warnings.push(
            "uses `pull_request_target` with `mode: \"team\"`; prefer standard `pull_request` for internal repos",
        );
    }
    if config.pointer("/ai/provider").and_then(Value::as_str) == Some("github-models")
        && !models_read_re.is_match(&text)
    {
        warnings.push(
            "`ai.provider` is `github-models` but workflow is missing `models: read` permission",
        );
    }
    let ast_count = config
        .pointer("/rules/astGrep")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if ast_count > 0 {
        let has_quoted = ast_quoted_re.is_match(&text);
        let has_unquoted = ast_unquoted_re.is_match(&text);
        if uses_reusable && !has_quoted {
            warnings.push(if has_unquoted {
                "`rules.astGrep` is configured, but `reusable-centinela.yml` requires string `ast-grep: 'true'` (quoted)"
            } else {
                "`rules.astGrep` is configured but workflow does not pass `ast-grep: 'true'`"
            });
        } else if !uses_reusable && !has_quoted && !has_unquoted {
            warnings.push(
                "`rules.astGrep` is configured but workflow does not pass `ast-grep: 'true'`",
            );
        }
    }

    let wf = WorkflowInspect {
        rel: rel.clone(),
        text,
    };
    if !errors.is_empty() {
        let mut combined = errors;
        combined.extend(warnings);
        (
            check("workflow", "fail", format!("{rel}: {}", combined.join("; "))),
            Some(wf),
        )
    } else if !warnings.is_empty() {
        (
            check("workflow", "warn", format!("{rel}: {}", warnings.join("; "))),
            Some(wf),
        )
    } else {
        (
            check("workflow", "ok", format!("{rel} looks aligned with config.")),
            Some(wf),
        )
    }
}

fn gh_failure(not_found: bool, stderr: &str) -> String {
    static HTTP_RE: OnceLock<Regex> = OnceLock::new();
    static AUTH_RE: OnceLock<Regex> = OnceLock::new();
    let http_re = HTTP_RE.get_or_init(|| Regex::new(r"HTTP (\d{3})").unwrap());
    let auth_re = AUTH_RE.get_or_init(|| Regex::new(r"(?i)auth login|not logged").unwrap());

    if not_found {
        return "`gh` is not installed".into();
    }
    if let Some(caps) = http_re.captures(stderr) {
        return format!("GitHub answered HTTP {}", &caps[1]);
    }
    if auth_re.is_match(stderr) {
        return "`gh` is not signed in".into();
    }
    "`gh api` failed".into()
}

fn gh_api_json(
    api_path: &str,
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<Value, (bool, String)> {
    let mut cmd = Command::new("gh");
    cmd.args(["api", api_path])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(env);
    let out = cmd
        .output()
        .map_err(|e| (e.kind() == std::io::ErrorKind::NotFound, e.to_string()))?;
    if !out.status.success() {
        return Err((false, String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| (false, e.to_string()))
}

fn check_event_policy(
    wf: &WorkflowInspect,
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Option<DoctorCheck> {
    let events = workflow_events(&wf.text);
    if !events.iter().any(|e| e == "pull_request_target") {
        return None;
    }
    let see = format!("See {EVENT_POLICY_DOCS}");
    let meta = match gh_api_json("repos/{owner}/{repo}", cwd, env) {
        Ok(v) => v,
        Err((nf, stderr)) => {
            return Some(check(
                "event-policy",
                "warn",
                format!(
                    "could not read the repository ({}; pass --repo owner/name), so whether GitHub blocks pull_request_target is unknown. {see}",
                    gh_failure(nf, &stderr)
                ),
            ));
        }
    };
    let repo = meta
        .get("full_name")
        .and_then(Value::as_str)
        .unwrap_or("the repository");
    let vis = meta.get("visibility").and_then(Value::as_str);
    if vis != Some("public") {
        return Some(match vis {
            Some(v) => check(
                "event-policy",
                "ok",
                format!("{repo} is {v}; GitHub blocks pull_request_target by default only in public repositories."),
            ),
            None => check(
                "event-policy",
                "warn",
                format!("could not determine the visibility of {repo}, so whether GitHub blocks pull_request_target is unknown. {see}"),
            ),
        });
    }

    let mut problems = Vec::new();
    let mut allowed_by = Vec::new();
    let label = |p: &Value| -> String {
        let s = p
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| p.get("id").map(|id| id.to_string().trim_matches('"').to_owned()))
            .unwrap_or_default();
        serde_json::to_string(&s).unwrap_or_else(|_| format!("{s:?}"))
    };

    match gh_api_json("repos/{owner}/{repo}/actions/policies?per_page=100", cwd, env) {
        Err((nf, stderr)) => {
            problems.push(format!(
                "could not read the Actions policies of {repo} ({}; reading them needs admin access), so whether pull_request_target is allowed is unknown",
                gh_failure(nf, &stderr)
            ));
        }
        Ok(list) => {
            let Some(policies) = list.get("policies").and_then(Value::as_array) else {
                problems.push(format!(
                    "unexpected Actions policies response from {repo}, so whether pull_request_target is allowed is unknown"
                ));
                return Some(check(
                    "event-policy",
                    "warn",
                    format!("{}. {see}", problems.join("; ")),
                ));
            };
            if let Some(tc) = list.get("total_count").and_then(Value::as_u64)
                && (tc as usize) > policies.len()
            {
                problems.push(format!(
                    "read {} of {tc} Actions policies, so whether another one restricts {} is unknown",
                    policies.len(),
                    wf.rel
                ));
            }
            let mut unreadable = Vec::new();
            for summary in policies
                .iter()
                .filter(|p| p.get("enforcement").and_then(Value::as_str) == Some("active"))
            {
                let policy = if summary.get("rules").is_some_and(Value::is_array) {
                    summary.clone()
                } else {
                    let id_str = summary
                        .get("id")
                        .map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    let path = format!("repos/{{owner}}/{{repo}}/actions/policies/{id_str}");
                    match gh_api_json(&path, cwd, env) {
                        Ok(v) if v.is_object() => v,
                        Ok(_) => {
                            unreadable.push(format!("{} (unexpected response)", label(summary)));
                            continue;
                        }
                        Err((nf, stderr)) => {
                            unreadable
                                .push(format!("{} ({})", label(summary), gh_failure(nf, &stderr)));
                            continue;
                        }
                    }
                };
                if !policy_covers_workflow(&policy, &wf.rel) {
                    continue;
                }
                let allow_lists: Vec<Vec<String>> = policy
                    .get("rules")
                    .and_then(Value::as_array)
                    .map(|rules| {
                        rules
                            .iter()
                            .filter(|r| {
                                r.get("type").and_then(Value::as_str)
                                    == Some("restrict_action_events")
                            })
                            .filter_map(|r| {
                                r.pointer("/parameters/allowed_events")
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .map(str::to_owned)
                                            .collect()
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if allow_lists.is_empty() {
                    continue;
                }
                if allow_lists
                    .iter()
                    .all(|al| al.iter().any(|e| e == "pull_request_target"))
                {
                    allowed_by.push(label(&policy));
                }
                let missing: Vec<String> = events
                    .iter()
                    .filter(|ev| allow_lists.iter().any(|al| !al.contains(ev)))
                    .map(|ev| format!("`{ev}`"))
                    .collect();
                if !missing.is_empty() {
                    problems.push(format!(
                        "policy {} does not list {}, so those runs of {} are blocked too (it must list every event the workflow uses)",
                        label(&policy),
                        missing.join(", "),
                        wf.rel
                    ));
                }
            }
            if !unreadable.is_empty() {
                problems.push(format!("could not read policy {}", unreadable.join(", ")));
            } else if allowed_by.is_empty() {
                problems.push(format!(
                    "{repo} is public and no active Actions policy allows pull_request_target for {}, so GitHub blocks pull request reviews",
                    wf.rel
                ));
            }
        }
    }

    let mut runs_note = String::new();
    let file_base = wf.rel.rsplit('/').next().unwrap_or(&wf.rel);
    let runs_path = format!(
        "repos/{{owner}}/{{repo}}/actions/workflows/{file_base}/runs?event=pull_request_target&per_page=20"
    );
    match gh_api_json(&runs_path, cwd, env) {
        Ok(runs_doc) => {
            if let Some(runs) = runs_doc.get("workflow_runs").and_then(Value::as_array)
                && let Some(latest) = runs
                    .iter()
                    .find(|r| r.get("status").and_then(Value::as_str) == Some("completed"))
                && latest.get("conclusion").and_then(Value::as_str) == Some("startup_failure")
            {
                let created: String = latest
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(10)
                    .collect();
                let when = format!(
                    "latest pull_request_target run ({created}) ended in startup_failure"
                );
                if !problems.is_empty() {
                    problems.push(format!("the {when}, which may mean GitHub blocked it"));
                } else {
                    runs_note = format!(
                        " The {when}; if GitHub blocked it, edit the pull request description to start a new run."
                    );
                }
            }
        }
        Err((nf, stderr)) => {
            if !stderr.contains("HTTP 404") {
                runs_note = format!(" Recent runs not checked ({}).", gh_failure(nf, &stderr));
            }
        }
    }

    if !problems.is_empty() {
        Some(check(
            "event-policy",
            "warn",
            format!("{}.{runs_note} {see}", problems.join("; ")),
        ))
    } else {
        Some(check(
            "event-policy",
            "ok",
            format!(
                "{repo} is public and policy {} allows pull_request_target for {}.{runs_note} Organization policies were not checked.",
                allowed_by.join(", "),
                wf.rel
            ),
        ))
    }
}

pub fn diagnose_repo(
    dir: &str,
    config_file: Option<&str>,
    repo: Option<&str>,
    offline: bool,
    env: &HashMap<String, String>,
) -> DoctorReport {
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let mut checks = Vec::new();

    // 1. Node.js check (reports parity with Node CLI when present, passes natively when absent).
    let node_probe = probe_binary("node", &["--version"], None, env);
    if node_probe.ok && !node_probe.output.is_empty() {
        let stripped = node_probe.output.trim_start_matches('v');
        let ok = semver_gte(stripped, NODE_FLOOR);
        checks.push(check(
            "node",
            if ok { "ok" } else { "fail" },
            if ok {
                format!("v{stripped} satisfies {NODE_FLOOR}")
            } else {
                format!("v{stripped} does not satisfy required {NODE_FLOOR}")
            },
        ));
    } else {
        checks.push(check(
            "node",
            "ok",
            "native Rust CLI (Node.js not required)",
        ));
    }

    // 2. Target directory validation.
    let target_dir = PathBuf::from(dir);
    let resolved_dir = match fs::metadata(&target_dir) {
        Ok(m) if m.is_dir() => fs::canonicalize(&target_dir).unwrap_or(target_dir),
        Ok(_) => {
            checks.push(check("dir", "fail", format!("not a directory: {dir}")));
            return DoctorReport {
                version,
                ok: false,
                checks,
            };
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            checks.push(check("dir", "fail", format!("not a directory: {dir}")));
            return DoctorReport {
                version,
                ok: false,
                checks,
            };
        }
        Err(err) => {
            checks.push(check(
                "dir",
                "fail",
                format!(r#"cannot inspect directory "{dir}": {err}"#),
            ));
            return DoctorReport {
                version,
                ok: false,
                checks,
            };
        }
    };

    // 3. Git repository detection.
    let mut repo_root = resolved_dir.clone();
    let git_probe = probe_binary(
        "git",
        &["rev-parse", "--show-toplevel"],
        Some(&resolved_dir),
        env,
    );
    if git_probe.ok && !git_probe.output.is_empty() {
        let raw_root = PathBuf::from(&git_probe.output);
        repo_root = fs::canonicalize(&raw_root).unwrap_or(raw_root);
        checks.push(check(
            "git",
            "ok",
            format!("repository root {}", repo_root.display()),
        ));
    } else {
        checks.push(check(
            "git",
            "warn",
            "not inside a git repository (`centinela review` requires git).",
        ));
    }

    // 4. Config validation.
    let mut config = resolve_config(&json!({})).expect("defaults valid");
    if let Some(cf) = config_file {
        if cf.trim().is_empty() {
            checks.push(check("config", "fail", "config file path is empty"));
        } else {
            let target = PathBuf::from(cf);
            match fs::metadata(&target) {
                Ok(m) if m.is_file() => match fs::read_to_string(&target) {
                    Ok(text) => {
                        let mut warnings = Vec::new();
                        match parse_config_with_warn(&text, &mut |w| warnings.push(w)) {
                            Ok(cfg) => {
                                config = cfg;
                                let abs = fs::canonicalize(&target).unwrap_or(target);
                                let rel = abs
                                    .strip_prefix(&repo_root)
                                    .ok()
                                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| {
                                        abs.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| cf.to_owned())
                                    });
                                let ast_n = config
                                    .pointer("/rules/astGrep")
                                    .and_then(Value::as_array)
                                    .map_or(0, Vec::len);
                                checks.push(check(
                                    "config",
                                    "ok",
                                    format!(
                                        "{rel} valid (mode={}, ai.provider={}, ai.profile={}, astGrep={ast_n})",
                                        config["mode"].as_str().unwrap_or(""),
                                        config["ai"]["provider"].as_str().unwrap_or(""),
                                        config["ai"]["profile"].as_str().unwrap_or("")
                                    ),
                                ));
                                for w in warnings {
                                    checks.push(check("config-regex", "warn", w));
                                }
                            }
                            Err(err) => checks.push(check("config", "fail", err)),
                        }
                    }
                    Err(err) => checks.push(check("config", "fail", err.to_string())),
                },
                _ => checks.push(check("config", "fail", format!("config file not found: {cf}"))),
            }
        }
    } else {
        let target = repo_root.join(".github/centinela.json");
        match fs::metadata(&target) {
            Ok(m) if m.is_file() => match fs::read_to_string(&target) {
                Ok(text) => {
                    let mut warnings = Vec::new();
                    match parse_config_with_warn(&text, &mut |w| warnings.push(w)) {
                        Ok(cfg) => {
                            config = cfg;
                            let ast_n = config
                                .pointer("/rules/astGrep")
                                .and_then(Value::as_array)
                                .map_or(0, Vec::len);
                            checks.push(check(
                                "config",
                                "ok",
                                format!(
                                    ".github/centinela.json valid (mode={}, ai.provider={}, ai.profile={}, astGrep={ast_n})",
                                    config["mode"].as_str().unwrap_or(""),
                                    config["ai"]["provider"].as_str().unwrap_or(""),
                                    config["ai"]["profile"].as_str().unwrap_or("")
                                ),
                            ));
                            for w in warnings {
                                checks.push(check("config-regex", "warn", w));
                            }
                        }
                        Err(err) => checks.push(check("config", "fail", err)),
                    }
                }
                Err(err) => checks.push(check("config", "fail", err.to_string())),
            },
            _ => checks.push(check(
                "config",
                "warn",
                "No .github/centinela.json found (using built-in defaults).",
            )),
        }
    }

    // 5. AI provider resolution (never echoes secret values).
    let bad_env = invalid_provider_setting(env);
    let resolved_provider = resolve_provider(env, &config);
    let cfg_provider = config
        .pointer("/ai/provider")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    if let Some(bad) = bad_env
        && cfg_provider == "auto"
    {
        checks.push(check(
            "ai-provider",
            "fail",
            format!(
                r#"invalid CENTINELA_AI_PROVIDER "{bad}" (expected auto, anthropic, openai, gemini, or github-models)"#
            ),
        ));
    } else if let Some(prov) = resolved_provider {
        checks.push(check("ai-provider", "ok", format!("active provider: {prov}")));
    } else if config.pointer("/ai/autoReview").and_then(Value::as_str) == Some("off") {
        checks.push(check(
            "ai-provider",
            "ok",
            "AI auto-review is off (deterministic checks only).",
        ));
    } else {
        checks.push(check(
            "ai-provider",
            "warn",
            "no local BYOK credentials in env (set ANTHROPIC_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY, or GITHUB_MODELS_TOKEN for `centinela review --ai`; CI uses GitHub secrets).",
        ));
    }

    // 6. Optional local `typos` binary.
    let explicit_typos = env.get("TYPOS_BIN").filter(|s| !s.is_empty());
    let typos_bin = explicit_typos.map(String::as_str).unwrap_or("typos");
    let typos_probe = probe_binary(typos_bin, &["--version"], None, env);
    let typos_disabled = config.pointer("/language/typos").and_then(Value::as_bool) == Some(false);
    if typos_probe.ok {
        let detail = if typos_probe.output.is_empty() {
            typos_bin.to_owned()
        } else {
            typos_probe.output
        };
        checks.push(check("typos", "ok", detail));
    } else if let Some(bin) = explicit_typos {
        checks.push(check(
            "typos",
            if typos_disabled { "warn" } else { "fail" },
            format!(r#"TYPOS_BIN "{bin}" could not be executed."#),
        ));
    } else if typos_disabled {
        checks.push(check("typos", "ok", "disabled in config"));
    } else {
        checks.push(check(
            "typos",
            "warn",
            format!(r#"binary "{typos_bin}" not found on PATH (local typo checks will be skipped)."#),
        ));
    }

    // 7. Optional local `ast-grep` binary (rejects Linux shadow-utils `/usr/bin/sg`).
    let ast_needed = config
        .pointer("/rules/astGrep")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let explicit_ast = env.get("AST_GREP_BIN").filter(|s| !s.is_empty());
    let ast_bin = explicit_ast.map(String::as_str).unwrap_or("ast-grep");
    let ast_probe = probe_binary(ast_bin, &["--version"], None, env);
    let is_ast_grep = |s: &str| s.to_ascii_lowercase().contains("ast-grep");
    if ast_probe.ok && is_ast_grep(&ast_probe.output) {
        checks.push(check("ast-grep", "ok", ast_probe.output));
    } else if let Some(bin) = explicit_ast {
        checks.push(check(
            "ast-grep",
            if ast_needed { "fail" } else { "warn" },
            if ast_probe.ok {
                format!(r#"AST_GREP_BIN "{bin}" did not identify as ast-grep."#)
            } else {
                format!(r#"AST_GREP_BIN "{bin}" could not be executed."#)
            },
        ));
    } else {
        let sg_probe = probe_binary("sg", &["--version"], None, env);
        if sg_probe.ok && is_ast_grep(&sg_probe.output) {
            checks.push(check("ast-grep", "ok", sg_probe.output));
        } else if ast_needed {
            checks.push(check(
                "ast-grep",
                "warn",
                "ast-grep not found on PATH (rules.astGrep configured; install ast-grep or set AST_GREP_BIN).",
            ));
        } else {
            checks.push(check(
                "ast-grep",
                "ok",
                "not installed (optional; no rules.astGrep configured).",
            ));
        }
    }

    // 8. Workflow alignment check.
    let (wf_check, wf_info) = check_workflow_file(&repo_root, &config);
    checks.push(wf_check);

    // 9. Event policy check via `gh api` unless `--offline`.
    if let Some(ref wf) = wf_info
        && !offline
    {
        let mut gh_env = env.clone();
        if let Some(r) = repo {
            gh_env.insert("GH_REPO".into(), r.to_owned());
        }
        if let Some(policy_check) = check_event_policy(wf, &repo_root, &gh_env) {
            checks.push(policy_check);
        }
    }

    let ok = checks.iter().all(|c| c.status != "fail");
    DoctorReport {
        version,
        ok,
        checks,
    }
}

pub fn format_doctor_report(report: &DoctorReport, as_json: bool) -> String {
    if as_json {
        return serde_json::to_string_pretty(report).unwrap_or_default();
    }
    let mut lines = vec![format!("centinela doctor v{}", report.version)];
    for c in &report.checks {
        let icon = match c.status.as_str() {
            "ok" => "OK  ",
            "warn" => "WARN",
            "fail" => "FAIL",
            other => other,
        };
        lines.push(format!("[{icon}] {}: {}", c.name, c.detail));
    }
    let fails = report.checks.iter().filter(|c| c.status == "fail").count();
    let warns = report.checks.iter().filter(|c| c.status == "warn").count();
    lines.push(String::new());
    lines.push(if fails > 0 {
        format!("Result: {fails} failure(s), {warns} warning(s).")
    } else if warns > 0 {
        format!("Result: ready with {warns} warning(s).")
    } else {
        "Result: all checks passed.".into()
    });
    lines.join("\n")
}

fn is_valid_repo_arg(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if name.contains('/') || owner.is_empty() || name.is_empty() || name == "." || name == ".." {
        return false;
    }
    owner
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn take_opt_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    if let Some((_, val)) = args[*i].split_once('=') {
        return Ok(val.to_owned());
    }
    if *i + 1 >= args.len() {
        return Err(format!("centinela doctor: Option '{flag}' argument missing"));
    }
    *i += 1;
    Ok(args[*i].clone())
}

pub fn run_doctor(args: &[String]) -> ExitCode {
    let mut dir: Option<String> = None;
    let mut config: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut offline = false;
    let mut as_json = false;
    let mut help = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let key = arg.split('=').next().unwrap_or(arg);
        let res: Result<(), String> = match key {
            "-h" | "--help" => {
                help = true;
                Ok(())
            }
            "--offline" => {
                offline = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            "--dir" => take_opt_value(args, &mut i, "--dir").map(|v| dir = Some(v)),
            "--config" => take_opt_value(args, &mut i, "--config").map(|v| config = Some(v)),
            "--repo" => take_opt_value(args, &mut i, "--repo").map(|v| repo = Some(v)),
            _ if arg.starts_with('-') => Err(format!("centinela doctor: Unknown option '{arg}'")),
            _ => Err(format!("centinela doctor: Unexpected argument '{arg}'")),
        };
        if let Err(err) = res {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
        i += 1;
    }

    if help {
        println!("{DOCTOR_USAGE}");
        return ExitCode::SUCCESS;
    }

    if let Some(ref r) = repo
        && !is_valid_repo_arg(r)
    {
        eprintln!(r#"centinela doctor: invalid --repo "{r}" (expected owner/name)"#);
        return ExitCode::from(1);
    }

    let env: HashMap<String, String> = std::env::vars().collect();
    let report = diagnose_repo(
        dir.as_deref().filter(|s| !s.is_empty()).unwrap_or("."),
        config.as_deref(),
        repo.as_deref(),
        offline,
        &env,
    );
    println!("{}", format_doctor_report(&report, as_json));
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
