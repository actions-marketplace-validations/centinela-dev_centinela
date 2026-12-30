//! Native GitHub Actions orchestrator (`centinela action`) matching `src/centinela.mjs`.

use crate::external_tools::{ast_grep_targets, find_ast_grep_findings, find_typos};
use crate::process::unicode_env;
use crate::rule_sources;
use centinela_ai::budget::{
    AI_MANUAL_MARKER, AI_MARKER, AiCost, EstimateReviewCostInput, add_ai_cost,
    apply_review_cost_cap, check_auto_review_quota, estimate_max_review_cost_usd,
    format_usage_telemetry, read_ai_cost, sum_monthly_cost_usd,
};
use centinela_ai::conversation::{
    answer_thread, count_bot_replies, filter_threads_for_delta, is_awaiting_maintainer,
    is_centinela_mention, is_maintainer_finding_body, partition_open_threads, render_thread_reply,
    render_thread_resolved_reply, thread_root_comment, verify_open_threads,
};
use centinela_ai::issues::{
    ISSUE_AI_MARKER, issue_ai_key, load_linked_issues, read_issue_ai_key, render_issue_ai_comment,
    triage_issue_with_ai,
};
use centinela_ai::learnings::{
    distill_regressions_with_ai, distill_signals_with_ai, harvest_signals,
};
use centinela_ai::providers::{
    AI_PROVIDERS, ModelClient, ProviderEnv, ProviderKind, TokenUsage, ai_configured,
    invalid_provider_setting, resolve_provider, retired_provider_setting,
};
use centinela_ai::review::{
    BuildPromptInput, BuiltPrompt, PrContext, RenderAiCommentInput, ai_marker, ask_claude,
    build_prompt, count_prompt_tokens, explore_context, finding_fingerprint, load_file_contents,
    load_project_rules, load_related_files, plan_inline, posted_fingerprints, read_ai_blobs,
    read_ai_findings, read_ai_head, read_ai_run_timestamps, render_ai_comment, review_body,
    review_comment_payload, select_incremental_files, select_review_tier, serialize_blob_map,
    serialize_findings, tier_model, valid_findings, verifier_model, verify_findings,
    with_ai_ledger,
};
use centinela_core::checks::{
    DependencyInfo, GlossaryEntry, LocaleGap, PrCommit, PrFile, PrTotals, PullRequestCheckInput,
    check_issue, check_pull_request_with_warn, size_of,
};
use centinela_core::commands::{
    MAINTAINER_ASSOCIATIONS, WRITE_PERMISSIONS, can_run, help_text, known_command, parse_command,
    wants_again, wants_all, wants_full,
};
use centinela_core::config::{
    RETIRED_AI_PROVIDER, RemoteRef, merge, parse_config_with_warn, parse_remote_ref, resolve_config,
};
use centinela_core::core::{
    Finding, ParsedMarker, compare_findings, is_first_timer, parse_marker, read_marker,
};
use centinela_core::enrich::{changed_dependencies, locale_gaps_with_reader, pinned_version};
use centinela_core::hash::review_key;
use centinela_core::hygiene::{
    BranchPrInfo, CheckRunInfo, OpenPullInfo, check_branch_state, check_ci_failures,
    check_migration_collisions, check_pr_overlap,
};
use centinela_core::language::detect_language;
use centinela_core::learnings::{
    apply_suppressions, can_share, effective_hub_rules, learning_stacks_for, merge_learning_layers,
    parse_learnings_doc, plan_learning_updates, render_learn_command_reply,
    render_learning_pr_body, retired_hub_rules, select_learnings_for_files, shared_learning_keys,
    shared_source_label, unreadable_private_patterns,
};
use centinela_core::lifecycle::{
    DAY_MS, last_activity, lifecycle_action, lifecycle_comment, reminder_at,
};
use centinela_core::packs::{apply_stack, detect_packs, manifest_paths};
use centinela_core::pricing::RawUsage;
use centinela_core::render::{
    AiBudgetNotice, RenderCommentInput, ThreadProgress, ThreadRef, WalkthroughRef, WelcomeInfo,
    render_comment, resolve_ui_language,
};
use centinela_core::run_event::{ModelCallUsage, build_run_event, summarize_usage};
use centinela_core::template::{find_contributing, find_template, template_sections};
use centinela_core::time_util::epoch_ms_to_iso8601;
use centinela_core::walkthrough::build_walkthrough;
use centinela_core::workflows::{WorkflowFile, is_workflow_or_action};
use centinela_github::GitHubError;
use centinela_github::client::GitHubClient;
use centinela_github::cloud::CloudReporter;
use centinela_github::oidc::OidcEnv;
use centinela_github::registry::{NPM_REGISTRY, RegistryInfo, registry_info};
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CONFIG_PATH: &str = ".github/centinela.json";
const MONTHLY_COMMENTS_LIMIT: usize = 3000;
const MAX_DEPENDENCIES: usize = 10;
const MAX_LOCALE_GAPS: usize = 10;
const BACKFILL_LIMIT: usize = 10;
const BACKFILL_SCAN: usize = 50;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct CommandTarget {
    pub name: String,
    pub manual: bool,
    pub comment_id: Option<u64>,
    pub login: Option<String>,
    pub association: Option<String>,
    pub bot: bool,
    pub item_author: Option<String>,
    pub again: bool,
    pub full: bool,
    pub all: bool,
    pub tier: String,
    pub language: String,
}

#[derive(Debug, Clone)]
pub struct ConversationTarget {
    pub is_review_comment: bool,
    pub comment: Value,
    pub in_reply_to_id: Option<u64>,
    pub language: String,
}

#[derive(Debug, Clone)]
pub struct ActionTarget {
    pub kind: String,
    pub number: Option<u64>,
    pub dry_run: bool,
    pub force: bool,
    pub config_file: Option<String>,
    pub git_ref: Option<String>,
    pub action: Option<String>,
    pub event_head_sha: Option<String>,
    pub event_label: Option<String>,
    pub command: Option<CommandTarget>,
    pub conversation: Option<ConversationTarget>,
}

fn flag_u64(args: &[String], name: &str) -> Option<u64> {
    let idx = args.iter().position(|a| a == name)?;
    args.get(idx + 1)?.parse::<u64>().ok()
}

fn flag_str<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let idx = args.iter().position(|a| a == name)?;
    args.get(idx + 1).map(String::as_str)
}

/// Parses CLI flags or `GITHUB_EVENT_PATH` / `GITHUB_EVENT_NAME` into an `ActionTarget`.
pub fn parse_target(
    args: &[String],
    env: &HashMap<String, String>,
) -> Result<ActionTarget, String> {
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let config_file = flag_str(args, "--config").map(ToOwned::to_owned);
    let force = dry_run && args.iter().any(|a| a == "--force");

    let base_manual = |kind: &str, number: Option<u64>| ActionTarget {
        kind: kind.to_owned(),
        number,
        dry_run,
        force,
        config_file: config_file.clone(),
        git_ref: None,
        action: None,
        event_head_sha: None,
        event_label: None,
        command: None,
        conversation: None,
    };

    if args.iter().any(|a| a == "--lifecycle") {
        return Ok(base_manual("lifecycle", None));
    }
    if args.iter().any(|a| a == "--learn") {
        return Ok(base_manual("learn", None));
    }
    if let Some(pr_num) = flag_u64(args, "--pr") {
        let mut target = base_manual("pr", Some(pr_num));
        if args.iter().any(|a| a == "--review") {
            target.command = Some(CommandTarget {
                name: "review".to_owned(),
                manual: true,
                comment_id: None,
                login: None,
                association: None,
                bot: false,
                item_author: None,
                again: args.iter().any(|a| a == "--again"),
                full: args.iter().any(|a| a == "--full"),
                all: false,
                tier: flag_str(args, "--tier").unwrap_or("deep").to_owned(),
                language: "en".to_owned(),
            });
        }
        return Ok(target);
    }
    if let Some(issue_num) = flag_u64(args, "--issue") {
        let mut target = base_manual("issue", Some(issue_num));
        if args.iter().any(|a| a == "--triage") {
            target.command = Some(CommandTarget {
                name: "triage".to_owned(),
                manual: true,
                comment_id: None,
                login: None,
                association: None,
                bot: false,
                item_author: None,
                again: false,
                full: false,
                all: false,
                tier: "deep".to_owned(),
                language: "en".to_owned(),
            });
        }
        return Ok(target);
    }

    let event_path = env
        .get("GITHUB_EVENT_PATH")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "centinela: pass --pr <n> or --issue <n>, or run inside GitHub Actions".to_owned()
        })?;
    let event_raw = fs::read_to_string(event_path)
        .map_err(|e| format!("centinela: failed reading GITHUB_EVENT_PATH: {e}"))?;
    let event: Value = serde_json::from_str(&event_raw)
        .map_err(|e| format!("centinela: invalid GITHUB_EVENT_PATH JSON: {e}"))?;
    let event_name = env
        .get("GITHUB_EVENT_NAME")
        .map(String::as_str)
        .unwrap_or("");
    let gh_sha = env.get("GITHUB_SHA").cloned();

    if matches!(event_name, "schedule" | "workflow_dispatch") {
        let inputs = event.get("inputs");
        let mode = inputs
            .and_then(|i| i.get("mode"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let num = inputs.and_then(|i| i.get("number")).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });
        let dispatch_dry = dry_run
            || inputs
                .and_then(|i| i.get("dry_run"))
                .is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"));
        if mode == "learn" {
            return Ok(ActionTarget {
                kind: "learn".to_owned(),
                number: None,
                dry_run: dispatch_dry,
                force: dispatch_dry,
                config_file,
                git_ref: None,
                action: None,
                event_head_sha: None,
                event_label: None,
                command: None,
                conversation: None,
            });
        }
        if mode == "review"
            && let Some(n) = num
        {
            return Ok(ActionTarget {
                kind: "pr".to_owned(),
                number: Some(n),
                dry_run: dispatch_dry,
                force: dispatch_dry,
                config_file,
                git_ref: gh_sha,
                action: None,
                event_head_sha: None,
                event_label: None,
                command: Some(CommandTarget {
                    name: "review".to_owned(),
                    manual: true,
                    comment_id: None,
                    login: None,
                    association: None,
                    bot: false,
                    item_author: None,
                    again: true,
                    full: false,
                    all: false,
                    tier: "deep".to_owned(),
                    language: "en".to_owned(),
                }),
                conversation: None,
            });
        }
        if mode == "triage"
            && let Some(n) = num
        {
            return Ok(ActionTarget {
                kind: "issue".to_owned(),
                number: Some(n),
                dry_run: dispatch_dry,
                force: dispatch_dry,
                config_file,
                git_ref: gh_sha,
                action: None,
                event_head_sha: None,
                event_label: None,
                command: Some(CommandTarget {
                    name: "triage".to_owned(),
                    manual: true,
                    comment_id: None,
                    login: None,
                    association: None,
                    bot: false,
                    item_author: None,
                    again: false,
                    full: false,
                    all: false,
                    tier: "deep".to_owned(),
                    language: "en".to_owned(),
                }),
                conversation: None,
            });
        }
        return Ok(ActionTarget {
            kind: "lifecycle".to_owned(),
            number: None,
            dry_run: dispatch_dry,
            force: false,
            config_file,
            git_ref: None,
            action: None,
            event_head_sha: None,
            event_label: None,
            command: None,
            conversation: None,
        });
    }

    if event_name == "pull_request_review" {
        return Ok(ActionTarget {
            kind: "pr".to_owned(),
            number: event.pointer("/pull_request/number").and_then(Value::as_u64),
            dry_run,
            force: false,
            config_file,
            git_ref: event
                .pointer("/pull_request/base/sha")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or(gh_sha),
            action: event.get("action").and_then(Value::as_str).map(ToOwned::to_owned),
            event_head_sha: event
                .pointer("/pull_request/head/sha")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            event_label: None,
            command: None,
            conversation: None,
        });
    }

    if event_name == "pull_request_review_comment" {
        let comment = event.get("comment").cloned().unwrap_or(Value::Null);
        let body = comment.get("body").and_then(Value::as_str).unwrap_or("");
        return Ok(ActionTarget {
            kind: "pr".to_owned(),
            number: event.pointer("/pull_request/number").and_then(Value::as_u64),
            dry_run,
            force: false,
            config_file,
            git_ref: event
                .pointer("/pull_request/base/sha")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or(gh_sha),
            action: event.get("action").and_then(Value::as_str).map(ToOwned::to_owned),
            event_head_sha: None,
            event_label: None,
            command: None,
            conversation: Some(ConversationTarget {
                is_review_comment: true,
                in_reply_to_id: comment.get("in_reply_to_id").and_then(Value::as_u64),
                language: detect_language(&[body]).to_owned(),
                comment,
            }),
        });
    }

    if event_name == "issue_comment" {
        let comment = event.get("comment").cloned().unwrap_or(Value::Null);
        let body = comment.get("body").and_then(Value::as_str).unwrap_or("");
        let cmd_name = parse_command(body);
        let is_pr = event
            .pointer("/issue/pull_request")
            .is_some_and(|v| !v.is_null());
        let lang = detect_language(&[body]).to_owned();
        let command = cmd_name.as_ref().map(|name| CommandTarget {
            name: name.clone(),
            manual: false,
            comment_id: comment.get("id").and_then(Value::as_u64),
            login: comment
                .pointer("/user/login")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            association: comment
                .get("author_association")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            bot: comment.pointer("/user/type").and_then(Value::as_str) == Some("Bot"),
            item_author: event
                .pointer("/issue/user/login")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            again: wants_again(body),
            full: wants_full(body),
            all: wants_all(body),
            tier: "deep".to_owned(),
            language: lang.clone(),
        });
        let conversation = if cmd_name.is_none() {
            Some(ConversationTarget {
                is_review_comment: false,
                comment,
                in_reply_to_id: None,
                language: lang,
            })
        } else {
            None
        };
        return Ok(ActionTarget {
            kind: if is_pr { "pr" } else { "issue" }.to_owned(),
            number: event.pointer("/issue/number").and_then(Value::as_u64),
            dry_run,
            force: false,
            config_file,
            git_ref: gh_sha,
            action: event.get("action").and_then(Value::as_str).map(ToOwned::to_owned),
            event_head_sha: None,
            event_label: None,
            command,
            conversation,
        });
    }

    let pr_num = event.pointer("/pull_request/number").and_then(Value::as_u64);
    let issue_num = event.pointer("/issue/number").and_then(Value::as_u64);
    let number = pr_num.or(issue_num).ok_or_else(|| {
        format!("centinela: event {event_name} has no pull request or issue")
    })?;
    Ok(ActionTarget {
        kind: if pr_num.is_some() { "pr" } else { "issue" }.to_owned(),
        number: Some(number),
        dry_run,
        force: false,
        config_file,
        // Always read config from pr.base.sha, never pr.head.sha.
        git_ref: event
            .pointer("/pull_request/base/sha")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or(gh_sha),
        action: event.get("action").and_then(Value::as_str).map(ToOwned::to_owned),
        event_head_sha: event
            .pointer("/pull_request/head/sha")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        event_label: event
            .pointer("/label/name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        command: None,
        conversation: None,
    })
}

/// Loads project config strictly from `config_file` or `base_ref`/default branch (never `pr.head.sha`).
pub async fn load_config(
    client: &GitHubClient,
    config_file: Option<&str>,
    git_ref: Option<&str>,
    warn: &mut dyn FnMut(String),
) -> Result<Value, String> {
    let raw_text = if let Some(path) = config_file {
        Some(fs::read_to_string(path).map_err(|e| format!("centinela: failed reading {path}: {e}"))?)
    } else {
        let base = match git_ref {
            Some(r) if !r.is_empty() => r.to_owned(),
            _ => client
                .repository()
                .await
                .map_err(|e| e.to_string())?
                .get("default_branch")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_owned(),
        };
        client
            .file_at(CONFIG_PATH, &base)
            .await
            .map_err(|e| e.to_string())?
    };
    let Some(raw) = raw_text.filter(|t| !t.is_empty()) else {
        return resolve_config(&json!({}));
    };
    let mut parsed: Value =
        serde_json::from_str(&raw).map_err(|e| format!("centinela: invalid config: {e}"))?;
    if let Some(ext) = parsed.get("extends").and_then(Value::as_str)
        && let Some(remote) = parse_remote_ref(ext)
        && !remote.path.is_empty()
        && let Ok(Some(base_text)) = client
            .external_file_at(&remote.repo, &remote.path, &remote.r#ref)
            .await
        && let Ok(base_obj) = serde_json::from_str::<Value>(&base_text)
    {
        parsed = merge(&base_obj, &parsed);
    }
    // Validation rejects the retired provider; here it stays selected, which resolves to no AI.
    let retired = parsed
        .pointer_mut("/ai/provider")
        .filter(|p| p.as_str() == Some(RETIRED_AI_PROVIDER))
        .map(|p| *p = json!("auto"))
        .is_some();
    let text = serde_json::to_string(&parsed).map_err(|e| e.to_string())?;
    let mut config = parse_config_with_warn(&text, warn)?;
    if retired {
        config["ai"]["provider"] = json!(RETIRED_AI_PROVIDER);
    }
    Ok(config)
}

/// Actions log warning for a run whose only or selected AI provider is GitHub Models.
fn retired_provider_warning(message: &str, config: &Value) -> String {
    if resolve_ui_language("", "", config) == "es" {
        "::warning::centinela: GitHub Models fue retirado y ya no funciona. La IA queda apagada; las revisiones deterministas continúan. Para usar IA, quite `github-models` y `github-models-token`, y configure anthropic, openai o gemini con su credencial".to_owned()
    } else {
        format!(
            "::warning::centinela: {message}. AI stays off; deterministic checks still run. To use AI, remove `github-models` and `github-models-token`, and configure anthropic, openai or gemini with its credential"
        )
    }
}

pub fn config_on_default_branch(
    git_ref: Option<&str>,
    config_file: Option<&str>,
    env: &HashMap<String, String>,
) -> Option<bool> {
    if config_file.is_some() {
        return None;
    }
    if git_ref.is_none() {
        return Some(true);
    }
    let path = env.get("GITHUB_EVENT_PATH")?;
    let raw = fs::read_to_string(path).ok()?;
    let event: Value = serde_json::from_str(&raw).ok()?;
    let base = event.pointer("/pull_request/base/ref").and_then(Value::as_str);
    let branch = base
        .map(|b| format!("refs/heads/{b}"))
        .or_else(|| env.get("GITHUB_REF").cloned())?;
    let main_branch = event
        .pointer("/repository/default_branch")
        .and_then(Value::as_str)?;
    Some(branch == format!("refs/heads/{main_branch}"))
}

pub fn should_skip(
    author: &str,
    association: Option<&str>,
    labels: &[String],
    draft: bool,
    config: &Value,
    is_maintainer_override: Option<bool>,
) -> Option<&'static str> {
    if draft {
        return Some("draft");
    }
    let lower = author.to_ascii_lowercase();
    if config
        .get("skipAuthors")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|a| a.to_ascii_lowercase() == lower)
        })
    {
        return Some("automation author");
    }
    let maintainer = match is_maintainer_override {
        Some(v) => v,
        None => {
            association.is_some_and(|a| MAINTAINER_ASSOCIATIONS.contains(&a))
                || config
                    .get("maintainers")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|m| m.to_ascii_lowercase() == lower)
                    })
        }
    };
    let mode = config
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("external");
    let opt_in = config
        .get("optInLabel")
        .and_then(Value::as_str)
        .unwrap_or("centinela");
    let has_opt_in = labels.iter().any(|l| l == opt_in);
    if mode == "all" {
        return None;
    }
    if mode == "team" {
        if !maintainer && !has_opt_in {
            return Some("external contributor without opt-in label");
        }
        return None;
    }
    if maintainer && !has_opt_in {
        return Some("maintainer without opt-in label");
    }
    None
}

