//! AI spending caps, monthly cost ledger, worst-case review estimates, and auto-review quotas.

use crate::providers::{
    ProviderKind, is_gpt_5_6_or_later, output_token_limit, provider_capabilities,
    resolve_model_for_provider,
};
use centinela_core::pricing::{RawUsage, estimate_cost_usd};
use centinela_core::time_util::{epoch_ms_to_iso8601, parse_iso8601_ms};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const AI_MARKER: &str = "<!-- centinela-ai";
pub const AI_BLOBS_MARKER: &str = "<!-- centinela-ai-blobs ";
pub const AI_RUNS_MARKER: &str = "<!-- centinela-ai-runs ";
pub const AI_FINDINGS_MARKER: &str = "<!-- centinela-ai-findings ";
pub const AI_COSTS_MARKER: &str = "<!-- centinela-ai-costs ";
pub const AI_MANUAL_MARKER: &str = "<!-- centinela-ai-manual -->";

pub const FAST_MAX_OUTPUT_TOKENS: usize = 16_000;
pub const DEEP_MAX_OUTPUT_TOKENS: usize = 64_000;
pub const EXPLORE_STEP_MAX_OUTPUT_TOKENS: usize = 2_048;
pub const VERIFIER_MAX_OUTPUT_TOKENS: usize = 4_096;
pub const EXPLORE_MAX_TOOL_CALLS_PER_STEP: usize = 4;
pub const EXPLORE_MAX_SUMMARY_CHARS: usize = 16_000;
pub const EXPLORE_MAX_PROMPT_CHARS: usize = 80_000;
pub const VERIFIER_MAX_EVIDENCE_CHARS: usize = 60_000;
pub const VERIFIER_CANDIDATES_CHARS: usize = 30_000;
pub const CHARS_PER_TOKEN: f64 = 2.3;
pub const MAX_RULES_CHARS: usize = 40_000;
pub const MAX_TOOL_OUTPUT_CHARS: usize = 14_000;
pub const MAX_HEADER_CHARS: usize = 64_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiCost {
    pub month: String,
    pub usd: f64,
    pub partial: bool,
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

pub fn utc_month_key(now_ms: i64) -> String {
    epoch_ms_to_iso8601(now_ms)
        .and_then(|iso| iso.get(..7).map(ToOwned::to_owned))
        .unwrap_or_else(|| "1970-01".to_owned())
}

fn ai_cost_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^<!-- centinela-ai [^\n]*-->\r?\n(?:<!-- centinela-ai-runs [0-9,]* -->\r?\n)?<!-- centinela-ai-costs (\d{4}-(?:0[1-9]|1[0-2])):(\d+(?:\.\d+)?)(\+)? -->",
        )
        .expect("ai cost regex")
    })
}

/// Reads the spend recorded in Centinela's AI comment header, or `None`.
pub fn read_ai_cost(body: &str) -> Option<AiCost> {
    let header: String = body.chars().take(MAX_HEADER_CHARS).collect();
    let caps = ai_cost_header_re().captures(&header)?;
    let month = caps.get(1)?.as_str().to_owned();
    let usd = caps.get(2)?.as_str().parse::<f64>().ok()?;
    let partial = caps.get(3).is_some();
    Some(AiCost { month, usd, partial })
}

/// Adds one review's spend to the current UTC month; an unknown cost leaves the month partial.
pub fn add_ai_cost(previous: Option<&AiCost>, now_ms: i64, usd: Option<f64>) -> AiCost {
    let month = utc_month_key(now_ms);
    let (prior_usd, prior_partial) = match previous {
        Some(p) if p.month == month => (p.usd, p.partial),
        _ => (0.0, false),
    };
    let known = usd.filter(|v| v.is_finite() && *v >= 0.0);
    AiCost {
        month,
        usd: round6(prior_usd + known.unwrap_or(0.0)),
        partial: prior_partial || known.is_none(),
    }
}

