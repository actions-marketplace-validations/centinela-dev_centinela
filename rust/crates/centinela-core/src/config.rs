//! Configuration defaults, deep merge, remote ref parsing, and strict validation matching `src/lib/config.mjs`.

use crate::regex_risk::regex_risk;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::OnceLock;

const DEFAULTS_RAW: &str = include_str!("../../../../src/defaults.json");

pub const AI_PROVIDERS: &[&str] = &["auto", "anthropic", "openai", "gemini"];
/// Still valid for the Node engine and the shared schema, but GitHub shut the service down.
pub const RETIRED_AI_PROVIDER: &str = "github-models";

pub fn retired_provider_message(setting: &str) -> String {
    format!(
        "{setting} no longer works because GitHub Models was retired; supported providers: {}",
        AI_PROVIDERS.join(", ")
    )
}
pub const SEVERITIES: &[&str] = &["blocking", "maintainer", "suggestion"];

/// Always reviewed by a maintainer; a project config can add paths but never remove these.
pub const SENSITIVE_FLOOR: &[&str] = &[
    ".github/**",
    "CODEOWNERS",
    "**/CODEOWNERS",
    "LICENSE*",
    "SECURITY.md",
    "**/SECURITY.md",
    ".npmrc",
    "**/.npmrc",
    ".yarnrc*",
    "pnpm-workspace.yaml",
    "**/package-lock.json",
    "**/pnpm-lock.yaml",
    "**/yarn.lock",
    "**/bun.lock",
    "**/bun.lockb",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRef {
    pub repo: String,
    pub path: String,
    pub r#ref: String,
}

pub fn defaults() -> Value {
    serde_json::from_str(DEFAULTS_RAW).expect("embedded src/defaults.json must be valid JSON")
}

/// Deep merges JSON objects key by key; arrays and scalars from `override_val` replace `base`.
/// Preserves key insertion order via `serde_json` `preserve_order`.
pub fn merge(base: &Value, override_val: &Value) -> Value {
    match (base, override_val) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let merged = match b.get(k) {
                    Some(bv) => merge(bv, v),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (_, o) => o.clone(),
    }
}

/// Parses `owner/repo[/path][@ref]` specs for `extends` and `learnings.shared`.
pub fn parse_remote_ref(spec: &str) -> Option<RemoteRef> {
    static REPO_RE: OnceLock<Regex> = OnceLock::new();
    let repo_re = REPO_RE.get_or_init(|| Regex::new(r"(?-u)^[\w.-]+/[\w.-]+$").unwrap());

    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (left, ref_part) = match trimmed.split_once('@') {
        Some((l, r)) => (l, if r.is_empty() { "main" } else { r }),
        None => (trimmed, "main"),
    };
    let parts: Vec<&str> = left.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let repo = format!("{}/{}", parts[0], parts[1]);
    if !repo_re.is_match(&repo) {
        return None;
    }
    Some(RemoteRef {
        repo,
        path: parts[2..].join("/"),
        r#ref: ref_part.to_owned(),
    })
}

fn is_integer_value(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && f >= (i64::MIN as f64)
        && f <= (i64::MAX as f64)
    {
        return Some(f as i64);
    }
    None
}

fn is_valid_message(value: &Value) -> bool {
    if let Some(s) = value.as_str() {
        return !s.trim().is_empty();
    }
    if let Some(obj) = value.as_object() {
        return !obj.is_empty()
            && obj
                .values()
                .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()));
    }
    false
}

