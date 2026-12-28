//! Pure PR hygiene detectors matching `src/lib/hygiene.mjs`.

use crate::checks::{PrCommit, PrFile};
use crate::core::{Finding, slice_utf16, utf16_len};
use crate::glob::GlobMatcher;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BranchPrBase {
    #[serde(rename = "ref")]
    pub ref_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BranchPrInfo {
    pub mergeable: Option<bool>,
    pub mergeable_state: Option<String>,
    pub base: Option<BranchPrBase>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct OpenPullInfo {
    pub number: u64,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub commits: Vec<PrCommit>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CheckAnnotation {
    pub path: Option<String>,
    pub start_line: Option<usize>,
    pub message: Option<String>,
    pub annotation_level: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CheckRunOutput {
    pub title: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CheckRunInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub output: Option<CheckRunOutput>,
    #[serde(default)]
    pub annotations: Vec<CheckAnnotation>,
}

fn migration_file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(.+/migrations)/(\d+)_[^/]+\.sql$").unwrap())
}

fn trivial_subject_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(merge\b|wip\b|fixup!|squash!|revert\b)").unwrap())
}

/// Flags merge conflicts and optionally branches far behind base.
pub fn check_branch_state(
    pr: &BranchPrInfo,
    behind_by: Option<i64>,
    config: &Value,
) -> Vec<Finding> {
    let mut results = Vec::new();
    let check_conflicts = config
        .pointer("/hygiene/checkConflicts")
        .and_then(Value::as_bool)
        != Some(false);
    let base = pr
        .base
        .as_ref()
        .and_then(|b| b.ref_name.as_deref())
        .unwrap_or("main");
    if check_conflicts
        && (pr.mergeable == Some(false) || pr.mergeable_state.as_deref() == Some("dirty"))
    {
        let mut params = Map::new();
        params.insert("base".into(), json!(base));
        results.push(Finding::new("merge-conflict", "blocking").with_params(params));
    }
    let max_behind = config
        .pointer("/hygiene/maxBehindCommits")
        .and_then(Value::as_i64);
    if let (Some(max_b), Some(behind)) = (max_behind, behind_by)
        && max_b > 0
        && behind > max_b
    {
        let mut params = Map::new();
        params.insert("behindBy".into(), json!(behind));
        params.insert("maxBehind".into(), json!(max_b));
        params.insert("base".into(), json!(base));
        results.push(Finding::new("branch-behind", "suggestion").with_params(params));
    }
    results
}

/// Detects numbered SQL migration files added by a PR whose prefix collides with or predates base.
pub fn check_migration_collisions(
    files: &[PrFile],
    base_paths: &[String],
    config: &Value,
) -> Vec<Finding> {
    let mig_cfg = config.pointer("/hygiene/migrations");
    if mig_cfg.and_then(Value::as_bool) == Some(false) {
        return Vec::new();
    }
    let custom_pattern = mig_cfg
        .and_then(Value::as_str)
        .filter(|&s| s != "auto")
        .map(|pat| GlobMatcher::new(&[pat]));

    let mut max_by_dir: HashMap<String, u64> = HashMap::new();
    let mut width_by_dir: HashMap<String, usize> = HashMap::new();
    for file in base_paths {
        if let Some(ref pat) = custom_pattern
            && !pat.is_match(file)
        {
            continue;
        }
        let Some(caps) = migration_file_re().captures(file) else {
            continue;
        };
        let dir = &caps[1];
        let digits = &caps[2];
        let Ok(num) = digits.parse::<u64>() else {
            continue;
        };
        let replace = match max_by_dir.get(dir) {
            None => true,
            Some(&cur) => num > cur,
        };
        if replace {
            max_by_dir.insert(dir.to_owned(), num);
            width_by_dir.insert(dir.to_owned(), digits.len());
        }
    }
    if max_by_dir.is_empty() {
        return Vec::new();
    }

    let mut results = Vec::new();
    for file in files {
        if file.status.as_deref() != Some("added") {
            continue;
        }
        if let Some(ref pat) = custom_pattern
            && !pat.is_match(&file.filename)
        {
            continue;
        }
        let Some(caps) = migration_file_re().captures(&file.filename) else {
            continue;
        };
        let dir = &caps[1];
        let digits = &caps[2];
        let Some(&latest) = max_by_dir.get(dir) else {
            continue;
        };
        let Ok(num) = digits.parse::<u64>() else {
            continue;
        };
        if num <= latest {
            let width = width_by_dir.get(dir).copied().unwrap_or(digits.len());
            let mut params = Map::new();
            params.insert("prefix".into(), json!(digits));
            params.insert("latest".into(), json!(format!("{latest:0width$}")));
            params.insert("next".into(), json!(format!("{:0width$}", latest + 1)));
            results.push(
                Finding::new("migration-collision", "blocking")
                    .with_params(params)
                    .with_file(&file.filename),
            );
        }
    }
    results
}

fn commit_subject(message: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let ws = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let first = message.split('\n').next().unwrap_or("");
    ws.replace_all(first, " ").trim().to_lowercase()
}

/// Detects PRs carrying commits whose subject matches another open non-draft PR.
pub fn check_pr_overlap(
    number: u64,
    commits: &[PrCommit],
    open_pulls: &[OpenPullInfo],
    config: &Value,
) -> Vec<Finding> {
    if config
        .pointer("/hygiene/checkOverlap")
        .and_then(Value::as_bool)
        == Some(false)
        || open_pulls.is_empty()
        || commits.is_empty()
    {
        return Vec::new();
    }
    let mut own_order: Vec<String> = Vec::new();
    let mut own_seen: HashSet<String> = HashSet::new();
    for c in commits {
        let subject = commit_subject(&c.message);
        if utf16_len(&subject) >= 16
            && !trivial_subject_re().is_match(&subject)
            && own_seen.insert(subject.clone())
        {
            own_order.push(subject);
        }
    }
    if own_order.is_empty() {
        return Vec::new();
    }

    let mut overlaps = Vec::new();
    for other in open_pulls {
        if other.number == number || other.draft {
            continue;
        }
        let mut other_subjects = HashSet::new();
        let title_subj = commit_subject(&other.title);
        if utf16_len(&title_subj) >= 16 && !trivial_subject_re().is_match(&title_subj) {
            other_subjects.insert(title_subj);
        }
        for c in &other.commits {
            let s = commit_subject(&c.message);
            if utf16_len(&s) >= 16 && !trivial_subject_re().is_match(&s) {
                other_subjects.insert(s);
            }
        }
        if let Some(shared) = own_order.iter().find(|s| other_subjects.contains(*s)) {
            overlaps.push((other.number, shared.clone()));
        }
    }

    overlaps
        .into_iter()
        .take(3)
        .map(|(num, subject)| {
            let mut params = Map::new();
            params.insert("number".into(), json!(num));
            params.insert("subject".into(), json!(subject));
            Finding::new("pr-overlap", "maintainer").with_params(params)
        })
        .collect()
}

fn clean_digest_line(text: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let ws = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let flat = text.replace("\r\n", " ").replace('\n', " ");
    let collapsed = ws.replace_all(&flat, " ");
    let cleaned: String = collapsed
        .chars()
        .filter(|&c| !matches!(c, '`' | '<' | '>'))
        .collect();
    slice_utf16(cleaned.trim(), 140).to_owned()
}

/// Summarizes failed CI check runs and error annotations, ignoring Centinela's own status context.
pub fn check_ci_failures(check_runs: &[CheckRunInfo], config: &Value) -> Vec<Finding> {
    if config
        .pointer("/hygiene/checkCi")
        .and_then(Value::as_bool)
        == Some(false)
        || check_runs.is_empty()
    {
        return Vec::new();
    }
    let own = config
        .get("statusContext")
        .and_then(Value::as_str)
        .unwrap_or("centinela")
        .to_lowercase();

    let mut failed = Vec::new();
    for run in check_runs {
        if run.status != "completed" {
            continue;
        }
        let conclusion = run.conclusion.as_deref().unwrap_or("");
        if !matches!(conclusion, "failure" | "timed_out" | "action_required") {
            continue;
        }
        if run.name.to_lowercase().contains(&own) {
            continue;
        }
        let annotations: Vec<String> = run
            .annotations
            .iter()
            .filter(|a| {
                a.message.as_deref().is_some_and(|m| !m.is_empty())
                    && a.annotation_level.as_deref() != Some("notice")
            })
            .take(2)
            .map(|a| {
                let loc = match (a.path.as_deref(), a.start_line) {
                    (Some(p), Some(line)) if !p.is_empty() && line > 0 => format!("{p}:{line} "),
                    _ => String::new(),
                };
                clean_digest_line(&format!("{loc}{}", a.message.as_deref().unwrap_or("")))
            })
            .filter(|s| !s.is_empty())
            .collect();
        let fallback_src = run
            .output
            .as_ref()
            .and_then(|o| {
                o.title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| o.summary.as_deref().filter(|s| !s.is_empty()))
            })
            .unwrap_or("");
        let fallback = clean_digest_line(fallback_src);
        let summary = annotations
            .first()
            .cloned()
            .or_else(|| (!fallback.is_empty()).then_some(fallback));

        failed.push(json!({
            "name": run.name,
            "conclusion": conclusion,
            "url": run.html_url,
            "summary": summary,
            "annotations": annotations,
        }));
    }
    if failed.is_empty() {
        return Vec::new();
    }
    let checks: Vec<Value> = failed
        .iter()
        .take(6)
        .map(|f| f["name"].clone())
        .collect();
    let highlights: Vec<String> = failed
        .iter()
        .filter_map(|f| {
            f["summary"]
                .as_str()
                .map(|s| format!("{}: {s}", f["name"].as_str().unwrap_or("")))
        })
        .take(3)
        .collect();
    let mut params = Map::new();
    params.insert("checks".into(), Value::Array(checks));
    params.insert("total".into(), json!(failed.len()));
    params.insert(
        "details".into(),
        Value::Array(failed.into_iter().take(6).collect()),
    );
    params.insert("highlights".into(), json!(highlights));
    vec![Finding::new("ci-failure", "suggestion").with_params(params)]
}
