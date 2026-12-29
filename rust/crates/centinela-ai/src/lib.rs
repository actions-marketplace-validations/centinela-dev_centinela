//! Multi-provider LLM HTTP adapters, WIF, SSE streaming, pricing, budgets, explorer, and verifier.

pub mod budget;
pub mod conversation;
pub mod issues;
pub mod learnings;
pub mod providers;
pub mod review;

pub use centinela_core::pricing::{
    CostEstimate, GEMINI_3_8_FLASH_DOUBLING_MS, RawUsage, estimate_cost_usd,
};

use centinela_core::bridge::{BridgeRequest, BridgeResponse};
use serde::Deserialize;
use serde_json::json;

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
    fn other_openai_models_price_at_their_list_rates() {
        for (model, input, cached, output) in [
            ("gpt-6.1-sol", 2.0, 0.1, 10.0),
            ("gpt-6-sol", 2.0, 0.2, 10.0),
            ("gpt-6.1-terra", 1.0, 0.05, 5.0),
            ("gpt-5.6-sol", 5.0, 0.5, 30.0),
            ("gpt-5.5-pro", 30.0, 30.0, 180.0),
            ("gpt-5.5", 5.0, 0.5, 30.0),
            ("gpt-5", 2.5, 1.25, 10.0),
            ("gpt-4.1", 2.0, 0.5, 8.0),
            ("gpt-4.1-mini", 0.4, 0.1, 1.6),
            ("gpt-4o-mini", 0.15, 0.075, 0.6),
        ] {
            let usage = RawUsage {
                input: Some(100_000.0),
                output: Some(100_000.0),
                cache_read: Some(100_000.0),
                ..Default::default()
            };
            let usd = estimate_cost_usd(model, Some(&usage), Some("openai"), 0).unwrap().usd.unwrap();
            assert!((usd - (input + cached + output) / 10.0).abs() < 1e-9, "{model}: {usd}");
        }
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