pub fn apply_team_relaxation(
    findings: Vec<Finding>,
    is_team_member: bool,
    config: &Value,
) -> Vec<Finding> {
    if !is_team_member
        || config
            .pointer("/pullRequest/relaxForTeam")
            .and_then(Value::as_bool)
            == Some(false)
    {
        return findings;
    }
    findings
        .into_iter()
        .map(|mut f| {
            if f.severity == "blocking" && matches!(f.id.as_str(), "description" | "screenshots") {
                f.severity = "suggestion".to_owned();
            }
            f
        })
        .collect()
}

pub fn own_comment<'a>(comments: &'a [Value], bot_login: Option<&str>) -> Option<&'a Value> {
    comments.iter().rev().find(|c| {
        c.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
            && bot_login.is_none_or(|b| c.pointer("/user/login").and_then(Value::as_str) == Some(b))
            && c.get("body")
                .and_then(Value::as_str)
                .and_then(read_marker)
                .is_some()
    })
}

pub fn approval_for(
    labels: &[String],
    config: &Value,
    head_sha: &str,
    previous_approved: Option<&str>,
    action: Option<&str>,
    event_head_sha: Option<&str>,
    event_label: Option<&str>,
) -> Option<String> {
    let override_label = config
        .get("overrideLabel")
        .and_then(Value::as_str)
        .unwrap_or("centinela: approved");
    if !labels.iter().any(|l| l == override_label) {
        return None;
    }
    if action == Some("labeled")
        && event_label == Some(override_label)
        && event_head_sha == Some(head_sha)
    {
        return Some(head_sha.to_owned());
    }
    (previous_approved == Some(head_sha)).then(|| head_sha.to_owned())
}

pub fn native_review_approval_for(
    reviews: &[Value],
    head_sha: &str,
    config: &Value,
) -> Option<String> {
    if head_sha.is_empty() || reviews.is_empty() {
        return None;
    }
    let maintainers: HashSet<String> = config
        .get("maintainers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|m| m.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let mut latest: HashMap<String, String> = HashMap::new();
    for r in reviews {
        if r.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
            || r.get("commit_id").and_then(Value::as_str) != Some(head_sha)
        {
            continue;
        }
        let login = r
            .pointer("/user/login")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let assoc = r.get("author_association").and_then(Value::as_str);
        let is_maint = assoc.is_some_and(|a| MAINTAINER_ASSOCIATIONS.contains(&a))
            || (!login.is_empty() && maintainers.contains(&login));
        if !is_maint {
            continue;
        }
        if let Some(state) = r.get("state").and_then(Value::as_str)
            && matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED")
        {
            latest.insert(login, state.to_owned());
        }
    }
    if latest.values().any(|s| s == "CHANGES_REQUESTED") {
        return None;
    }
    latest
        .values()
        .any(|s| s == "APPROVED")
        .then(|| head_sha.to_owned())
}

pub fn carry_approval(
    previous: Option<&ParsedMarker>,
    tree: Option<&str>,
    findings: &[Finding],
) -> bool {
    let Some(prev) = previous else {
        return false;
    };
    if prev.approved.is_none()
        || prev.tree.is_none()
        || prev.seen.is_none()
        || prev.tree.as_deref() != tree
    {
        return false;
    }
    !findings
        .iter()
        .any(|f| f.severity != "suggestion" && f.is_new == Some(true))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageOutcome {
    pub state: &'static str,
    pub blocking: bool,
    pub maintainer: bool,
}

pub fn outcome(findings: &[Finding], approved: bool) -> TriageOutcome {
    if approved {
        return TriageOutcome {
            state: "success",
            blocking: false,
            maintainer: false,
        };
    }
    let blocking = findings.iter().any(|f| f.severity == "blocking");
    let maintainer = findings.iter().any(|f| f.severity == "maintainer");
    TriageOutcome {
        state: if blocking || maintainer {
            "failure"
        } else {
            "success"
        },
        blocking,
        maintainer,
    }
}

pub fn relevant_event(target: &ActionTarget, config: &Value) -> bool {
    if !matches!(target.action.as_deref(), Some("labeled" | "unlabeled")) {
        return true;
    }
    let ev = target.event_label.as_deref().unwrap_or("");
    for key in ["aiReview", "aiTriage", "learn"] {
        if config
            .pointer(&format!("/labels/{key}/name"))
            .and_then(Value::as_str)
            == Some(ev)
        {
            return target.action.as_deref() == Some("labeled");
        }
    }
    let opt_in = config.get("optInLabel").and_then(Value::as_str).unwrap_or("");
    let override_l = config
        .get("overrideLabel")
        .and_then(Value::as_str)
        .unwrap_or("");
    let bug_l = config
        .pointer("/issues/bugLabel")
        .and_then(Value::as_str)
        .unwrap_or("");
    ev == opt_in || ev == override_l || ev == bug_l
}

pub fn reports_clean_issue(
    action: Option<&str>,
    event_label: Option<&str>,
    config: &Value,
    needs_opt_in: bool,
) -> bool {
    if !matches!(action, Some("labeled" | "unlabeled")) {
        return true;
    }
    let opt_in = config.get("optInLabel").and_then(Value::as_str);
    if needs_opt_in && action == Some("labeled") && event_label == opt_in {
        return true;
    }
    event_label == config.pointer("/issues/bugLabel").and_then(Value::as_str)
}

async fn is_verified_maintainer(
    client: &GitHubClient,
    login: Option<&str>,
    association: Option<&str>,
    config: &Value,
) -> bool {
    let lower = login.unwrap_or("").to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if config
        .get("maintainers")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|m| m.to_ascii_lowercase() == lower)
        })
    {
        return true;
    }
    if association == Some("OWNER") {
        return true;
    }
    // Association alone also covers read-only collaborators, so a failed lookup fails closed.
    client
        .collaborator_permission(login.unwrap_or(""))
        .await
        .ok()
        .flatten()
        .is_some_and(|p| WRITE_PERMISSIONS.contains(&p.as_str()))
}

/// Whether a scheduled lifecycle run should also trigger the weekly learning pass (Mondays UTC).
fn should_run_weekly_learning(config: &Value, now_ms: i64) -> bool {
    // 1970-01-01 was a Thursday.
    let monday = (now_ms.div_euclid(DAY_MS) + 4).rem_euclid(7) == 1;
    let weekly = config
        .pointer("/learnings/weeklyPr")
        .and_then(Value::as_bool)
        == Some(true);
    weekly && monday
}

fn is_labeled(target: &ActionTarget, config: &Value, key: &str) -> bool {
    target.action.as_deref() == Some("labeled")
        && target.event_label.is_some()
        && target.event_label.as_deref()
            == config
                .pointer(&format!("/labels/{key}/name"))
                .and_then(Value::as_str)
}

fn model_call(model: &str, provider: ProviderKind, usage: &TokenUsage) -> ModelCallUsage {
    ModelCallUsage {
        model: Some(model.to_owned()),
        provider: Some(provider.as_str().to_owned()),
        usage: Some(RawUsage {
            input: Some(usage.input_tokens as f64),
            output: Some(usage.output_tokens as f64),
            cache_read: Some(usage.cache_read_input_tokens as f64),
            cache_write: Some(usage.cache_creation_input_tokens as f64),
            ..Default::default()
        }),
    }
}

