//! JSON function parity bridge contract for cross-runtime verification against `src/lib/*`.

use crate::checks::{
    DependencyInfo, GlossaryEntry, LocaleGap, PrCommit, PrFile, PrTotals, PullRequestCheckInput,
    TypoInfo, check_issue, check_patterns_with_warn, check_pull_request_with_warn, size_of,
};
use crate::config::{parse_config_with_warn, parse_remote_ref, resolve_config_with_warn};
use crate::core::{
    Finding, added_lines, compare_findings, marker_for, parse_marker, sections,
};
use crate::diff::{parse_unified_diff, unquote_git_path};
use crate::enrich::{changed_dependencies, pinned_version};
use crate::event_policy::{policy_covers_workflow, workflow_events};
use crate::glob::{Glob, escape_glob};
use crate::hash::{review_key, rules_version, sha256_hex};
use crate::hygiene::{
    BranchPrInfo, CheckRunInfo, OpenPullInfo, check_branch_state, check_ci_failures,
    check_migration_collisions, check_pr_overlap,
};
use crate::language::detect_language;
use crate::learnings::{
    apply_suppressions, classify_scope, detect_regression_pulls, escape_prose, inline_code,
    merge_learning_layers, parse_learnings_doc, parse_regression_pull, plan_learning_updates,
    render_learn_command_reply, render_learning_pr_body, sanitize_prose, sanitize_shared_candidate,
    select_learnings_for_files, validate_regression_candidates,
};
use crate::packs::{apply_stack, detect_packs, manifest_paths};
use crate::regex_risk::regex_risk;
use crate::render::{
    RenderCommentInput, format_usd, render_comment, resolve_ui_language, tu_coverage_gaps,
};
use crate::run_event::{ModelCallUsage, build_run_event, summarize_usage};
use crate::secrets::find_secret;
use crate::template::{find_contributing, find_template, template_sections};
use crate::time_util::parse_iso8601_ms;
use crate::walkthrough::{
    AgentPromptFinding, BudgetSection, build_agent_prompt, build_walkthrough, classify_layer,
    enforce_comment_budget, estimate_effort, extract_exported_signatures, is_valid_mermaid,
};
use crate::workflows::{ChangedFileRef, WorkflowFile, check_workflows, jobs, run_lines, untrusted};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Deserialize)]
pub struct BridgeRequest {
    pub op: String,
    #[serde(default)]
    pub input: Value,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct BridgeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BridgeResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Sha256Input {
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesVersionInput {
    sources: Vec<String>,
    config: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewKeyInput {
    rules_version: String,
    kind: String,
    #[serde(default)]
    head_sha: String,
    title: Option<String>,
    body: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct DetectLanguageInput {
    texts: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GlobMatchInput {
    glob: String,
    file: String,
}

#[derive(Debug, Deserialize)]
struct RegexRiskInput {
    pattern: String,
    #[serde(default)]
    flags: String,
}

fn parse_input<T: for<'de> Deserialize<'de>>(val: &Value) -> Result<T, BridgeResponse> {
    serde_json::from_value(val.clone()).map_err(|e| BridgeResponse::err(e.to_string()))
}

fn str_vec_field(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Evaluates a single fixture entry from `evals/fixtures/*.json`, mirroring `evals/run-eval.mjs:evaluateCase`.
fn eval_fixture_case(entry: &Value) -> Result<Value, String> {
    let base_config = match entry.get("config") {
        Some(cfg) if !cfg.is_null() => resolve_config_with_warn(cfg, &mut |_| {})?,
        _ => parse_config_with_warn("", &mut |_| {})?,
    };
    let packs = str_vec_field(entry, "packs");
    let base_paths = str_vec_field(entry, "basePaths");
    let applied = apply_stack(&base_config, &packs, &base_paths);
    let config = applied.config;
    let rules = applied.rules;

    let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("pr");
    let must_find: Vec<String> = entry
        .pointer("/expect/mustFind")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let must_not_find: Vec<String> = entry
        .pointer("/expect/mustNotFind")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();

    let mut found_order: Vec<String> = Vec::new();
    let mut found_set: HashSet<String> = HashSet::new();
    let mut add_found = |item: String| {
        if found_set.insert(item.clone()) {
            found_order.push(item);
        }
    };

    if kind == "regression-learn" {
        let harvest = config
            .pointer("/learnings/harvestRegressions")
            .and_then(Value::as_bool)
            != Some(false);
        let pulls: Vec<Value> = entry
            .get("pulls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let repo = entry.get("repo").and_then(Value::as_str).unwrap_or("owner/repo");
        let now_str = entry
            .get("now")
            .and_then(Value::as_str)
            .unwrap_or("2026-12-04T00:00:00Z");
        let now_ms = parse_iso8601_ms(now_str).unwrap_or(0);
        let lookback = config
            .pointer("/learnings/regressionLookbackDays")
            .and_then(Value::as_i64)
            .unwrap_or(30);
        let detected = if harvest {
            detect_regression_pulls(&pulls, repo, now_ms, lookback, 60, 8)
        } else {
            Vec::new()
        };
        let regressions: Vec<Value> = detected
            .iter()
            .map(|r| {
                let regressed_pr = r.target_pr.map(|num| {
                    json!({
                        "number": num,
                        "title": "",
                        "body": "",
                        "files": [],
                        "diff": ""
                    })
                });
                json!({
                    "kind": r.kind,
                    "reason": r.reason,
                    "mergedAt": r.merged_at,
                    "revertedCommit": r.reverted_commit,
                    "fixPr": { "number": r.pr, "title": r.title, "body": "", "files": [], "diff": "" },
                    "regressedPr": regressed_pr,
                    "paths": []
                })
            })
            .collect();
        for r in &detected {
            let label = match r.target_pr {
                Some(t) => format!("{}:#{}->#{t}", r.kind, r.pr),
                None => format!("{}:#{}", r.kind, r.pr),
            };
            add_found(label);
        }
        if let Some(rc) = entry.get("regressionCandidates")
            && !rc.is_null()
        {
            let plan = plan_learning_updates(&json!({
                "signals": { "maintainerComments": [], "feedback": [], "regressions": regressions },
                "regressionCandidates": rc,
                "stacks": entry.get("stacks").cloned().unwrap_or_else(|| json!([])),
                "repo": repo,
                "isPrivate": entry.get("isPrivate").and_then(Value::as_bool) == Some(true),
                "config": config,
            }));
            if let Some(arr) = plan.get("addedLocal").and_then(Value::as_array) {
                for item in arr {
                    if let Some(lid) = item.get("id").and_then(Value::as_str) {
                        add_found(format!("learning-local:{lid}"));
                        if item.get("pattern").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) {
                            add_found(format!("learning-pattern:{lid}"));
                        }
                    }
                }
            }
            if let Some(arr) = plan.get("addedShared").and_then(Value::as_array) {
                for item in arr {
                    if let Some(lid) = item.pointer("/entry/id").and_then(Value::as_str) {
                        add_found(format!("learning-shared:{lid}"));
                        if item
                            .pointer("/entry/pattern")
                            .and_then(Value::as_str)
                            .is_some_and(|p| !p.is_empty())
                        {
                            add_found(format!("learning-pattern:{lid}"));
                        }
                    }
                }
            }
            if let Some(arr) = plan.get("astGrepProposals").and_then(Value::as_array) {
                for item in arr {
                    if let Some(rid) = item.pointer("/rule/id").and_then(Value::as_str) {
                        add_found(format!("ast-grep:{rid}"));
                    }
                }
            }
            if let Some(arr) = plan.get("pathInstructionProposals").and_then(Value::as_array) {
                for item in arr {
                    if let Some(paths) = item.pointer("/entry/paths").and_then(Value::as_array) {
                        let joined = paths
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",");
                        add_found(format!("path-instruction:{joined}"));
                    }
                }
            }
        }
    } else if kind == "issue" {
        let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
        let body = entry.get("body").and_then(Value::as_str).unwrap_or("");
        let labels = str_vec_field(entry, "labels");
        let actual = check_issue(title, body, &labels, &config);
        for f in actual {
            add_found(f.id);
        }
    } else if kind == "prose" {
        let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
        add_found(format!("line:{}", sanitize_prose(text, 700)));
        add_found(format!("comment:{}", escape_prose(text, 700)));
        add_found(format!("code:{}", inline_code(text, 200)));
    } else {
        let files: Vec<PrFile> = entry
            .get("files")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let commits: Vec<PrCommit> = entry
            .get("commits")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let totals: PrTotals = entry
            .get("totals")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(PrTotals {
                files: Some(files.len()),
                commits: Some(commits.len()),
            });
        let workflows: Vec<WorkflowFile> = entry
            .get("workflows")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let locale_gaps: Vec<LocaleGap> = entry
            .get("localeGaps")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let dependencies: Vec<DependencyInfo> = entry
            .get("dependencies")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let typos: Vec<TypoInfo> = entry
            .get("typos")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let glossary: BTreeMap<String, Vec<GlossaryEntry>> = BTreeMap::new();

        let pr_input = PullRequestCheckInput {
            title: entry.get("title").and_then(Value::as_str).unwrap_or(""),
            body: entry.get("body").and_then(Value::as_str).unwrap_or(""),
            author: entry
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or("contributor"),
            repo: Some(entry.get("repo").and_then(Value::as_str).unwrap_or("owner/repo")),
            files: &files,
            commits: &commits,
            totals: Some(&totals),
            config: &config,
            rules: &rules,
            workflows: &workflows,
            locale_gaps: &locale_gaps,
            dependencies: &dependencies,
            typos: &typos,
            glossary: &glossary,
        };
        let mut raw = check_pull_request_with_warn(&pr_input, &mut |_| {});

        let pr_info: BranchPrInfo = entry
            .get("pr")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let behind_by = entry.get("behindBy").and_then(Value::as_i64);
        raw.extend(check_branch_state(&pr_info, behind_by, &config));
        raw.extend(check_migration_collisions(&files, &base_paths, &config));

        let open_pulls: Vec<OpenPullInfo> = entry
            .get("openPulls")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let number = entry.get("number").and_then(Value::as_u64).unwrap_or(1);
        raw.extend(check_pr_overlap(number, &commits, &open_pulls, &config));

        let check_runs: Vec<CheckRunInfo> = entry
            .get("checkRuns")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        raw.extend(check_ci_failures(&check_runs, &config));

        let suppressions: Vec<Value> = entry
            .get("suppressions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let actual = apply_suppressions(&raw, &suppressions);
        for f in actual {
            add_found(f.id);
        }
    }

    let true_positives: Vec<String> = must_find
        .iter()
        .filter(|id| found_set.contains(*id))
        .cloned()
        .collect();
    let false_negatives: Vec<String> = must_find
        .iter()
        .filter(|id| !found_set.contains(*id))
        .cloned()
        .collect();
    let false_positives: Vec<String> = must_not_find
        .iter()
        .filter(|id| found_set.contains(*id))
        .cloned()
        .collect();
    let passed = false_negatives.is_empty() && false_positives.is_empty();

    Ok(json!({
        "id": id,
        "passed": passed,
        "truePositives": true_positives,
        "falseNegatives": false_negatives,
        "falsePositives": false_positives,
        "found": found_order,
    }))
}

/// Dispatches pure `centinela-core` bridge operations. Returns `None` for ops owned by other crates.
pub fn dispatch_core(req: &BridgeRequest) -> Option<BridgeResponse> {
    match req.op.as_str() {
        "ping" => Some(BridgeResponse::ok(json!({
            "engine": "rust",
            "version": env!("CARGO_PKG_VERSION"),
        }))),
        "sha256" => {
            let input: Sha256Input = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            Some(BridgeResponse::ok(json!(sha256_hex(&input.value))))
        }
        "rules_version" => {
            let input: RulesVersionInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            let refs: Vec<&str> = input.sources.iter().map(String::as_str).collect();
            match rules_version(&refs, &input.config) {
                Ok(hash) => Some(BridgeResponse::ok(json!(hash))),
                Err(e) => Some(BridgeResponse::err(e.to_string())),
            }
        }
        "review_key" => {
            let input: ReviewKeyInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            match review_key(
                &input.rules_version,
                &input.kind,
                &input.head_sha,
                input.title.as_deref(),
                input.body.as_deref(),
                &input.labels,
            ) {
                Ok(key) => Some(BridgeResponse::ok(json!(key))),
                Err(e) => Some(BridgeResponse::err(e.to_string())),
            }
        }
        "detect_language" => {
            let input: DetectLanguageInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            let refs: Vec<&str> = input.texts.iter().map(String::as_str).collect();
            Some(BridgeResponse::ok(json!(detect_language(&refs))))
        }
        "glob_match" => {
            let input: GlobMatchInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            Some(BridgeResponse::ok(json!(Glob::compile(&input.glob).is_match(&input.file))))
        }
        "escape_glob" => {
            let name = req.input.get("name").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(escape_glob(name))))
        }
        "regex_risk" => {
            let input: RegexRiskInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            Some(BridgeResponse::ok(json!(regex_risk(&input.pattern, &input.flags))))
        }
        "added_lines" => {
            let patch = req.input.get("patch").and_then(Value::as_str);
            Some(BridgeResponse::ok(json!(added_lines(patch))))
        }
        "sections" => {
            let body = req.input.get("body").and_then(Value::as_str).unwrap_or("");
            let entries: Vec<Value> = sections(body)
                .into_iter()
                .map(|(k, v)| json!([k, v]))
                .collect();
            Some(BridgeResponse::ok(Value::Array(entries)))
        }
        "template_sections" => {
            let template = req.input.get("template").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(template_sections(template))))
        }
        "find_template" => {
            let paths = str_vec_field(&req.input, "paths");
            Some(BridgeResponse::ok(json!(find_template(&paths))))
        }
        "find_contributing" => {
            let paths = str_vec_field(&req.input, "paths");
            Some(BridgeResponse::ok(json!(find_contributing(&paths))))
        }
        "marker_for" => {
            let key = req.input.get("key").and_then(Value::as_str).unwrap_or("");
            let approved = req.input.get("approved").and_then(Value::as_str);
            let tree = req.input.get("tree").and_then(Value::as_str);
            let seen = str_vec_field(&req.input, "seen");
            Some(BridgeResponse::ok(json!(marker_for(key, approved, tree, &seen))))
        }
        "parse_marker" => {
            let text = req.input.get("text").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(parse_marker(text))))
        }
        "compare_findings" => {
            let findings: Vec<Finding> = match req
                .input
                .get("findings")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
            {
                Ok(v) => v.unwrap_or_default(),
                Err(e) => return Some(BridgeResponse::err(e.to_string())),
            };
            let prev: Option<Vec<String>> = req
                .input
                .get("previousSeen")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            Some(BridgeResponse::ok(json!(compare_findings(
                &findings,
                prev.as_deref()
            ))))
        }
        "resolve_config" => {
            let project = req.input.get("project").cloned().unwrap_or_else(|| json!({}));
            let mut warnings = Vec::new();
            match resolve_config_with_warn(&project, &mut |w| warnings.push(w)) {
                Ok(config) => Some(BridgeResponse::ok(json!({ "config": config, "warnings": warnings }))),
                Err(err) => Some(BridgeResponse::ok(json!({ "error": err }))),
            }
        }
        "parse_remote_ref" => {
            let spec = req.input.get("spec").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(parse_remote_ref(spec))))
        }
        "find_secret" => {
            let text = req.input.get("text").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(find_secret(text))))
        }
        "workflow_untrusted" => {
            let text = req.input.get("text").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(untrusted(text))))
        }
        "workflow_run_lines" => {
            let content = req.input.get("content").and_then(Value::as_str).unwrap_or("");
            let mut lines: Vec<usize> = run_lines(content).into_iter().collect();
            lines.sort_unstable();
            Some(BridgeResponse::ok(json!(lines)))
        }
        "workflow_jobs" => {
            let content = req.input.get("content").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(jobs(content))))
        }
        "check_workflows" => {
            let files: Vec<ChangedFileRef> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let workflows: Vec<WorkflowFile> = req
                .input
                .get("workflows")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let owner = req.input.get("owner").and_then(Value::as_str);
            Some(BridgeResponse::ok(json!(check_workflows(&files, &workflows, owner))))
        }
        "detect_packs" => {
            let paths = str_vec_field(&req.input, "paths");
            let manifests: Vec<Value> = req
                .input
                .get("manifests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Some(BridgeResponse::ok(json!(detect_packs(&paths, &manifests))))
        }
        "manifest_paths" => {
            let paths = str_vec_field(&req.input, "paths");
            let limit = req.input.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize;
            Some(BridgeResponse::ok(json!(manifest_paths(&paths, limit))))
        }
        "size_of" => {
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            Some(BridgeResponse::ok(json!(size_of(&files, &config))))
        }
        "check_patterns" => {
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            let packs = str_vec_field(&req.input, "packs");
            let base_paths = str_vec_field(&req.input, "basePaths");
            let applied = apply_stack(&config, &packs, &base_paths);
            let mut warnings = Vec::new();
            let findings = check_patterns_with_warn(
                &files,
                &applied.config,
                &applied.rules,
                &mut |w| warnings.push(w),
            );
            Some(BridgeResponse::ok(json!({ "findings": findings, "warnings": warnings })))
        }
        "check_pull_request" => {
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let commits: Vec<PrCommit> = req
                .input
                .get("commits")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let totals: Option<PrTotals> = req
                .input
                .get("totals")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let workflows: Vec<WorkflowFile> = req
                .input
                .get("workflows")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let locale_gaps: Vec<LocaleGap> = req
                .input
                .get("localeGaps")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let dependencies: Vec<DependencyInfo> = req
                .input
                .get("dependencies")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let typos: Vec<TypoInfo> = req
                .input
                .get("typos")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let glossary: BTreeMap<String, Vec<GlossaryEntry>> = req
                .input
                .get("glossary")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let base_config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            let packs = str_vec_field(&req.input, "packs");
            let base_paths = str_vec_field(&req.input, "basePaths");
            let applied = apply_stack(&base_config, &packs, &base_paths);
            let ctx = PullRequestCheckInput {
                title: req.input.get("title").and_then(Value::as_str).unwrap_or(""),
                body: req.input.get("body").and_then(Value::as_str).unwrap_or(""),
                author: req
                    .input
                    .get("author")
                    .and_then(Value::as_str)
                    .unwrap_or("contributor"),
                repo: req.input.get("repo").and_then(Value::as_str),
                files: &files,
                commits: &commits,
                totals: totals.as_ref(),
                config: &applied.config,
                rules: &applied.rules,
                workflows: &workflows,
                locale_gaps: &locale_gaps,
                dependencies: &dependencies,
                typos: &typos,
                glossary: &glossary,
            };
            let findings = check_pull_request_with_warn(&ctx, &mut |_| {});
            Some(BridgeResponse::ok(json!(findings)))
        }
        "check_issue" => {
            let title = req.input.get("title").and_then(Value::as_str).unwrap_or("");
            let body = req.input.get("body").and_then(Value::as_str).unwrap_or("");
            let labels = str_vec_field(&req.input, "labels");
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            Some(BridgeResponse::ok(json!(check_issue(title, body, &labels, &config))))
        }
        "hygiene_all" => {
            let pr: BranchPrInfo = req
                .input
                .get("pr")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let behind_by = req.input.get("behindBy").and_then(Value::as_i64);
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let base_paths = str_vec_field(&req.input, "basePaths");
            let number = req.input.get("number").and_then(Value::as_u64).unwrap_or(1);
            let commits: Vec<PrCommit> = req
                .input
                .get("commits")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let open_pulls: Vec<OpenPullInfo> = req
                .input
                .get("openPulls")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let check_runs: Vec<CheckRunInfo> = req
                .input
                .get("checkRuns")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            let mut out = check_branch_state(&pr, behind_by, &config);
            out.extend(check_migration_collisions(&files, &base_paths, &config));
            out.extend(check_pr_overlap(number, &commits, &open_pulls, &config));
            out.extend(check_ci_failures(&check_runs, &config));
            Some(BridgeResponse::ok(json!(out)))
        }
        "walkthrough" => {
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            let language = req.input.get("language").and_then(Value::as_str).unwrap_or("en");
            Some(BridgeResponse::ok(json!(build_walkthrough(&files, &config, language))))
        }
        "classify_layer" => {
            let filename = req.input.get("filename").and_then(Value::as_str).unwrap_or("");
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            Some(BridgeResponse::ok(json!(classify_layer(filename, &config))))
        }
        "extract_exported_signatures" => {
            let patch = req.input.get("patch").and_then(Value::as_str).unwrap_or("");
            let limit = req.input.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize;
            Some(BridgeResponse::ok(json!(extract_exported_signatures(patch, limit))))
        }
        "estimate_effort" => {
            let files: Vec<PrFile> = req
                .input
                .get("files")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            Some(BridgeResponse::ok(json!(estimate_effort(&files, &config))))
        }
        "is_valid_mermaid" => {
            let diagram = req.input.get("diagram").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(is_valid_mermaid(diagram))))
        }
        "build_agent_prompt" => {
            let findings: Vec<AgentPromptFinding> = req
                .input
                .get("findings")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let max = req.input.get("maxFindings").and_then(Value::as_u64).unwrap_or(25) as usize;
            Some(BridgeResponse::ok(json!(build_agent_prompt(&findings, max))))
        }
        "enforce_comment_budget" => {
            let sections: Vec<BudgetSection> = req
                .input
                .get("sections")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let max = req
                .input
                .get("maxChars")
                .and_then(Value::as_u64)
                .unwrap_or(55_000) as usize;
            Some(BridgeResponse::ok(json!(enforce_comment_budget(&sections, max))))
        }
        "parse_learnings_doc" => {
            Some(BridgeResponse::ok(parse_learnings_doc(req.input.get("doc"))))
        }
        "merge_learning_layers" => {
            let layers: Vec<Value> = req
                .input
                .get("layers")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let stacks = str_vec_field(&req.input, "activeStacks");
            Some(BridgeResponse::ok(merge_learning_layers(&layers, &stacks)))
        }
        "select_learnings_for_files" => {
            let learnings: Vec<Value> = req
                .input
                .get("learnings")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let suppressions: Vec<Value> = req
                .input
                .get("suppressions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let files = str_vec_field(&req.input, "files");
            let limit = req.input.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
            Some(BridgeResponse::ok(json!(select_learnings_for_files(
                &learnings,
                &suppressions,
                &files,
                limit
            ))))
        }
        "apply_suppressions" => {
            let findings: Vec<Finding> = req
                .input
                .get("findings")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let suppressions: Vec<Value> = req
                .input
                .get("suppressions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Some(BridgeResponse::ok(json!(apply_suppressions(&findings, &suppressions))))
        }
        "classify_scope" => {
            let candidate = req.input.get("candidate").cloned().unwrap_or_else(|| json!({}));
            let stacks = str_vec_field(&req.input, "stacks");
            let is_private = req.input.get("isPrivate").and_then(Value::as_bool) == Some(true);
            let share_scope = req
                .input
                .get("shareScope")
                .and_then(Value::as_str)
                .unwrap_or("public-only");
            let shared_is_public =
                req.input.get("sharedIsPublic").and_then(Value::as_bool) != Some(false);
            let private_patterns = str_vec_field(&req.input, "privatePatterns");
            let repo_name = req.input.get("repoName").and_then(Value::as_str);
            Some(BridgeResponse::ok(json!(classify_scope(
                &candidate,
                &stacks,
                is_private,
                share_scope,
                shared_is_public,
                &private_patterns,
                repo_name
            ))))
        }
        "sanitize_shared_candidate" => {
            let candidate = req.input.get("candidate").cloned().unwrap_or_else(|| json!({}));
            let is_private = req.input.get("isPrivate").and_then(Value::as_bool) == Some(true);
            let private_patterns = str_vec_field(&req.input, "privatePatterns");
            let repo_name = req.input.get("repoName").and_then(Value::as_str);
            Some(BridgeResponse::ok(sanitize_shared_candidate(
                &candidate,
                is_private,
                &private_patterns,
                repo_name,
            )))
        }
        "sanitize_prose" => {
            let text = req.input.get("text").and_then(Value::as_str).unwrap_or("");
            let max = req.input.get("max").and_then(Value::as_u64).unwrap_or(400) as usize;
            Some(BridgeResponse::ok(json!(sanitize_prose(text, max))))
        }
        "parse_regression_pull" => {
            let pr = req.input.get("pr").cloned().unwrap_or(Value::Null);
            let repo = req.input.get("repo").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(parse_regression_pull(&pr, repo))))
        }
        "detect_regression_pulls" => {
            let pulls: Vec<Value> = req
                .input
                .get("pulls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let repo = req.input.get("repo").and_then(Value::as_str).unwrap_or("");
            let now = req.input.get("now").and_then(Value::as_i64).unwrap_or(0);
            let lookback = req.input.get("lookbackDays").and_then(Value::as_i64).unwrap_or(30);
            let max_pulls = req.input.get("maxPulls").and_then(Value::as_u64).unwrap_or(60) as usize;
            let max_regs = req
                .input
                .get("maxRegressions")
                .and_then(Value::as_u64)
                .unwrap_or(8) as usize;
            Some(BridgeResponse::ok(json!(detect_regression_pulls(
                &pulls, repo, now, lookback, max_pulls, max_regs
            ))))
        }
        "validate_regression_candidates" => {
            let harvested = req
                .input
                .get("harvestedRegressions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let existing_learnings = req
                .input
                .get("existingLearnings")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let existing_ast = req
                .input
                .get("existingAstGrep")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let existing_pi = req
                .input
                .get("existingPathInstructions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let repo_short = req.input.get("repoShort").and_then(Value::as_str).unwrap_or("");
            let res = validate_regression_candidates(
                req.input.get("raw"),
                &harvested,
                &existing_learnings,
                &existing_ast,
                &existing_pi,
                repo_short,
            );
            let learnings: Vec<Value> = res.learnings.into_iter().map(|(v, _)| v).collect();
            Some(BridgeResponse::ok(json!({
                "learnings": learnings,
                "astGrepCandidates": res.ast_grep_candidates,
                "pathInstructionCandidates": res.path_instruction_candidates,
            })))
        }
        "plan_learning_updates" => Some(BridgeResponse::ok(plan_learning_updates(&req.input))),
        "render_learning_pr_body" => {
            let plan = req.input.get("plan").cloned().unwrap_or_else(|| json!({}));
            let repo = req.input.get("repo").and_then(Value::as_str).unwrap_or("");
            let language = req.input.get("language").and_then(Value::as_str).unwrap_or("en");
            let formality = req.input.get("formality").and_then(Value::as_str).unwrap_or("usted");
            Some(BridgeResponse::ok(json!(render_learning_pr_body(
                &plan, repo, language, formality
            ))))
        }
        "render_learn_command_reply" => {
            let plan = req.input.get("plan").cloned().unwrap_or_else(|| json!({}));
            let repo = req.input.get("repo").and_then(Value::as_str).unwrap_or("");
            let language = req.input.get("language").and_then(Value::as_str).unwrap_or("en");
            let formality = req.input.get("formality").and_then(Value::as_str).unwrap_or("usted");
            let local_url = req.input.get("localPrUrl").and_then(Value::as_str);
            let shared_url = req.input.get("sharedPrUrl").and_then(Value::as_str);
            Some(BridgeResponse::ok(json!(render_learn_command_reply(
                &plan, repo, language, formality, local_url, shared_url
            ))))
        }
        "summarize_usage" => {
            let calls: Vec<ModelCallUsage> = req
                .input
                .get("calls")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let now = req.input.get("now").and_then(Value::as_i64).unwrap_or(0);
            Some(BridgeResponse::ok(json!(summarize_usage(&calls, now))))
        }
        "build_run_event" => match build_run_event(&req.input) {
            Ok(ev) => Some(BridgeResponse::ok(ev)),
            Err(err) => Some(BridgeResponse::ok(json!({ "error": err }))),
        },
        "resolve_ui_language" => {
            let title = req.input.get("title").and_then(Value::as_str).unwrap_or("");
            let body = req.input.get("body").and_then(Value::as_str).unwrap_or("");
            let config = req.input.get("config").cloned().unwrap_or_else(|| json!({}));
            Some(BridgeResponse::ok(json!(resolve_ui_language(title, body, &config))))
        }
        "format_usd" => {
            let val = req.input.get("value").and_then(Value::as_f64).unwrap_or(0.0);
            Some(BridgeResponse::ok(json!(format_usd(val))))
        }
        "tu_coverage_gaps" => Some(BridgeResponse::ok(json!(tu_coverage_gaps()))),
        "render_comment" => {
            let input: RenderCommentInput = match parse_input(&req.input) {
                Ok(v) => v,
                Err(r) => return Some(r),
            };
            Some(BridgeResponse::ok(json!(render_comment(&input))))
        }
        "eval_case" => match eval_fixture_case(&req.input) {
            Ok(res) => Some(BridgeResponse::ok(res)),
            Err(err) => Some(BridgeResponse::err(err)),
        },
        "workflow_events" => {
            let text = req.input.get("text").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(workflow_events(text))))
        }
        "policy_covers_workflow" => {
            let policy = req.input.get("policy").cloned().unwrap_or(Value::Null);
            let rel = req.input.get("rel").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(policy_covers_workflow(&policy, rel))))
        }
        "unquote_git_path" => {
            let raw = req.input.get("raw").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(unquote_git_path(raw))))
        }
        "parse_unified_diff" => {
            let diff = req.input.get("diff").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(parse_unified_diff(diff))))
        }
        "changed_dependencies" => {
            let base = req.input.get("base").filter(|v| !v.is_null());
            let head = req.input.get("head").filter(|v| !v.is_null());
            Some(BridgeResponse::ok(json!(changed_dependencies(base, head))))
        }
        "pinned_version" => {
            let spec = req.input.get("spec").and_then(Value::as_str).unwrap_or("");
            Some(BridgeResponse::ok(json!(pinned_version(spec))))
        }
        _ => None,
    }
}