fn validate_stack(stack: &Value) -> Result<(), String> {
    if stack.as_str() == Some("auto") {
        return Ok(());
    }
    if let Some(arr) = stack.as_array()
        && arr.iter().all(Value::is_string)
    {
        return Ok(());
    }
    Err(r#"centinela: stack must be "auto" or a list of pack ids"#.into())
}

/// Translates JS regex flags (`i`, `m`, `s`, `u`) into a Rust regex compile check,
/// rejecting invalid regex syntax and JS-only unsupported features explicitly.
pub fn compile_js_regex(pattern: &str, flags: &str) -> Result<Regex, String> {
    let cleaned: String = flags.chars().filter(|&c| c != 'g' && c != 'y').collect();
    let mut prefix = String::new();
    for ch in cleaned.chars() {
        match ch {
            'i' | 'm' | 's' => {
                if !prefix.contains(ch) {
                    prefix.push(ch);
                }
            }
            'u' | 'v' | 'd' => {}
            _ => return Err(format!("invalid regex flag '{ch}'")),
        }
    }
    let full = if prefix.is_empty() {
        pattern.to_owned()
    } else {
        format!("(?{prefix}){pattern}")
    };
    Regex::new(&full).map_err(|e| e.to_string())
}

fn validate_rule(
    rule: &Value,
    index: usize,
    warn: &mut dyn FnMut(String),
) -> Result<Value, String> {
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    let id_re = ID_RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]*$").unwrap());

    let where_str = format!("rules.custom[{index}]");
    let obj = rule
        .as_object()
        .ok_or_else(|| format!("centinela: {where_str}.id must be lowercase words joined by hyphens"))?;
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    if !id_re.is_match(id) {
        return Err(format!(
            "centinela: {where_str}.id must be lowercase words joined by hyphens"
        ));
    }
    let sev = obj.get("severity").and_then(Value::as_str).unwrap_or("");
    if !SEVERITIES.contains(&sev) {
        return Err(format!(
            "centinela: {where_str}.severity must be one of {}",
            SEVERITIES.join(", ")
        ));
    }
    let has_msg = match obj.get("message") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(false)) => false,
        Some(_) => true,
    };
    if !has_msg {
        return Err(format!("centinela: {where_str}.message is required"));
    }
    let has_pattern = obj
        .get("pattern")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_paths = obj
        .get("paths")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !has_pattern && !has_paths {
        return Err(format!(
            "centinela: {where_str} needs a pattern, paths or both"
        ));
    }
    for key in ["pattern", "unless"] {
        let Some(pat) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let flags: String = if key == "pattern" {
            obj.get("flags")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .filter(|&c| c != 'g' && c != 'y')
                .collect()
        } else {
            String::new()
        };
        // Validate syntax via regex_risk parser first (handles JS-valid constructs like lookarounds),
        // then check Rust regex compatibility.
        let risk = regex_risk(pat, &flags);
        if let Some(ref r) = risk
            && r.starts_with("Invalid regular expression")
        {
            return Err(format!(
                "centinela: {where_str}.{key} is not a valid regular expression: {r}"
            ));
        }
        if let Some(r) = risk {
            warn(format!(
                "centinela: warning: {where_str}.{key} may stall the review on a crafted line: {r}"
            ));
        }
    }
    Ok(rule.clone())
}

fn validate_ast_grep_rule(rule: &Value, index: usize) -> Result<Value, String> {
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    static LANG_RE: OnceLock<Regex> = OnceLock::new();
    let id_re = ID_RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]*$").unwrap());
    let lang_re = LANG_RE.get_or_init(|| Regex::new(r"(?i)^[a-z][a-z0-9_+-]{0,29}$").unwrap());
    const AST_KEYS: &[&str] = &[
        "id", "severity", "language", "pattern", "message", "paths", "exclude",
    ];

    let where_str = format!("rules.astGrep[{index}]");
    let obj = rule
        .as_object()
        .ok_or_else(|| format!("centinela: {where_str} must be an object"))?;
    if let Some(unknown) = obj.keys().find(|k| !AST_KEYS.contains(&k.as_str())) {
        return Err(format!("centinela: {where_str}.{unknown} is not a known key"));
    }
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    if !id_re.is_match(id) {
        return Err(format!(
            "centinela: {where_str}.id must be lowercase words joined by hyphens"
        ));
    }
    let sev = obj.get("severity").and_then(Value::as_str).unwrap_or("");
    if !SEVERITIES.contains(&sev) {
        return Err(format!(
            "centinela: {where_str}.severity must be one of {}",
            SEVERITIES.join(", ")
        ));
    }
    let lang = obj.get("language").and_then(Value::as_str).unwrap_or("");
    if !lang_re.is_match(lang) {
        return Err(format!(
            "centinela: {where_str}.language must be a valid ast-grep language name"
        ));
    }
    let pat = obj.get("pattern").and_then(Value::as_str);
    if pat.is_none_or(|p| p.trim().is_empty() || p.encode_utf16().count() > 2000) {
        return Err(format!(
            "centinela: {where_str}.pattern must be a non-empty string (<= 2000 chars)"
        ));
    }
    if obj.get("message").is_none_or(|m| !is_valid_message(m)) {
        return Err(format!(
            "centinela: {where_str}.message must be a non-empty string or language map"
        ));
    }
    for key in ["paths", "exclude"] {
        if let Some(val) = obj.get(key) {
            let valid = val.as_array().is_some_and(|arr| {
                arr.iter()
                    .all(|p| p.as_str().is_some_and(|s| !s.trim().is_empty()))
            });
            if !valid {
                return Err(format!(
                    "centinela: {where_str}.{key} must be a list of non-empty globs"
                ));
            }
        }
    }
    Ok(rule.clone())
}

