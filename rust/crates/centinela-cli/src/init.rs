//! Native `centinela init` onboarding CLI matching `src/cli-init.mjs`.

use crate::doctor::EVENT_POLICY_DOCS;
use centinela_core::config::resolve_config;
use centinela_core::packs::detect_packs;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

pub const SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/centinela-dev/centinela/v1/schema/centinela.schema.json";

const INIT_USAGE: &str = "Usage:\n  centinela init [--dir .] [--mode external|team|all] [--provider auto|anthropic|openai|gemini|github-models|wif|none]\n                 [--formality usted|tu] [--output auto|en|es] [--maintainer <login>]\n                 [--shared <owner/repo@ref>] [--extends <owner/repo/path.json@ref>] [--schedule] [--write]";

pub fn event_policy_warning() -> String {
    format!(
        "Public repositories: GitHub blocks pull_request_target unless an Actions policy allows it (Settings > Actions > Policies). Run `centinela doctor` after pushing the workflow. See {EVENT_POLICY_DOCS}"
    )
}

fn walk_shallow(root: &Path, max_depth: i32, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if max_depth < 0 || !root.exists() {
        return out;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    let mut names: Vec<(String, PathBuf, bool)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name != ".github" {
                return None;
            }
            if matches!(
                name.as_str(),
                "node_modules" | "dist" | "build" | ".git" | "vendor" | "target"
            ) {
                return None;
            }
            let is_dir = entry.file_type().ok()?.is_dir();
            Some((name, entry.path(), is_dir))
        })
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, is_dir) in names {
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if is_dir {
            out.extend(walk_shallow(&path, max_depth - 1, &rel));
        } else {
            out.push(rel);
        }
    }
    out
}

pub fn suggest_custom_rules_from_markdown(markdown: &str) -> Vec<Value> {
    static DRIZZLE_RE: OnceLock<Regex> = OnceLock::new();
    static TENANT_RE: OnceLock<Regex> = OnceLock::new();
    static CONSOLE_RE: OnceLock<Regex> = OnceLock::new();

    if markdown.is_empty() {
        return Vec::new();
    }
    let drizzle = DRIZZLE_RE.get_or_init(|| Regex::new(r"(?i)\.default\(\s*null\s*\)").unwrap());
    let tenant = TENANT_RE.get_or_init(|| Regex::new(r"(?i)\btenantId\b").unwrap());
    let console_log =
        CONSOLE_RE.get_or_init(|| Regex::new(r"(?i)\b(console\.log|no console\.log)\b").unwrap());

    let mut rules = Vec::new();
    if drizzle.is_match(markdown) {
        rules.push(json!({
            "id": "drizzle-null-default",
            "severity": "blocking",
            "paths": ["**/db/**"],
            "pattern": "\\.default\\(null\\)",
            "message": "Avoid `.default(null)` on JSON text columns; omit the default."
        }));
    }
    if tenant.is_match(markdown) {
        rules.push(json!({
            "id": "tenant-scope",
            "severity": "suggestion",
            "paths": ["**/routers/**", "**/application/**"],
            "message": "Confirm every query scopes by `tenantId`."
        }));
    }
    if console_log.is_match(markdown) {
        rules.push(json!({
            "id": "no-console-log",
            "severity": "suggestion",
            "paths": ["src/**", "apps/*/src/**", "packages/*/src/**"],
            "pattern": "\\bconsole\\.log\\s*\\(",
            "message": "Use the structured logger instead of `console.log`."
        }));
    }
    rules
}

