//! Multi-provider AI pricing and telemetry boundary for Centinela (HTTP adapters land in Wave 3).

use centinela_core::bridge::{BridgeRequest, BridgeResponse};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;

/// UTC timestamp (milliseconds) for 2027-01-01T00:00:00Z when `gemini-3.8-flash` rates double.
pub const GEMINI_3_8_FLASH_DOUBLING_MS: i64 = 1_798_761_600_000;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RawUsage {
    pub input: Option<f64>,
    pub input_tokens: Option<f64>,
    pub output: Option<f64>,
    pub output_tokens: Option<f64>,
    #[serde(rename = "cacheRead")]
    pub cache_read: Option<f64>,
    pub cache_read_input_tokens: Option<f64>,
    #[serde(rename = "cacheWrite")]
    pub cache_write: Option<f64>,
    pub cache_creation_input_tokens: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostEstimate {
    pub usd: Option<f64>,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

#[derive(Clone, Copy)]
struct LongContextRate {
    over: f64,
    input: f64,
    output: f64,
}

#[derive(Clone, Copy)]
struct ScheduledRate {
    effective_from_ms: i64,
    input: f64,
    output: f64,
    cache_read: f64,
}

#[derive(Clone, Copy)]
struct RateSpec {
    input: f64,
    output: f64,
    cache_read: f64,
    long: Option<LongContextRate>,
    schedule: &'static [ScheduledRate],
}

struct CompiledRate {
    regex: Regex,
    spec: RateSpec,
}

const GEMINI_3_8_SCHEDULE: &[ScheduledRate] = &[ScheduledRate {
    effective_from_ms: GEMINI_3_8_FLASH_DOUBLING_MS,
    input: 1.5,
    output: 7.5,
    cache_read: 0.1,
}];

fn pricing_table() -> &'static [CompiledRate] {
    static TABLE: OnceLock<Vec<CompiledRate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let defs: &[(&str, RateSpec)] = &[
            (
                r"(?i)(?:fable|mythos)-5[-.]2",
                RateSpec { input: 8.0, output: 40.0, cache_read: 0.025, long: None, schedule: &[] },
            ),
            (
                r"(?i)(?:fable|mythos)-5[-.]1",
                RateSpec { input: 10.0, output: 50.0, cache_read: 0.025, long: None, schedule: &[] },
            ),
            (
                r"(?i)(?:fable|mythos)-5",
                RateSpec { input: 10.0, output: 50.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)opus-5[-.][56]",
                RateSpec { input: 4.0, output: 20.0, cache_read: 0.05, long: None, schedule: &[] },
            ),
            (
                r"(?i)opus-4(?:[-.]1|-0|-20\d{6}|[@:]|$)|3-opus",
                RateSpec { input: 15.0, output: 75.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)opus",
                RateSpec { input: 5.0, output: 25.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)sonnet-5[-.][56]",
                RateSpec { input: 2.0, output: 10.0, cache_read: 0.05, long: None, schedule: &[] },
            ),
            (
                r"(?i)sonnet-5",
                RateSpec { input: 2.0, output: 10.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)sonnet",
                RateSpec { input: 3.0, output: 15.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)haiku-5[-.]5",
                RateSpec {
                    input: 0.1,
                    output: 0.5,
                    cache_read: 0.1,
                    long: Some(LongContextRate { over: 100_000.0, input: 0.5, output: 2.5 }),
                    schedule: &[],
                },
            ),
            (
                r"(?i)haiku",
                RateSpec { input: 1.0, output: 5.0, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)gpt-4\.1-mini|gpt-4o-mini",
                RateSpec { input: 0.4, output: 1.6, cache_read: 0.5, long: None, schedule: &[] },
            ),
            (
                r"(?i)gpt-5|gpt-4\.1|gpt-4o",
                RateSpec { input: 2.5, output: 10.0, cache_read: 0.5, long: None, schedule: &[] },
            ),
            (
                r"(?i)gemini-3[-.]8-flash",
                RateSpec {
                    input: 0.75,
                    output: 3.75,
                    cache_read: 0.1,
                    long: None,
                    schedule: GEMINI_3_8_SCHEDULE,
                },
            ),
            // Gemini 4 cache-write billing starts 2027-01-12; revisit once final write rates publish.
            (
                r"(?i)gemini-4[-.]helium",
                RateSpec { input: 1.5, output: 7.5, cache_read: 0.1, long: None, schedule: &[] },
            ),
            (
                r"(?i)gemini.*flash-lite",
                RateSpec { input: 0.1, output: 0.4, cache_read: 0.25, long: None, schedule: &[] },
            ),
            (
                r"(?i)gemini.*flash",
                RateSpec { input: 0.3, output: 2.5, cache_read: 0.25, long: None, schedule: &[] },
            ),
            (
                r"(?i)gemini.*pro",
                RateSpec { input: 1.25, output: 10.0, cache_read: 0.25, long: None, schedule: &[] },
            ),
        ];
        defs.iter()
            .map(|(pat, spec)| CompiledRate {
                regex: Regex::new(pat).expect("valid built-in pricing regex"),
                spec: *spec,
            })
            .collect()
    })
}

