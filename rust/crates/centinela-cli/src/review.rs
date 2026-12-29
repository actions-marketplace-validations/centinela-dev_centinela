//! Native local pre-PR deterministic and AI-assisted review CLI matching `src/cli-review.mjs`.

use crate::args::parse_args;
use crate::external_tools::{find_ast_grep_findings, find_typos};
use crate::git;
use crate::process::capture;
use centinela_ai::budget::{CHARS_PER_TOKEN, MAX_RULES_CHARS};
use centinela_ai::providers::{
    ModelClient, ProviderEnv, ai_configured, retired_provider_setting,
};
use centinela_ai::review::{
    BuildPromptInput, PrContext, RuleDoc, ask_claude, build_prompt, import_specifiers,
    is_code_file, resolve_import, reviewable_files, valid_findings, verify_findings,
};
use centinela_core::checks::{
    DependencyInfo, PrFile, PrTotals, check_dependencies, check_language, check_patterns_with_warn,
    check_sensitive, check_size,
};
use centinela_core::config::{parse_config_with_warn, resolve_config_with_warn};
use centinela_core::core::{Finding, slice_utf16, utf16_len};
use centinela_core::diff::{DiffFile, parse_unified_diff, untracked_entry};
use centinela_core::enrich::{changed_dependencies, locale_gaps_with_reader, pinned_version};
use centinela_core::packs::{apply_stack, detect_packs, manifest_paths};
use centinela_core::render::resolve_ui_language;
use centinela_core::walkthrough::{
    AgentPromptFinding, EffortEstimate, Walkthrough, build_agent_prompt, build_walkthrough,
    estimate_effort,
};
use centinela_core::workflows::{ChangedFileRef, WorkflowFile, check_workflows, is_workflow_or_action};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const REVIEW_USAGE: &str = "Usage:\n  centinela review [--dir .] [--staged | --base <ref>] [--format text|json|prompt]\n                   [--ai] [--config <path>] [--no-fail]";