async fn sync_labels(
    client: &GitHubClient,
    number: u64,
    current: &[String],
    wanted: &HashSet<String>,
    managed: &[String],
) -> Result<(), String> {
    for name in managed {
        if current.iter().any(|c| c == name) && !wanted.contains(name) {
            client
                .remove_label(number, name)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    let missing: Vec<String> = wanted
        .iter()
        .filter(|name| !current.iter().any(|c| c == *name))
        .cloned()
        .collect();
    if !missing.is_empty() {
        client
            .add_labels(number, &missing)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct RunOptions {
    pub client: GitHubClient,
    pub config: Value,
    pub version: String,
    pub engine_version: String,
    pub bot_login: Option<String>,
    pub number: u64,
    pub dry_run: bool,
    pub force: bool,
    pub recheck: bool,
    pub action: Option<String>,
    pub event_head_sha: Option<String>,
    pub event_label: Option<String>,
    pub git_ref: Option<String>,
    pub repo: String,
    pub env: HashMap<String, String>,
    pub default_branch: Option<bool>,
    pub report_clean: bool,
    /// Known when triage already verified the author, so the AI review does not ask again.
    pub author_is_maintainer: Option<bool>,
    /// Shared across a run, so an outage makes only the first event wait.
    pub cloud: Option<Arc<CloudReporter>>,
}

impl RunOptions {
    fn provider_env(&self) -> ProviderEnv {
        ProviderEnv::from_map(&self.env)
    }

    async fn report_event(&self, input: &Value, log: &mut dyn FnMut(String)) {
        let Ok(event) = build_run_event(input) else {
            return;
        };
        // 1. Local JSONL file sink (`CENTINELA_RUN_EVENTS_FILE`), fail-open.
        if let Some(file) = self
            .env
            .get("CENTINELA_RUN_EVENTS_FILE")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let target = Path::new(file);
            let write_res = (|| -> Result<(), String> {
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(target)
                    .map_err(|e| e.to_string())?;
                writeln!(f, "{event}").map_err(|e| e.to_string())?;
                Ok(())
            })();
            if let Err(err) = write_res {
                log(format!("run event not reported: {err}"));
            }
        }
        // 2. Centinela Cloud OIDC reporter (`CENTINELA_CLOUD_URL`), fail-open.
        if let Some(reporter) = &self.cloud
            && let Err(err) = reporter.report(&event).await
        {
            log(format!("run event not reported: {err}"));
        }
    }

    fn base_event_context(&self, item: &Value, config: &Value, maintainer: bool) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("number".to_owned(), json!(item.get("number").and_then(Value::as_u64).unwrap_or(self.number)));
        let repo_id = item
            .pointer("/base/repo/id")
            .cloned()
            .or_else(|| self.env.get("GITHUB_REPOSITORY_ID").map(|v| json!(v)));
        let owner_id = item
            .pointer("/base/repo/owner/id")
            .cloned()
            .or_else(|| self.env.get("GITHUB_REPOSITORY_OWNER_ID").map(|v| json!(v)));
        m.insert(
            "repository".to_owned(),
            json!({ "id": repo_id, "ownerId": owner_id }),
        );
        if let Some(db) = self.default_branch {
            m.insert("defaultBranch".to_owned(), json!(db));
        }
        m.insert(
            "engine".to_owned(),
            json!({ "version": self.engine_version, "rules": self.version }),
        );
        m.insert(
            "author".to_owned(),
            json!({
                "association": item.get("author_association").cloned().unwrap_or(Value::Null),
                "type": item.pointer("/user/type").cloned().unwrap_or(Value::Null),
                "login": item.pointer("/user/login").cloned().unwrap_or(Value::Null),
                "maintainer": maintainer,
            }),
        );
        m.insert(
            "mode".to_owned(),
            config.get("mode").cloned().unwrap_or(json!("external")),
        );
        m.insert(
            "profile".to_owned(),
            config.pointer("/ai/profile").cloned().unwrap_or(Value::Null),
        );
        m
    }
}

fn map_pr_file(raw: &Value) -> PrFile {
    PrFile {
        filename: raw
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        status: raw
            .get("status")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        additions: raw.get("additions").and_then(Value::as_u64).map(|n| n as usize),
        deletions: raw.get("deletions").and_then(Value::as_u64).map(|n| n as usize),
        patch: raw.get("patch").and_then(Value::as_str).map(ToOwned::to_owned),
        previous_filename: raw
            .get("previous_filename")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        sha: raw.get("sha").and_then(Value::as_str).map(ToOwned::to_owned),
    }
}

fn map_pr_commit(raw: &Value) -> PrCommit {
    PrCommit {
        sha: raw
            .get("sha")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        message: raw
            .pointer("/commit/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        author_login: raw
            .pointer("/author/login")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        committer_login: raw
            .pointer("/committer/login")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        verified: raw
            .pointer("/commit/verification/verified")
            .and_then(Value::as_bool)
            == Some(true),
    }
}

async fn check_monthly_ai_budget(
    client: &GitHubClient,
    config: &Value,
    tier: &str,
    provider: Option<centinela_ai::providers::ProviderKind>,
    bot_login: Option<&str>,
    now_ms: i64,
    log: &mut dyn FnMut(String),
) -> Option<AiBudgetNotice> {
    let limit_usd = config
        .pointer("/ai/maxCostUsdPerMonth")
        .and_then(Value::as_f64)?;
    let est_in = EstimateReviewCostInput {
        prompt_tokens: 0,
        config,
        provider,
        // Only the missing price matters here, not the amount.
        responses_api: false,
        tier,
        agentic: config.pointer("/ai/agentic").and_then(Value::as_bool) != Some(false),
        max_input_tokens: config
            .pointer("/ai/maxInputTokens")
            .and_then(Value::as_u64)
            .unwrap_or(180_000) as usize,
        now_ms,
    };
    if estimate_max_review_cost_usd(&est_in).is_none() {
        log("monthly AI spend unknown (model price not listed); pausing auto AI review".to_owned());
        return Some(AiBudgetNotice {
            reason: "monthly-budget-unknown".to_owned(),
            spent_usd: 0.0,
            limit_usd,
        });
    }
    let iso = epoch_ms_to_iso8601(now_ms).unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned());
    let month_start = format!("{}-01T00:00:00.000Z", &iso[..7]);
    match client
        .repo_issue_comments(Some(&month_start), MONTHLY_COMMENTS_LIMIT)
        .await
    {
        Err(err) => {
            log(format!(
                "monthly AI spend unknown ({err}); pausing auto AI review"
            ));
            Some(AiBudgetNotice {
                reason: "monthly-budget-unknown".to_owned(),
                spent_usd: 0.0,
                limit_usd,
            })
        }
        Ok(comments) => {
            if comments.len() >= MONTHLY_COMMENTS_LIMIT {
                log("monthly AI spend unknown (too many comments to read); pausing auto AI review"
                    .to_owned());
                return Some(AiBudgetNotice {
                    reason: "monthly-budget-unknown".to_owned(),
                    spent_usd: 0.0,
                    limit_usd,
                });
            }
            match sum_monthly_cost_usd(&comments, bot_login, now_ms) {
                None => {
                    log("monthly AI spend unknown (a review this month used a model with no listed price); pausing auto AI review".to_owned());
                    Some(AiBudgetNotice {
                        reason: "monthly-budget-unknown".to_owned(),
                        spent_usd: 0.0,
                        limit_usd,
                    })
                }
                Some(spent) if spent >= limit_usd => Some(AiBudgetNotice {
                    reason: "monthly-budget".to_owned(),
                    spent_usd: spent,
                    limit_usd,
                }),
                Some(_) => None,
            }
        }
    }
}

async fn load_stack(
    client: &GitHubClient,
    base_sha: &str,
    config: &Value,
) -> Result<(Vec<String>, Vec<String>), String> {
    let tracked = client.tree(base_sha).await.map_err(|e| e.to_string())?;
    let mut packs = Vec::new();
    let mut seen = HashSet::new();
    let setting = config.get("stack");
    let is_auto = setting.is_none() || setting.and_then(Value::as_str) == Some("auto");
    if is_auto {
        let mut manifests = Vec::new();
        for m in manifest_paths(&tracked, 12) {
            if let Ok(Some(text)) = client.file_at(&m, base_sha).await
                && let Ok(val) = serde_json::from_str::<Value>(&text)
            {
                manifests.push(val);
            }
        }
        for p in detect_packs(&tracked, &manifests) {
            if seen.insert(p.clone()) {
                packs.push(p);
            }
        }
    } else if let Some(arr) = setting.and_then(Value::as_array) {
        for p in arr.iter().filter_map(Value::as_str) {
            if seen.insert(p.to_owned()) {
                packs.push(p.to_owned());
            }
        }
    }
    if config.pointer("/rules/electron").and_then(Value::as_bool) == Some(true)
        && seen.insert("electron".to_owned())
    {
        packs.push("electron".to_owned());
    }
    Ok((packs, tracked))
}

#[derive(Default)]
struct Learned {
    learnings: Vec<Value>,
    suppressions: Vec<Value>,
    glossary: BTreeMap<String, Vec<GlossaryEntry>>,
}

fn local_learnings_path(config: &Value) -> &str {
    config
        .pointer("/learnings/localPath")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .unwrap_or(".github/centinela/learnings.json")
}

fn shared_learnings_dir(shared: &RemoteRef) -> &str {
    match shared.path.trim_end_matches('/') {
        "" => "learnings",
        path => path,
    }
}

/// A store about to be rewritten. Only a missing or empty file is an empty store: writing over one
/// that could not be read, or parsed whole, would delete its rules.
fn learnings_to_update(
    file: &str,
    text: Result<Option<String>, GitHubError>,
) -> Result<Value, String> {
    let text = text.map_err(|e| format!("could not read {file}: {e}"))?;
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok(parse_learnings_doc(None));
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|doc| {
            let map = doc.as_object()?;
            let parsed = parse_learnings_doc(Some(&doc));
            let len = |value: &Value| value.as_array().map(Vec::len);
            // Without `learnings`, any other key may hold the rules under a wrong name.
            let known = ["version", "learnings", "suppressions", "glossary", "lastHarvestAt"];
            let whole = (map.contains_key("learnings")
                || map.keys().all(|key| known.contains(&key.as_str())))
                && map.get("glossary").is_none_or(Value::is_object)
                && ["learnings", "suppressions"]
                    .iter()
                    .all(|key| map.get(*key).is_none_or(|raw| len(raw) == len(&parsed[*key])));
            whole.then_some(parsed)
        })
        .ok_or_else(|| format!("{file} is not a valid learnings store; fix it and run again"))
}

async fn load_shared_to_update(
    client: &GitHubClient,
    shared: &RemoteRef,
    keys: Vec<String>,
    docs: &mut Map<String, Value>,
    hub_checked: &mut bool,
    mut tolerated: Option<&mut Vec<String>>,
) -> Result<(), String> {
    for key in keys {
        let file = format!("{}/{key}", shared_learnings_dir(shared));
        let text = client.external_file_to_update(&shared.repo, &file, &shared.r#ref).await;
        let missing = matches!(text, Ok(None));
        let mut read = learnings_to_update(&format!("{}/{file}", shared.repo), text);
        if missing && !*hub_checked {
            match client.check_external_ref(&shared.repo, &shared.r#ref).await {
                Ok(()) => *hub_checked = true,
                Err(e) => {
                    read = Err(format!("could not read {}@{}: {e}", shared.repo, shared.r#ref));
                }
            }
        }
        match (read, tolerated.as_deref_mut()) {
            (Ok(doc), _) => {
                docs.insert(key, doc);
            }
            (Err(reason), Some(list)) if list.contains(&reason) => {}
            (Err(reason), Some(list)) => list.push(reason),
            (Err(reason), None) => return Err(reason),
        }
    }
    Ok(())
}

/// Merges shared (global and per-stack) and repository learnings.
async fn load_learnings(
    client: &GitHubClient,
    git_ref: &str,
    config: &Value,
    packs: &[String],
    tracked: &[String],
) -> Learned {
    if config
        .pointer("/learnings/enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Learned::default();
    }
    let stacks = learning_stacks_for(packs, tracked);
    let mut texts = Vec::new();
    if let Some(shared) = config
        .pointer("/learnings/shared")
        .and_then(Value::as_str)
        .and_then(parse_remote_ref)
    {
        let dir = shared_learnings_dir(&shared);
        for key in shared_learning_keys(&stacks) {
            let file = format!("{dir}/{key}");
            let text = client.external_file_at(&shared.repo, &file, &shared.r#ref);
            texts.extend(text.await.ok().flatten());
        }
    }
    let local_path = local_learnings_path(config);
    texts.extend(client.file_at(local_path, git_ref).await.ok().flatten());

    let layers: Vec<Value> = texts
        .iter()
        .map(|t| parse_learnings_doc(serde_json::from_str::<Value>(t).ok().as_ref()))
        .collect();
    let merged = merge_learning_layers(&layers, &stacks);
    let list = |key: &str| {
        merged
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    Learned {
        learnings: list("learnings"),
        suppressions: list("suppressions"),
        glossary: merged
            .get("glossary")
            .cloned()
            .and_then(|g| serde_json::from_value(g).ok())
            .unwrap_or_default(),
    }
}

/// Changed npm dependencies with the license and age the registry reports.
async fn dependency_changes(
    client: &GitHubClient,
    registry: &str,
    files: &[PrFile],
    base_sha: &str,
    head_sha: &str,
    now_ms: i64,
) -> Result<Vec<DependencyInfo>, String> {
    let mut found = Vec::new();
    for f in files {
        if !(f.filename == "package.json" || f.filename.ends_with("/package.json"))
            || f.status.as_deref() == Some("removed")
        {
            continue;
        }
        let mut manifests = Vec::new();
        for sha in [base_sha, head_sha] {
            let text = client
                .file_at(&f.filename, sha)
                .await
                .map_err(|e| e.to_string())?;
            manifests.push(text.and_then(|t| serde_json::from_str::<Value>(&t).ok()));
        }
        for dep in changed_dependencies(manifests[0].as_ref(), manifests[1].as_ref()) {
            if found.len() >= MAX_DEPENDENCIES {
                return Ok(found);
            }
            let pinned = pinned_version(&dep.spec);
            let info = match &pinned {
                Some(v) => registry_info(client.http(), registry, &dep.name, v, now_ms).await,
                None => RegistryInfo::default(),
            };
            found.push(DependencyInfo {
                name: dep.name,
                version: pinned.unwrap_or(dep.spec),
                license: info.license,
                age_days: info.age_days,
            });
        }
    }
    Ok(found)
}

/// Keys a changed locale file has and its siblings in the other languages lack.
async fn find_locale_gaps(
    client: &GitHubClient,
    files: &[PrFile],
    parity: Option<&Value>,
    head_sha: &str,
    cache: &mut HashMap<String, Option<String>>,
) -> Result<Vec<LocaleGap>, String> {
    let mut gaps = Vec::new();
    let dir = parity.and_then(|p| p.get("dir")).and_then(Value::as_str);
    let languages: Vec<&str> = parity
        .and_then(|p| p.get("languages"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(dir) = dir.filter(|d| !d.is_empty() && languages.len() > 1) else {
        return Ok(gaps);
    };
    let dir = dir.trim_end_matches('/');
    for file in files {
        let Some((lang, suffix)) = file
            .filename
            .strip_prefix(&format!("{dir}/"))
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        if !languages.contains(&lang)
            || !suffix.ends_with(".json")
            || file.status.as_deref() == Some("removed")
        {
            continue;
        }
        for language in &languages {
            let path = format!("{dir}/{language}/{suffix}");
            if let Entry::Vacant(slot) = cache.entry(path) {
                // A failed read must not look like a sibling with every key missing.
                let read = client.file_at(slot.key(), head_sha).await;
                slot.insert(read.map_err(|e| e.to_string())?);
            }
        }
        let left = MAX_LOCALE_GAPS - gaps.len();
        gaps.extend(locale_gaps_with_reader(
            std::slice::from_ref(file),
            parity,
            left,
            |p| cache.get(p).cloned().flatten(),
        ));
        if gaps.len() >= MAX_LOCALE_GAPS {
            break;
        }
    }
    Ok(gaps)
}

/// Branch, migration, overlap and CI findings, matching `collectHygiene` in `src/lib/hygiene.mjs`.
#[allow(clippy::too_many_arguments)]
async fn collect_hygiene(
    client: &GitHubClient,
    pr: &Value,
    number: u64,
    files: &[PrFile],
    commits: &[PrCommit],
    tracked: &[String],
    config: &Value,
) -> Vec<Finding> {
    let enabled = |key: &str| {
        config
            .pointer(&format!("/hygiene/{key}"))
            .and_then(Value::as_bool)
            != Some(false)
    };
    let head_sha = pr
        .pointer("/head/sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    let base_ref = pr
        .pointer("/base/ref")
        .and_then(Value::as_str)
        .unwrap_or("");
    let info: BranchPrInfo = serde_json::from_value(json!({
        "mergeable": pr.get("mergeable"),
        "mergeable_state": pr.get("mergeable_state"),
        "base": { "ref": base_ref },
    }))
    .unwrap_or_default();

    let max_behind = config
        .pointer("/hygiene/maxBehindCommits")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Against the branch tip: `base.sha` is where the pull request started, so it is never behind.
    let behind_by = if max_behind > 0 && !base_ref.is_empty() {
        client
            .compare(base_ref, head_sha)
            .await
            .ok()
            .flatten()
            .and_then(|c| c.get("behind_by").and_then(Value::as_i64))
    } else {
        None
    };
    let mut findings = check_branch_state(&info, behind_by, config);

    let tip = if enabled("migrations")
        && !base_ref.is_empty()
        && files.iter().any(|f| f.status.as_deref() == Some("added"))
    {
        client.tree(base_ref).await.ok()
    } else {
        None
    };
    findings.extend(check_migration_collisions(
        files,
        tip.as_deref().unwrap_or(tracked),
        config,
    ));

    if enabled("checkOverlap") {
        let pulls: Vec<OpenPullInfo> = client
            .open_pulls(20)
            .await
            .unwrap_or_default()
            .iter()
            .map(|p| OpenPullInfo {
                number: p.get("number").and_then(Value::as_u64).unwrap_or(0),
                title: p
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                draft: p.get("draft").and_then(Value::as_bool) == Some(true),
                commits: Vec::new(),
            })
            .collect();
        findings.extend(check_pr_overlap(number, commits, &pulls, config));
    }

    if enabled("checkCi") {
        let own = config
            .get("statusContext")
            .and_then(Value::as_str)
            .unwrap_or("centinela")
            .to_ascii_lowercase();
        let mut runs = Vec::new();
        let mut annotated = 0;
        for raw in client.check_runs(head_sha).await.unwrap_or_default() {
            let Ok(mut run) = serde_json::from_value::<CheckRunInfo>(raw.clone()) else {
                continue;
            };
            let failed = run.status == "completed"
                && matches!(
                    run.conclusion.as_deref(),
                    Some("failure" | "timed_out" | "action_required")
                )
                && !run.name.to_ascii_lowercase().contains(&own);
            if let Some(id) = raw.get("id").and_then(Value::as_u64)
                && failed
                && annotated < 3
            {
                annotated += 1;
                let notes = client
                    .check_run_annotations(id, 10)
                    .await
                    .unwrap_or_default();
                run.annotations = notes
                    .into_iter()
                    .filter_map(|a| serde_json::from_value(a).ok())
                    .collect();
            }
            runs.push(run);
        }
        findings.extend(check_ci_failures(&runs, config));
    }
    findings
}

fn welcome_for(assoc: Option<&str>, config: &Value, tracked: &[String]) -> Option<WelcomeInfo> {
    is_first_timer(assoc).then(|| WelcomeInfo {
        link: config
            .pointer("/links/contributing")
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| find_contributing(tracked).map(Value::String)),
    })
}

/// Native pull-request triage matching `src/centinela.mjs:triagePullRequest`.
pub async fn triage_pull_request(
    options: &RunOptions,
    log: &mut dyn FnMut(String),
) -> Result<Option<(Vec<Finding>, TriageOutcome)>, String> {
    let started_at = now_epoch_ms();
    let client = &options.client;
    let config = &options.config;
    let number = options.number;

    let pr = client.pull(number).await.map_err(|e| e.to_string())?;
    let state = pr.get("state").and_then(Value::as_str).unwrap_or("");
    if state != "open" && !options.force {
        log(format!("#{number} is {state}; nothing to do"));
        return Ok(None);
    }
    let labels: Vec<String> = pr
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let base_repo = pr.pointer("/base/repo/full_name").and_then(Value::as_str);
    let head_repo = pr.pointer("/head/repo/full_name").and_then(Value::as_str);
    let is_fork_pr = base_repo.is_some()
        && head_repo.is_none_or(|h| !h.eq_ignore_ascii_case(base_repo.unwrap_or("")));
    if options.env.get("GITHUB_EVENT_NAME").map(String::as_str) == Some("pull_request")
        && is_fork_pr
        && !options.dry_run
        && !options.force
    {
        log(format!(
            "#{number} skipped: fork pull request on read-only pull_request trigger"
        ));
        return Ok(None);
    }
    if let Some(paused) = config.pointer("/labels/paused/name").and_then(Value::as_str)
        && labels.iter().any(|l| l == paused)
        && !options.force
        && !options.recheck
    {
        log(format!("#{number} paused by maintainer ({paused})"));
        return Ok(None);
    }

    let head_sha = pr
        .pointer("/head/sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    let base_sha = pr
        .pointer("/base/sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    let base_ref = pr
        .pointer("/base/ref")
        .and_then(Value::as_str)
        .unwrap_or("main");
    let author = pr.pointer("/user/login").and_then(Value::as_str).unwrap_or("");
    let assoc = pr.get("author_association").and_then(Value::as_str);
    let draft = pr.get("draft").and_then(Value::as_bool) == Some(true);

    if draft && !options.force {
        log(format!("#{number} skipped: draft"));
        return Ok(None);
    }

    let lower_author = author.to_ascii_lowercase();
    let is_automation = config
        .get("skipAuthors")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|a| a.to_ascii_lowercase() == lower_author)
        });
    if is_automation && !options.force {
        if !options.dry_run {
            let skipped = client.set_status(head_sha, "success", "Skipped: automation author");
            if let Err(err) = skipped.await {
                log(format!("could not set the skipped status: {err}"));
            }
        }
        log(format!("#{number} skipped: automation author"));
        return Ok(None);
    }

    let author_is_maintainer = is_verified_maintainer(client, Some(author), assoc, config).await;
    if let Some(skip) = should_skip(
        author,
        assoc,
        &labels,
        draft,
        config,
        Some(author_is_maintainer),
    ) && !options.force
    {
        if skip != "draft" && !options.dry_run {
            let awaiting = skip == "external contributor without opt-in label";
            let opt_in = config
                .get("optInLabel")
                .and_then(Value::as_str)
                .unwrap_or("centinela");
            let desc = if awaiting {
                format!("Waiting for the {opt_in} label")
            } else {
                format!("Skipped: {skip}")
            };
            let state = if awaiting { "pending" } else { "success" };
            if let Err(err) = client.set_status(head_sha, state, &desc).await {
                log(format!("could not set the skipped status: {err}"));
            }
        }
        log(format!("#{number} skipped: {skip}"));
        return Ok(None);
    }

    let comments = client.comments(number).await.map_err(|e| e.to_string())?;
    let existing = own_comment(&comments, options.bot_login.as_deref());
    let existing_id = existing.and_then(|c| c.get("id")).and_then(Value::as_u64);
    let existing_body = existing.and_then(|c| c.get("body")).and_then(Value::as_str);
    let previous_ai = comments.iter().rev().find(|c| {
        c.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
            && options
                .bot_login
                .as_deref()
                .is_none_or(|b| c.pointer("/user/login").and_then(Value::as_str) == Some(b))
            && c.get("body")
                .and_then(Value::as_str)
                .is_some_and(|b| b.starts_with(AI_MARKER))
    });
    let previous = existing_body.and_then(parse_marker);
    let pr_reviews = client.reviews(number).await.unwrap_or_default();

    let mut approved_sha = approval_for(
        &labels,
        config,
        head_sha,
        previous.as_ref().and_then(|p| p.approved.as_deref()),
        options.action.as_deref(),
        options.event_head_sha.as_deref(),
        options.event_label.as_deref(),
    )
    .or_else(|| native_review_approval_for(&pr_reviews, head_sha, config));

    let override_label = config
        .get("overrideLabel")
        .and_then(Value::as_str)
        .unwrap_or("centinela: approved");
    let labeled = labels.iter().any(|l| l == override_label);
    let carry = labeled
        && approved_sha.is_none()
        && previous
            .as_ref()
            .is_some_and(|p| p.approved.is_some() && p.tree.is_some());
    let tree = if approved_sha.is_some() || carry {
        Some(
            client
                .commit_tree(head_sha)
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let carrying = carry
        && tree.is_some()
        && previous.as_ref().and_then(|p| p.tree.as_deref()) == tree.as_deref();
    if labeled && approved_sha.is_none() && !carrying && !options.dry_run {
        client
            .remove_label(number, override_label)
            .await
            .map_err(|e| e.to_string())?;
    }

    let opt_in = config
        .get("optInLabel")
        .and_then(Value::as_str)
        .unwrap_or("centinela");
    let mut key_labels: Vec<String> = labels
        .iter()
        .filter(|l| l.as_str() == opt_in)
        .cloned()
        .collect();
    key_labels.push(
        approved_sha
            .clone()
            .or_else(|| carrying.then(|| format!("tree:{}", tree.as_deref().unwrap_or(""))))
            .unwrap_or_default(),
    );

    let title = pr.get("title").and_then(Value::as_str).unwrap_or("");
    let pr_body = pr.get("body").and_then(Value::as_str).unwrap_or("");
    let key = review_key(
        &options.version,
        "pr",
        head_sha,
        Some(title),
        Some(pr_body),
        &key_labels,
    )
    .map_err(|e| e.to_string())?;
    if existing_body.and_then(read_marker).as_deref() == Some(key.as_str())
        && !options.force
        && !options.recheck
    {
        log(format!("#{number} unchanged since the last review"));
        return Ok(None);
    }

    let raw_files = client.pull_files(number).await.map_err(|e| e.to_string())?;
    let raw_commits = client.pull_commits(number).await.map_err(|e| e.to_string())?;
    let files: Vec<PrFile> = raw_files.iter().map(map_pr_file).collect();
    let commits: Vec<PrCommit> = raw_commits.iter().map(map_pr_commit).collect();

    let (packs, tracked) = load_stack(client, base_sha, config).await?;
    let applied = apply_stack(config, &packs, &tracked);
    let mut effective = applied.config;
    let rules = applied.rules;

    if config.pointer("/pullRequest/sections").and_then(Value::as_str) == Some("template") {
        let secs = if let Some(tpl_path) = find_template(&tracked) {
            let tpl_text = client
                .file_at(&tpl_path, base_sha)
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            serde_json::to_value(template_sections(&tpl_text)).unwrap_or_else(|_| json!([]))
        } else {
            json!([])
        };
        if let Some(pr_obj) = effective.get_mut("pullRequest").and_then(Value::as_object_mut) {
            pr_obj.insert("sections".to_owned(), secs);
        }
    }

    let mut workflows = Vec::new();
    for f in files
        .iter()
        .filter(|f| is_workflow_or_action(&f.filename) && f.status.as_deref() != Some("removed"))
    {
        let content = if workflows.len() < 30 {
            // A finding saved from a failed read would survive reruns, since the head is unchanged.
            client
                .file_at(&f.filename, head_sha)
                .await
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        workflows.push(WorkflowFile {
            file: f.filename.clone(),
            content,
        });
    }

    let dependencies =
        dependency_changes(client, NPM_REGISTRY, &files, base_sha, head_sha, started_at).await?;
    let mut head_cache: HashMap<String, Option<String>> = HashMap::new();
    let gaps = find_locale_gaps(
        client,
        &files,
        effective.pointer("/language/localeParity"),
        head_sha,
        &mut head_cache,
    )
    .await?;

    let typos = if effective
        .pointer("/language/typos")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let exclude: Vec<String> = effective
            .pointer("/language/typosExclude")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let ignore_words: Vec<String> = effective
            .pointer("/language/typosIgnoreWords")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let spanish = effective
            .pointer("/language/spanishRegister")
            .is_some_and(Value::is_object);
        let req = options.env.get("CENTINELA_REQUIRE_TYPOS").map(String::as_str) == Some("1");
        let bin = options.env.get("TYPOS_BIN").map(String::as_str);
        match find_typos(&files, &exclude, &ignore_words, spanish, bin)? {
            Some(found) => found,
            None if req => {
                return Err("centinela: typos binary is required (CENTINELA_REQUIRE_TYPOS=1) but was not found".to_owned());
            }
            None => {
                log("typos binary not found; spelling check skipped".to_owned());
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let ast_findings = if let Some(ast_rules) = effective
        .pointer("/rules/astGrep")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        let bin = options.env.get("AST_GREP_BIN").map(String::as_str);
        for file in ast_grep_targets(&files, ast_rules, bin) {
            if let Entry::Vacant(slot) = head_cache.entry(file) {
                let txt = client.file_at(slot.key(), head_sha).await.ok().flatten();
                slot.insert(txt);
            }
        }
        let req = options
            .env
            .get("CENTINELA_REQUIRE_AST_GREP")
            .map(String::as_str)
            == Some("1");
        match find_ast_grep_findings(&files, ast_rules, bin, |p| head_cache.get(p).cloned().flatten()) {
            Some(found) => found,
            None if req => {
                return Err("centinela: ast-grep binary is required (CENTINELA_REQUIRE_AST_GREP=1) but was not found".to_owned());
            }
            None => {
                log("no usable ast-grep binary found; structural rules skipped".to_owned());
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let hygiene_findings =
        collect_hygiene(client, &pr, number, &files, &commits, &tracked, &effective).await;
    let learned = load_learnings(client, base_ref, &effective, &packs, &tracked).await;

    let totals = PrTotals {
        files: pr
            .get("changed_files")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        commits: pr.get("commits").and_then(Value::as_u64).map(|n| n as usize),
    };
    let check_input = PullRequestCheckInput {
        title,
        body: pr_body,
        author,
        repo: Some(&options.repo),
        files: &files,
        commits: &commits,
        totals: Some(&totals),
        config: &effective,
        rules: &rules,
        workflows: &workflows,
        locale_gaps: &gaps,
        dependencies: &dependencies,
        typos: &typos,
        glossary: &learned.glossary,
    };
    let mut raw_findings = check_pull_request_with_warn(&check_input, &mut |w| log(w.to_owned()));
    raw_findings.extend(ast_findings);
    raw_findings.extend(hygiene_findings);

    let relaxed = apply_team_relaxation(raw_findings, author_is_maintainer, &effective);
    let filtered = apply_suppressions(&relaxed, &learned.suppressions);
    let compared = compare_findings(
        &filtered,
        previous.as_ref().and_then(|p| p.seen.as_deref()),
    );
    let findings = compared.findings;

    if carrying {
        if carry_approval(previous.as_ref(), tree.as_deref(), &findings) {
            approved_sha = Some(head_sha.to_owned());
        } else if !options.dry_run {
            client
                .remove_label(number, override_label)
                .await
                .map_err(|e| e.to_string())?;
        }
    }

    let welcome = welcome_for(assoc, config, &tracked);

    let approved = approved_sha.is_some();
    let result = outcome(&findings, approved);
    let language = resolve_ui_language(title, pr_body, &effective);
    let prov_env = options.provider_env();
    let cfg_provider = effective.pointer("/ai/provider").and_then(Value::as_str);

    // Open thread verification: auto-resolve addressed suggestions; leave maintainer threads open.
    let mut thread_progress: Option<ThreadProgress> = None;
    let mut shared_model: Option<ModelClient> = None;
    let mut triage_calls: Vec<ModelCallUsage> = Vec::new();
    // Only maintainer threads the author still has to fix keep waiting-on-author.
    let mut author_owes_maintainer = false;
    let raw_threads = client.review_threads(number).await.unwrap_or_default();
    if !raw_threads.is_empty() {
        let (own_open, other_open) =
            partition_open_threads(&raw_threads, options.bot_login.as_deref());
        let previous_blobs = previous_ai
            .and_then(|c| c.get("body"))
            .and_then(Value::as_str)
            .and_then(read_ai_blobs);
        let changed_delta: Option<Vec<String>> = previous_blobs.as_ref().map(|prev| {
            let current_paths: HashSet<&str> = files.iter().map(|f| f.filename.as_str()).collect();
            let delta = select_incremental_files(&files, Some(prev), &effective);
            let mut out: Vec<String> = delta
                .target_files
                .iter()
                .map(|f| f.filename.clone())
                .collect();
            for p in prev.keys() {
                if !current_paths.contains(p.as_str()) {
                    out.push(p.clone());
                }
            }
            for f in delta.target_files {
                if let Some(prev_name) = &f.previous_filename {
                    out.push(prev_name.clone());
                }
            }
            out
        });

        let awaiting: HashSet<String> = own_open
            .iter()
            .filter(|t| is_awaiting_maintainer(t, options.bot_login.as_deref()))
            .map(|t| t.id.clone())
            .collect();
        let mut remaining_own = own_open
            .iter()
            .map(|t| {
                let mut cloned = t.clone();
                if awaiting.contains(&t.id) {
                    cloned.pending_maintainer = true;
                }
                cloned
            })
            .collect::<Vec<_>>();
        let non_awaiting: Vec<_> = own_open
            .into_iter()
            .filter(|t| !awaiting.contains(&t.id))
            .collect();
        let candidates = filter_threads_for_delta(
            &non_awaiting,
            changed_delta.as_deref(),
            options.action.as_deref() == Some("edited"),
        );

        let mut resolved_now: Vec<Value> = Vec::new();
        if !candidates.is_empty() && ai_configured(&prov_env, cfg_provider) {
            if shared_model.is_none() {
                match ModelClient::from_env(&prov_env, cfg_provider).await {
                    Ok(model) => shared_model = Some(model),
                    Err(err) => log(format!("thread verification failed: {err}")),
                }
            }
            if let Some(ref model) = shared_model {
                let pr_ctx = PrContext {
                    number,
                    title: title.to_owned(),
                    body: pr_body.to_owned(),
                    base_sha: base_sha.to_owned(),
                    base_ref: base_ref.to_owned(),
                    head_sha: head_sha.to_owned(),
                };
                let check = verify_open_threads(
                    model,
                    client,
                    &pr_ctx,
                    &candidates,
                    &files,
                    language,
                    &effective,
                )
                .await;
                if let Some(err) = &check.error {
                    log(format!("thread verification: {err}"));
                }
                for call in check.calls {
                    triage_calls.push(model_call(&call.model, model.provider(), &call.usage));
                }
                let checked_ids: HashSet<&str> = candidates.iter().map(|t| t.id.as_str()).collect();
                remaining_own.retain(|t| !checked_ids.contains(t.id.as_str()));
                remaining_own.extend(check.still_open);

                let short_sha: String = head_sha.chars().take(7).collect();
                for t in check.resolved {
                    let needs_maint = t.severity == "maintainer";
                    if !options.dry_run {
                        let already_replied = t.replies.iter().any(|r| {
                            r.body.contains(&format!("`{short_sha}`"))
                                && (r.body.starts_with("Addressed in `")
                                    || r.body.starts_with("Resuelto en `")
                                    || r.body.starts_with("Looks addressed in `")
                                    || r.body.starts_with("Parece resuelto en `"))
                        });
                        if let Some(root_id) = t.root_comment_id
                            && !already_replied
                        {
                            let reply = render_thread_resolved_reply(
                                head_sha,
                                &t.reason,
                                language,
                                needs_maint,
                            );
                            let _ = client.reply_to_review_comment(number, root_id, &reply).await;
                        }
                        if needs_maint {
                            let mut pending = t;
                            pending.pending_maintainer = true;
                            remaining_own.push(pending);
                        } else if client.resolve_review_thread(&t.id).await.unwrap_or(false) {
                            resolved_now.push(json!({
                                "path": t.path,
                                "line": t.line,
                                "url": t.url,
                            }));
                        } else {
                            remaining_own.push(t);
                        }
                    } else if needs_maint {
                        let mut pending = t;
                        pending.pending_maintainer = true;
                        remaining_own.push(pending);
                    } else {
                        resolved_now.push(json!({
                            "path": t.path,
                            "line": t.line,
                            "url": t.url,
                        }));
                    }
                }
            }
        }

        author_owes_maintainer = remaining_own
            .iter()
            .any(|t| t.severity == "maintainer" && !t.pending_maintainer);
        if !resolved_now.is_empty() || !remaining_own.is_empty() || !other_open.is_empty() {
            thread_progress = Some(ThreadProgress {
                sha: head_sha.chars().take(7).collect(),
                resolved_now,
                own_open: remaining_own
                    .iter()
                    .map(|t| ThreadRef {
                        path: t.path.clone(),
                        line: t.line.map(|n| n as usize),
                        url: t.url.clone(),
                        is_outdated: t.is_outdated,
                    })
                    .collect(),
                other_open: other_open
                    .iter()
                    .map(|t| ThreadRef {
                        path: t.path.clone(),
                        line: t.line.map(|n| n as usize),
                        url: t.url.clone(),
                        is_outdated: t.is_outdated,
                    })
                    .collect(),
            });
        }
    }

    let size = size_of(&files, config);
    let tier = select_review_tier(&files, &size.label, &effective);
    let prev_blobs = if effective.pointer("/ai/incremental").and_then(Value::as_bool) == Some(false)
    {
        None
    } else {
        previous_ai
            .and_then(|c| c.get("body"))
            .and_then(Value::as_str)
            .and_then(read_ai_blobs)
    };
    let inc = select_incremental_files(&files, prev_blobs.as_ref(), &effective);
    let already_reviewed = previous_ai
        .and_then(|c| c.get("body"))
        .and_then(Value::as_str)
        .and_then(read_ai_head)
        .as_deref()
        == Some(head_sha)
        || (inc.incremental && inc.target_files.is_empty());
    let will_consider_auto_ai = tier != "off"
        && !already_reviewed
        && !result.blocking
        && (shared_model.is_some() || ai_configured(&prov_env, cfg_provider));

    let mut auto_allowed = false;
    let mut ai_budget_notice: Option<AiBudgetNotice> = None;
    if will_consider_auto_ai {
        let now = now_epoch_ms();
        let runs = previous_ai
            .and_then(|c| c.get("body"))
            .and_then(Value::as_str)
            .map(read_ai_run_timestamps)
            .unwrap_or_default();
        let quota = check_auto_review_quota(
            &pr_reviews,
            &runs,
            options.bot_login.as_deref(),
            now,
            &effective,
        );
        if !quota.allowed {
            log(format!(
                "#{number} auto AI review paused ({}: {}/hr, {} total); comment /centinela review when ready",
                quota.reason.as_deref().unwrap_or("limit"),
                quota.in_last_hour,
                quota.total
            ));
        } else {
            let prov = shared_model
                .as_ref()
                .map(|m| m.provider())
                .or_else(|| resolve_provider(&prov_env, cfg_provider));
            ai_budget_notice = check_monthly_ai_budget(
                client,
                &effective,
                tier,
                prov,
                options.bot_login.as_deref(),
                now,
                log,
            )
            .await;
            auto_allowed = ai_budget_notice.is_none();
        }
    }

    let walkthrough = build_walkthrough(&files, &effective, language);
    let body = render_comment(&RenderCommentInput {
        kind: "pr".to_owned(),
        repo: options.repo.clone(),
        config: config.clone(),
        author: author.to_owned(),
        findings: findings.clone(),
        language: language.to_owned(),
        key: key.clone(),
        rules_version: options.version.clone(),
        approved,
        approved_sha: approved_sha.clone(),
        tree: approved.then_some(tree).flatten(),
        seen: compared.seen,
        resolved: compared.resolved,
        thread_progress: thread_progress.clone(),
        welcome,
        walkthrough: walkthrough.map(|w| WalkthroughRef {
            markdown: Some(w.markdown),
        }),
        stack: packs,
        ai_budget_notice,
    });

    let non_sugg = findings.iter().filter(|f| f.severity != "suggestion").count();
    let description = if result.state == "success" {
        if approved {
            "Approved by a maintainer".to_owned()
        } else {
            "Automated checks passed".to_owned()
        }
    } else {
        format!("{non_sugg} item(s) to resolve before review")
    };

    if options.dry_run {
        log(format!(
            "size/{} ({} lines) · status {}: {description}\n\n{body}",
            size.label, size.lines, result.state
        ));
        return Ok(Some((findings, result)));
    }

    let mut wanted: HashSet<String> = HashSet::new();
    wanted.insert(format!("size/{}", size.label));
    let waiting_name = config
        .pointer("/labels/waitingOnAuthor/name")
        .and_then(Value::as_str)
        .unwrap_or("status: waiting-on-author");
    let needs_maint_name = config
        .pointer("/labels/needsMaintainer/name")
        .and_then(Value::as_str)
        .unwrap_or("status: needs-maintainer");
    let ready_name = config
        .pointer("/labels/readyForMaintainer/name")
        .and_then(Value::as_str);

    if result.blocking || (!approved && author_owes_maintainer) {
        wanted.insert(waiting_name.to_owned());
    }
    if result.maintainer {
        wanted.insert(needs_maint_name.to_owned());
    }
    let has_ci_fail = findings.iter().any(|f| f.id == "ci-failure");
    if result.state == "success"
        && !has_ci_fail
        && (approved || !author_owes_maintainer)
        && let Some(ready) = ready_name
    {
        wanted.insert(ready.to_owned());
    }

    for label in &wanted {
        if let Some(bucket) = label.strip_prefix("size/") {
            if let Some(color) = config
                .pointer(&format!("/labels/size/{bucket}/color"))
                .and_then(Value::as_str)
            {
                client
                    .ensure_label(label, color)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        } else if let Some(obj) = config.get("labels").and_then(Value::as_object) {
            for val in obj.values() {
                if val.get("name").and_then(Value::as_str) == Some(label.as_str())
                    && let Some(color) = val.get("color").and_then(Value::as_str)
                {
                    client
                        .ensure_label(label, color)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }

    // Re-check head SHA right before mutating GitHub state so stale results never bind to a newer push.
    let current = client.pull(number).await.map_err(|e| e.to_string())?;
    if current.pointer("/head/sha").and_then(Value::as_str) != Some(head_sha) {
        log(format!(
            "#{number} moved to a new head; leaving it to the next run"
        ));
        return Ok(None);
    }

    client
        .upsert_comment(number, existing_id, &body)
        .await
        .map_err(|e| e.to_string())?;
    let mut managed: Vec<String> = config
        .pointer("/labels/size")
        .and_then(Value::as_object)
        .map(|o| o.keys().map(|k| format!("size/{k}")).collect())
        .unwrap_or_default();
    managed.push(waiting_name.to_owned());
    managed.push(needs_maint_name.to_owned());
    if let Some(r) = ready_name {
        managed.push(r.to_owned());
    }
    sync_labels(client, number, &labels, &wanted, &managed).await?;
    client
        .set_status(head_sha, result.state, &description)
        .await
        .map_err(|e| e.to_string())?;
    log(format!(
        "#{number} reviewed: {} ({} findings)",
        result.state,
        findings.len()
    ));

    let mut ev = options.base_event_context(&pr, &effective, author_is_maintainer);
    ev.insert("phase".to_owned(), json!("triage"));
    ev.insert("kind".to_owned(), json!("pr"));
    ev.insert("headSha".to_owned(), json!(head_sha));
    ev.insert("language".to_owned(), json!(language));
    ev.insert("state".to_owned(), json!(result.state));
    ev.insert("approved".to_owned(), json!(approved));
    let mut statuses = Vec::new();
    if wanted.contains(waiting_name) {
        statuses.push("waiting-on-author");
    }
    if wanted.contains(needs_maint_name) {
        statuses.push("needs-maintainer");
    }
    if ready_name.is_some_and(|r| wanted.contains(r)) {
        statuses.push("ready-for-maintainer");
    }
    ev.insert("status".to_owned(), json!(statuses));
    ev.insert("findings".to_owned(), serde_json::to_value(&findings).unwrap_or(json!([])));
    ev.insert("resolved".to_owned(), json!(compared.resolved));
    ev.insert("size".to_owned(), serde_json::to_value(&size).unwrap_or(Value::Null));
    ev.insert("usage".to_owned(), serde_json::to_value(&triage_calls).unwrap_or(json!([])));
    ev.insert("startedAt".to_owned(), json!(started_at));
    ev.insert("endedAt".to_owned(), json!(now_epoch_ms().max(started_at)));
    options.report_event(&Value::Object(ev), log).await;

    if will_consider_auto_ai && auto_allowed {
        let auto_options = RunOptions {
            config: effective.clone(),
            author_is_maintainer: Some(author_is_maintainer),
            ..options.clone()
        };
        if let Err(err) = run_ai_review(&auto_options, false, false, tier, true, log).await {
            log(format!("auto AI review ({tier}) failed: {err}"));
        }
    }

    Ok(Some((findings, result)))
}

/// Replaces an over-limit estimate with the provider's exact count when it has one.
async fn check_prompt_limit(
    model: &ModelClient,
    prompt: &mut BuiltPrompt,
    config: &Value,
    tier: &str,
    max_tokens: usize,
) {
    if prompt.too_large
        && let Ok(Some(exact)) = count_prompt_tokens(model, prompt, config, tier).await
    {
        prompt.tokens = exact as usize;
        prompt.too_large = prompt.tokens > max_tokens;
    }
}

/// Keeps one paid model call for the cost total and reports it in the log and step summary.
fn record_usage(
    options: &RunOptions,
    calls: &mut Vec<ModelCallUsage>,
    phase: &str,
    model: &str,
    provider: ProviderKind,
    usage: &TokenUsage,
    log: &mut dyn FnMut(String),
) {
    if usage.input_tokens
        + usage.output_tokens
        + usage.cache_read_input_tokens
        + usage.cache_creation_input_tokens
        == 0
    {
        return;
    }
    let call = model_call(model, provider, usage);
    let spent = format_usage_telemetry(model, call.usage.as_ref(), Some(provider), now_epoch_ms());
    calls.push(call);
    let line = format!("usage ({phase}, {model}): {spent}");
    append_step_summary(&options.env, &format!("- PR #{} {line}\n", options.number));
    log(line);
}

/// The run timestamps and monthly cost an AI comment must carry after this run, and its own cost.
fn review_ledger(
    existing_body: Option<&str>,
    calls: &[ModelCallUsage],
    counted: bool,
    now_ms: i64,
) -> (Vec<i64>, Option<AiCost>, Option<f64>) {
    let mut runs = existing_body.map(read_ai_run_timestamps).unwrap_or_default();
    if counted {
        runs.push(now_ms);
    }
    let run_usd = summarize_usage(calls, now_ms).and_then(|u| u.usd);
    let previous = existing_body.and_then(read_ai_cost);
    let cost = if calls.is_empty() {
        previous
    } else {
        Some(add_ai_cost(previous.as_ref(), now_ms, run_usd))
    };
    (runs, cost, run_usd)
}

/// Best-effort: a missing or read-only summary file never fails the run.
fn append_step_summary(env: &HashMap<String, String>, text: &str) {
    if let Some(path) = env.get("GITHUB_STEP_SUMMARY").filter(|p| !p.is_empty())
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = file.write_all(text.as_bytes());
    }
}

const NO_AI_PROVIDER: &str = "no AI provider is configured; set ANTHROPIC_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY or Anthropic WIF variables";

/// Native AI PR review matching `src/centinela.mjs:runAiReview`.
pub async fn run_ai_review(
    options: &RunOptions,
    again: bool,
    full: bool,
    tier: &str,
    automatic: bool,
    log: &mut dyn FnMut(String),
) -> Result<bool, String> {
    let started_at = now_epoch_ms();
    let client = &options.client;
    let config = &options.config;
    let number = options.number;

    let pr = client.pull(number).await.map_err(|e| e.to_string())?;
    if pr.get("state").and_then(Value::as_str) != Some("open") && !options.force {
        log(format!("#{number} is not open; no AI review"));
        return Ok(false);
    }
    let pr_labels: Vec<String> = pr
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if automatic
        && let Some(paused) = config.pointer("/labels/paused/name").and_then(Value::as_str)
        && pr_labels.iter().any(|l| l == paused)
        && !options.force
    {
        log(format!(
            "#{number} paused by maintainer ({paused}); skipping auto AI review"
        ));
        return Ok(false);
    }

    let head_sha = pr.pointer("/head/sha").and_then(Value::as_str).unwrap_or("");
    let base_sha = pr.pointer("/base/sha").and_then(Value::as_str).unwrap_or("");
    let base_ref = pr
        .pointer("/base/ref")
        .and_then(Value::as_str)
        .unwrap_or("main");
    let title = pr.get("title").and_then(Value::as_str).unwrap_or("");
    let pr_body = pr.get("body").and_then(Value::as_str).unwrap_or("");
    let language = resolve_ui_language(title, pr_body, config);

    let comments = client.comments(number).await.map_err(|e| e.to_string())?;
    let existing = comments.iter().rev().find(|c| {
        c.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
            && options
                .bot_login
                .as_deref()
                .is_none_or(|b| c.pointer("/user/login").and_then(Value::as_str) == Some(b))
            && c.get("body")
                .and_then(Value::as_str)
                .is_some_and(|b| b.starts_with(AI_MARKER))
    });
    let existing_id = existing.and_then(|c| c.get("id")).and_then(Value::as_u64);
    let existing_body = existing.and_then(|c| c.get("body")).and_then(Value::as_str);

    if existing_body.and_then(read_ai_head).as_deref() == Some(head_sha) && !again && !full {
        log(format!("#{number} already has an AI review for {head_sha}"));
        return Ok(true);
    }

    let raw_files = client.pull_files(number).await.map_err(|e| e.to_string())?;
    let files: Vec<PrFile> = raw_files.iter().map(map_pr_file).collect();
    let rule_paths: Vec<String> = config
        .pointer("/ai/rules")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_default();
    let rules = load_project_rules(client, base_ref, &rule_paths).await;
    let (packs, tracked) = load_stack(client, base_sha, config).await?;
    let raw_review_comments = client.review_comments(number).await.unwrap_or_default();
    let raw_checks = client.check_runs(head_sha).await.unwrap_or_default();
    let linked_issues = load_linked_issues(client, title, pr_body, &options.repo, 3).await;

    let previous_blobs = if !full
        && !again
        && config.pointer("/ai/incremental").and_then(Value::as_bool) != Some(false)
    {
        existing_body.and_then(read_ai_blobs)
    } else {
        None
    };
    let delta = select_incremental_files(&files, previous_blobs.as_ref(), config);
    if delta.incremental && delta.target_files.is_empty() {
        log(format!(
            "#{number} no reviewable file blobs changed since last AI review; skipping"
        ));
        return Ok(true);
    }
    let review_files: Vec<PrFile> = if delta.incremental {
        delta.target_files.into_iter().cloned().collect()
    } else {
        files.clone()
    };
    let unchanged_files: Vec<PrFile> = if delta.incremental {
        delta.unchanged_files.into_iter().cloned().collect()
    } else {
        Vec::new()
    };

    let learned = load_learnings(client, base_ref, config, &packs, &tracked).await;
    let review_names: Vec<String> = review_files.iter().map(|f| f.filename.clone()).collect();
    let learnings =
        select_learnings_for_files(&learned.learnings, &learned.suppressions, &review_names, 25);
    let glossary: Vec<Value> = learned
        .glossary
        .get(language)
        .map(|entries| entries.iter().map(|g| json!(g)).collect())
        .unwrap_or_default();
    let existing_reviews: Vec<Value> = raw_review_comments
        .iter()
        .filter(|c| {
            !(c.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
                && options
                    .bot_login
                    .as_deref()
                    .is_none_or(|b| c.pointer("/user/login").and_then(Value::as_str) == Some(b)))
        })
        .map(|c| {
            json!({
                "user": c.pointer("/user/login").cloned().unwrap_or(Value::Null),
                "path": c.get("path").cloned().unwrap_or(Value::Null),
                "line": c.get("line").cloned().unwrap_or(Value::Null),
                "body": c.get("body").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let status_ctx = config
        .get("statusContext")
        .and_then(Value::as_str)
        .unwrap_or("centinela")
        .to_ascii_lowercase();
    let ci_failures: Vec<Value> = raw_checks
        .iter()
        .filter(|r| {
            r.get("status").and_then(Value::as_str) == Some("completed")
                && matches!(
                    r.get("conclusion").and_then(Value::as_str),
                    Some("failure" | "timed_out")
                )
                && !r
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains(&status_ctx)
        })
        .map(|r| {
            json!({
                "name": r.get("name").cloned().unwrap_or(Value::Null),
                "conclusion": r.get("conclusion").cloned().unwrap_or(Value::Null),
                "summary": r.pointer("/output/title").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    let prov_env = options.provider_env();
    let cfg_provider = config.pointer("/ai/provider").and_then(Value::as_str);
    let active_model = if !options.dry_run && ai_configured(&prov_env, cfg_provider) {
        Some(
            ModelClient::from_env(&prov_env, cfg_provider)
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let cfg_max_in = config
        .pointer("/ai/maxInputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(180_000) as usize;
    let effective_max_tokens = active_model
        .as_ref()
        .map_or(cfg_max_in, |m| cfg_max_in.min(m.capabilities().max_input_tokens));
    let cfg_max_file = config
        .pointer("/ai/maxFileTokens")
        .and_then(Value::as_u64)
        .unwrap_or(60_000) as usize;
    let file_budget = ((cfg_max_file.min(effective_max_tokens / 2)) as f64 * 2.3) as usize;

    let contents = load_file_contents(client, &review_files, head_sha, config, file_budget).await;
    let related = load_related_files(client, &contents, &review_files, &tracked, head_sha, config).await;

    let pr_ctx = PrContext {
        number,
        title: title.to_owned(),
        body: pr_body.to_owned(),
        base_sha: base_sha.to_owned(),
        base_ref: base_ref.to_owned(),
        head_sha: head_sha.to_owned(),
    };
    let mut prompt = build_prompt(&BuildPromptInput {
        pr: &pr_ctx,
        files: &review_files,
        unchanged_files: &unchanged_files,
        rules: &rules,
        path_instructions: &[],
        learnings: &learnings,
        glossary: &glossary,
        existing_reviews: &existing_reviews,
        ci_failures: &ci_failures,
        linked_issues: &linked_issues,
        explored_context: "",
        contents: &contents,
        related: &related,
        stack: &packs,
        language,
        max_input_tokens: Some(effective_max_tokens),
        config,
    });

    if options.dry_run {
        log(format!(
            "#{number} AI review ({tier}) prompt: ~{} tokens, {} files",
            prompt.tokens,
            prompt.files.len()
        ));
        return Ok(true);
    }
    let Some(ref model) = active_model else {
        log(NO_AI_PROVIDER.to_owned());
        return Ok(false);
    };

    let mut effective_tier = tier.to_owned();
    let mut effective_agentic =
        config.pointer("/ai/agentic").and_then(Value::as_bool) != Some(false);
    check_prompt_limit(
        model,
        &mut prompt,
        config,
        &effective_tier,
        effective_max_tokens,
    )
    .await;

    let cap = apply_review_cost_cap(&EstimateReviewCostInput {
        prompt_tokens: prompt.tokens,
        config,
        provider: Some(model.provider()),
        responses_api: model.uses_responses_api(),
        tier: &effective_tier,
        agentic: effective_agentic,
        max_input_tokens: effective_max_tokens,
        now_ms: now_epoch_ms(),
    });
    if cap.downgraded {
        effective_tier = cap.tier;
        effective_agentic = cap.agentic;
        log(format!(
            "#{number} AI review downgraded for per-review budget: {tier} -> {effective_tier}, agentic={effective_agentic}"
        ));
    }
    if cap.still_over_cap {
        log(format!(
            "#{number} AI review worst-case estimate still exceeds ai.maxCostUsdPerReview"
        ));
    }

    let mut model_calls: Vec<ModelCallUsage> = Vec::new();
    let mut explored_summary = String::new();
    if !prompt.too_large && effective_agentic {
        let explored = explore_context(
            model,
            &prompt,
            client,
            &pr_ctx,
            &tracked,
            config,
            &effective_tier,
        )
        .await;
        if let Some(err) = &explored.error {
            let left = if explored.context.is_empty() { "without its" } else { "with partial" };
            log(format!("explorer stopped early, reviewing {left} context: {err}"));
        }
        let exp_model = tier_model(config, model.provider(), "fast");
        for u in &explored.usages {
            record_usage(
                options,
                &mut model_calls,
                "explore",
                &exp_model,
                model.provider(),
                u,
                log,
            );
        }
        if !explored.context.is_empty() {
            explored_summary = explored.context;
            prompt = build_prompt(&BuildPromptInput {
                pr: &pr_ctx,
                files: &review_files,
                unchanged_files: &unchanged_files,
                rules: &rules,
                path_instructions: &[],
                learnings: &learnings,
                glossary: &glossary,
                existing_reviews: &existing_reviews,
                ci_failures: &ci_failures,
                linked_issues: &linked_issues,
                explored_context: &explored_summary,
                contents: &contents,
                related: &related,
                stack: &packs,
                language,
                max_input_tokens: Some(effective_max_tokens),
                config,
            });
            check_prompt_limit(
                model,
                &mut prompt,
                config,
                &effective_tier,
                effective_max_tokens,
            )
            .await;
        }
    }

    let mut review_result: Option<Value> = None;
    let mut review_error: Option<String> = None;
    let mut used_model = tier_model(config, model.provider(), &effective_tier);
    if !prompt.too_large {
        let ask = match ask_claude(model, &prompt, config, &effective_tier).await {
            Ok(ask) => ask,
            Err(err) => {
                if let Some(usage) = err.usage() {
                    record_usage(
                        options,
                        &mut model_calls,
                        "review",
                        &used_model,
                        model.provider(),
                        usage,
                        log,
                    );
                }
                // The caps read this comment, so what was already paid must reach it.
                if !model_calls.is_empty() {
                    let (runs, cost, run_cost_usd) =
                        review_ledger(existing_body, &model_calls, automatic, now_epoch_ms());
                    let body = existing_body.map_or_else(
                        || {
                            let failed = render_ai_comment(&RenderAiCommentInput {
                                head: head_sha,
                                language,
                                model: &used_model,
                                too_large: false,
                                error: Some("failed"),
                                result: None,
                                files: &[],
                                blobs: None,
                                run_timestamps: &runs,
                                tokens: prompt.tokens,
                                inline: &[],
                                findings_marker: None,
                                formality: config
                                    .pointer("/language/formality")
                                    .and_then(Value::as_str)
                                    .unwrap_or("usted"),
                                profile: "chill",
                                linked_issues: &[],
                                show_agent_prompt: false,
                                cost: cost.as_ref(),
                                cost_usd: run_cost_usd,
                                show_cost: false,
                            });
                            // Without a head the next run still reviews this commit.
                            failed.replacen(&ai_marker(head_sha), &ai_marker(""), 1)
                        },
                        |body| with_ai_ledger(body, &runs, cost.as_ref()),
                    );
                    if let Err(e) = client.upsert_comment(number, existing_id, &body).await {
                        log(format!("could not record what the failed review cost: {e}"));
                    }
                }
                return Err(err.to_string());
            }
        };
        used_model = ask.model;
        record_usage(
            options,
            &mut model_calls,
            "review",
            &used_model,
            model.provider(),
            &ask.usage,
            log,
        );
        review_error = ask.error;
        review_result = ask.result;
    }

    if let Some(ref mut res) = review_result {
        let candidates = valid_findings(res, &prompt.files);
        if !candidates.is_empty() {
            let audit = verify_findings(
                model,
                &prompt,
                &candidates,
                &review_files,
                &contents,
                &existing_reviews,
                &rules,
                &explored_summary,
                config,
            )
            .await;
            match audit {
                // The review is already paid for: keep it and its cost.
                Err(err) => {
                    log(format!("verifier failed, keeping every finding: {err}"));
                    if let Some(usage) = err.usage() {
                        record_usage(
                            options,
                            &mut model_calls,
                            "verify",
                            &verifier_model(config, model.provider()),
                            model.provider(),
                            usage,
                            log,
                        );
                    }
                }
                Ok(verified) => {
                    if let Some(err) = verified.error {
                        log(format!("verifier answer was unusable ({err}), keeping every finding"));
                    }
                    if verified.dropped > 0 {
                        log(format!(
                            "verifier filtered {} low-signal finding(s)",
                            verified.dropped
                        ));
                    }
                    let v_model = verifier_model(config, model.provider());
                    record_usage(
                        options,
                        &mut model_calls,
                        "verify",
                        &v_model,
                        model.provider(),
                        &verified.usage,
                        log,
                    );
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert(
                            "findings".to_owned(),
                            serde_json::to_value(&verified.findings).unwrap_or(json!([])),
                        );
                    }
                }
            }
        }
    }

    let profile = config
        .pointer("/ai/profile")
        .and_then(Value::as_str)
        .unwrap_or("chill");
    let inline_enabled = config.pointer("/ai/inline").and_then(Value::as_bool) != Some(false);
    let posted_fps = posted_fingerprints(&raw_review_comments, options.bot_login.as_deref());
    let mut inline_posted = Vec::new();
    if let Some(ref res) = review_result {
        let current_findings = valid_findings(res, &prompt.files);
        let plan = plan_inline(
            &current_findings,
            &review_files,
            &posted_fps,
            inline_enabled,
            profile,
        );
        let line_inline: Vec<_> = plan.inline.iter().filter(|f| !f.file_level).cloned().collect();
        let file_inline: Vec<_> = plan.inline.iter().filter(|f| f.file_level).cloned().collect();
        if !line_inline.is_empty() {
            let comments_payload: Vec<Value> = line_inline
                .iter()
                .map(|f| {
                    let empty = HashSet::new();
                    let set = plan.lines.get(&f.file).unwrap_or(&empty);
                    review_comment_payload(f, set, language)
                })
                .collect();
            let rev_body = if automatic {
                review_body(line_inline.len(), language)
            } else {
                format!("{}\n\n{AI_MANUAL_MARKER}", review_body(line_inline.len(), language))
            };
            let posted = client
                .create_review(
                    number,
                    json!({
                        "commit_id": head_sha,
                        "event": "COMMENT",
                        "body": rev_body,
                        "comments": comments_payload,
                    }),
                )
                .await;
            match posted {
                Ok(_) => inline_posted.extend(line_inline),
                Err(err) => log(format!(
                    "inline review failed, keeping line findings in the summary: {err}"
                )),
            }
        }
        for f in file_inline {
            let empty = HashSet::new();
            let mut payload = review_comment_payload(&f, &empty, language);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("commit_id".to_owned(), json!(head_sha));
            }
            match client.create_review_comment(number, payload).await {
                Ok(_) => inline_posted.push(f),
                Err(err) => log(format!(
                    "file-level review comment failed ({}), keeping in summary: {err}",
                    f.file
                )),
            }
        }
    }

    let finished_at = now_epoch_ms();
    let included_set: HashSet<String> = prompt.files.iter().cloned().collect();
    let blobs = review_result.as_ref().and_then(|_| {
        serialize_blob_map(
            &files,
            Some(&included_set),
            if delta.incremental {
                previous_blobs.as_ref()
            } else {
                None
            },
        )
    });
    let counted = automatic && (review_result.is_some() || review_error.is_some());
    let (run_timestamps, cost, run_cost_usd) =
        review_ledger(existing_body, &model_calls, counted, finished_at);

    let unchanged_names: Vec<String> = unchanged_files.iter().map(|f| f.filename.clone()).collect();
    let carried = if delta.incremental && review_result.is_some() {
        let prev_raw = existing_body.map(read_ai_findings).unwrap_or_default();
        valid_findings(&json!({ "findings": prev_raw }), &unchanged_names)
    } else {
        Vec::new()
    };
    let mut shown = review_result
        .as_ref()
        .map(|r| valid_findings(r, &prompt.files))
        .unwrap_or_default();
    shown.extend(carried.iter().cloned());
    if !carried.is_empty()
        && let Some(ref mut res) = review_result
        && let Some(obj) = res.as_object_mut()
    {
        obj.insert(
            "findings".to_owned(),
            serde_json::to_value(&shown).unwrap_or(json!([])),
        );
    }

    let mut all_files = prompt.files.clone();
    for f in &carried {
        if !all_files.contains(&f.file) {
            all_files.push(f.file.clone());
        }
    }
    let mut all_inline = inline_posted;
    for f in &carried {
        if posted_fps.contains(&finding_fingerprint(f)) {
            all_inline.push(f.clone());
        }
    }

    let base_repo = pr.pointer("/base/repo/full_name").and_then(Value::as_str);
    let head_repo = pr.pointer("/head/repo/full_name").and_then(Value::as_str);
    let is_fork = base_repo.is_none()
        || head_repo.is_none_or(|h| !h.eq_ignore_ascii_case(base_repo.unwrap_or("")));
    let ap_mode = config
        .pointer("/ai/agentPrompt")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let show_agent_prompt = ap_mode == "always"
        || (ap_mode == "auto" && config.get("mode").and_then(Value::as_str) == Some("team") && !is_fork);

    let findings_marker = serialize_findings(&shown);
    let body = render_ai_comment(&RenderAiCommentInput {
        head: head_sha,
        language,
        model: &used_model,
        too_large: prompt.too_large,
        error: review_error.as_deref(),
        result: review_result.as_ref(),
        files: &all_files,
        blobs: blobs.as_deref(),
        run_timestamps: &run_timestamps,
        tokens: prompt.tokens,
        inline: &all_inline,
        findings_marker: findings_marker.as_deref(),
        formality: config
            .pointer("/language/formality")
            .and_then(Value::as_str)
            .unwrap_or("usted"),
        profile,
        linked_issues: &linked_issues,
        show_agent_prompt,
        cost: cost.as_ref(),
        cost_usd: run_cost_usd,
        show_cost: config.pointer("/ai/showCost").and_then(Value::as_bool) == Some(true),
    });
    client
        .upsert_comment(number, existing_id, &body)
        .await
        .map_err(|e| e.to_string())?;

    let prev_fps: HashSet<String> = if review_result.is_some() {
        existing_body
            .map(read_ai_findings)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .map(|f| finding_fingerprint(&f))
            .collect()
    } else {
        HashSet::new()
    };
    let shown_fps: HashSet<String> = shown.iter().map(finding_fingerprint).collect();
    let resolved_count = prev_fps.iter().filter(|fp| !shown_fps.contains(*fp)).count();
    let ev_findings: Vec<Value> = shown
        .iter()
        .map(|f| {
            let fp = finding_fingerprint(f);
            json!({
                "id": format!("ai/{}", f.category),
                "severity": f.severity,
                "fingerprint": fp,
                "isNew": !prev_fps.contains(&fp),
            })
        })
        .collect();
    let author_is_maintainer = match options.author_is_maintainer {
        Some(known) => known,
        None => {
            is_verified_maintainer(
                client,
                pr.pointer("/user/login").and_then(Value::as_str),
                pr.get("author_association").and_then(Value::as_str),
                config,
            )
            .await
        }
    };
    let mut ev = options.base_event_context(&pr, config, author_is_maintainer);
    ev.insert("phase".to_owned(), json!("ai-review"));
    ev.insert("kind".to_owned(), json!("pr"));
    ev.insert("headSha".to_owned(), json!(head_sha));
    ev.insert("language".to_owned(), json!(language));
    ev.insert(
        "outcome".to_owned(),
        json!(if prompt.too_large {
            "too-large"
        } else {
            review_error.as_deref().unwrap_or("ok")
        }),
    );
    ev.insert("findings".to_owned(), Value::Array(ev_findings));
    ev.insert("resolved".to_owned(), json!(resolved_count));
    ev.insert(
        "usage".to_owned(),
        serde_json::to_value(&model_calls).unwrap_or(json!([])),
    );
    ev.insert("startedAt".to_owned(), json!(started_at));
    ev.insert("endedAt".to_owned(), json!(finished_at.max(started_at)));
    options.report_event(&Value::Object(ev), log).await;

    Ok(true)
}

/// The trusted ref to read from: the event's, else the default branch.
async fn default_ref(client: &GitHubClient, git_ref: Option<&str>) -> Result<String, String> {
    if let Some(r) = git_ref.filter(|r| !r.is_empty()) {
        return Ok(r.to_owned());
    }
    let repo = client.repository().await.map_err(|e| e.to_string())?;
    let branch = repo.get("default_branch").and_then(Value::as_str);
    Ok(branch.unwrap_or("main").to_owned())
}

/// Native issue triage (deterministic + semantic AI with verified-merged close guard).
/// `Ok(false)` means nothing was triaged, or that a requested AI triage gave no result.
pub async fn triage_issue(
    options: &RunOptions,
    run_ai: bool,
    log: &mut dyn FnMut(String),
) -> Result<bool, String> {
    let started_at = now_epoch_ms();
    let client = &options.client;
    let config = &options.config;
    let number = options.number;

    let issue = client.issue(number).await.map_err(|e| e.to_string())?;
    if issue.get("pull_request").is_some_and(|v| !v.is_null()) {
        log(format!("#{number} is a pull request; skipped"));
        return Ok(false);
    }
    if issue.get("state").and_then(Value::as_str) != Some("open") && !options.force {
        log(format!("#{number} is not open; nothing to do"));
        return Ok(false);
    }
    let labels: Vec<String> = issue
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let author = issue.pointer("/user/login").and_then(Value::as_str).unwrap_or("");
    let assoc = issue.get("author_association").and_then(Value::as_str);
    let author_is_maintainer = is_verified_maintainer(client, Some(author), assoc, config).await;

    if let Some(skip) = should_skip(
        author,
        assoc,
        &labels,
        false,
        config,
        Some(author_is_maintainer),
    ) && !options.force
        && !run_ai
    {
        log(format!("#{number} skipped: {skip}"));
        return Ok(false);
    }

    let title = issue.get("title").and_then(Value::as_str).unwrap_or("");
    let body = issue.get("body").and_then(Value::as_str).unwrap_or("");
    let bug_label = config
        .pointer("/issues/bugLabel")
        .and_then(Value::as_str)
        .unwrap_or("bug");
    let key_labels: Vec<String> = labels
        .iter()
        .filter(|l| l.as_str() == bug_label)
        .cloned()
        .collect();
    let key = review_key(
        &options.version,
        "issue",
        "",
        Some(title),
        Some(body),
        &key_labels,
    )
    .map_err(|e| e.to_string())?;

    let comments = client.comments(number).await.map_err(|e| e.to_string())?;
    let existing = own_comment(&comments, options.bot_login.as_deref());
    let existing_id = existing.and_then(|c| c.get("id")).and_then(Value::as_u64);
    let existing_body = existing.and_then(|c| c.get("body")).and_then(Value::as_str);
    let unchanged = existing_body.and_then(read_marker).as_deref() == Some(key.as_str())
        && !options.force
        && !options.recheck;

    let language = resolve_ui_language(title, body, config);
    if !unchanged {
        let raw = check_issue(title, body, &labels, config);
        let compared = compare_findings(
            &raw,
            existing_body
                .and_then(parse_marker)
                .and_then(|m| m.seen)
                .as_deref(),
        );
        let findings = compared.findings;
        let mut welcome = welcome_for(assoc, config, &[]);
        if let Some(info) = welcome.as_mut().filter(|w| w.link.is_none()) {
            let tree_ref = default_ref(client, options.git_ref.as_deref()).await?;
            let tracked = client.tree(&tree_ref).await.unwrap_or_default();
            info.link = find_contributing(&tracked).map(Value::String);
        }
        let rendered = render_comment(&RenderCommentInput {
            kind: "issue".to_owned(),
            repo: options.repo.clone(),
            config: config.clone(),
            author: author.to_owned(),
            findings: findings.clone(),
            language: language.to_owned(),
            key: key.clone(),
            rules_version: options.version.clone(),
            approved: false,
            approved_sha: None,
            tree: None,
            seen: compared.seen,
            resolved: compared.resolved,
            thread_progress: None,
            welcome,
            walkthrough: None,
            stack: Vec::new(),
            ai_budget_notice: None,
        });
        if options.dry_run {
            log(rendered);
        } else {
            let needs_info_name = config
                .pointer("/labels/needsInfo/name")
                .and_then(Value::as_str)
                .unwrap_or("status: needs-info");
            let needs_info_color = config
                .pointer("/labels/needsInfo/color")
                .and_then(Value::as_str)
                .unwrap_or("fbca04");
            let mut wanted = HashSet::new();
            if findings.iter().any(|f| f.severity == "blocking") {
                wanted.insert(needs_info_name.to_owned());
                client
                    .ensure_label(needs_info_name, needs_info_color)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if !findings.is_empty() || existing.is_some() {
                client
                    .upsert_comment(number, existing_id, &rendered)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let labels_changed = (!wanted.is_empty()) != labels.iter().any(|l| l == needs_info_name);
            sync_labels(
                client,
                number,
                &labels,
                &wanted,
                &[needs_info_name.to_owned()],
            )
            .await?;
            log(format!("#{number} reviewed ({} findings)", findings.len()));

            let opt_in = config.get("optInLabel").and_then(Value::as_str).unwrap_or("");
            let without_opt_in: Vec<String> = labels
                .iter()
                .filter(|l| l.as_str() != opt_in)
                .cloned()
                .collect();
            let needs_opt_in = should_skip(
                author,
                assoc,
                &without_opt_in,
                false,
                config,
                Some(author_is_maintainer),
            )
            .is_some();
            let rep_clean = options.report_clean
                && reports_clean_issue(
                    options.action.as_deref(),
                    options.event_label.as_deref(),
                    config,
                    needs_opt_in,
                );
            if rep_clean || !findings.is_empty() || existing.is_some() || labels_changed {
                let mut ev = options.base_event_context(&issue, config, author_is_maintainer);
                ev.insert("phase".to_owned(), json!("triage"));
                ev.insert("kind".to_owned(), json!("issue"));
                ev.insert("language".to_owned(), json!(language));
                ev.insert(
                    "state".to_owned(),
                    json!(if wanted.is_empty() { "success" } else { "failure" }),
                );
                ev.insert(
                    "status".to_owned(),
                    json!(if wanted.is_empty() {
                        Vec::<&str>::new()
                    } else {
                        vec!["needs-info"]
                    }),
                );
                ev.insert("findings".to_owned(), serde_json::to_value(&findings).unwrap_or(json!([])));
                ev.insert("resolved".to_owned(), json!(compared.resolved));
                ev.insert("startedAt".to_owned(), json!(started_at));
                ev.insert("endedAt".to_owned(), json!(now_epoch_ms().max(started_at)));
                options.report_event(&Value::Object(ev), log).await;
            }
        }
    }

    let prov_env = options.provider_env();
    let cfg_provider = config.pointer("/ai/provider").and_then(Value::as_str);
    let has_provider = ai_configured(&prov_env, cfg_provider);
    if run_ai && !has_provider {
        log(NO_AI_PROVIDER.to_owned());
        return Ok(false);
    }
    let should_run_ai = (run_ai
        || config
            .pointer("/issues/aiTriage")
            .and_then(Value::as_bool)
            != Some(false))
        && has_provider;
    if should_run_ai {
        let ai_started = now_epoch_ms();
        let existing_ai = comments.iter().rev().find(|c| {
            c.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
                && options
                    .bot_login
                    .as_deref()
                    .is_none_or(|b| c.pointer("/user/login").and_then(Value::as_str) == Some(b))
                && c.get("body")
                    .and_then(Value::as_str)
                    .is_some_and(|b| b.starts_with(ISSUE_AI_MARKER))
        });
        if existing_ai
            .and_then(|c| c.get("body"))
            .and_then(Value::as_str)
            .and_then(read_issue_ai_key)
            .as_deref()
            == Some(issue_ai_key(title, body).as_str())
            && !run_ai
            && !options.force
        {
            return Ok(true);
        }
        let base_ref = default_ref(client, options.git_ref.as_deref())
            .await
            .unwrap_or_else(|_| "main".to_owned());
        let rule_paths: Vec<String> = config
            .pointer("/ai/rules")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        let rules = load_project_rules(client, &base_ref, &rule_paths).await;
        let (packs, tracked) = load_stack(client, &base_ref, config)
            .await
            .unwrap_or_default();
        let learnings = load_learnings(client, &base_ref, config, &packs, &tracked)
            .await
            .learnings;
        let model = ModelClient::from_env(&prov_env, cfg_provider)
            .await
            .map_err(|e| e.to_string())?;
        let ai_out = triage_issue_with_ai(
            &model,
            client,
            &issue,
            &rules,
            &learnings,
            &tracked,
            &base_ref,
            language,
            config,
        )
        .await
        .map_err(|e| e.to_string())?;
        let call = model_call(&ai_out.model, model.provider(), &ai_out.usage);

        if let Some(err) = ai_out.error {
            log(format!("#{number} AI triage failed: {err}"));
            if !options.dry_run {
                let mut ev = options.base_event_context(&issue, config, author_is_maintainer);
                ev.insert("phase".to_owned(), json!("ai-triage"));
                ev.insert("kind".to_owned(), json!("issue"));
                ev.insert("language".to_owned(), json!(language));
                ev.insert("outcome".to_owned(), json!(err));
                ev.insert("status".to_owned(), json!([]));
                ev.insert("usage".to_owned(), serde_json::to_value(vec![call]).unwrap_or(json!([])));
                ev.insert("startedAt".to_owned(), json!(ai_started));
                ev.insert("endedAt".to_owned(), json!(now_epoch_ms().max(ai_started)));
                options.report_event(&Value::Object(ev), log).await;
            }
            return Ok(!run_ai);
        }

        if let Some(res) = ai_out.result {
            // Never auto-close on LLM output alone: verify via GitHub API that fixing PR is merged.
            let mut should_close = false;
            if let Some(pr_num) = res.fixed_by_pr
                && res.close_if_fixed
                && config
                    .pointer("/issues/autoCloseFixed")
                    .and_then(Value::as_bool)
                    != Some(false)
                && let Ok(fixing_pr) = client.pull(pr_num).await
            {
                should_close = fixing_pr.get("merged").and_then(Value::as_bool) == Some(true)
                    || fixing_pr.get("merged_at").and_then(Value::as_str).is_some();
            }
            let comment_body = render_issue_ai_comment(
                title,
                body,
                &res,
                should_close,
                language,
                config
                    .pointer("/language/formality")
                    .and_then(Value::as_str)
                    .unwrap_or("usted"),
            );
            if options.dry_run {
                log(comment_body);
            } else {
                let existing_ai_id = existing_ai
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_u64);
                client
                    .upsert_comment(number, existing_ai_id, &comment_body)
                    .await
                    .map_err(|e| e.to_string())?;
                if config
                    .pointer("/issues/autoLabel")
                    .and_then(Value::as_bool)
                    != Some(false)
                {
                    let to_add: Vec<String> = res
                        .labels
                        .iter()
                        .filter(|l| !labels.iter().any(|cur| cur == *l))
                        .cloned()
                        .collect();
                    for name in &to_add {
                        let color = if name.starts_with("area:") {
                            "5319e7"
                        } else {
                            "ededed"
                        };
                        client
                            .ensure_label(name, color)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    if !to_add.is_empty() {
                        client
                            .add_labels(number, &to_add)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                }
                if should_close {
                    client
                        .close(number, false, "completed")
                        .await
                        .map_err(|e| e.to_string())?;
                    log(format!(
                        "#{number} closed as completed (fixed by a merged PR)"
                    ));
                }
                let ai_status = if config
                    .pointer("/issues/autoLabel")
                    .and_then(Value::as_bool)
                    != Some(false)
                    && res.labels.iter().any(|l| l == "needs-info")
                {
                    vec!["needs-info"]
                } else {
                    Vec::new()
                };
                let mut ev = options.base_event_context(&issue, config, author_is_maintainer);
                ev.insert("phase".to_owned(), json!("ai-triage"));
                ev.insert("kind".to_owned(), json!("issue"));
                ev.insert("language".to_owned(), json!(language));
                ev.insert("outcome".to_owned(), json!("ok"));
                ev.insert("status".to_owned(), json!(ai_status));
                ev.insert("usage".to_owned(), serde_json::to_value(vec![call]).unwrap_or(json!([])));
                ev.insert("startedAt".to_owned(), json!(ai_started));
                ev.insert("endedAt".to_owned(), json!(now_epoch_ms().max(ai_started)));
                options.report_event(&Value::Object(ev), log).await;
            }
        }
    }

    Ok(true)
}

/// Native `/centinela` slash-command handler matching `src/centinela.mjs:runCommand`.
pub async fn run_command(
    command: &CommandTarget,
    options: &RunOptions,
    kind: &str,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    let client = &options.client;
    let config = &options.config;
    if command.manual && command.name == "review" {
        let _ = run_ai_review(options, command.again, command.full, &command.tier, false, log).await?;
        return Ok(());
    }
    if command.manual && command.name == "triage" {
        let _ = triage_issue(options, true, log).await?;
        return Ok(());
    }
    if command.name.is_empty() || command.bot {
        log("no Centinela command in this comment".to_owned());
        return Ok(());
    }
    let allowed = can_run(
        &command.name,
        command.login.as_deref(),
        command.association.as_deref(),
        command.item_author.as_deref(),
        config,
    ) && (matches!(command.name.as_str(), "recheck" | "help")
        || is_verified_maintainer(
            client,
            command.login.as_deref(),
            command.association.as_deref(),
            config,
        )
        .await);
    if !allowed {
        log(format!(
            "{} may not run Centinela commands here",
            command.login.as_deref().unwrap_or("user")
        ));
        return Ok(());
    }

    let formality = config
        .pointer("/language/formality")
        .and_then(Value::as_str)
        .unwrap_or("usted");
    let react = |content: &'static str| {
        let dry = options.dry_run;
        let cid = command.comment_id;
        async move {
            if !dry
                && let Some(id) = cid
            {
                client.react(id, content).await.map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        }
    };

    if !known_command(&command.name) || command.name == "help" {
        react(if known_command(&command.name) {
            "eyes"
        } else {
            "confused"
        })
        .await?;
        let txt = help_text(&command.language, formality);
        if options.dry_run {
            log(txt);
        } else {
            client
                .comment(options.number, &txt)
                .await
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    react("eyes").await?;
    match command.name.as_str() {
        "review" => {
            if kind != "pr" {
                react("confused").await?;
                return Ok(());
            }
            let ok = match run_ai_review(options, command.again, command.full, "deep", false, log)
                .await
            {
                Ok(done) => done,
                Err(err) => {
                    log(format!("AI review failed: {err}"));
                    false
                }
            };
            react(if ok { "+1" } else { "confused" }).await?;
        }
        "triage" => {
            if kind != "issue" {
                react("confused").await?;
                return Ok(());
            }
            let ok = match triage_issue(options, true, log).await {
                Ok(done) => done,
                Err(err) => {
                    log(format!("AI issue triage failed: {err}"));
                    false
                }
            };
            react(if ok { "+1" } else { "confused" }).await?;
        }
        "learn" => {
            let learn_lang = learn_language(config, Some(&command.language));
            let learned = match run_learn(
                options,
                !options.dry_run,
                Some(learn_lang),
                now_epoch_ms(),
                log,
            )
            .await
            {
                Ok(outcome) => Some(outcome),
                Err(err) => {
                    log(format!("learning run failed: {err}"));
                    None
                }
            };
            if let Some(ref outcome) = learned
                && !options.dry_run
                && options.number > 0
            {
                let reply = render_learn_command_reply(
                    &outcome.plan,
                    &options.repo,
                    learn_lang,
                    formality,
                    outcome.local_pr_url.as_deref(),
                    outcome.shared_pr_url.as_deref(),
                );
                let _ = client.comment(options.number, &reply).await;
            }
            react(if learned.is_some() { "+1" } else { "confused" }).await?;
        }
        "pause" => {
            if kind != "pr" {
                react("confused").await?;
                return Ok(());
            }
            let paused_name = config
                .pointer("/labels/paused/name")
                .and_then(Value::as_str)
                .unwrap_or("centinela: paused");
            let paused_color = config
                .pointer("/labels/paused/color")
                .and_then(Value::as_str)
                .unwrap_or("94a3b8");
            if !options.dry_run {
                client
                    .ensure_label(paused_name, paused_color)
                    .await
                    .map_err(|e| e.to_string())?;
                client
                    .add_labels(options.number, &[paused_name.to_owned()])
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let msg = if command.language == "es" {
                if formality == "tu" {
                    format!(
                        "Revisiones automáticas pausadas en esta pull request (`{paused_name}`). Comenta `/centinela resume` cuando quieras reanudarlas."
                    )
                } else {
                    format!(
                        "Revisiones automáticas pausadas en esta pull request (`{paused_name}`). Comente `/centinela resume` cuando desee reanudarlas."
                    )
                }
            } else {
                format!(
                    "Automatic reviews paused on this pull request (`{paused_name}`). Comment `/centinela resume` when ready to resume."
                )
            };
            if options.dry_run {
                log(msg);
            } else {
                client
                    .comment(options.number, &msg)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            react("+1").await?;
        }
        "resume" => {
            if kind != "pr" {
                react("confused").await?;
                return Ok(());
            }
            let paused_name = config
                .pointer("/labels/paused/name")
                .and_then(Value::as_str)
                .unwrap_or("centinela: paused");
            if !options.dry_run
                && let Err(err) = client.remove_label(options.number, paused_name).await
            {
                log(format!(
                    "could not remove paused label ({paused_name}): {err}"
                ));
                react("confused").await?;
                return Ok(());
            }
            let recheck_opts = RunOptions {
                recheck: true,
                ..options.clone()
            };
            triage_pull_request(&recheck_opts, log).await?;
            react("+1").await?;
        }
        "resolve" => {
            if kind != "pr" {
                react("confused").await?;
                return Ok(());
            }
            let raw_threads = client.review_threads(options.number).await.unwrap_or_default();
            let (own_open, _) =
                partition_open_threads(&raw_threads, options.bot_login.as_deref());
            let targets: Vec<_> = if command.all {
                own_open
            } else {
                own_open
                    .into_iter()
                    .filter(|t| {
                        t.is_outdated || is_awaiting_maintainer(t, options.bot_login.as_deref())
                    })
                    .collect()
            };
            let mut resolved_count = 0usize;
            for t in &targets {
                if options.dry_run
                    || client.resolve_review_thread(&t.id).await.unwrap_or(false)
                {
                    resolved_count += 1;
                }
            }
            let failed_count = targets.len().saturating_sub(resolved_count);
            let msg = if command.language == "es" {
                if targets.is_empty() {
                    "No se encontraron hilos abiertos de Centinela listos para resolver.".to_owned()
                } else if resolved_count == 0 {
                    let check = if formality == "tu" { "verifica" } else { "verifique" };
                    format!(
                        "No se pudo resolver ninguno de los {} hilos de Centinela ({check} los permisos de la app o del token).",
                        targets.len()
                    )
                } else if failed_count > 0 {
                    format!(
                        "Se resolvieron {resolved_count} de {} hilos de Centinela ({failed_count} fallaron).",
                        targets.len()
                    )
                } else if resolved_count == 1 {
                    "Se resolvió 1 hilo de Centinela.".to_owned()
                } else {
                    format!("Se resolvieron {resolved_count} hilos de Centinela.")
                }
            } else if targets.is_empty() {
                "No open Centinela review threads matched for resolution.".to_owned()
            } else if resolved_count == 0 {
                format!(
                    "Could not resolve any of the {} matching Centinela review threads (check token permissions).",
                    targets.len()
                )
            } else if failed_count > 0 {
                format!(
                    "Resolved {resolved_count} of {} Centinela review threads ({failed_count} failed).",
                    targets.len()
                )
            } else {
                format!(
                    "Resolved {resolved_count} Centinela review {}.",
                    if resolved_count == 1 { "thread" } else { "threads" }
                )
            };
            if options.dry_run {
                log(msg);
            } else {
                client
                    .comment(options.number, &msg)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            react(if !targets.is_empty() && resolved_count == 0 {
                "confused"
            } else {
                "+1"
            })
            .await?;
        }
        "draft-pr" | "fix-nits" => {
            log(format!(
                "command /centinela {} is handled by the Tier 2 execution workflow",
                command.name
            ));
            react("+1").await?;
        }
        _ => {
            let recheck_opts = RunOptions {
                recheck: true,
                ..options.clone()
            };
            if kind == "pr" {
                triage_pull_request(&recheck_opts, log).await?;
            } else {
                triage_issue(&recheck_opts, false, log).await?;
            }
            react("+1").await?;
        }
    }
    Ok(())
}

/// Native conversational thread handler matching `src/centinela.mjs:runConversation`.
pub async fn run_conversation(
    options: &RunOptions,
    conversation: &ConversationTarget,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    let client = &options.client;
    let config = &options.config;
    if config
        .pointer("/conversation/enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        log("conversation replies are off".to_owned());
        return Ok(());
    }
    let comment = &conversation.comment;
    if comment.is_null() || comment.pointer("/user/type").and_then(Value::as_str) == Some("Bot") {
        log("ignoring bot comment".to_owned());
        return Ok(());
    }
    let comment_body = comment.get("body").and_then(Value::as_str).unwrap_or("");
    let mut existing_review_comments = Vec::new();
    let mut parent_comment: Option<Value> = None;
    if conversation.is_review_comment {
        let Some(reply_to) = conversation.in_reply_to_id else {
            log("top-level review comment is not a Centinela reply".to_owned());
            return Ok(());
        };
        existing_review_comments = client.review_comments(options.number).await.unwrap_or_default();
        parent_comment = existing_review_comments
            .iter()
            .find(|c| c.get("id").and_then(Value::as_u64) == Some(reply_to))
            .cloned();
        let is_own_parent = parent_comment.as_ref().is_some_and(|p| {
            p.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
                && options
                    .bot_login
                    .as_deref()
                    .is_none_or(|b| p.pointer("/user/login").and_then(Value::as_str) == Some(b))
        });
        if !is_own_parent && !is_centinela_mention(comment_body, options.bot_login.as_deref()) {
            log("review reply is not addressed to Centinela".to_owned());
            return Ok(());
        }
    } else if !is_centinela_mention(comment_body, options.bot_login.as_deref()) {
        log("comment does not mention Centinela".to_owned());
        return Ok(());
    }

    let prov_env = options.provider_env();
    let cfg_provider = config.pointer("/ai/provider").and_then(Value::as_str);
    if !ai_configured(&prov_env, cfg_provider) {
        log("AI provider is not configured for replies".to_owned());
        return Ok(());
    }

    let item = if conversation.is_review_comment {
        client.pull(options.number).await.map_err(|e| e.to_string())?
    } else {
        client.issue(options.number).await.map_err(|e| e.to_string())?
    };

    let login = comment
        .pointer("/user/login")
        .and_then(Value::as_str)
        .unwrap_or("");
    let assoc = comment.get("author_association").and_then(Value::as_str);
    let maintainer = is_verified_maintainer(client, Some(login), assoc, config).await;
    let item_author = item.pointer("/user/login").and_then(Value::as_str).unwrap_or("");
    let is_author = !login.is_empty() && login.eq_ignore_ascii_case(item_author);
    if !maintainer && !is_author {
        log(format!(
            "{} may not invoke Centinela conversations on #{}",
            if login.is_empty() { "user" } else { login },
            options.number
        ));
        return Ok(());
    }

    let max_replies = match config.pointer("/conversation/maxAuthorReplies") {
        None => Some(5usize),
        Some(Value::Null) => None,
        Some(v) => v.as_u64().map(|n| n as usize),
    };
    if !maintainer
        && let Some(cap) = max_replies
    {
        let mut total = count_bot_replies(&existing_review_comments, options.bot_login.as_deref());
        let Ok(issue_comments) = client.comments(options.number).await else {
            log(format!(
                "could not verify prior reply count on #{}; failing closed",
                options.number
            ));
            return Ok(());
        };
        total += count_bot_replies(&issue_comments, options.bot_login.as_deref());
        if !conversation.is_review_comment && item.get("pull_request").is_some_and(|v| !v.is_null())
        {
            let Ok(rev_comments) = client.review_comments(options.number).await else {
                log(format!(
                    "could not verify prior review replies on #{}; failing closed",
                    options.number
                ));
                return Ok(());
            };
            total += count_bot_replies(&rev_comments, options.bot_login.as_deref());
        }
        if total >= cap {
            log(format!("author reply cap ({cap}) reached on #{}", options.number));
            return Ok(());
        }
    }

    let root_comment = if conversation.is_review_comment {
        thread_root_comment(&existing_review_comments, parent_comment.as_ref()).cloned()
    } else {
        None
    };
    let base_ref = default_ref(client, item.pointer("/base/ref").and_then(Value::as_str))
        .await
        .unwrap_or_else(|_| "main".to_owned());
    let rule_paths: Vec<String> = config
        .pointer("/ai/rules")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_default();
    let rules = load_project_rules(client, &base_ref, &rule_paths).await;
    let (packs, tracked) = load_stack(client, &base_ref, config)
        .await
        .unwrap_or_default();
    let learnings = load_learnings(client, &base_ref, config, &packs, &tracked)
        .await
        .learnings;

    let model = ModelClient::from_env(&prov_env, cfg_provider)
        .await
        .map_err(|e| e.to_string())?;
    let ans = answer_thread(
        &model,
        &item,
        comment,
        root_comment.as_ref().or(parent_comment.as_ref()),
        &rules,
        &learnings,
        &conversation.language,
        config,
    )
    .await
    .map_err(|e| e.to_string())?;
    let Some(mut res) = ans.result else {
        log("could not generate thread reply".to_owned());
        return Ok(());
    };

    // Never let a non-maintainer conversationally auto-resolve a maintainer-severity thread.
    let own_root = root_comment.as_ref().is_some_and(|rc| {
        rc.pointer("/user/type").and_then(Value::as_str) == Some("Bot")
            && options
                .bot_login
                .as_deref()
                .is_none_or(|b| rc.pointer("/user/login").and_then(Value::as_str) == Some(b))
            && rc
                .get("body")
                .and_then(Value::as_str)
                .is_some_and(|b| b.contains("<!-- centinela-ai-finding"))
    });
    let root_is_maint = root_comment
        .as_ref()
        .and_then(|rc| rc.get("body"))
        .and_then(Value::as_str)
        .is_some_and(is_maintainer_finding_body);
    let parent_is_maint = parent_comment
        .as_ref()
        .and_then(|pc| pc.get("body"))
        .and_then(Value::as_str)
        .is_some_and(is_maintainer_finding_body);
    let can_resolve = maintainer || (own_root && !root_is_maint && !parent_is_maint);

    if conversation.is_review_comment && !can_resolve && res.outcome == "dismissed" {
        res.outcome = "acknowledged".to_owned();
        res.reply = if conversation.language == "es" {
            "Gracias por el contexto. Como este punto requiere revisión de un mantenedor, dejo el hilo abierto para su confirmación.".to_owned()
        } else {
            "Thanks for the context. Because this finding requires maintainer review, I am leaving the thread open for a maintainer to confirm and resolve.".to_owned()
        };
    }

    let reply_text = render_thread_reply(&res, ans.parent_fp.as_deref());
    if options.dry_run {
        log(reply_text);
        return Ok(());
    }
    if conversation.is_review_comment {
        let target_id = root_comment
            .as_ref()
            .or(parent_comment.as_ref())
            .and_then(|c| c.get("id"))
            .and_then(Value::as_u64)
            .or_else(|| comment.get("id").and_then(Value::as_u64))
            .unwrap_or(0);
        client
            .reply_to_review_comment(options.number, target_id, &reply_text)
            .await
            .map_err(|e| e.to_string())?;
        if can_resolve && res.outcome == "dismissed" {
            let _ = client
                .resolve_review_thread_for_comment(options.number, target_id)
                .await;
        }
    } else {
        client
            .comment(options.number, &reply_text)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Native quiet-period lifecycle reminders and optional polite closing matching `src/centinela.mjs:runLifecycle`.
pub async fn run_lifecycle(
    client: &GitHubClient,
    config: &Value,
    dry_run: bool,
    bot_login: Option<&str>,
    now_ms: i64,
    log: &mut dyn FnMut(String),
) -> Result<Vec<(u64, String)>, String> {
    if !dry_run {
        for key in ["aiReview", "aiTriage", "learn"] {
            if let (Some(name), Some(color)) = (
                config
                    .pointer(&format!("/labels/{key}/name"))
                    .and_then(Value::as_str),
                config
                    .pointer(&format!("/labels/{key}/color"))
                    .and_then(Value::as_str),
            ) {
                client
                    .ensure_label(name, color)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    let remind_days = config
        .pointer("/lifecycle/remindAfterDays")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let close_days = config
        .pointer("/lifecycle/closeAfterDays")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if remind_days == 0 {
        log("lifecycle reminders are off".to_owned());
        return Ok(Vec::new());
    }

    let mut waiting: BTreeMap<u64, Value> = BTreeMap::new();
    for ptr in ["/labels/waitingOnAuthor/name", "/labels/needsInfo/name"] {
        if let Some(label) = config.pointer(ptr).and_then(Value::as_str) {
            for item in client.waiting_on(label).await.map_err(|e| e.to_string())? {
                if let Some(num) = item.get("number").and_then(Value::as_u64) {
                    waiting.insert(num, item);
                }
            }
        }
    }

    let override_label = config
        .get("overrideLabel")
        .and_then(Value::as_str)
        .unwrap_or("centinela: approved");
    let needs_maint = config
        .pointer("/labels/needsMaintainer/name")
        .and_then(Value::as_str)
        .unwrap_or("status: needs-maintainer");
    let mut external_cfg = config.clone();
    if let Some(obj) = external_cfg.as_object_mut() {
        obj.insert("mode".to_owned(), json!("external"));
    }

    let mut actions = Vec::new();
    for (num, item) in &waiting {
        let labels: Vec<String> = item
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if labels.iter().any(|l| l == override_label || l == needs_maint) {
            continue;
        }
        let author = item.pointer("/user/login").and_then(Value::as_str).unwrap_or("");
        let assoc = item.get("author_association").and_then(Value::as_str);
        let draft = item.get("draft").and_then(Value::as_bool) == Some(true);
        if should_skip(author, assoc, &labels, draft, &external_cfg, None).is_some() {
            continue;
        }
        // An unread timeline would hide earlier reminders and post another one.
        let timeline = client.timeline(*num).await.map_err(|e| e.to_string())?;
        let created = item.get("created_at").and_then(Value::as_str).unwrap_or("");
        let activity = last_activity(created, author, &timeline);
        let reminded = reminder_at(&timeline, bot_login);
        let Some(action) = lifecycle_action(now_ms, activity, reminded, remind_days, close_days)
        else {
            continue;
        };
        let ref_ts = if action == "close" {
            reminded.unwrap_or(activity)
        } else {
            activity
        };
        let days = (now_ms - ref_ts) / DAY_MS;
        let title = item.get("title").and_then(Value::as_str).unwrap_or("");
        let body_txt = item.get("body").and_then(Value::as_str).unwrap_or("");
        let lang = resolve_ui_language(title, body_txt, config);
        let formality = config
            .pointer("/language/formality")
            .and_then(Value::as_str)
            .unwrap_or("usted");
        let comment_body = lifecycle_comment(action, lang, author, days, close_days, formality);
        actions.push((*num, action.to_owned()));
        if dry_run {
            log(format!("#{num} {action}\n{comment_body}"));
            continue;
        }
        client
            .comment(*num, &comment_body)
            .await
            .map_err(|e| e.to_string())?;
        if action == "close" {
            let is_pr = item.get("pull_request").is_some_and(|v| !v.is_null());
            client
                .close(*num, is_pr, "not_planned")
                .await
                .map_err(|e| e.to_string())?;
        }
        log(format!("#{num} {action}"));
    }
    log(format!(
        "lifecycle: {} waiting on the author, {} action(s)",
        waiting.len(),
        actions.len()
    ));
    Ok(actions)
}

/// Reviews a few open items Centinela has not seen, such as those opened before it was installed.
async fn run_backfill(options: &RunOptions, log: &mut dyn FnMut(String)) -> Result<(), String> {
    let client = &options.client;
    let mut reviewed = 0;
    let items = client.open_items().await.map_err(|e| e.to_string())?;
    for item in items.iter().take(BACKFILL_SCAN) {
        if reviewed >= BACKFILL_LIMIT {
            break;
        }
        let Some(number) = item.get("number").and_then(Value::as_u64) else {
            continue;
        };
        let author = item.pointer("/user/login").and_then(Value::as_str);
        let assoc = item.get("author_association").and_then(Value::as_str);
        let labels: Vec<String> = item
            .get("labels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
            .map(ToOwned::to_owned)
            .collect();
        let draft = item.get("draft").and_then(Value::as_bool) == Some(true);
        let login = author.unwrap_or("");
        let skip = |maintainer| {
            should_skip(
                login,
                assoc,
                &labels,
                draft,
                &options.config,
                Some(maintainer),
            )
            .is_some()
        };
        // Drafts and automation authors are skipped either way, so they cost no permission lookup.
        if (skip(true) && skip(false))
            || skip(is_verified_maintainer(client, author, assoc, &options.config).await)
        {
            continue;
        }
        let comments = client.comments(number).await.map_err(|e| e.to_string())?;
        if own_comment(&comments, options.bot_login.as_deref()).is_some() {
            continue;
        }
        // A clean issue keeps no marker, so reporting it would repeat on every pass.
        let item_options = RunOptions {
            number,
            action: None,
            report_clean: false,
            ..options.clone()
        };
        let result = if item.get("pull_request").is_some_and(|v| !v.is_null()) {
            triage_pull_request(&item_options, log).await.map(|_| ())
        } else {
            triage_issue(&item_options, false, log).await.map(|_| ())
        };
        if let Err(err) = result {
            log(format!("#{number} backfill failed: {err}"));
        }
        reviewed += 1;
    }
    log(format!(
        "backfill: {reviewed} item(s) reviewed for the first time"
    ));
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LearnOutcome {
    pub plan: Value,
    pub local_pr_url: Option<String>,
    pub shared_pr_url: Option<String>,
}

/// The configured output language, else the language of the request.
fn learn_language(config: &Value, requested: Option<&str>) -> &'static str {
    match config.pointer("/language/output").and_then(Value::as_str) {
        Some("en") => "en",
        Some("es") => "es",
        _ if requested == Some("es") => "es",
        _ => "en",
    }
}

/// Native self-learning pass matching `src/centinela.mjs:runLearn`.
pub async fn run_learn(
    options: &RunOptions,
    open_pr: bool,
    language: Option<&str>,
    now_ms: i64,
    log: &mut dyn FnMut(String),
) -> Result<LearnOutcome, String> {
    let client = &options.client;
    let config = &options.config;
    let ui_language = learn_language(config, language);
    let formality = if config.pointer("/language/formality").and_then(Value::as_str) == Some("tu") {
        "tu"
    } else {
        "usted"
    };

    let repo_info = client
        .repository()
        .await
        .map_err(|e| format!("could not read the repository: {e}"))?;
    let base_branch = repo_info
        .get("default_branch")
        .and_then(Value::as_str)
        .unwrap_or("main");
    // Unknown visibility counts as private, so nothing is shared by mistake.
    let is_private = repo_info.get("private").and_then(Value::as_bool) != Some(false);
    let local_path = local_learnings_path(config);

    let (local_text, (packs, tracked)) = tokio::join!(
        client.file_at(local_path, base_branch),
        async { load_stack(client, base_branch, config).await.unwrap_or_default() },
    );
    let current_local = learnings_to_update(local_path, local_text)?;
    let since = current_local.get("lastHarvestAt").and_then(Value::as_str);

    let signals = harvest_signals(
        client,
        config,
        &options.repo,
        options.bot_login.as_deref(),
        base_branch,
        since,
        now_ms,
    )
    .await
    .map_err(|e| format!("could not read review comments: {e}"))?;

    let share_scope = config
        .pointer("/learnings/shareScope")
        .and_then(Value::as_str)
        .unwrap_or("public-only");
    let may_share = can_share(share_scope, is_private, true);
    let shared_ref = config
        .pointer("/learnings/shared")
        .and_then(Value::as_str)
        .and_then(parse_remote_ref);
    if shared_ref.is_some()
        && may_share
        && let Some(patterns) = config.pointer("/learnings/privatePatterns").and_then(Value::as_array)
    {
        for index in unreadable_private_patterns(patterns) {
            log(format!(
                "learn: learnings.privatePatterns[{index}] does not compile, so no rule is shared"
            ));
        }
    }
    let active_stacks = learning_stacks_for(&packs, &tracked);
    let mut current_shared = Map::new();
    let mut hub_checked = false;
    if let Some(ref sr) = shared_ref {
        let keys = shared_learning_keys(&active_stacks);
        // A run that cannot share reads the hub only to know its rules, so a failure is a warning.
        let mut warnings = (!may_share).then(Vec::new);
        load_shared_to_update(
            client,
            sr,
            keys,
            &mut current_shared,
            &mut hub_checked,
            warnings.as_mut(),
        )
        .await?;
        for reason in warnings.into_iter().flatten() {
            log(format!("learn: warning: {reason}"));
        }
    }

    let mut distilled: Option<Value> = None;
    let mut regression_candidates: Option<Value> = None;
    let comment_count = signals
        .get("maintainerComments")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let regressions = signals
        .get("regressions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_ai_signals = comment_count > 0 || !regressions.is_empty();
    let prov_env = options.provider_env();
    let cfg_provider = config.pointer("/ai/provider").and_then(Value::as_str);

    if has_ai_signals && ai_configured(&prov_env, cfg_provider) {
        let mut existing_learnings = current_local
            .get("learnings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        existing_learnings.extend(effective_hub_rules(&current_shared, &active_stacks));
        if may_share {
            let seen: HashSet<String> = existing_learnings
                .iter()
                .filter_map(|l| l.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect();
            for rule in retired_hub_rules(&current_shared, &active_stacks) {
                if rule
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !seen.contains(id))
                {
                    existing_learnings.push(rule);
                }
            }
        }
        match ModelClient::from_env(&prov_env, cfg_provider).await {
            Ok(active_model) => {
                if comment_count > 0 {
                    match distill_signals_with_ai(
                        &active_model,
                        &signals,
                        &existing_learnings,
                        &active_stacks,
                        config,
                    )
                    .await
                    {
                        Ok(res) => {
                            if res.usage.input_tokens > 0 {
                                log(format!(
                                    "learn distiller usage: {} input, {} output tokens",
                                    res.usage.input_tokens, res.usage.output_tokens
                                ));
                            }
                            if let Some(reason) = res.error {
                                log(format!(
                                    "AI distillation failed, falling back to heuristic routing: {reason}"
                                ));
                            }
                            distilled = res.candidates;
                        }
                        Err(err) => {
                            log(format!(
                                "AI distillation failed, falling back to heuristic routing: {err}"
                            ));
                        }
                    }
                }
                if !regressions.is_empty() {
                    let existing_ast = config
                        .pointer("/rules/astGrep")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let existing_pi = config
                        .pointer("/ai/pathInstructions")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    match distill_regressions_with_ai(
                        &active_model,
                        &regressions,
                        &existing_learnings,
                        &existing_ast,
                        &existing_pi,
                        &active_stacks,
                        config,
                    )
                    .await
                    {
                        Ok(res) => {
                            if res.usage.input_tokens > 0 {
                                log(format!(
                                    "regression distiller usage: {} input, {} output tokens",
                                    res.usage.input_tokens, res.usage.output_tokens
                                ));
                            }
                            if let Some(reason) = res.error {
                                log(format!(
                                    "regression distillation failed, keeping deterministic summary: {reason}"
                                ));
                            }
                            regression_candidates = res.candidates;
                        }
                        Err(err) => {
                            log(format!(
                                "regression distillation failed, keeping deterministic summary: {err}"
                            ));
                        }
                    }
                }
            }
            Err(err) => {
                log(format!(
                    "AI distillation failed, falling back to heuristic routing: {err}"
                ));
            }
        }
    }

    let mut plan_input = json!({
        "currentLocal": current_local,
        "currentShared": current_shared,
        "signals": signals,
        "candidates": distilled,
        "regressionCandidates": regression_candidates,
        "stacks": active_stacks,
        "repo": options.repo,
        "isPrivate": is_private,
        "config": config,
    });
    let mut plan = plan_learning_updates(&plan_input);
    // A rule can belong to a stack this repository does not use, whose file was not loaded.
    if let Some(ref sr) = shared_ref {
        let unread: Vec<String> = plan["sharedUpdates"]
            .as_object()
            .into_iter()
            .flat_map(Map::keys)
            .filter(|key| !current_shared.contains_key(*key))
            .cloned()
            .collect();
        if !unread.is_empty() {
            load_shared_to_update(client, sr, unread, &mut current_shared, &mut hub_checked, None)
                .await?;
            plan_input["currentShared"] = Value::Object(current_shared);
            plan = plan_learning_updates(&plan_input);
        }
    }
    let body = render_learning_pr_body(&plan, &options.repo, ui_language, formality);
    if let Some(dropped) = plan.get("droppedPatterns").and_then(Value::as_array) {
        for item in dropped {
            let id = serde_json::to_string(item.get("id").unwrap_or(&Value::Null))
                .unwrap_or_default();
            let reason = serde_json::to_string(item.get("reason").unwrap_or(&Value::Null))
                .unwrap_or_default();
            log(format!("learn: pattern of {id} not used: {reason}"));
        }
    }
    if let Some(skipped) = plan.get("skippedKnown").and_then(Value::as_u64) {
        log(format!("learn: skipped {skipped} rule(s) the hub already holds"));
    }
    let arr_len = |k: &str| plan.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let scanned_prs = signals
        .get("scannedPrs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let added_local_len = arr_len("addedLocal");
    let added_shared_len = arr_len("addedShared");
    let retirements_len = arr_len("retirements");
    let promotions_len = arr_len("promotions");
    let regressions_len = arr_len("regressions");
    let ast_len = arr_len("astGrepProposals");
    let path_len = arr_len("pathInstructionProposals");
    log(format!(
        "learn: scanned {scanned_prs} PRs, {regressions_len} regression(s) · +{added_local_len} local, +{added_shared_len} shared, -{retirements_len} retired, {promotions_len} promotable, {ast_len} ast-grep, {path_len} path-instruction"
    ));

    if options.dry_run || !open_pr {
        if added_local_len
            + added_shared_len
            + retirements_len
            + regressions_len
            + ast_len
            + path_len
            > 0
        {
            log(body.clone());
        }
        return Ok(LearnOutcome {
            plan,
            local_pr_url: None,
            shared_pr_url: None,
        });
    }

    let mut local_pr_url: Option<String> = None;
    let mut shared_pr_url: Option<String> = None;
    let branch = "chore/centinela-learnings";
    if added_local_len > 0 || retirements_len > 0 {
        client
            .ensure_branch(Some(&options.repo), branch, base_branch)
            .await
            .map_err(|e| e.to_string())?;
        let next_local_json = serde_json::to_string_pretty(&plan["nextLocal"])
            .map_err(|e| e.to_string())?;
        client
            .upsert_repo_file(
                Some(&options.repo),
                local_path,
                &format!("{next_local_json}\n"),
                branch,
                "chore(centinela): update local learned rules",
            )
            .await
            .map_err(|e| e.to_string())?;
        let pr = client
            .open_or_update_pull(
                Some(&options.repo),
                branch,
                base_branch,
                "chore(centinela): update learned rules",
                &body,
            )
            .await
            .map_err(|e| e.to_string())?;
        local_pr_url = pr
            .get("html_url")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }

    if let Some(ref sr) = shared_ref
        && let Some(shared_updates) = plan.get("sharedUpdates").and_then(Value::as_object)
        && !shared_updates.is_empty()
    {
        let source_label = shared_source_label(&options.repo, is_private);
        let shared_branch = format!("chore/centinela-learnings-{source_label}");
        let dir = shared_learnings_dir(sr);
        client
            .ensure_branch(Some(&sr.repo), &shared_branch, &sr.r#ref)
            .await
            .map_err(|e| e.to_string())?;
        for (key, doc) in shared_updates {
            let doc_json = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?;
            client
                .upsert_repo_file(
                    Some(&sr.repo),
                    &format!("{dir}/{key}"),
                    &format!("{doc_json}\n"),
                    &shared_branch,
                    &format!("chore(centinela): update {key} from {source_label}"),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        let shared_body = render_learning_pr_body(
            &json!({
                "addedLocal": [],
                "addedShared": plan.get("addedShared").cloned().unwrap_or_else(|| json!([])),
                "retirements": [],
                "promotions": [],
                "regressions": [],
                "astGrepProposals": [],
                "pathInstructionProposals": [],
                "postMergeFixes": [],
            }),
            if is_private {
                "private repository"
            } else {
                &options.repo
            },
            ui_language,
            formality,
        );
        let shared_pr = client
            .open_or_update_pull(
                Some(&sr.repo),
                &shared_branch,
                &sr.r#ref,
                &format!("chore(centinela): fleet learnings from {source_label}"),
                &shared_body,
            )
            .await
            .map_err(|e| e.to_string())?;
        shared_pr_url = shared_pr
            .get("html_url")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }

    if local_pr_url.is_none() && (regressions_len > 0 || ast_len > 0 || path_len > 0) {
        log(body.clone());
    }

    Ok(LearnOutcome {
        plan,
        local_pr_url,
        shared_pr_url,
    })
}

/// CLI entrypoint for `centinela action`.
pub fn run_action(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage:\n  centinela action [--pr <n> | --issue <n> | --lifecycle | --learn] [--review] [--triage]\n                   [--dry-run] [--force] [--config <path>]"
        );
        return ExitCode::SUCCESS;
    }

    let env = unicode_env();
    let target = match parse_target(args, &env) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };
    let repo = env.get("GITHUB_REPOSITORY").cloned().unwrap_or_default();
    let token = env
        .get("GITHUB_TOKEN")
        .or_else(|| env.get("GH_TOKEN"))
        .cloned()
        .unwrap_or_default();
    let api_base = env
        .get("GITHUB_API_URL")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| centinela_github::client::DEFAULT_API_BASE.to_owned());

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("centinela action: failed to start runtime: {err}");
            return ExitCode::from(1);
        }
    };

    let outcome: Result<(), String> = rt.block_on(async {
        let init_client = GitHubClient::with_base_url(&token, &repo, "centinela", &api_base)
            .map_err(|e| e.to_string())?;
        let config = load_config(
            &init_client,
            target.config_file.as_deref(),
            target.git_ref.as_deref(),
            &mut |w| println!("{w}"),
        )
        .await?;

        let prov_env = ProviderEnv::from_map(&env);
        let cfg_provider = config.pointer("/ai/provider").and_then(Value::as_str);
        if let Some(message) = retired_provider_setting(&prov_env, cfg_provider) {
            println!("{}", retired_provider_warning(&message, &config));
        } else if let Some(bad) = invalid_provider_setting(&prov_env)
            && config
                .pointer("/ai/provider")
                .and_then(Value::as_str)
                .unwrap_or("auto")
                == "auto"
        {
            println!(
                "centinela: CENTINELA_AI_PROVIDER=\"{bad}\" is not one of {}; AI stays off until it is fixed",
                AI_PROVIDERS.join(", ")
            );
        }

        let status_ctx = config
            .get("statusContext")
            .and_then(Value::as_str)
            .unwrap_or("centinela");
        let client = GitHubClient::with_base_url(&token, &repo, status_ctx, api_base)
            .map_err(|e| e.to_string())?;
        if target.kind != "lifecycle" && !relevant_event(&target, &config) {
            println!(
                "label {} does not affect the review",
                target.event_label.as_deref().unwrap_or("")
            );
            return Ok(());
        }

        let bot_login = env
            .get("CENTINELA_BOT_LOGIN")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                (env.get("GITHUB_ACTIONS").map(String::as_str) == Some("true"))
                    .then(|| "github-actions[bot]".to_owned())
            });
        let version = rule_sources::version(&config)?;
        let oidc = OidcEnv::from_pairs(
            env.get("ACTIONS_ID_TOKEN_REQUEST_URL").map(String::as_str),
            env.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN").map(String::as_str),
        );
        let cloud_url = env.get("CENTINELA_CLOUD_URL").map(String::as_str);
        let cloud = CloudReporter::from_env(cloud_url, oidc).map(Arc::new);
        let options = RunOptions {
            client,
            config: config.clone(),
            version,
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            bot_login: bot_login.clone(),
            number: target.number.unwrap_or(0),
            dry_run: target.dry_run,
            force: target.force,
            recheck: false,
            action: target.action.clone(),
            event_head_sha: target.event_head_sha.clone(),
            event_label: target.event_label.clone(),
            git_ref: target.git_ref.clone(),
            repo,
            default_branch: config_on_default_branch(
                target.git_ref.as_deref(),
                target.config_file.as_deref(),
                &env,
            ),
            env,
            report_clean: true,
            author_is_maintainer: None,
            cloud,
        };
        let mut log = |msg: String| {
            println!("{msg}");
            if options.dry_run {
                append_step_summary(&options.env, &format!("{msg}\n\n"));
            }
        };

        if target.kind == "lifecycle" {
            let now_ms = now_epoch_ms();
            run_lifecycle(
                &options.client,
                &options.config,
                options.dry_run,
                options.bot_login.as_deref(),
                now_ms,
                &mut log,
            )
            .await?;
            run_backfill(&options, &mut log).await?;
            if should_run_weekly_learning(&options.config, now_ms)
                && let Err(err) =
                    run_learn(&options, !options.dry_run, None, now_ms, &mut log).await
            {
                log(format!("weekly learning pass failed: {err}"));
            }
            return Ok(());
        }
        if target.kind == "learn" {
            run_learn(&options, !options.dry_run, None, now_epoch_ms(), &mut log).await?;
            return Ok(());
        }
        if let Some(cmd) = target.command {
            run_command(&cmd, &options, &target.kind, &mut log).await?;
            return Ok(());
        }
        if let Some(conv) = target.conversation {
            run_conversation(&options, &conv, &mut log).await?;
            return Ok(());
        }
        for (kind, key) in [
            ("pr", "aiReview"),
            ("issue", "aiTriage"),
            ("pr", "learn"),
            ("issue", "learn"),
        ] {
            if target.kind != kind || !is_labeled(&target, &config, key) {
                continue;
            }
            let label = target.event_label.as_deref().unwrap_or("");
            let result: Result<(), String> = match (kind, key) {
                ("pr", "aiReview") => run_ai_review(&options, true, false, "deep", false, &mut log)
                    .await
                    .map(|_| ()),
                ("issue", "aiTriage") => triage_issue(&options, true, &mut log).await.map(|_| ()),
                (_, "learn") => {
                    run_learn(&options, !options.dry_run, None, now_epoch_ms(), &mut log)
                        .await
                        .map(|_| ())
                }
                _ => Ok(()),
            };
            if let Err(err) = result {
                log(format!("labeled action ({label}) failed: {err}"));
            }
            if !options.dry_run {
                options
                    .client
                    .remove_label(options.number, label)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        if target.kind == "pr" {
            triage_pull_request(&options, &mut log).await?;
        } else {
            triage_issue(&options, false, &mut log).await?;
        }
        Ok(())
    });

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn new_dependencies_carry_the_registry_license_and_age() {
        let srv = MockServer::start().await;
        for (sha, manifest) in [
            ("base1", json!({ "dependencies": {} })),
            (
                "head1",
                json!({ "dependencies": { "@acme/kit": "^1.2.3" } }),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/repos/o/r/contents/package.json"))
                .and(query_param("ref", sha))
                .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
                .mount(&srv)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/npm/%40acme%2Fkit"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "versions": { "1.2.3": { "license": "GPL-3.0" } },
                "time": { "1.2.3": "2026-12-20T00:00:00Z" }
            })))
            .mount(&srv)
            .await;
        let client = GitHubClient::with_base_url("t", "o/r", "centinela", srv.uri()).unwrap();
        let files = [PrFile {
            filename: "package.json".to_owned(),
            ..Default::default()
        }];
        let now = centinela_core::time_util::parse_iso8601_ms("2026-12-22T12:00:00Z").unwrap();
        let registry = format!("{}/npm", srv.uri());
        let found = dependency_changes(&client, &registry, &files, "base1", "head1", now)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].license.as_deref(), Some("GPL-3.0"));
        assert_eq!(found[0].age_days, Some(2));
        // The token must never leave for the registry.
        let seen = srv.received_requests().await.unwrap();
        let lookup = seen
            .iter()
            .find(|r| r.url.path().starts_with("/npm"))
            .unwrap();
        assert!(!lookup.headers.contains_key("authorization"));
    }

    #[test]
    fn weekly_learning_runs_only_on_mondays_utc_when_enabled() {
        let weekly = json!({ "learnings": { "weeklyPr": true } });
        let monday = 1_798_416_000_000; // 2026-12-28 (Monday UTC)
        assert!(should_run_weekly_learning(&weekly, monday));
        assert!(!should_run_weekly_learning(&weekly, monday + DAY_MS));
        assert!(!should_run_weekly_learning(&json!({}), monday));
    }
}