/// Sums this UTC month's spend across Centinela's AI comments, or `None` when any part is unknown.
pub fn sum_monthly_cost_usd(
    comments: &[Value],
    bot_login: Option<&str>,
    now_ms: i64,
) -> Option<f64> {
    let month = utc_month_key(now_ms);
    let mut dedup: HashMap<String, &Value> = HashMap::new();
    for (idx, c) in comments.iter().enumerate() {
        let key = c
            .get("id")
            .and_then(|v| {
                v.as_u64()
                    .map(|n| format!("id:{n}"))
                    .or_else(|| v.as_str().map(|s| format!("id:{s}")))
            })
            .unwrap_or_else(|| format!("idx:{idx}"));
        dedup.insert(key, c);
    }

    let mut total = 0.0;
    for comment in dedup.values() {
        if comment.pointer("/user/type").and_then(Value::as_str) != Some("Bot") {
            continue;
        }
        if let Some(expected) = bot_login
            && comment.pointer("/user/login").and_then(Value::as_str) != Some(expected)
        {
            continue;
        }
        let Some(body) = comment.get("body").and_then(Value::as_str) else {
            continue;
        };
        if !body.starts_with(AI_MARKER) {
            continue;
        }
        let Some(cost) = read_ai_cost(body) else {
            continue;
        };
        if cost.month != month {
            continue;
        }
        if cost.partial {
            return None;
        }
        total += cost.usd;
    }
    Some(round6(total))
}

#[derive(Debug, Clone)]
pub struct EstimateReviewCostInput<'a> {
    pub prompt_tokens: usize,
    pub config: &'a Value,
    pub provider: Option<ProviderKind>,
    /// Whether calls go to the OpenAI Responses API, which raises the output limits.
    pub responses_api: bool,
    pub tier: &'a str,
    pub agentic: bool,
    pub max_input_tokens: usize,
    pub now_ms: i64,
}

