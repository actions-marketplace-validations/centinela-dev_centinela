//! GitHub Actions workflow and composite action security checks matching `src/lib/workflows.mjs`.

use crate::core::{Finding, added_lines};
use crate::glob::GlobMatcher;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use std::collections::HashSet;
use std::sync::OnceLock;

const SAFE_FIELDS: &[&str] = &[
    "number",
    "id",
    "node_id",
    "sha",
    "action",
    "state",
    "merged",
    "draft",
    "created",
    "deleted",
    "forced",
    "size",
    "login",
    "url",
    "html_url",
    "created_at",
    "updated_at",
    "run_id",
    "run_number",
    "run_attempt",
    "workflow_id",
    "conclusion",
    "status",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorkflowFile {
    pub file: String,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChangedFileRef {
    pub filename: String,
    pub status: Option<String>,
    pub patch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowJob {
    pub name: String,
    pub line: usize,
    pub runs_on: Option<usize>,
    pub timeout: bool,
}

pub fn is_workflow(file: &str) -> bool {
    static MATCHER: OnceLock<GlobMatcher> = OnceLock::new();
    MATCHER
        .get_or_init(|| {
            GlobMatcher::new(&[".github/workflows/*.yml", ".github/workflows/*.yaml"])
        })
        .is_match(file)
}

fn is_action(file: &str) -> bool {
    static MATCHER: OnceLock<GlobMatcher> = OnceLock::new();
    MATCHER
        .get_or_init(|| GlobMatcher::new(&["**/action.yml", "**/action.yaml"]))
        .is_match(file)
}

pub fn is_workflow_or_action(file: &str) -> bool {
    is_workflow(file) || is_action(file)
}

/// Linear byte scanner for `${{ ... }}` expressions (replaces JS negative lookahead regex).
fn scan_expressions(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < text.len() {
        let Some(rel_open) = text[i..].find("${{") else {
            break;
        };
        let body_start = i + rel_open + 3;
        let Some(rel_close) = text[body_start..].find("}}") else {
            break;
        };
        let body_end = body_start + rel_close;
        out.push(&text[body_start..body_end]);
        i = body_end + 2;
    }
    out
}

fn normalize_expression(expression: &str) -> String {
    static BRACKET_RE: OnceLock<Regex> = OnceLock::new();
    let re = BRACKET_RE
        .get_or_init(|| Regex::new(r#"(?-u)\[\s*['"]([\w-]+)['"]\s*\]"#).expect("bracket regex"));
    re.replace_all(expression, ".$1").into_owned()
}

/// Whether any `${{ }}` expression on the line reads text an author controls.
pub fn untrusted(text: &str) -> bool {
    static HEAD_REF_RE: OnceLock<Regex> = OnceLock::new();
    static EVENT_RE: OnceLock<Regex> = OnceLock::new();
    static SAFE_ROOTS_RE: OnceLock<Regex> = OnceLock::new();
    let head_ref = HEAD_REF_RE.get_or_init(|| Regex::new(r"(?-u)\bgithub\.head_ref\b").unwrap());
    let event_re = EVENT_RE
        .get_or_init(|| Regex::new(r"(?-u)\bgithub\.event\b((?:\.[\w-]+|\.\*)*)").unwrap());
    let safe_roots = SAFE_ROOTS_RE.get_or_init(|| {
        Regex::new(r"(?-u)^(repository|inputs|installation|organization|enterprise)\b").unwrap()
    });

    for raw in scan_expressions(text) {
        let expr = normalize_expression(raw);
        if head_ref.is_match(&expr) {
            return true;
        }
        for caps in event_re.captures_iter(&expr) {
            let path = caps.get(1).map_or("", |m| m.as_str());
            let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
            let joined = parts.join(".");
            if safe_roots.is_match(&joined) {
                continue;
            }
            if parts.is_empty() || !SAFE_FIELDS.contains(parts.last().unwrap()) {
                return true;
            }
        }
    }
    false
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// 1-based line numbers inside `run:` scripts where `${{ }}` lands in a shell.
pub fn run_lines(content: &str) -> HashSet<usize> {
    static RUN_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_SCALAR_RE: OnceLock<Regex> = OnceLock::new();
    let run_re = RUN_RE.get_or_init(|| Regex::new(r"^(\s*)(-\s+)?run:\s*(.*)$").unwrap());
    let block_scalar =
        BLOCK_SCALAR_RE.get_or_init(|| Regex::new(r"^[|>](?:[1-9][+-]?|[+-][1-9]?)?\s*(#.*)?$").unwrap());

    let lines: Vec<&str> = content.split('\n').collect();
    let mut inside = HashSet::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(caps) = run_re.captures(line) else {
            continue;
        };
        let column = caps[1].chars().count() + caps.get(2).map_or(0, |m| m.as_str().chars().count());
        let rhs = &caps[3];
        if !block_scalar.is_match(rhs) {
            inside.insert(i + 1);
        }
        for (j, next_line) in lines.iter().enumerate().skip(i + 1) {
            if !next_line.trim().is_empty() && indent_of(next_line) <= column {
                break;
            }
            inside.insert(j + 1);
        }
    }
    inside
}

/// Parses top-level jobs under `jobs:` by indentation.
pub fn jobs(content: &str) -> Vec<WorkflowJob> {
    static JOBS_RE: OnceLock<Regex> = OnceLock::new();
    static RUNS_ON_RE: OnceLock<Regex> = OnceLock::new();
    static TIMEOUT_RE: OnceLock<Regex> = OnceLock::new();
    let jobs_re = JOBS_RE.get_or_init(|| Regex::new(r"^jobs:\s*$").unwrap());
    let runs_on_re = RUNS_ON_RE.get_or_init(|| Regex::new(r"^\s*runs-on:").unwrap());
    let timeout_re = TIMEOUT_RE.get_or_init(|| Regex::new(r"^\s*timeout-minutes:").unwrap());

    let lines: Vec<&str> = content.split('\n').collect();
    let Some(start) = lines.iter().position(|l| jobs_re.is_match(l)) else {
        return Vec::new();
    };
    let mut result: Vec<(WorkflowJob, Option<usize>)> = Vec::new();
    let mut job_indent: Option<usize> = None;

    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let ind = indent_of(line);
        if ind == 0 {
            break;
        }
        let ji = *job_indent.get_or_insert(ind);
        if ind == ji {
            let name = trimmed.split(':').next().unwrap_or(trimmed).to_owned();
            result.push((
                WorkflowJob {
                    name,
                    line: i + 1,
                    runs_on: None,
                    timeout: false,
                },
                None,
            ));
        } else if let Some((current, child_indent)) = result.last_mut() {
            let ci = *child_indent.get_or_insert(ind);
            if ind != ci {
                continue;
            }
            if runs_on_re.is_match(line) {
                current.runs_on = Some(i + 1);
            }
            if timeout_re.is_match(line) {
                current.timeout = true;
            }
        }
    }
    result.into_iter().map(|(j, _)| j).collect()
}

struct CheckoutRisk {
    severity: &'static str,
    via: Option<&'static str>,
}

fn head_checkout(text: &str, action: bool, privileged: bool, commented: bool) -> Option<CheckoutRisk> {
    static PR_HEAD_REF_RE: OnceLock<Regex> = OnceLock::new();
    static COMMENT_HEAD_REF_RE: OnceLock<Regex> = OnceLock::new();
    static COMPUTED_REF_RE: OnceLock<Regex> = OnceLock::new();
    static PR_NUM_RE: OnceLock<Regex> = OnceLock::new();
    static ISSUE_NUM_RE: OnceLock<Regex> = OnceLock::new();

    let pr_head_ref = PR_HEAD_REF_RE.get_or_init(|| {
        Regex::new(r"\b(ref|repository)\s*:\s*\$\{\{.*(pull_request\.head\.(sha|ref|repo)|github\.head_ref|merge_commit_sha|workflow_run\.head_(sha|branch|repository|commit))|refs/pull/|\bpull/[^/\n]{1,80}/(?:head|merge)\b|\bgh\s+pr\s+checkout\b").unwrap()
    });
    let comment_head_ref = COMMENT_HEAD_REF_RE.get_or_init(|| {
        Regex::new(r"\brefs/pull/|\bpull/[^/\n]{1,80}/(?:head|merge)\b|\bgh\s+pr\s+checkout\b").unwrap()
    });
    let computed_ref = COMPUTED_REF_RE.get_or_init(|| {
        Regex::new(r#"^\s*(?:-\s+)?(?:ref|repository)\s*:\s*['"]?\$\{\{[^}]*\b(?:steps|needs)\.[A-Za-z0-9_-]+\.outputs\b"#).unwrap()
    });
    let pr_num = PR_NUM_RE.get_or_init(|| Regex::new(r"(?-u)\bpull_request\.number\b").unwrap());
    let issue_num = ISSUE_NUM_RE.get_or_init(|| Regex::new(r"(?-u)\bissue\.number\b").unwrap());

    if (privileged || action) && pr_head_ref.is_match(text) {
        return Some(if action {
            CheckoutRisk {
                severity: "maintainer",
                via: Some("action"),
            }
        } else {
            CheckoutRisk {
                severity: "blocking",
                via: None,
            }
        });
    }
    if !commented {
        return None;
    }
    let other_trigger = pr_num.is_match(text) && !issue_num.is_match(text);
    if comment_head_ref.is_match(text) && !other_trigger {
        return Some(CheckoutRisk {
            severity: "blocking",
            via: None,
        });
    }
    if computed_ref.is_match(text) {
        return Some(CheckoutRisk {
            severity: "maintainer",
            via: Some("computed"),
        });
    }
    None
}

/// Checks changed workflow and composite action files for security and reliability issues.
pub fn check_workflows(
    files: &[ChangedFileRef],
    workflows: &[WorkflowFile],
    owner: Option<&str>,
) -> Vec<Finding> {
    static PRIVILEGED_RE: OnceLock<Regex> = OnceLock::new();
    static COMMENT_TRIGGER_RE: OnceLock<Regex> = OnceLock::new();
    static WRITE_ALL_RE: OnceLock<Regex> = OnceLock::new();
    static USES_RE: OnceLock<Regex> = OnceLock::new();
    static FULL_SHA_RE: OnceLock<Regex> = OnceLock::new();

    let privileged_re =
        PRIVILEGED_RE.get_or_init(|| Regex::new(r"(?-u)\b(pull_request_target|workflow_run)\b").unwrap());
    let comment_trigger_re =
        COMMENT_TRIGGER_RE.get_or_init(|| Regex::new(r"(?-u)\bissue_comment\b").unwrap());
    let write_all_re =
        WRITE_ALL_RE.get_or_init(|| Regex::new(r"(?-u)\bpermissions:\s*write-all\b").unwrap());
    let uses_re =
        USES_RE.get_or_init(|| Regex::new(r#"(?-u)\buses:\s*['"]?([\w.-]+)/[\w./-]+@([\w.-]+)"#).unwrap());
    let full_sha_re = FULL_SHA_RE.get_or_init(|| Regex::new(r"^[0-9a-f]{40}$").unwrap());

    let mut results = Vec::new();
    for wf in workflows {
        let Some(changed) = files.iter().find(|f| f.filename == wf.file) else {
            continue;
        };
        let Some(content) = wf.content.as_deref().filter(|c| !c.is_empty()) else {
            results.push(Finding::new("workflow-unread", "maintainer").with_file(&wf.file));
            continue;
        };
        let added = added_lines(changed.patch.as_deref());
        let added_set: HashSet<usize> = added.iter().map(|l| l.line).collect();
        let scripts = run_lines(content);
        let action = !is_workflow(&wf.file);
        let privileged = privileged_re.is_match(content);
        let commented = comment_trigger_re.is_match(content);

        let newly_privileged = added
            .iter()
            .any(|l| privileged_re.is_match(&l.text) || comment_trigger_re.is_match(&l.text));
        let scanned: Vec<(usize, &str)> = if newly_privileged {
            content
                .split('\n')
                .enumerate()
                .map(|(i, t)| (i + 1, t))
                .collect()
        } else {
            added.iter().map(|l| (l.line, l.text.as_str())).collect()
        };

        for (line, text) in scanned {
            if scripts.contains(&line) && untrusted(text) {
                results.push(
                    Finding::new("workflow-injection", "blocking")
                        .with_file(&wf.file)
                        .with_line(line),
                );
            }
            if let Some(checkout) = head_checkout(text, action, privileged, commented) {
                let mut params = Map::new();
                if let Some(via) = checkout.via {
                    params.insert("via".into(), json!(via));
                }
                results.push(
                    Finding::new("workflow-pr-target-checkout", checkout.severity)
                        .with_params(params)
                        .with_file(&wf.file)
                        .with_line(line),
                );
            }
        }

        for item in &added {
            if write_all_re.is_match(&item.text) {
                results.push(
                    Finding::new("workflow-write-all", "maintainer")
                        .with_file(&wf.file)
                        .with_line(item.line),
                );
            }
            if let Some(caps) = uses_re.captures(&item.text) {
                let org = &caps[1];
                let ref_val = &caps[2];
                let is_trusted_org =
                    org == "actions" || org == "github" || owner.is_some_and(|o| o == org);
                if !is_trusted_org && !full_sha_re.is_match(ref_val) {
                    results.push(
                        Finding::new("workflow-unpinned-action", "suggestion")
                            .with_file(&wf.file)
                            .with_line(item.line),
                    );
                }
            }
        }

        for job in jobs(content) {
            let is_new = changed.status.as_deref() == Some("added")
                || job.runs_on.is_some_and(|r| added_set.contains(&r));
            if job.runs_on.is_some() && !job.timeout && is_new {
                let mut params = Map::new();
                params.insert("job".into(), json!(job.name));
                results.push(
                    Finding::new("workflow-timeout", "suggestion")
                        .with_params(params)
                        .with_file(&wf.file)
                        .with_line(job.line),
                );
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_checks_expressions_linearly() {
        assert!(untrusted(r#"echo "${{ github.event.issue.title }}""#));
        assert!(untrusted(r#"echo "${{ github['event']['pull_request']['body'] }}""#));
        assert!(!untrusted(r#"gh issue edit ${{ github.event.issue.number }}"#));
        assert!(!untrusted(r#"echo "${{ github.event.repository.name }}""#));
    }
}
