//! Metadata-only run event telemetry matching `src/lib/run-event.mjs`.

use crate::core::is_first_timer;
use crate::hash::sha256_hex;
use crate::pricing::{RawUsage, estimate_cost_usd};
use crate::time_util::epoch_ms_to_iso8601;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::OnceLock;

pub const RUN_EVENT_SCHEMA: u32 = 1;
pub const RUN_EVENT_PHASES: &[&str] = &["triage", "ai-review", "ai-triage"];
pub const RUN_EVENT_KINDS: &[&str] = &["pr", "issue"];
pub const RUN_EVENT_OUTCOMES: &[&str] = &["ok", "too-large", "refusal", "truncated", "unreadable"];
pub const RUN_EVENT_SEVERITIES: &[&str] = &["blocking", "maintainer", "suggestion"];
pub const RUN_EVENT_STATUSES: &[&str] = &[
    "waiting-on-author",
    "needs-maintainer",
    "ready-for-maintainer",
    "needs-info",
];

const MAX_FINDINGS: usize = 200;
const MAX_ID: usize = 80;
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ModelCallUsage {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub usage: Option<RawUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub usd: Option<f64>,
    pub models: Vec<String>,
    pub provider: Option<String>,
}

fn token_count(value: Option<f64>) -> u64 {
    match value {
        Some(v) if v.is_finite() && v > 0.0 => (v.trunc() as u64).min(MAX_SAFE_INT),
        _ => 0,
    }
}

fn short_text(value: Option<&str>) -> Option<String> {
    value
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_ID).collect())
}

fn parse_positive_id(value: Option<&Value>) -> Option<u64> {
    let val = value?;
    if let Some(u) = val.as_u64() {
        return (u > 0 && u <= MAX_SAFE_INT).then_some(u);
    }
    if let Some(i) = val.as_i64() {
        return (i > 0 && (i as u64) <= MAX_SAFE_INT).then_some(i as u64);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f > 0.0 && f <= (MAX_SAFE_INT as f64) {
            return Some(f as u64);
        }
        return None;
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let n = trimmed.parse::<u64>().ok()?;
            return (n > 0 && n <= MAX_SAFE_INT).then_some(n);
        }
    }
    None
}

fn count_pos(value: Option<&Value>) -> u64 {
    parse_positive_id(value).unwrap_or(0)
}

/// Summarizes token totals and estimated USD across model calls, using `now_ms` for dated rates.
pub fn summarize_usage(calls: &[ModelCallUsage], now_ms: i64) -> Option<UsageSummary> {
    let mut input = 0u64;
    let mut output = 0u64;
    let mut cache_read = 0u64;
    let mut cache_write = 0u64;
    let mut models: BTreeSet<String> = BTreeSet::new();
    let mut usd: Option<f64> = Some(0.0);
    let mut provider: Option<String> = None;
    let mut made = false;

    for call in calls {
        let Some(ref raw) = call.usage else {
            continue;
        };
        let c_in = token_count(raw.input.or(raw.input_tokens));
        let c_out = token_count(raw.output.or(raw.output_tokens));
        let c_read = token_count(raw.cache_read.or(raw.cache_read_input_tokens));
        let c_write = token_count(raw.cache_write.or(raw.cache_creation_input_tokens));
        if c_in == 0 && c_out == 0 && c_read == 0 && c_write == 0 {
            continue;
        }
        let clean = RawUsage {
            input: Some(c_in as f64),
            output: Some(c_out as f64),
            cache_read: Some(c_read as f64),
            cache_write: Some(c_write as f64),
            ..Default::default()
        };
        let cost = estimate_cost_usd(
            call.model.as_deref().unwrap_or(""),
            Some(&clean),
            call.provider.as_deref(),
            now_ms,
        );
        made = true;
        input += c_in;
        output += c_out;
        cache_read += c_read;
        cache_write += c_write;
        if let Some(m) = short_text(call.model.as_deref()) {
            models.insert(m);
        }
        if provider.is_none() {
            provider = short_text(call.provider.as_deref());
        }
        let call_usd = cost
            .and_then(|c| c.usd)
            .filter(|v| v.is_finite() && *v >= 0.0);
        usd = match (usd, call_usd) {
            (Some(acc), Some(v)) => Some(acc + v),
            _ => None,
        };
    }

    if !made {
        return None;
    }

    let rounded_usd = usd.map(|v| format!("{v:.6}").parse::<f64>().unwrap_or(v));
    Some(UsageSummary {
        input,
        output,
        cache_read,
        cache_write,
        usd: rounded_usd,
        models: models.into_iter().collect(),
        provider,
    })
}