/// Estimates worst-case USD cost for one AI review across exploration, main review, and verification.
pub fn estimate_max_review_cost_usd(input: &EstimateReviewCostInput<'_>) -> Option<f64> {
    let caps = input.provider.map(provider_capabilities);
    let effective_max_input = caps.map_or(input.max_input_tokens, |c| {
        input.max_input_tokens.min(c.max_input_tokens)
    });
    let input_tokens = input.prompt_tokens.min(effective_max_input);
    let ai_cfg = input.config.get("ai").unwrap_or(&Value::Null);
    let caching_enabled = ai_cfg.get("promptCaching").and_then(Value::as_bool) != Some(false)
        && caps.is_none_or(|c| c.supports_caching);
    let mut total = 0.0;

    let max_tool_steps = ai_cfg
        .get("maxToolSteps")
        .and_then(Value::as_u64)
        .unwrap_or(6) as usize;
    let max_steps = if input.tier == "fast" {
        max_tool_steps.min(2)
    } else {
        max_tool_steps
    };
    let run_explorer = input.agentic && caps.is_none_or(|c| c.supports_tools) && max_steps > 0;

    let cfg_model = ai_cfg.get("model").and_then(Value::as_str);
    let cfg_fast = ai_cfg
        .get("fastModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let cfg_verifier = ai_cfg
        .get("verifierModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let prov_str = input.provider.map(|p| p.as_str());
    let output_limit = |model: &str, requested: usize| {
        input.provider.map_or(requested, |p| {
            output_token_limit(p, model, input.responses_api, requested)
        })
    };
    let cost_usd = |model: &str, mut usage: RawUsage| {
        if is_gpt_5_6_or_later(model) {
            // Any input can be billed as a cache write, even without cache breakpoints.
            let fresh = usage.input.take().unwrap_or(0.0);
            usage.cache_write = Some(usage.cache_write.unwrap_or(0.0) + fresh);
        }
        estimate_cost_usd(model, Some(&usage), prov_str, input.now_ms)?.usd
    };

    if run_explorer {
        let explore_model =
            resolve_model_for_provider(cfg_fast.or(cfg_model), input.provider, Some("fast"));
        let step_output = output_limit(&explore_model, EXPLORE_STEP_MAX_OUTPUT_TOKENS);
        let base_input = input_tokens.min((EXPLORE_MAX_PROMPT_CHARS as f64 / CHARS_PER_TOKEN).ceil() as usize);
        let step_growth = ((EXPLORE_MAX_TOOL_CALLS_PER_STEP * MAX_TOOL_OUTPUT_CHARS) as f64
            / CHARS_PER_TOKEN)
            .ceil() as usize
            + step_output;
        let can_cache_explorer = max_steps > 1 && caching_enabled;
        let mut delta_accumulated = 0usize;

        for i in 0..max_steps {
            let step_usage = if can_cache_explorer {
                if i == 0 {
                    RawUsage {
                        cache_write: Some(base_input as f64),
                        output: Some(step_output as f64),
                        ..Default::default()
                    }
                } else {
                    RawUsage {
                        cache_read: Some(base_input as f64),
                        input: Some(
                            effective_max_input
                                .min(base_input + delta_accumulated)
                                .saturating_sub(base_input) as f64,
                        ),
                        output: Some(step_output as f64),
                        ..Default::default()
                    }
                }
            } else {
                RawUsage {
                    input: Some(effective_max_input.min(base_input + delta_accumulated) as f64),
                    output: Some(step_output as f64),
                    ..Default::default()
                }
            };
            total += cost_usd(&explore_model, step_usage)?;
            delta_accumulated += step_growth;
        }
    }

    let main_requested = if input.tier == "fast" {
        cfg_fast.or(cfg_model)
    } else {
        cfg_model
    };
    let main_model = resolve_model_for_provider(main_requested, input.provider, Some(input.tier));
    let main_input = effective_max_input.min(
        input_tokens
            + if run_explorer {
                (EXPLORE_MAX_SUMMARY_CHARS as f64 / CHARS_PER_TOKEN).ceil() as usize
            } else {
                0
            },
    );
    let tier_out = if input.tier == "fast" {
        FAST_MAX_OUTPUT_TOKENS
    } else {
        DEEP_MAX_OUTPUT_TOKENS
    };
    let main_output = output_limit(&main_model, tier_out);
    let cache_write = if caching_enabled {
        main_input.min((MAX_RULES_CHARS as f64 / CHARS_PER_TOKEN).ceil() as usize)
    } else {
        0
    };
    let main_usage = RawUsage {
        input: Some(main_input.saturating_sub(cache_write) as f64),
        cache_write: Some(cache_write as f64),
        output: Some(main_output as f64),
        ..Default::default()
    };
    total += cost_usd(&main_model, main_usage)?;

    if ai_cfg.get("verify").and_then(Value::as_bool) != Some(false) {
        let verifier_model = resolve_model_for_provider(
            cfg_verifier.or(cfg_fast).or(cfg_model),
            input.provider,
            Some("fast"),
        );
        let verifier_input = effective_max_input.min(
            main_input.min((VERIFIER_MAX_EVIDENCE_CHARS as f64 / CHARS_PER_TOKEN).ceil() as usize)
                + (VERIFIER_CANDIDATES_CHARS as f64 / CHARS_PER_TOKEN).ceil() as usize,
        );
        let v_usage = RawUsage {
            input: Some(verifier_input as f64),
            output: Some(output_limit(&verifier_model, VERIFIER_MAX_OUTPUT_TOKENS) as f64),
            ..Default::default()
        };
        total += cost_usd(&verifier_model, v_usage)?;
    }

    Some(round6(total))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostCapDecision {
    pub tier: String,
    pub agentic: bool,
    pub initial_estimate_usd: Option<f64>,
    pub final_estimate_usd: Option<f64>,
    pub cap_usd: Option<f64>,
    pub downgraded: bool,
    pub still_over_cap: bool,
}

/// Applies `ai.maxCostUsdPerReview` as a worst-case downgrade threshold (never a hard abort).
pub fn apply_review_cost_cap(input: &EstimateReviewCostInput<'_>) -> CostCapDecision {
    let cap_usd = input
        .config
        .pointer("/ai/maxCostUsdPerReview")
        .and_then(Value::as_f64);
    let initial = cap_usd.and_then(|_| estimate_max_review_cost_usd(input));
    let mut tier = input.tier.to_owned();
    let mut agentic = input.agentic;
    let mut final_est = initial;

    if let Some(cap) = cap_usd {
        for next_agentic in [input.agentic, false] {
            if final_est.is_none_or(|est| est <= cap) {
                break;
            }
            let cand_in = EstimateReviewCostInput {
                tier: "fast",
                agentic: next_agentic,
                ..input.clone()
            };
            if let Some(cand_est) = estimate_max_review_cost_usd(&cand_in)
                && final_est.is_some_and(|cur| cand_est < cur)
            {
                tier = "fast".to_owned();
                agentic = next_agentic;
                final_est = Some(cand_est);
            }
        }
    }

    let still_over_cap = match (final_est, cap_usd) {
        (Some(est), Some(cap)) => est > cap,
        _ => false,
    };
    CostCapDecision {
        downgraded: tier != input.tier || agentic != input.agentic,
        tier,
        agentic,
        initial_estimate_usd: initial,
        final_estimate_usd: final_est,
        cap_usd,
        still_over_cap,
    }
}

fn is_centinela_review(review: &Value, bot_login: Option<&str>) -> bool {
    if review.get("submitted_at").and_then(Value::as_str).is_none() {
        return false;
    }
    let login = review.pointer("/user/login").and_then(Value::as_str);
    if let Some(expected) = bot_login {
        if login != Some(expected) {
            return false;
        }
    } else if review.pointer("/user/type").and_then(Value::as_str) != Some("Bot") {
        return false;
    }
    let body = review.get("body").and_then(Value::as_str).unwrap_or("");
    let lower = body.to_ascii_lowercase();
    (lower.contains("centinela") || lower.contains("<!-- centinela-ai"))
        && !body.contains(AI_MANUAL_MARKER)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoReviewQuota {
    pub allowed: bool,
    pub reason: Option<String>,
    pub in_last_hour: usize,
    pub total: usize,
}

/// Enforces per-PR hourly and total auto-review caps combining PR reviews and AI run timestamps.
pub fn check_auto_review_quota(
    reviews: &[Value],
    run_timestamps: &[i64],
    bot_login: Option<&str>,
    now_ms: i64,
    config: &Value,
) -> AutoReviewQuota {
    let max_per_hour = match config.pointer("/ai/maxAutoReviewsPerHour") {
        None => Some(4usize),
        Some(Value::Null) => None,
        Some(v) => v.as_u64().map(|n| n as usize),
    };
    let max_per_pr = match config.pointer("/ai/maxAutoReviewsPerPr") {
        None => Some(8usize),
        Some(Value::Null) => None,
        Some(v) => v.as_u64().map(|n| n as usize),
    };

    let review_ts: Vec<i64> = reviews
        .iter()
        .filter(|r| is_centinela_review(r, bot_login))
        .filter_map(|r| r.get("submitted_at").and_then(Value::as_str))
        .filter_map(parse_iso8601_ms)
        .collect();

    let mut unique = review_ts.clone();
    for &ts in run_timestamps {
        if !review_ts.iter().any(|&r| (r - ts).abs() <= 60_000) {
            unique.push(ts);
        }
    }
    let hour_ago = now_ms - 3_600_000;
    let in_last_hour = unique.iter().filter(|&&ts| ts >= hour_ago).count();
    let total = unique.len();

    if let Some(limit) = max_per_hour
        && in_last_hour >= limit
    {
        return AutoReviewQuota {
            allowed: false,
            reason: Some("hourly-limit".to_owned()),
            in_last_hour,
            total,
        };
    }
    if let Some(limit) = max_per_pr
        && total >= limit
    {
        return AutoReviewQuota {
            allowed: false,
            reason: Some("pr-limit".to_owned()),
            in_last_hour,
            total,
        };
    }
    AutoReviewQuota {
        allowed: true,
        reason: None,
        in_last_hour,
        total,
    }
}

pub fn format_usage_telemetry(
    model: &str,
    usage: Option<&RawUsage>,
    provider: Option<ProviderKind>,
    now_ms: i64,
) -> String {
    let Some(cost) = estimate_cost_usd(model, usage, provider.map(|p| p.as_str()), now_ms) else {
        return String::new();
    };
    let cache_part = if cost.cache_read > 0.0 || cost.cache_write > 0.0 {
        format!(
            ", cache {} read / {} write",
            cost.cache_read as u64, cost.cache_write as u64
        )
    } else {
        String::new()
    };
    let usd_part = cost
        .usd
        .map(|u| format!(" (~${u:.4})"))
        .unwrap_or_default();
    format!(
        "{} input, {} output{cache_part} tokens{usd_part}",
        cost.input as u64, cost.output as u64
    )
}