fn clean_num(value: Option<f64>) -> f64 {
    match value {
        Some(v) if v.is_finite() => v,
        _ => 0.0,
    }
}

/// Estimates USD cost matching `src/lib/providers.mjs:estimateCostUsd` (including dated schedules).
pub fn estimate_cost_usd(
    model: &str,
    usage: Option<&RawUsage>,
    provider: Option<&str>,
    now_ms: i64,
) -> Option<CostEstimate> {
    let usage = usage?;
    let input = clean_num(usage.input.or(usage.input_tokens));
    let output = clean_num(usage.output.or(usage.output_tokens));
    let cache_read = clean_num(usage.cache_read.or(usage.cache_read_input_tokens));
    let cache_write = clean_num(usage.cache_write.or(usage.cache_creation_input_tokens));

    if provider == Some("github-models") {
        return Some(CostEstimate {
            usd: Some(0.0),
            input,
            output,
            cache_read,
            cache_write,
        });
    }

    let Some(entry) = pricing_table().iter().find(|r| r.regex.is_match(model)) else {
        return Some(CostEstimate {
            usd: None,
            input,
            output,
            cache_read,
            cache_write,
        });
    };

    let mut in_rate = entry.spec.input;
    let mut out_rate = entry.spec.output;
    let mut cache_read_mult = entry.spec.cache_read;
    for sched in entry.spec.schedule {
        if now_ms >= sched.effective_from_ms {
            in_rate = sched.input;
            out_rate = sched.output;
            cache_read_mult = sched.cache_read;
        }
    }
    if let Some(long) = entry.spec.long
        && input + cache_read + cache_write > long.over
    {
        in_rate = long.input;
        out_rate = long.output;
    }

    let usd = (input * in_rate
        + cache_write * in_rate * 1.25
        + cache_read * in_rate * cache_read_mult
        + output * out_rate)
        / 1_000_000.0;

    Some(CostEstimate {
        usd: Some(usd),
        input,
        output,
        cache_read,
        cache_write,
    })
}

#[derive(Debug, Deserialize)]
struct EstimateCostInput {
    #[serde(default)]
    model: String,
    usage: Option<RawUsage>,
    provider: Option<String>,
    now: i64,
}

/// Dispatches `centinela-ai` JSON parity bridge operations.
pub fn dispatch_ai(req: &BridgeRequest) -> Option<BridgeResponse> {
    if req.op != "estimate_cost_usd" {
        return None;
    }
    let input: EstimateCostInput = match serde_json::from_value(req.input.clone()) {
        Ok(v) => v,
        Err(e) => return Some(BridgeResponse::err(e.to_string())),
    };
    let result = estimate_cost_usd(
        &input.model,
        input.usage.as_ref(),
        input.provider.as_deref(),
        input.now,
    );
    Some(BridgeResponse::ok(json!(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_3_8_flash_doubles_at_2027_utc_boundary() {
        let usage = RawUsage {
            input: Some(1_000_000.0),
            output: Some(1_000_000.0),
            cache_read: Some(1_000_000.0),
            ..Default::default()
        };
        let pre = estimate_cost_usd(
            "gemini-3.8-flash",
            Some(&usage),
            Some("gemini"),
            GEMINI_3_8_FLASH_DOUBLING_MS - 1,
        )
        .unwrap();
        let post = estimate_cost_usd(
            "gemini-3.8-flash",
            Some(&usage),
            Some("gemini"),
            GEMINI_3_8_FLASH_DOUBLING_MS,
        )
        .unwrap();
        assert!((pre.usd.unwrap() - 4.575).abs() < 1e-12);
        assert!((post.usd.unwrap() - 9.15).abs() < 1e-12);
    }

    #[test]
    fn gemini_4_helium_prices_at_1_50_and_7_50() {
        let usage = RawUsage {
            input: Some(1_000_000.0),
            output: Some(1_000_000.0),
            cache_read: Some(1_000_000.0),
            ..Default::default()
        };
        let res = estimate_cost_usd("gemini-4-helium", Some(&usage), Some("gemini"), 0).unwrap();
        assert!((res.usd.unwrap() - 9.15).abs() < 1e-12);
    }
}