fn build_workflow(mode: &str, provider: &str, schedule: bool) -> String {
    let pr_event = if mode == "team" {
        "pull_request"
    } else {
        "pull_request_target"
    };
    let schedule_block = if schedule {
        "  schedule:\n    - cron: '23 9 * * *'\n"
    } else {
        ""
    };
    let policy_comment = if pr_event == "pull_request_target" {
        format!(
            "\n# Public repositories need an Actions policy that allows pull_request_target:\n# {EVENT_POLICY_DOCS}\n"
        )
    } else {
        String::new()
    };
    let trigger_block = format!(
        "name: Centinela\n{policy_comment}\non:\n  {pr_event}:\n    types: [opened, reopened, synchronize, edited, ready_for_review, labeled, unlabeled]\n  issues:\n    types: [opened, reopened, edited, labeled, unlabeled]\n  issue_comment:\n    types: [created]\n  pull_request_review_comment:\n    types: [created]\n  pull_request_review:\n    types: [submitted]\n{schedule_block}  workflow_dispatch:\n\npermissions: {{}}"
    );

    if provider == "github-models" {
        let pr_condition = if mode == "team" {
            "(github.event_name == 'pull_request' &&\n      github.event.pull_request.head.repo.full_name == github.repository)"
        } else {
            "github.event_name == 'pull_request_target'"
        };
        return format!(
            "{trigger_block}\n\njobs:\n  centinela:\n    if: >-\n      github.event_name == 'schedule' ||\n      github.event_name == 'workflow_dispatch' ||\n      (github.event_name == 'issue_comment' &&\n      github.event.comment.user.type != 'Bot' &&\n      (startsWith(github.event.comment.body, '/centinela') ||\n      contains(github.event.comment.body, '@centinela'))) ||\n      (github.event_name == 'pull_request_review_comment' &&\n      github.event.comment.user.type != 'Bot') ||\n      (github.event_name == 'pull_request_review' &&\n      github.event.review.state == 'approved' &&\n      github.event.review.user.type != 'Bot') ||\n      (({pr_condition} ||\n      github.event_name == 'issues') &&\n      ((github.event.action != 'labeled' && github.event.action != 'unlabeled') ||\n      contains(fromJSON('[\"triage\", \"triage: approved\", \"bug\"]'), github.event.label.name) ||\n      (github.event.action == 'labeled' &&\n      contains(fromJSON('[\"centinela: ai-review\", \"centinela: triage\", \"centinela: learn\"]'), github.event.label.name))))\n    concurrency:\n      group: centinela-${{{{ github.event.pull_request.number || github.event.issue.number }}}}\n      cancel-in-progress: \"${{{{ github.event_name != 'issue_comment' && github.event_name != 'pull_request_review_comment' && !contains(fromJSON('[\\\"centinela: ai-review\\\", \\\"centinela: triage\\\", \\\"centinela: learn\\\"]'), github.event.label.name) }}}}\"\n    runs-on: ubuntu-latest\n    timeout-minutes: 12\n    permissions:\n      contents: write\n      issues: write\n      pull-requests: write\n      statuses: write\n      checks: read\n      id-token: write\n      models: read\n    steps:\n      - uses: centinela-dev/centinela@v1\n        with:\n          cloud-url: ${{{{ vars.CENTINELA_CLOUD_URL }}}}\n          ai-provider: github-models\n          github-models-token: ${{{{ secrets.GITHUB_TOKEN }}}}\n"
        );
    }

    format!(
        "{trigger_block}\n\njobs:\n  centinela:\n    permissions:\n      contents: write\n      issues: write\n      pull-requests: write\n      statuses: write\n      checks: read\n      id-token: write\n    uses: centinela-dev/centinela/.github/workflows/reusable-centinela.yml@v1\n    secrets:\n      CENTINELA_APP_PRIVATE_KEY: ${{{{ secrets.CENTINELA_APP_PRIVATE_KEY }}}}\n      ANTHROPIC_API_KEY: ${{{{ secrets.ANTHROPIC_API_KEY }}}}\n      OPENAI_API_KEY: ${{{{ secrets.OPENAI_API_KEY }}}}\n      GEMINI_API_KEY: ${{{{ secrets.GEMINI_API_KEY }}}}\n"
    )
}

pub struct InitOptions {
    pub dir: PathBuf,
    pub mode: String,
    pub provider: String,
    pub formality: Option<String>,
    pub output: Option<String>,
    pub maintainer: Option<String>,
    pub shared: Option<String>,
    pub extends_ref: Option<String>,
    pub schedule: bool,
    pub write: bool,
}

pub struct InitPlan {
    pub packs: Vec<String>,
    pub config: Value,
    pub workflow: String,
}

