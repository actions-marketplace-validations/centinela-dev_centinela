//! Strict metadata-only validation for incoming run-event payloads.

use centinela_core::run_event::{
    RUN_EVENT_KINDS, RUN_EVENT_OUTCOMES, RUN_EVENT_PHASES, RUN_EVENT_SCHEMA, RUN_EVENT_SEVERITIES,
    RUN_EVENT_STATUSES,
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::OnceLock;

const MAX_FINDINGS: usize = 200;
const MAX_ID: usize = 80;

const TOP_KEYS: &[&str] = &[
    "schema",
    "phase",
    "kind",
    "at",
    "durationMs",
    "repository",
    "number",
    "headSha",
    "defaultBranch",
    "engine",
    "author",
    "language",
    "mode",
    "profile",
    "state",
    "outcome",
    "approved",
    "status",
    "counts",
    "findings",
    "size",
    "usage",
];

#[derive(Debug, Clone, Serialize)]
pub struct ValidatedFinding {
    pub id: String,
    pub severity: String,
    pub fingerprint: String,
    pub is_new: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidatedRunEvent {
    pub phase: String,
    pub kind: String,
    pub at: String,
    pub duration_ms: i64,
    pub repository_id: Option<i64>,
    pub owner_id: Option<i64>,
    pub number: i64,
    pub head_sha: Option<String>,
    pub default_branch: Option<bool>,
    pub engine_version: Option<String>,
    pub engine_rules: Option<String>,
    pub author_first_time: bool,
    pub author_bot: bool,
    pub author_maintainer: bool,
    pub language: Option<String>,
    pub mode: Option<String>,
    pub profile: Option<String>,
    pub state: Option<String>,
    pub outcome: String,
    pub approved: bool,
    pub status: Vec<String>,
    pub blocking_count: i64,
    pub maintainer_count: i64,
    pub suggestion_count: i64,
    pub new_count: i64,
    pub resolved_count: i64,
    pub size_label: Option<String>,
    pub size_lines: Option<i64>,
    pub usage_input: Option<i64>,
    pub usage_output: Option<i64>,
    pub usage_cache_read: Option<i64>,
    pub usage_cache_write: Option<i64>,
    pub usage_usd: Option<f64>,
    pub usage_provider: Option<String>,
    /// Not stored, but part of what makes two events the same.
    pub usage_models: Vec<String>,
    pub findings: Vec<ValidatedFinding>,
}

fn check_allowed_keys(obj: &Map<String, Value>, allowed: &[&str], scope: &str) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unexpected property in {scope}: {key}"));
        }
    }
    Ok(())
}

fn req_nullable_short_string(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max_len => Ok(Some(s.clone())),
        None => Err(format!("{key} is required")),
        Some(_) => Err(format!("{key} must be null or a string of at most {max_len} chars")),
    }
}

fn is_valid_rfc3339(input: &str) -> bool {
    static RFC3339_RE: OnceLock<Regex> = OnceLock::new();
    let re = RFC3339_RE.get_or_init(|| {
        Regex::new(
            r"^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.\d{1,9})?(?:[Zz]|([+-])(\d{2}):(\d{2}))$",
        )
        .unwrap()
    });
    let Some(caps) = re.captures(input) else {
        return false;
    };
    let year: u32 = caps[1].parse().unwrap_or(0);
    let month: u32 = caps[2].parse().unwrap_or(0);
    let day: u32 = caps[3].parse().unwrap_or(0);
    let hour: u32 = caps[4].parse().unwrap_or(99);
    let minute: u32 = caps[5].parse().unwrap_or(99);
    let second: u32 = caps[6].parse().unwrap_or(99);

    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 60 {
        return false;
    }
    let is_leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        2 => 28,
        _ => return false,
    };
    if !(1..=max_day).contains(&day) {
        return false;
    }
    if let (Some(tz_h), Some(tz_m)) = (caps.get(8), caps.get(9)) {
        let th: u32 = tz_h.as_str().parse().unwrap_or(99);
        let tm: u32 = tz_m.as_str().parse().unwrap_or(99);
        if th > 23 || tm > 59 {
            return false;
        }
    }
    true
}

fn req_non_neg_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, String> {
    obj.get(key)
        .and_then(Value::as_i64)
        .filter(|v| *v >= 0)
        .ok_or_else(|| format!("{key} must be a non-negative integer"))
}

fn req_pos_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, String> {
    obj.get(key)
        .and_then(Value::as_i64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| format!("{key} must be a positive integer"))
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{key} must be a boolean"))
}