/// Builds a strictly validated metadata-only run event matching `src/lib/run-event.mjs:buildRunEvent`.
pub fn build_run_event(input: &Value) -> Result<Value, String> {
    static SHA_RE: OnceLock<Regex> = OnceLock::new();
    static FP_RE: OnceLock<Regex> = OnceLock::new();
    let sha_re = SHA_RE.get_or_init(|| Regex::new(r"^[a-f0-9]{7,64}$").unwrap());
    let fp_re = FP_RE.get_or_init(|| Regex::new(r"^[a-f0-9]{8,64}$").unwrap());

    let obj = input
        .as_object()
        .ok_or_else(|| "run event input must be an object".to_owned())?;

    let phase = obj.get("phase").and_then(Value::as_str).unwrap_or("");
    if !RUN_EVENT_PHASES.contains(&phase) {
        return Err(format!("unknown run event phase: {phase}"));
    }
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
    if !RUN_EVENT_KINDS.contains(&kind) {
        return Err(format!("unknown run event kind: {kind}"));
    }
    let number = parse_positive_id(obj.get("number"))
        .ok_or_else(|| "run event number must be a positive integer".to_owned())?;

    let resolved_outcome = match obj.get("outcome") {
        None | Some(Value::Null) => "ok",
        Some(v) => v.as_str().unwrap_or(""),
    };
    if !RUN_EVENT_OUTCOMES.contains(&resolved_outcome) {
        return Err(format!("unknown run event outcome: {resolved_outcome}"));
    }

    let started_at = obj
        .get("startedAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let ended_at = obj
        .get("endedAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let (Some(s_ms), Some(e_ms)) = (started_at, ended_at) else {
        return Err("run event needs startedAt <= endedAt in milliseconds".into());
    };
    if e_ms < s_ms {
        return Err("run event needs startedAt <= endedAt in milliseconds".into());
    }
    let ended_i64 = e_ms.trunc() as i64;
    let at = epoch_ms_to_iso8601(ended_i64)
        .ok_or_else(|| "run event needs startedAt <= endedAt in milliseconds".to_owned())?;

    let repo = obj.get("repository").and_then(Value::as_object).and_then(|r| {
        let id = parse_positive_id(r.get("id"))?;
        let owner_id = parse_positive_id(r.get("ownerId"))?;
        Some((id, owner_id))
    });

    let safe_engine = obj.get("engine").and_then(Value::as_object);
    let safe_author = obj.get("author").and_then(Value::as_object);
    let safe_status: Vec<&str> = obj
        .get("status")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut blocking = 0u64;
    let mut maintainer = 0u64;
    let mut suggestion = 0u64;
    let mut new_count = 0u64;
    let mut published = Vec::new();
    if let Some(arr) = obj.get("findings").and_then(Value::as_array) {
        for f in arr {
            let Some(sev) = f.get("severity").and_then(Value::as_str) else {
                continue;
            };
            if !RUN_EVENT_SEVERITIES.contains(&sev) {
                continue;
            }
            match sev {
                "blocking" => blocking += 1,
                "maintainer" => maintainer += 1,
                "suggestion" => suggestion += 1,
                _ => {}
            }
            let is_new = f.get("isNew").and_then(Value::as_bool) == Some(true);
            if is_new {
                new_count += 1;
            }
            if published.len() < MAX_FINDINGS {
                let id = short_text(f.get("id").and_then(Value::as_str))
                    .unwrap_or_else(|| "unknown".into());
                let base_fp = f
                    .get("fingerprint")
                    .and_then(Value::as_str)
                    .filter(|s| fp_re.is_match(s))
                    .map(str::to_owned)
                    .unwrap_or_else(|| sha256_hex(&id)[..8].to_owned());
                let fp = match repo {
                    Some((rid, oid)) => {
                        sha256_hex(&format!("{rid}:{oid}\0{base_fp}"))[..12].to_owned()
                    }
                    None => base_fp,
                };
                published.push(json!({
                    "id": id,
                    "severity": sev,
                    "fingerprint": fp,
                    "new": is_new,
                }));
            }
        }
    }

    let head_sha = obj
        .get("headSha")
        .and_then(Value::as_str)
        .filter(|s| sha_re.is_match(s));
    let default_branch = obj.get("defaultBranch").and_then(Value::as_bool);
    let author_assoc = safe_author
        .and_then(|a| a.get("association"))
        .and_then(Value::as_str);
    let author_type = safe_author
        .and_then(|a| a.get("type"))
        .and_then(Value::as_str);
    let author_login = safe_author
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let author_bot = author_type == Some("Bot") || author_login.ends_with("[bot]");
    let author_maintainer = safe_author
        .and_then(|a| a.get("maintainer"))
        .and_then(Value::as_bool)
        == Some(true);

    let state = obj
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "success" | "failure" | "pending"));

    let status: Vec<&str> = RUN_EVENT_STATUSES
        .iter()
        .copied()
        .filter(|name| safe_status.contains(name))
        .collect();

    let size = obj.get("size").and_then(Value::as_object).and_then(|s| {
        let label = s.get("label").and_then(Value::as_str)?;
        let capped: String = label.chars().take(8).collect();
        Some(json!({
            "label": capped,
            "lines": count_pos(s.get("lines")),
        }))
    });

    let calls: Vec<ModelCallUsage> = obj
        .get("usage")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let usage = summarize_usage(&calls, ended_i64);

    let repo_json = repo.map(|(id, owner_id)| json!({ "id": id, "ownerId": owner_id }));

    Ok(json!({
        "schema": RUN_EVENT_SCHEMA,
        "phase": phase,
        "kind": kind,
        "at": at,
        "durationMs": (e_ms - s_ms).round() as i64,
        "repository": repo_json,
        "number": number,
        "headSha": head_sha,
        "defaultBranch": default_branch,
        "engine": {
            "version": short_text(safe_engine.and_then(|e| e.get("version")).and_then(Value::as_str)),
            "rules": short_text(safe_engine.and_then(|e| e.get("rules")).and_then(Value::as_str)),
        },
        "author": {
            "firstTime": is_first_timer(author_assoc),
            "bot": author_bot,
            "maintainer": author_maintainer,
        },
        "language": short_text(obj.get("language").and_then(Value::as_str)),
        "mode": short_text(obj.get("mode").and_then(Value::as_str)),
        "profile": short_text(obj.get("profile").and_then(Value::as_str)),
        "state": state,
        "outcome": resolved_outcome,
        "approved": obj.get("approved").and_then(Value::as_bool) == Some(true),
        "status": status,
        "counts": {
            "blocking": blocking,
            "maintainer": maintainer,
            "suggestion": suggestion,
            "new": new_count,
            "resolved": count_pos(obj.get("resolved")),
        },
        "findings": published,
        "size": size,
        "usage": usage,
    }))
}