/// Resolves and strictly validates a Centinela project configuration object.
pub fn resolve_config_with_warn(
    project: &Value,
    warn: &mut dyn FnMut(String),
) -> Result<Value, String> {
    let Some(proj_obj) = project.as_object() else {
        return Err("centinela: the config must be a JSON object".into());
    };
    let defs = defaults();
    let allowed: HashSet<&str> = defs
        .as_object()
        .expect("defaults is object")
        .keys()
        .map(String::as_str)
        .collect();

    let mut rest = Map::new();
    for (k, v) in proj_obj {
        if k == "$schema" {
            continue;
        }
        if !allowed.contains(k.as_str()) {
            return Err(format!(r#"centinela: unknown config key "{k}""#));
        }
        rest.insert(k.clone(), v.clone());
    }

    let mut config = merge(&defs, &Value::Object(rest));

    let mode = config.get("mode").and_then(Value::as_str).unwrap_or("");
    if !matches!(mode, "external" | "team" | "all") {
        return Err("centinela: mode must be external, team or all".into());
    }
    if !config.get("pullRequest").is_some_and(Value::is_object) {
        return Err("centinela: pullRequest must be an object".into());
    }
    if !config.get("language").is_some_and(Value::is_object) {
        return Err("centinela: language must be an object".into());
    }

    // Merge sensitive floor while deduplicating in insertion order.
    {
        let paths_obj = config
            .get_mut("paths")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "centinela: paths must be an object".to_owned())?;
        let mut seen = HashSet::new();
        let mut sensitive = Vec::new();
        for &p in SENSITIVE_FLOOR {
            if seen.insert(p.to_owned()) {
                sensitive.push(Value::String(p.to_owned()));
            }
        }
        if let Some(arr) = paths_obj.get("sensitive").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str()
                    && seen.insert(s.to_owned())
                {
                    sensitive.push(Value::String(s.to_owned()));
                }
            }
        }
        paths_obj.insert("sensitive".into(), Value::Array(sensitive));
    }

    validate_stack(config.get("stack").unwrap_or(&Value::Null))?;

    let pr = config.get("pullRequest").and_then(Value::as_object).unwrap();
    let sections = pr.get("sections").unwrap_or(&Value::Null);
    if sections.as_str() != Some("template") && !sections.is_array() {
        return Err(
            r#"centinela: pullRequest.sections must be "template" or a list of sections"#.into(),
        );
    }
    for key in ["singleLineTitle", "requireScreenshots"] {
        let val = pr.get(key).and_then(Value::as_str).unwrap_or("");
        if !matches!(val, "blocking" | "suggestion" | "off") {
            return Err(format!(
                "centinela: pullRequest.{key} must be blocking, suggestion or off"
            ));
        }
    }
    let verify_sig = pr
        .get("verifyMaintainerSignatures")
        .filter(|v| !v.is_null())
        .map_or(Some("maintainer"), Value::as_str);
    if !matches!(verify_sig, Some("maintainer" | "suggestion" | "off")) {
        return Err(
            "centinela: pullRequest.verifyMaintainerSignatures must be maintainer, suggestion or off"
                .into(),
        );
    }
    if !pr.get("relaxForTeam").is_some_and(Value::is_boolean) {
        return Err("centinela: pullRequest.relaxForTeam must be a boolean".into());
    }
    if !pr.get("walkthrough").is_some_and(Value::is_boolean) {
        return Err("centinela: pullRequest.walkthrough must be a boolean".into());
    }

    let lang = config.get("language").and_then(Value::as_object).unwrap();
    let output = lang.get("output").and_then(Value::as_str).unwrap_or("");
    if !matches!(output, "auto" | "en" | "es") {
        return Err("centinela: language.output must be auto, en or es".into());
    }
    let formality = lang.get("formality").and_then(Value::as_str).unwrap_or("");
    if !matches!(formality, "usted" | "tu") {
        return Err("centinela: language.formality must be usted or tu".into());
    }
    if let Some(rl) = lang.get("reviewLanguage")
        && !rl.is_null()
    {
        let valid = rl.as_str().is_some_and(|s| {
            s.encode_utf16().count() <= 60
                && !s
                    .replace(['\r', '\n', '<', '>'], " ")
                    .trim()
                    .is_empty()
        });
        if !valid {
            return Err(
                "centinela: language.reviewLanguage must be a short string or null".into(),
            );
        }
    }

    // Validate custom rules and astGrep rules
    let custom_validated = {
        let rules_obj = config
            .get("rules")
            .and_then(Value::as_object)
            .ok_or_else(|| "centinela: rules must be an object".to_owned())?;
        let mut out = Vec::new();
        if let Some(arr) = rules_obj.get("custom").and_then(Value::as_array) {
            for (idx, rule) in arr.iter().enumerate() {
                out.push(validate_rule(rule, idx, warn)?);
            }
        }
        out
    };
    let ast_validated = {
        let rules_obj = config.get("rules").and_then(Value::as_object).unwrap();
        match rules_obj.get("astGrep") {
            None => None,
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for (idx, rule) in arr.iter().enumerate() {
                    out.push(validate_ast_grep_rule(rule, idx)?);
                }
                Some(out)
            }
            Some(_) => {
                return Err("centinela: rules.astGrep must be a list of structural rules".into());
            }
        }
    };
    {
        let rules_obj = config
            .get_mut("rules")
            .and_then(Value::as_object_mut)
            .unwrap();
        rules_obj.insert("custom".into(), Value::Array(custom_validated));
        if let Some(ast) = ast_validated {
            rules_obj.insert("astGrep".into(), Value::Array(ast));
        }
    }

    // AI validation
    let ai = config
        .get("ai")
        .and_then(Value::as_object)
        .ok_or_else(|| "centinela: ai must be an object".to_owned())?;
    let provider = ai
        .get("provider")
        .filter(|v| !v.is_null())
        .map_or(Some("auto"), Value::as_str);
    if provider == Some(RETIRED_AI_PROVIDER) {
        return Err(format!(
            "centinela: {}",
            retired_provider_message("ai.provider \"github-models\"")
        ));
    }
    if !provider.is_some_and(|p| AI_PROVIDERS.contains(&p)) {
        return Err(format!(
            "centinela: ai.provider must be {}",
            AI_PROVIDERS.join(", ")
        ));
    }
    for key in ["effort", "fastEffort"] {
        if let Some(val) = ai.get(key)
            && !val.is_null()
            && val.as_str() != Some("")
            && !val
                .as_str()
                .is_some_and(|s| matches!(s, "low" | "medium" | "high" | "xhigh" | "max"))
        {
            return Err(format!(
                "centinela: ai.{key} must be low, medium, high, xhigh or max"
            ));
        }
    }
    let profile = ai.get("profile").and_then(Value::as_str).unwrap_or("");
    if !matches!(profile, "chill" | "assertive") {
        return Err("centinela: ai.profile must be chill or assertive".into());
    }
    let agent_prompt = ai.get("agentPrompt").and_then(Value::as_str).unwrap_or("");
    if !matches!(agent_prompt, "auto" | "always" | "off") {
        return Err("centinela: ai.agentPrompt must be auto, always or off".into());
    }
    let auto_review = ai.get("autoReview").and_then(Value::as_str).unwrap_or("");
    if !matches!(auto_review, "off" | "tiered" | "always") {
        return Err("centinela: ai.autoReview must be off, tiered or always".into());
    }
    if !ai
        .get("maxToolSteps")
        .and_then(is_integer_value)
        .is_some_and(|v| v >= 0)
    {
        return Err("centinela: ai.maxToolSteps must be zero or a positive number".into());
    }
    for key in ["maxAutoReviewsPerHour", "maxAutoReviewsPerPr"] {
        let val = ai.get(key).unwrap_or(&Value::Null);
        if !val.is_null() && !is_integer_value(val).is_some_and(|v| v >= 0) {
            return Err(format!(
                "centinela: ai.{key} must be zero, a positive number or null"
            ));
        }
    }
    for key in ["maxCostUsdPerReview", "maxCostUsdPerMonth"] {
        let val = ai.get(key).unwrap_or(&Value::Null);
        if !val.is_null()
            && !val
                .as_f64()
                .is_some_and(|v| v.is_finite() && v >= 0.0)
        {
            return Err(format!(
                "centinela: ai.{key} must be zero, a positive number or null"
            ));
        }
    }
    if !ai.get("showCost").is_some_and(Value::is_boolean) {
        return Err("centinela: ai.showCost must be a boolean".into());
    }
    if !ai
        .get("maxInputTokens")
        .and_then(is_integer_value)
        .is_some_and(|v| v > 0)
    {
        return Err("centinela: ai.maxInputTokens must be a positive number".into());
    }
    for key in ["maxFileTokens", "maxRelatedTokens"] {
        if !ai
            .get(key)
            .and_then(is_integer_value)
            .is_some_and(|v| v >= 0)
        {
            return Err(format!(
                "centinela: ai.{key} must be zero or a positive number"
            ));
        }
    }
    let valid_ai_rules = ai
        .get("rules")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().all(Value::is_string));
    if !valid_ai_rules {
        return Err("centinela: ai.rules must be a list of repository paths".into());
    }
    if let Some(pi) = ai.get("pathInstructions") {
        let arr = pi.as_array().ok_or_else(|| {
            "centinela: ai.pathInstructions must be a list of { paths, instructions } entries"
                .to_owned()
        })?;
        for (idx, entry) in arr.iter().enumerate() {
            let valid_paths = entry
                .as_object()
                .and_then(|o| o.get("paths"))
                .and_then(Value::as_array)
                .is_some_and(|paths| {
                    !paths.is_empty()
                        && paths
                            .iter()
                            .all(|p| p.as_str().is_some_and(|s| !s.trim().is_empty()))
                });
            if !valid_paths {
                return Err(format!(
                    "centinela: ai.pathInstructions[{idx}].paths must be a non-empty list of globs"
                ));
            }
            let valid_instr = entry
                .as_object()
                .and_then(|o| o.get("instructions"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 4000);
            if !valid_instr {
                return Err(format!(
                    "centinela: ai.pathInstructions[{idx}].instructions must be a non-empty string (<= 4000 chars)"
                ));
            }
        }
    }

    // Learnings validation
    let learnings = config
        .get("learnings")
        .and_then(Value::as_object)
        .ok_or_else(|| "centinela: learnings must be an object".to_owned())?;
    let share_scope = learnings
        .get("shareScope")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(share_scope, "public-only" | "all" | "off") {
        return Err("centinela: learnings.shareScope must be public-only, all or off".into());
    }
    if let Some(pp) = learnings.get("privatePatterns") {
        let valid = pp.as_array().is_some_and(|arr| {
            arr.iter()
                .all(|p| p.as_str().is_some_and(|s| !s.trim().is_empty()))
        });
        if !valid {
            return Err(
                "centinela: learnings.privatePatterns must be a list of non-empty strings".into(),
            );
        }
    }
    if !learnings
        .get("harvestRegressions")
        .is_some_and(Value::is_boolean)
    {
        return Err("centinela: learnings.harvestRegressions must be a boolean".into());
    }
    if !learnings
        .get("regressionLookbackDays")
        .and_then(is_integer_value)
        .is_some_and(|v| (1..=180).contains(&v))
    {
        return Err(
            "centinela: learnings.regressionLookbackDays must be an integer between 1 and 180"
                .into(),
        );
    }

    if let Some(conv) = config.get("conversation").and_then(Value::as_object)
        && let Some(val) = conv.get("maxAuthorReplies")
        && !val.is_null()
        && !is_integer_value(val).is_some_and(|v| v >= 0)
    {
        return Err(
            "centinela: conversation.maxAuthorReplies must be zero, a positive number or null"
                .into(),
        );
    }

    for key in ["maintainers", "skipAuthors"] {
        let valid = config
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().all(Value::is_string));
        if !valid {
            return Err(format!("centinela: {key} must be a list of logins"));
        }
    }

    if let Some(shared) = learnings.get("shared")
        && !shared.is_null()
        && shared.as_str() != Some("")
        && shared.as_str().and_then(parse_remote_ref).is_none()
    {
        return Err("centinela: learnings.shared must look like owner/repo[@ref]".into());
    }
    if let Some(ext) = config.get("extends")
        && !ext.is_null()
        && ext.as_str() != Some("")
        && ext.as_str().and_then(parse_remote_ref).is_none()
    {
        return Err("centinela: extends must look like owner/repo/path.json[@ref]".into());
    }

    let lifecycle = config
        .get("lifecycle")
        .and_then(Value::as_object)
        .ok_or_else(|| "centinela: lifecycle must be an object".to_owned())?;
    for key in ["remindAfterDays", "closeAfterDays"] {
        let val = lifecycle.get(key).unwrap_or(&Value::Null);
        if !val.is_null() && !is_integer_value(val).is_some_and(|v| v > 0) {
            return Err(format!(
                "centinela: lifecycle.{key} must be a positive number of days or null"
            ));
        }
    }

    let labels = config
        .get("labels")
        .and_then(Value::as_object)
        .ok_or_else(|| "centinela: labels must be an object".to_owned())?;
    let paused_ok = labels
        .get("paused")
        .and_then(Value::as_object)
        .and_then(|o| o.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !paused_ok {
        return Err("centinela: labels.paused.name must be a non-empty label name".into());
    }

    let sizes: Vec<String> = labels
        .get("size")
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    let justify_from = config
        .get("size")
        .and_then(Value::as_object)
        .and_then(|o| o.get("justifyFrom"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !sizes.iter().any(|s| s == justify_from) {
        return Err(format!(
            "centinela: size.justifyFrom must be one of {}",
            sizes.join(", ")
        ));
    }
    let deep_from = ai
        .get("deepFromSize")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !sizes.iter().any(|s| s == deep_from) {
        return Err(format!(
            "centinela: ai.deepFromSize must be one of {}",
            sizes.join(", ")
        ));
    }

    Ok(config)
}

pub fn resolve_config(project: &Value) -> Result<Value, String> {
    resolve_config_with_warn(project, &mut |_| {})
}

pub fn parse_config_with_warn(
    text: &str,
    warn: &mut dyn FnMut(String),
) -> Result<Value, String> {
    if text.is_empty() {
        return resolve_config_with_warn(&json!({}), warn);
    }
    let parsed: Value =
        serde_json::from_str(text).map_err(|e| format!("centinela: invalid config: {e}"))?;
    resolve_config_with_warn(&parsed, warn).map_err(|e| format!("centinela: invalid config: {e}"))
}

pub fn parse_config(text: &str) -> Result<Value, String> {
    parse_config_with_warn(text, &mut |_| {})
}

/// Resolves a link value that may be a single string or a per-language map.
pub fn link_for<'a>(value: Option<&'a Value>, language: &str) -> Option<&'a str> {
    let val = value?;
    if let Some(s) = val.as_str() {
        return if s.is_empty() { None } else { Some(s) };
    }
    if let Some(obj) = val.as_object() {
        return obj
            .get(language)
            .or_else(|| obj.get("en"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_resolve_and_include_sensitive_floor() {
        let cfg = resolve_config(&json!({})).expect("defaults resolve");
        assert_eq!(cfg["mode"], "external");
        let sens = cfg["paths"]["sensitive"].as_array().unwrap();
        assert!(sens.iter().any(|v| v == ".github/**"));
        assert!(sens.iter().any(|v| v == "**/package-lock.json"));
    }

    #[test]
    fn warns_on_unsafe_custom_regex_without_throwing() {
        let mut warnings = Vec::new();
        let cfg = resolve_config_with_warn(
            &json!({
                "rules": {
                    "custom": [
                        {
                            "id": "unsafe-both",
                            "severity": "suggestion",
                            "message": "Test rule",
                            "pattern": "(a+)+$",
                            "unless": "(a|aa)*b"
                        },
                        {
                            "id": "unsafe-i-flag",
                            "severity": "suggestion",
                            "message": "Case-insensitive overlap",
                            "pattern": "(a|A)+$",
                            "flags": "i"
                        }
                    ]
                }
            }),
            &mut |w| warnings.push(w),
        )
        .expect("should warn without failing");
        assert_eq!(cfg["rules"]["custom"].as_array().unwrap().len(), 2);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].contains("rules.custom[0].pattern may stall the review"));
        assert!(warnings[1].contains("rules.custom[0].unless may stall the review"));
        assert!(warnings[2].contains("rules.custom[1].pattern may stall the review"));
    }

    #[test]
    fn rejects_unknown_keys_and_invalid_providers() {
        let err = resolve_config(&json!({ "bogus": true })).unwrap_err();
        assert_eq!(err, r#"centinela: unknown config key "bogus""#);
        let err2 = resolve_config(&json!({ "ai": { "provider": "invalid" } })).unwrap_err();
        assert!(err2.contains("ai.provider must be"));
    }
}