const MAX_LOCAL_FILE_BYTES: u64 = 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedFinding {
    pub id: String,
    pub category: String,
    pub severity: String,
    pub file: Option<String>,
    pub line: Option<usize>,
    pub title: String,
    pub detail: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReviewResult {
    pub mode: String,
    pub files: Vec<String>,
    pub effort: EffortEstimate,
    pub walkthrough: Option<Walkthrough>,
    pub findings: Vec<NormalizedFinding>,
    pub ai_findings: Vec<Value>,
}

fn is_safe_ref(r: &str) -> bool {
    let t = r.trim();
    !t.is_empty() && !t.starts_with('-') && !r.contains(['\0', '\r', '\n'])
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = capture(&mut git::command(dir, args, None)?, GIT_TIMEOUT)
        .map_err(|e| format!("git failed: {e}"))?;
    if out.status.is_none() {
        return Err(format!("git {} timed out", args.join(" ")));
    }
    if !out.success() {
        return Err(out.stderr.trim().to_owned());
    }
    Ok(out.stdout)
}

fn safe_git_show(dir: &Path, spec: &str) -> Option<String> {
    run_git(dir, &["show", spec]).ok()
}

/// Root of the git repository that contains `dir`, or `None` outside one.
fn git_root(dir: &Path) -> Result<Option<PathBuf>, String> {
    match run_git(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(out) if !out.trim().is_empty() => {
            let p = PathBuf::from(out.trim());
            Ok(Some(fs::canonicalize(&p).unwrap_or(p)))
        }
        // Not a repository, unless git hung: then every later call would hang as well.
        Err(err) if err.ends_with("timed out") => Err(err),
        _ => Ok(None),
    }
}

pub struct GitLocalSource {
    pub root: PathBuf,
    pub mode: String,
    pub staged: bool,
    pub base: Option<String>,
    has_head: bool,
    base_commit: Option<String>,
}

impl GitLocalSource {
    pub fn open(dir: &Path, staged: bool, base: Option<&str>) -> Result<Self, String> {
        let start_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if let Some(b) = base
            && !is_safe_ref(b)
        {
            return Err(format!(r#"centinela review: invalid --base ref "{b}""#));
        }
        // Checked here too, so a refusal is reported instead of reading as "not a repository".
        if let Some(error) = git::refusal(&start_dir, std::env::var_os("GIT_DIR").is_some()) {
            return Err(error);
        }
        let root = git_root(&start_dir)?.unwrap_or(start_dir);
        let has_head = run_git(&root, &["rev-parse", "--verify", "HEAD"]).is_ok();
        let base_commit = match base {
            Some(b) if has_head => match run_git(&root, &["merge-base", b, "HEAD"]) {
                Ok(mb) if !mb.trim().is_empty() => Some(mb.trim().to_owned()),
                _ => Some(b.to_owned()),
            },
            Some(b) => Some(b.to_owned()),
            None => None,
        };
        let mode = if staged {
            "staged"
        } else if base.is_some() {
            "base"
        } else {
            "worktree"
        }
        .to_owned();
        Ok(Self {
            root,
            mode,
            staged,
            base: base.map(str::to_owned),
            has_head,
            base_commit,
        })
    }

    pub fn tree(&self) -> Vec<String> {
        match run_git(&self.root, &["-c", "core.quotepath=false", "ls-files", "-z"]) {
            Ok(raw) => raw
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn read_worktree_file(&self, file_path: &str) -> Option<String> {
        if file_path.is_empty() || file_path.contains('\0') || Path::new(file_path).is_absolute() {
            return None;
        }
        let target = self.root.join(file_path);
        let meta = fs::symlink_metadata(&target).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_LOCAL_FILE_BYTES {
            return None;
        }
        // Verify canonical path so symlinked parent directories cannot escape repository root.
        let canon = fs::canonicalize(&target).ok()?;
        if !canon.starts_with(&self.root) {
            return None;
        }
        // Decode lossily: a Latin-1 file is still text the checks must see, not a binary.
        let bytes = fs::read(&canon).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn untracked_files(&self) -> Vec<String> {
        match run_git(
            &self.root,
            &[
                "-c",
                "core.quotepath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
            ],
        ) {
            Ok(raw) => raw
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn pull_files(&self) -> Result<Vec<DiffFile>, String> {
        let mut args = vec![
            "-c",
            "core.quotepath=false",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--unified=3",
            "--no-color",
        ];
        let range: String;
        if self.staged {
            args.push("--cached");
        } else if let Some(ref b) = self.base {
            range = format!("{b}...HEAD");
            args.push(&range);
        } else if self.has_head {
            args.push("HEAD");
        } else {
            args.push("--cached");
        }
        // Without `--` a file named like the revision makes git refuse the argument as ambiguous.
        args.push("--");
        let diff_out = run_git(&self.root, &args)?;
        let mut files = parse_unified_diff(&diff_out);
        if self.staged || self.base.is_some() {
            return Ok(files);
        }
        let known: HashSet<String> = files.iter().map(|f| f.filename.clone()).collect();
        for filename in self.untracked_files() {
            if known.contains(&filename) {
                continue;
            }
            let content = self.read_worktree_file(&filename);
            files.push(untracked_entry(&filename, content.as_deref()));
        }
        Ok(files)
    }

    pub fn file_at(&self, file_path: &str, ref_kind: &str) -> Option<String> {
        let clean = file_path.trim_start_matches('/');
        if clean.is_empty()
            || clean.contains('\0')
            || clean.split(['/', '\\']).any(|s| s == ".." || s == ".")
        {
            return None;
        }
        if ref_kind == "base" {
            if let Some(ref bc) = self.base_commit {
                return safe_git_show(&self.root, &format!("{bc}:{clean}"));
            }
            return if self.has_head {
                safe_git_show(&self.root, &format!("HEAD:{clean}"))
            } else {
                None
            };
        }
        if self.staged {
            return safe_git_show(&self.root, &format!(":{clean}"));
        }
        if self.base.is_some() {
            return safe_git_show(&self.root, &format!("HEAD:{clean}"));
        }
        self.read_worktree_file(clean)
    }
}

/// Where a review or diagnosis takes its config from.
pub enum ConfigInput<'a> {
    /// A file the caller named, or the repository's own when `None`.
    Path(Option<&'a str>),
    /// A file already read and checked; it is not opened again.
    Read { path: PathBuf, text: String },
    /// The caller found no config file; nothing is opened.
    Absent,
    /// The caller would not read the config file, for this reason.
    Refused(String),
}

fn load_local_config(
    root: &Path,
    config: &ConfigInput,
    warn: &mut dyn FnMut(String),
) -> Result<Value, String> {
    let config_file = match config {
        ConfigInput::Path(path) => *path,
        ConfigInput::Read { text, .. } => return parse_config_with_warn(text, warn),
        ConfigInput::Absent => return resolve_config_with_warn(&json!({}), warn),
        ConfigInput::Refused(error) => return Err(error.clone()),
    };
    let target = match config_file {
        Some(cf) => PathBuf::from(cf),
        None => root.join(".github/centinela.json"),
    };
    if let Some(cf) = config_file
        && !target.exists()
    {
        return Err(format!("centinela review: config file not found: {cf}"));
    }
    if !target.exists() {
        return resolve_config_with_warn(&json!({}), warn);
    }
    // A link to a device or pipe would read forever, or swallow the MCP client's next request.
    if !target.is_file() {
        return Err(format!(
            "centinela review: not a config file: {}",
            target.display()
        ));
    }
    let text = fs::read_to_string(&target).map_err(|e| format!("centinela review: {e}"))?;
    parse_config_with_warn(&text, warn)
}

fn normalize_finding(f: &Finding) -> NormalizedFinding {
    let detail = if let Some(custom) = f.params.get("message") {
        if let Some(s) = custom.as_str() {
            s.to_owned()
        } else if let Some(obj) = custom.as_object() {
            obj.get("en")
                .or_else(|| obj.values().next())
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        } else {
            String::new()
        }
    } else if f.id == "ast-grep-unchecked" {
        "Structural rules (ast-grep) could not check this: it is too large, past the 40-file limit, missing from the diff, or ast-grep failed. A maintainer should review it by hand.".into()
    } else if f.id == "pattern-line-too-long" {
        let rules = f
            .params
            .get("rules")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.get("id").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let count = f.params.get("count").and_then(Value::as_u64).unwrap_or(0);
        let max_len = f
            .params
            .get("maxLength")
            .and_then(Value::as_u64)
            .unwrap_or(2000);
        format!(
            "Project rules ({rules}) did not run on {count} line(s) longer than {max_len} characters. Check by hand."
        )
    } else if f.id == "typo" {
        let typo = f.params.get("typo").and_then(Value::as_str).unwrap_or("");
        let corrs: Vec<&str> = f
            .params
            .get("corrections")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if corrs.is_empty() {
            format!(r#"Possible typo "{typo}"."#)
        } else {
            format!(r#"Possible typo "{typo}" (suggestions: {})."#, corrs.join(", "))
        }
    } else {
        format!(r#"Deterministic rule "{}" matched."#, f.id)
    };

    NormalizedFinding {
        id: f.id.clone(),
        category: f.id.clone(),
        severity: f.severity.clone(),
        file: f.file.clone(),
        line: f.line,
        title: f.id.clone(),
        detail,
        source: "deterministic".into(),
    }
}

/// Runs deterministic local repository review over staged, base, or worktree changes.
pub fn review_local_repo(
    dir: &Path,
    staged: bool,
    base: Option<&str>,
    config: ConfigInput,
    warn: &mut dyn FnMut(String),
) -> Result<LocalReviewResult, String> {
    review_local_repo_with_ai(dir, staged, base, config, false, warn)
}

/// Runs local repository review with optional native `--ai` review and verification.
pub fn review_local_repo_with_ai(
    dir: &Path,
    staged: bool,
    base: Option<&str>,
    config: ConfigInput,
    ai: bool,
    warn: &mut dyn FnMut(String),
) -> Result<LocalReviewResult, String> {
    let source = GitLocalSource::open(dir, staged, base)?;
    let config = load_local_config(&source.root, &config, warn)?;
    let diff_files = source.pull_files()?;
    if diff_files.is_empty() {
        return Ok(LocalReviewResult {
            mode: source.mode,
            files: Vec::new(),
            effort: estimate_effort(&[], &config),
            walkthrough: None,
            findings: Vec::new(),
            ai_findings: Vec::new(),
        });
    }

    let pr_files: Vec<PrFile> = diff_files.iter().map(DiffFile::to_pr_file).collect();
    let tracked = source.tree();

    // Detect active stack packs from config + tracked paths + manifests.
    let mut packs: Vec<String> = Vec::new();
    let mut seen_packs: HashSet<String> = HashSet::new();
    let is_auto = config.get("stack").and_then(Value::as_str) == Some("auto");
    if is_auto {
        let manifests: Vec<Value> = manifest_paths(&tracked, 12)
            .into_iter()
            .filter_map(|m| {
                let text = source.file_at(&m, "base")?;
                serde_json::from_str(&text).ok()
            })
            .collect();
        for p in detect_packs(&tracked, &manifests) {
            if seen_packs.insert(p.clone()) {
                packs.push(p);
            }
        }
    } else if let Some(arr) = config.get("stack").and_then(Value::as_array) {
        for item in arr {
            if let Some(p) = item.as_str()
                && seen_packs.insert(p.to_owned())
            {
                packs.push(p.to_owned());
            }
        }
    }
    if config.pointer("/rules/electron").and_then(Value::as_bool) == Some(true)
        && seen_packs.insert("electron".into())
    {
        packs.push("electron".into());
    }

    let applied = apply_stack(&config, &packs, &tracked);
    let effective = applied.config;
    let rules = applied.rules;

    let mut workflows = Vec::new();
    for f in &pr_files {
        if is_workflow_or_action(&f.filename) && f.status.as_deref() != Some("removed") {
            let content = if workflows.len() < 30 {
                source.file_at(&f.filename, "head")
            } else {
                None
            };
            workflows.push(WorkflowFile {
                file: f.filename.clone(),
                content,
            });
        }
    }

    let gaps = locale_gaps_with_reader(
        &pr_files,
        effective.pointer("/language/localeParity"),
        10,
        |p| source.file_at(p, "head"),
    );

    // Local dependency changes (no npm registry HTTP calls in deterministic offline review).
    let mut dependencies = Vec::new();
    let mut unverified = 0usize;
    for f in &pr_files {
        if (f.filename == "package.json" || f.filename.ends_with("/package.json"))
            && f.status.as_deref() != Some("removed")
        {
            let base_doc: Option<Value> = source
                .file_at(&f.filename, "base")
                .and_then(|s| serde_json::from_str(&s).ok());
            let head_doc: Option<Value> = source
                .file_at(&f.filename, "head")
                .and_then(|s| serde_json::from_str(&s).ok());
            for ch in changed_dependencies(base_doc.as_ref(), head_doc.as_ref()) {
                if dependencies.len() >= 10 {
                    break;
                }
                let pinned = pinned_version(&ch.spec);
                unverified += usize::from(pinned.is_some());
                let ver = pinned.unwrap_or(ch.spec);
                dependencies.push(DependencyInfo {
                    name: ch.name,
                    version: ver,
                    license: None,
                    age_days: None,
                });
            }
        }
    }

    if unverified > 0 {
        warn(format!(
            "centinela review: license and release age were not checked for {unverified} changed dependencies (deps.blockedLicenses, deps.minAgeDays); run with CENTINELA_ENGINE=node to check them"
        ));
    }

    let typos = if effective
        .pointer("/language/typos")
        .and_then(Value::as_bool)
        != Some(false)
    {
        let exclude: Vec<String> = effective
            .pointer("/language/typosExclude")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let ignore_words: Vec<String> = effective
            .pointer("/language/typosIgnoreWords")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let spanish_enabled = effective
            .pointer("/language/spanishRegister")
            .is_some_and(Value::is_object);
        find_typos(&pr_files, &exclude, &ignore_words, spanish_enabled, None)?.unwrap_or_default()
    } else {
        Vec::new()
    };

    let ast_rules: Vec<Value> = effective
        .pointer("/rules/astGrep")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ast_findings = if !ast_rules.is_empty() {
        find_ast_grep_findings(&pr_files, &ast_rules, None, |p| source.file_at(p, "head"))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let totals = PrTotals {
        files: Some(pr_files.len()),
        commits: Some(1),
    };
    let empty_glossary = BTreeMap::new();

    let mut raw = Vec::new();
    raw.extend(check_size(&pr_files, &effective));
    raw.extend(check_language(
        &pr_files,
        &effective,
        &gaps,
        &empty_glossary,
        &typos,
    ));
    raw.extend(check_sensitive(&pr_files, &[], Some(&totals), &effective));
    raw.extend(check_patterns_with_warn(&pr_files, &effective, &rules, warn));
    if effective
        .pointer("/rules/workflows")
        .and_then(Value::as_bool)
        != Some(false)
    {
        let file_refs: Vec<ChangedFileRef> = pr_files
            .iter()
            .map(|f| ChangedFileRef {
                filename: f.filename.clone(),
                status: f.status.clone(),
                patch: f.patch.clone(),
            })
            .collect();
        raw.extend(check_workflows(&file_refs, &workflows, Some("")));
    }
    raw.extend(check_dependencies(&dependencies, &effective));
    raw.extend(ast_findings);

    let mut findings: Vec<NormalizedFinding> = raw.iter().map(normalize_finding).collect();
    let mut ai_findings: Vec<Value> = Vec::new();
    let lang = resolve_ui_language("", "", &effective);

    if ai {
        let env = ProviderEnv::from_process_env();
        let cfg_provider = effective.pointer("/ai/provider").and_then(Value::as_str);
        if let Some(message) = retired_provider_setting(&env, cfg_provider) {
            return Err(format!("centinela review --ai: {message}"));
        }
        if !ai_configured(&env, cfg_provider) {
            return Err("centinela review --ai: no AI provider credentials configured (set ANTHROPIC_API_KEY, GEMINI_API_KEY, or OPENAI_API_KEY)".to_owned());
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("centinela review --ai: failed to start runtime: {e}"))?;
        let ai_items = rt.block_on(async {
            let model = ModelClient::from_env(&env, cfg_provider)
                .await
                .map_err(|e| format!("centinela review --ai: {e}"))?;

            let mut project_rules: Vec<RuleDoc> = Vec::new();
            let mut rules_left = MAX_RULES_CHARS;
            if let Some(rule_paths) = effective.pointer("/ai/rules").and_then(Value::as_array) {
                for p in rule_paths.iter().filter_map(Value::as_str) {
                    if rules_left == 0 {
                        break;
                    }
                    if let Some(text) = source.file_at(p, "base") {
                        let clipped = slice_utf16(&text, rules_left).to_owned();
                        rules_left = rules_left.saturating_sub(utf16_len(&clipped));
                        project_rules.push(RuleDoc {
                            file: p.to_owned(),
                            text: clipped,
                        });
                    }
                }
            }

            let cfg_max_in = effective
                .pointer("/ai/maxInputTokens")
                .and_then(Value::as_u64)
                .unwrap_or(180_000) as usize;
            let effective_max_tokens = cfg_max_in.min(model.capabilities().max_input_tokens);
            let cfg_max_file = effective
                .pointer("/ai/maxFileTokens")
                .and_then(Value::as_u64)
                .unwrap_or(60_000) as usize;
            let mut content_budget =
                (cfg_max_file.min(effective_max_tokens / 2) as f64 * CHARS_PER_TOKEN) as usize;
            let mut contents = BTreeMap::new();
            for f in reviewable_files(&pr_files, &effective)
                .into_iter()
                .filter(|f| f.status.as_deref() != Some("removed"))
                .take(40)
            {
                if let Some(text) = source.file_at(&f.filename, "head")
                    && utf16_len(&text) <= content_budget.min(120_000)
                {
                    content_budget = content_budget.saturating_sub(utf16_len(&text));
                    contents.insert(f.filename.clone(), text);
                }
            }

            let changed_set: HashSet<String> =
                pr_files.iter().map(|f| f.filename.clone()).collect();
            let mut known: HashSet<String> = tracked.iter().cloned().collect();
            known.extend(changed_set.iter().cloned());
            let mut wanted = Vec::new();
            let mut wanted_seen = HashSet::new();
            for (file, text) in &contents {
                if !is_code_file(file) {
                    continue;
                }
                for spec in import_specifiers(text) {
                    if let Some(target) = resolve_import(file, &spec, &known)
                        && !changed_set.contains(&target)
                        && wanted_seen.insert(target.clone())
                    {
                        wanted.push(target);
                    }
                }
            }
            let max_rel_tokens = effective
                .pointer("/ai/maxRelatedTokens")
                .and_then(Value::as_u64)
                .unwrap_or(20_000) as usize;
            let mut rel_left = (max_rel_tokens as f64 * CHARS_PER_TOKEN) as usize;
            let mut related = BTreeMap::new();
            for file in wanted.into_iter().take(30) {
                if rel_left == 0 || related.len() >= 15 {
                    break;
                }
                if let Some(text) = source.file_at(&file, "head")
                    && utf16_len(&text) <= rel_left.min(30_000)
                {
                    rel_left = rel_left.saturating_sub(utf16_len(&text));
                    related.insert(file, text);
                }
            }

            let pr_ctx = PrContext {
                number: 0,
                title: format!("Local {} review", source.mode),
                body: String::new(),
                base_sha: "base".to_owned(),
                base_ref: "base".to_owned(),
                head_sha: "head".to_owned(),
            };
            let prompt = build_prompt(&BuildPromptInput {
                pr: &pr_ctx,
                files: &pr_files,
                unchanged_files: &[],
                rules: &project_rules,
                path_instructions: &[],
                learnings: &[],
                glossary: &[],
                existing_reviews: &[],
                ci_failures: &[],
                linked_issues: &[],
                explored_context: "",
                contents: &contents,
                related: &related,
                stack: &packs,
                language: lang,
                max_input_tokens: Some(effective_max_tokens),
                config: &effective,
            });
            if prompt.too_large {
                return Err(format!(
                    "centinela review --ai: diff (~{} tokens) exceeds ai.maxInputTokens ({effective_max_tokens})",
                    prompt.tokens
                ));
            }
            let outcome = ask_claude(&model, &prompt, &effective, "fast")
                .await
                .map_err(|e| format!("centinela review --ai: {e}"))?;
            if let Some(err) = outcome.error {
                return Err(format!("centinela review --ai: model returned \"{err}\""));
            }
            let Some(res) = outcome.result else {
                return Ok(Vec::new());
            };
            let mut verified = valid_findings(&res, &prompt.files);
            if !verified.is_empty() {
                let audit = verify_findings(
                    &model,
                    &prompt,
                    &verified,
                    &pr_files,
                    &contents,
                    &[],
                    &project_rules,
                    "",
                    &effective,
                )
                .await;
                match audit {
                    // The review is already paid for: keep it.
                    Err(err) => eprintln!(
                        "centinela review --ai: verifier failed, keeping every finding: {err}"
                    ),
                    Ok(audit) => {
                        if let Some(err) = audit.error {
                            eprintln!(
                                "centinela review --ai: verifier answer was unusable ({err}), keeping every finding"
                            );
                        }
                        verified = audit.findings;
                    }
                }
            }
            Ok(verified)
        })?;

        for item in ai_items {
            let mut val = serde_json::to_value(&item).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("source".to_owned(), Value::String("ai".to_owned()));
            }
            ai_findings.push(val);
            findings.push(NormalizedFinding {
                id: item.category.clone(),
                category: item.category,
                severity: item.severity,
                file: Some(item.file),
                line: (item.line > 0).then_some(item.line as usize),
                title: item.title,
                detail: item.detail,
                source: "ai".to_owned(),
            });
        }
    }

    let effort = estimate_effort(&pr_files, &effective);
    let walkthrough = build_walkthrough(&pr_files, &effective, lang);

    Ok(LocalReviewResult {
        mode: source.mode,
        files: pr_files.into_iter().map(|f| f.filename).collect(),
        effort,
        walkthrough,
        findings,
        ai_findings,
    })
}

pub fn format_review_output(result: &LocalReviewResult, format: &str) -> String {
    if format == "json" {
        return serde_json::to_string_pretty(result).unwrap_or_default();
    }
    if format == "prompt" {
        if result.findings.is_empty() {
            return "No findings.".into();
        }
        let prompt_items: Vec<AgentPromptFinding> = result
            .findings
            .iter()
            .map(|f| AgentPromptFinding {
                file: f.file.clone(),
                start_line: None,
                line: f.line,
                severity: Some(f.severity.clone()),
                category: Some(f.category.clone()),
                id: Some(f.id.clone()),
                title: Some(f.title.clone()),
                detail: Some(f.detail.clone()),
                suggestion: None,
            })
            .collect();
        return build_agent_prompt(&prompt_items, 25);
    }
    if result.files.is_empty() {
        return format!("centinela review ({}): no changed files.", result.mode);
    }
    let mut lines = vec![format!(
        "centinela review ({}) · {} file(s), {} line(s) · effort {}/5",
        result.mode,
        result.files.len(),
        result.effort.lines,
        result.effort.score
    )];
    if result.findings.is_empty() {
        lines.push("OK: no findings.".into());
        return lines.join("\n");
    }
    for sev in ["blocking", "maintainer", "suggestion"] {
        let items: Vec<&NormalizedFinding> = result
            .findings
            .iter()
            .filter(|f| f.severity == sev)
            .collect();
        if items.is_empty() {
            continue;
        }
        lines.push(String::new());
        lines.push(format!("[{sev}] ({})", items.len()));
        for f in items {
            let loc = match (f.file.as_deref(), f.line) {
                (Some(file), Some(line)) => format!("{file}:{line}"),
                (Some(file), None) => file.to_owned(),
                _ => "general".to_owned(),
            };
            let suffix = if !f.detail.is_empty() && f.detail != f.title {
                format!(" — {}", f.detail)
            } else {
                String::new()
            };
            lines.push(format!("- {loc} ({}): {}{suffix}", f.category, f.title));
        }
    }
    lines.join("\n")
}

pub fn run_review(args: &[String]) -> ExitCode {
    let parsed = match parse_args(
        "review",
        args,
        &["dir", "base", "format", "config"],
        &["staged", "ai", "no-fail"],
    ) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };
    let staged = parsed.flag("staged");
    let base = parsed.value("base");

    if parsed.flag("help") {
        println!("{REVIEW_USAGE}");
        return ExitCode::SUCCESS;
    }
    if staged && base.is_some() {
        eprintln!("centinela review: pass either --staged or --base, not both");
        return ExitCode::from(1);
    }
    let fmt = parsed.non_empty("format").unwrap_or("text");
    if !matches!(fmt, "text" | "json" | "prompt") {
        eprintln!(r#"centinela review: invalid --format "{fmt}" (expected text, json, or prompt)"#);
        return ExitCode::from(1);
    }

    // Warnings go to stderr so `--format json` stdout always stays valid JSON.
    let result = match review_local_repo_with_ai(
        Path::new(parsed.non_empty("dir").unwrap_or(".")),
        staged,
        base,
        ConfigInput::Path(parsed.value("config")),
        parsed.flag("ai"),
        &mut |w| eprintln!("{w}"),
    ) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };

    println!("{}", format_review_output(&result, fmt));
    let has_blocking = result.findings.iter().any(|f| f.severity == "blocking");
    if has_blocking && !parsed.flag("no-fail") {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