pub fn scaffold_for_repo(opts: &InitOptions) -> Result<InitPlan, String> {
    if !matches!(opts.mode.as_str(), "external" | "team" | "all") {
        return Err(format!(
            r#"centinela init: invalid --mode "{}" (expected external, team, or all)"#,
            opts.mode
        ));
    }
    if !matches!(
        opts.provider.as_str(),
        "auto" | "anthropic" | "openai" | "gemini" | "github-models" | "wif" | "none"
    ) {
        return Err(format!(
            r#"centinela init: invalid --provider "{}" (expected auto, anthropic, openai, gemini, github-models, wif, or none)"#,
            opts.provider
        ));
    }
    if let Some(ref f) = opts.formality
        && !f.is_empty()
        && !matches!(f.as_str(), "usted" | "tu")
    {
        return Err(format!(
            r#"centinela init: invalid --formality "{f}" (expected usted or tu)"#
        ));
    }
    if let Some(ref o) = opts.output
        && !o.is_empty()
        && !matches!(o.as_str(), "auto" | "en" | "es")
    {
        return Err(format!(
            r#"centinela init: invalid --output "{o}" (expected auto, en, or es)"#
        ));
    }

    let paths = walk_shallow(&opts.dir, 3, "");
    let manifests: Vec<Value> = paths
        .iter()
        .filter(|p| p.as_str() == "package.json" || p.ends_with("/package.json"))
        .take(10)
        .filter_map(|file| {
            let text = fs::read_to_string(opts.dir.join(file)).ok()?;
            serde_json::from_str(&text).ok()
        })
        .collect();
    let packs = detect_packs(&paths, &manifests);

    let rule_files: Vec<String> = ["AGENTS.md", "CLAUDE.md", ".github/triage/REVIEW.md", "CONTRIBUTING.md"]
        .into_iter()
        .filter(|&f| paths.iter().any(|p| p == f))
        .map(str::to_owned)
        .collect();
    let prose = rule_files
        .iter()
        .map(|file| fs::read_to_string(opts.dir.join(file)).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    let suggested_custom = suggest_custom_rules_from_markdown(&prose);
    let security = ["SECURITY.md", "docs/SECURITY.md"]
        .into_iter()
        .find(|&f| paths.iter().any(|p| p == f));

    let mut ai_map = Map::new();
    if opts.provider == "none" {
        ai_map.insert("autoReview".into(), json!("off"));
    } else {
        if opts.provider != "auto" && opts.provider != "wif" {
            ai_map.insert("provider".into(), json!(opts.provider));
        }
        ai_map.insert("autoReview".into(), json!("tiered"));
    }
    if !rule_files.is_empty() {
        ai_map.insert("rules".into(), json!(rule_files));
    }

    let mut lang_map = Map::new();
    if let Some(ref o) = opts.output
        && !o.is_empty()
    {
        lang_map.insert("output".into(), json!(o));
    }
    if let Some(ref f) = opts.formality
        && !f.is_empty()
    {
        lang_map.insert("formality".into(), json!(f));
    }

    let mut rules_map = Map::new();
    rules_map.insert("ui".into(), json!(true));
    rules_map.insert("comments".into(), json!(true));
    if !suggested_custom.is_empty() {
        rules_map.insert("custom".into(), Value::Array(suggested_custom));
    }

    let mut config_map = Map::new();
    config_map.insert("$schema".into(), json!(SCHEMA_URL));
    if let Some(ref ext) = opts.extends_ref
        && !ext.is_empty()
    {
        config_map.insert("extends".into(), json!(ext));
    }
    if opts.mode != "external" {
        config_map.insert("mode".into(), json!(opts.mode));
    }
    if let Some(ref maint) = opts.maintainer
        && !maint.is_empty()
    {
        config_map.insert("maintainers".into(), json!([maint]));
    }
    config_map.insert("stack".into(), json!("auto"));
    if !lang_map.is_empty() {
        config_map.insert("language".into(), Value::Object(lang_map));
    }
    config_map.insert("rules".into(), Value::Object(rules_map));
    config_map.insert("ai".into(), Value::Object(ai_map));
    if let Some(ref sh) = opts.shared
        && !sh.is_empty()
    {
        config_map.insert(
            "learnings".into(),
            json!({ "shared": sh, "shareScope": "public-only", "weeklyPr": true }),
        );
    }
    if let Some(sec) = security {
        config_map.insert("links".into(), json!({ "security": sec }));
    }

    let config = Value::Object(config_map);
    resolve_config(&config).map_err(|err| {
        let stripped = err.strip_prefix("centinela: ").unwrap_or(&err);
        format!("centinela init: {stripped}")
    })?;

    let workflow = build_workflow(&opts.mode, &opts.provider, opts.schedule);
    Ok(InitPlan {
        packs,
        config,
        workflow,
    })
}

fn take_opt_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    if let Some((_, val)) = args[*i].split_once('=') {
        return Ok(val.to_owned());
    }
    if *i + 1 >= args.len() {
        return Err(format!("centinela init: Option '{flag}' argument missing"));
    }
    *i += 1;
    Ok(args[*i].clone())
}