/// Validates a run event strictly against `schema/run-event.schema.json` (fail-closed on unknown keys).
pub fn validate_run_event(value: &Value) -> Result<ValidatedRunEvent, String> {
    static SHA_RE: OnceLock<Regex> = OnceLock::new();
    static FP_RE: OnceLock<Regex> = OnceLock::new();
    let sha_re = SHA_RE.get_or_init(|| Regex::new(r"^[a-f0-9]{7,64}$").unwrap());
    let fp_re = FP_RE.get_or_init(|| Regex::new(r"^[a-f0-9]{8,64}$").unwrap());

    let obj = value
        .as_object()
        .ok_or_else(|| "run event body must be a JSON object".to_owned())?;
    check_allowed_keys(obj, TOP_KEYS, "run event")?;

    let schema = obj
        .get("schema")
        .and_then(Value::as_u64)
        .ok_or_else(|| "schema must be 1".to_owned())?;
    if schema != u64::from(RUN_EVENT_SCHEMA) {
        return Err(format!("unsupported run event schema: {schema}"));
    }

    let phase = obj
        .get("phase")
        .and_then(Value::as_str)
        .filter(|s| RUN_EVENT_PHASES.contains(s))
        .ok_or_else(|| "invalid phase".to_owned())?
        .to_owned();

    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| RUN_EVENT_KINDS.contains(s))
        .ok_or_else(|| "invalid kind".to_owned())?
        .to_owned();

    let at = obj
        .get("at")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 64 && is_valid_rfc3339(s))
        .ok_or_else(|| "invalid at timestamp".to_owned())?
        .to_owned();

    let duration_ms = req_non_neg_i64(obj, "durationMs")?;
    let number = req_pos_i64(obj, "number")?;

    let (repository_id, owner_id) = match obj.get("repository") {
        Some(Value::Null) => (None, None),
        Some(Value::Object(repo)) => {
            check_allowed_keys(repo, &["id", "ownerId"], "repository")?;
            (Some(req_pos_i64(repo, "id")?), Some(req_pos_i64(repo, "ownerId")?))
        }
        _ => return Err("repository must be null or { id, ownerId }".to_owned()),
    };

    let head_sha = match obj.get("headSha") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if sha_re.is_match(s) => Some(s.clone()),
        _ => return Err("headSha must be null or 7-64 lowercase hex chars".to_owned()),
    };

    let default_branch = match obj.get("defaultBranch") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        _ => return Err("defaultBranch must be null or boolean".to_owned()),
    };

    let engine = obj
        .get("engine")
        .and_then(Value::as_object)
        .ok_or_else(|| "engine must be an object".to_owned())?;
    check_allowed_keys(engine, &["version", "rules"], "engine")?;
    let engine_version = req_nullable_short_string(engine, "version", MAX_ID)?;
    let engine_rules = req_nullable_short_string(engine, "rules", MAX_ID)?;

    let author = obj
        .get("author")
        .and_then(Value::as_object)
        .ok_or_else(|| "author must be an object".to_owned())?;
    check_allowed_keys(author, &["firstTime", "bot", "maintainer"], "author")?;
    let author_first_time = req_bool(author, "firstTime")?;
    let author_bot = req_bool(author, "bot")?;
    let author_maintainer = req_bool(author, "maintainer")?;

    let language = req_nullable_short_string(obj, "language", MAX_ID)?;
    let mode = req_nullable_short_string(obj, "mode", MAX_ID)?;
    let profile = req_nullable_short_string(obj, "profile", MAX_ID)?;

    let state = match obj.get("state") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if matches!(s.as_str(), "success" | "failure" | "pending") => {
            Some(s.clone())
        }
        _ => return Err("state must be success, failure, pending, or null".to_owned()),
    };

    let outcome = obj
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|s| RUN_EVENT_OUTCOMES.contains(s))
        .ok_or_else(|| "invalid outcome".to_owned())?
        .to_owned();

    let approved = req_bool(obj, "approved")?;

    let status_arr = obj
        .get("status")
        .and_then(Value::as_array)
        .ok_or_else(|| "status must be an array".to_owned())?;
    let mut seen_status = BTreeSet::new();
    let mut status = Vec::with_capacity(status_arr.len());
    for item in status_arr {
        let Some(s) = item.as_str() else {
            return Err("status entries must be strings".to_owned());
        };
        if !RUN_EVENT_STATUSES.contains(&s) {
            return Err(format!("invalid status value: {s}"));
        }
        if !seen_status.insert(s) {
            return Err(format!("duplicate status value: {s}"));
        }
        status.push(s.to_owned());
    }

    let counts = obj
        .get("counts")
        .and_then(Value::as_object)
        .ok_or_else(|| "counts must be an object".to_owned())?;
    check_allowed_keys(
        counts,
        &["blocking", "maintainer", "suggestion", "new", "resolved"],
        "counts",
    )?;
    let blocking_count = req_non_neg_i64(counts, "blocking")?;
    let maintainer_count = req_non_neg_i64(counts, "maintainer")?;
    let suggestion_count = req_non_neg_i64(counts, "suggestion")?;
    let new_count = req_non_neg_i64(counts, "new")?;
    let resolved_count = req_non_neg_i64(counts, "resolved")?;

    let findings_arr = obj
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| "findings must be an array".to_owned())?;
    if findings_arr.len() > MAX_FINDINGS {
        return Err(format!("findings exceeds max length {MAX_FINDINGS}"));
    }
    let mut findings = Vec::with_capacity(findings_arr.len());
    for (idx, item) in findings_arr.iter().enumerate() {
        let f = item
            .as_object()
            .ok_or_else(|| format!("findings[{idx}] must be an object"))?;
        check_allowed_keys(f, &["id", "severity", "fingerprint", "new"], "finding")?;
        let id = f
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.chars().count() <= MAX_ID)
            .ok_or_else(|| format!("findings[{idx}].id must be 1..={MAX_ID} chars"))?
            .to_owned();
        let severity = f
            .get("severity")
            .and_then(Value::as_str)
            .filter(|s| RUN_EVENT_SEVERITIES.contains(s))
            .ok_or_else(|| format!("findings[{idx}].severity is invalid"))?
            .to_owned();
        let fingerprint = f
            .get("fingerprint")
            .and_then(Value::as_str)
            .filter(|s| fp_re.is_match(s))
            .ok_or_else(|| format!("findings[{idx}].fingerprint must be 8-64 hex chars"))?
            .to_owned();
        let is_new = req_bool(f, "new")?;
        findings.push(ValidatedFinding {
            id,
            severity,
            fingerprint,
            is_new,
        });
    }

    let (size_label, size_lines) = match obj.get("size") {
        Some(Value::Null) => (None, None),
        Some(Value::Object(sz)) => {
            check_allowed_keys(sz, &["label", "lines"], "size")?;
            let label = sz
                .get("label")
                .and_then(Value::as_str)
                .filter(|s| s.chars().count() <= 8)
                .ok_or_else(|| "size.label must be a string of at most 8 chars".to_owned())?
                .to_owned();
            let lines = req_non_neg_i64(sz, "lines")?;
            (Some(label), Some(lines))
        }
        _ => return Err("size must be null or { label, lines }".to_owned()),
    };

    let (usage_input, usage_output, usage_cache_read, usage_cache_write, usage_usd, usage_provider, usage_models) =
        match obj.get("usage") {
            Some(Value::Null) => (None, None, None, None, None, None, Vec::new()),
            Some(Value::Object(u)) => {
                check_allowed_keys(
                    u,
                    &[
                        "input",
                        "output",
                        "cacheRead",
                        "cacheWrite",
                        "usd",
                        "models",
                        "provider",
                    ],
                    "usage",
                )?;
                let input = req_non_neg_i64(u, "input")?;
                let output = req_non_neg_i64(u, "output")?;
                let cache_read = req_non_neg_i64(u, "cacheRead")?;
                let cache_write = req_non_neg_i64(u, "cacheWrite")?;
                let usd = match u.get("usd") {
                    Some(Value::Null) => None,
                    Some(v) => {
                        let f = v
                            .as_f64()
                            .filter(|n| n.is_finite() && *n >= 0.0)
                            .ok_or_else(|| "usage.usd must be null or non-negative number".to_owned())?;
                        Some(f)
                    }
                    None => return Err("usage.usd is required".to_owned()),
                };
                let models = u
                    .get("models")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "usage.models must be an array".to_owned())?;
                let models = models
                    .iter()
                    .map(|m| m.as_str().filter(|s| s.chars().count() <= MAX_ID).map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| "usage.models items must be strings up to 80 chars".to_owned())?;
                let provider = req_nullable_short_string(u, "provider", MAX_ID)?;
                (
                    Some(input),
                    Some(output),
                    Some(cache_read),
                    Some(cache_write),
                    usd,
                    provider,
                    models,
                )
            }
            _ => return Err("usage must be null or an object".to_owned()),
        };

    Ok(ValidatedRunEvent {
        phase,
        kind,
        at,
        duration_ms,
        repository_id,
        owner_id,
        number,
        head_sha,
        default_branch,
        engine_version,
        engine_rules,
        author_first_time,
        author_bot,
        author_maintainer,
        language,
        mode,
        profile,
        state,
        outcome,
        approved,
        status,
        blocking_count,
        maintainer_count,
        suggestion_count,
        new_count,
        resolved_count,
        size_label,
        size_lines,
        usage_input,
        usage_output,
        usage_cache_read,
        usage_cache_write,
        usage_usd,
        usage_provider,
        usage_models,
        findings,
    })
}