pub fn run_init(args: &[String]) -> ExitCode {
    let mut dir: Option<String> = None;
    let mut mode: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut formality: Option<String> = None;
    let mut output: Option<String> = None;
    let mut maintainer: Option<String> = None;
    let mut shared: Option<String> = None;
    let mut extends_ref: Option<String> = None;
    let mut schedule = false;
    let mut write = false;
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
            "--schedule" => {
                schedule = true;
                Ok(())
            }
            "--write" => {
                write = true;
                Ok(())
            }
            "--dir" => take_opt_value(args, &mut i, "--dir").map(|v| dir = Some(v)),
            "--mode" => take_opt_value(args, &mut i, "--mode").map(|v| mode = Some(v)),
            "--provider" => take_opt_value(args, &mut i, "--provider").map(|v| provider = Some(v)),
            "--formality" => {
                take_opt_value(args, &mut i, "--formality").map(|v| formality = Some(v))
            }
            "--output" => take_opt_value(args, &mut i, "--output").map(|v| output = Some(v)),
            "--maintainer" => {
                take_opt_value(args, &mut i, "--maintainer").map(|v| maintainer = Some(v))
            }
            "--shared" => take_opt_value(args, &mut i, "--shared").map(|v| shared = Some(v)),
            "--extends" => take_opt_value(args, &mut i, "--extends").map(|v| extends_ref = Some(v)),
            _ if arg.starts_with('-') => Err(format!("centinela init: Unknown option '{arg}'")),
            _ => Err(format!("centinela init: Unexpected argument '{arg}'")),
        };
        if let Err(err) = res {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
        i += 1;
    }

    if help {
        println!("{INIT_USAGE}");
        return ExitCode::SUCCESS;
    }

    let resolved_dir = match dir.as_deref().filter(|s| !s.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let opts = InitOptions {
        dir: resolved_dir,
        mode: mode
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "external".into()),
        provider: provider
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "auto".into()),
        formality,
        output,
        maintainer,
        shared,
        extends_ref,
        schedule,
        write,
    };

    let plan = match scaffold_for_repo(&opts) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };

    let has_prt = plan
        .workflow
        .lines()
        .any(|l| l.starts_with(' ') && l.trim_start().starts_with("pull_request_target:"));
    let pretty_cfg = serde_json::to_string_pretty(&plan.config).unwrap_or_default();

    if !opts.write {
        let packs_str = if plan.packs.is_empty() {
            "none".to_owned()
        } else {
            plan.packs.join(", ")
        };
        println!("Detected stack packs: {packs_str}");
        println!("\n--- .github/centinela.json ---\n{pretty_cfg}");
        println!("\n--- .github/workflows/centinela.yml ---\n{}", plan.workflow);
        if has_prt {
            println!("\n{}", event_policy_warning());
        }
        println!("Pass --write to write these files.");
    } else {
        let wf_dir = opts.dir.join(".github/workflows");
        if let Err(err) = fs::create_dir_all(&wf_dir) {
            eprintln!("centinela init: {err}");
            return ExitCode::from(1);
        }
        if let Err(err) = fs::write(opts.dir.join(".github/centinela.json"), format!("{pretty_cfg}\n")) {
            eprintln!("centinela init: {err}");
            return ExitCode::from(1);
        }
        if let Err(err) = fs::write(wf_dir.join("centinela.yml"), &plan.workflow) {
            eprintln!("centinela init: {err}");
            return ExitCode::from(1);
        }
        let packs_str = if plan.packs.is_empty() {
            "generic".to_owned()
        } else {
            plan.packs.join(", ")
        };
        println!("Wrote .github/centinela.json and .github/workflows/centinela.yml ({packs_str})");
        if has_prt {
            println!("\n{}", event_policy_warning());
        }
    }
    ExitCode::SUCCESS
}
