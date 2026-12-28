//! OpenAI Responses adapter, its routing against chat completions, and the live provider defaults.

use centinela_ai::budget::{EstimateReviewCostInput, estimate_max_review_cost_usd};
use centinela_ai::providers::{
    AiError, ModelAuth, ModelClient, ModelRequest, ProviderEnv, ProviderKind,
    provider_capabilities, resolve_model_for_provider, resolve_provider, retired_provider_setting,
};
use centinela_ai::review::{
    AiFinding, BuildPromptInput, BuiltPrompt, PrContext, build_prompt, explore_context,
    verify_findings,
};
use centinela_core::config::resolve_config;
use centinela_core::pricing::{RawUsage, estimate_cost_usd};
use centinela_github::client::GitHubClient;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// An OpenAI client on the mock server, whose URL alone would select chat completions.
fn client_at(srv: &MockServer, responses_api: bool) -> ModelClient {
    let auth = ModelAuth::ApiKey("oai-key".to_owned());
    ModelClient::new(ProviderKind::OpenAi, format!("{}/v1/", srv.uri()), auth)
        .with_responses_api(responses_api)
}

async fn openai_answering(template: ResponseTemplate) -> (MockServer, ModelClient) {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("authorization", "Bearer oai-key"))
        .respond_with(template)
        .mount(&srv)
        .await;
    let client = client_at(&srv, true);
    (srv, client)
}

fn ask(text: &str) -> ModelRequest {
    ModelRequest {
        model: "gpt-6-luna".to_owned(),
        max_tokens: 64_000,
        messages: vec![json!({ "role": "user", "content": text })],
        ..Default::default()
    }
}

fn pr() -> PrContext {
    PrContext {
        number: 5,
        title: "feat: login".to_owned(),
        body: String::new(),
        base_sha: "base1".to_owned(),
        base_ref: "main".to_owned(),
        head_sha: "head1".to_owned(),
    }
}

fn prompt(pr: &PrContext, config: &Value) -> BuiltPrompt {
    build_prompt(&BuildPromptInput {
        pr,
        files: &[],
        unchanged_files: &[],
        rules: &[],
        path_instructions: &[],
        learnings: &[],
        glossary: &[],
        existing_reviews: &[],
        ci_failures: &[],
        linked_issues: &[],
        explored_context: "",
        contents: &BTreeMap::new(),
        related: &BTreeMap::new(),
        stack: &[],
        language: "en",
        max_input_tokens: None,
        config,
    })
}

fn message(text: &str) -> Value {
    json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": text }] })
}

async fn bodies(srv: &MockServer) -> Vec<Value> {
    let sent = srv.received_requests().await.unwrap();
    sent.iter().map(|r| r.body_json().unwrap()).collect()
}

fn env(pairs: &[(&str, &str)]) -> ProviderEnv {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    ProviderEnv::from_map(&map)
}

#[tokio::test]
async fn only_openai_itself_gets_the_responses_api() {
    for (base, responses) in [
        (None, true),
        (Some(""), true),
        (Some("https://api.openai.com/v1"), true),
        (Some("https://api.openai.com/v1/"), true),
        (Some("https://API.OpenAI.com/v1"), true),
        (Some("https://openrouter.ai/api/v1"), false),
        (Some("http://localhost:11434/v1/"), false),
        (Some("https://eu.api.openai.com/v1"), true),
        (Some("https://us.api.openai.com/v1/"), true),
        (Some("http://api.openai.com/v1"), false),
        (Some("https://api.openai.com.example.test/v1"), false),
        (Some("https://eu.api.openai.com.example.test/v1"), false),
        (Some("https://notapi.openai.com/v1"), false),
        (Some("https://api.openai.com@example.test/v1"), false),
        (Some("https://example.test/api.openai.com/v1"), false),
        (Some("not a url"), false),
    ] {
        let mut pairs = vec![("OPENAI_API_KEY", "k")];
        pairs.extend(base.map(|b| ("OPENAI_BASE_URL", b)));
        let client = ModelClient::from_env(&env(&pairs), None).await.unwrap();
        assert_eq!(client.uses_responses_api(), responses, "base={base:?}");
    }
}

#[tokio::test]
async fn each_route_calls_its_own_endpoint() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed", "output": [message("from responses")]
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{ "finish_reason": "stop", "message": { "content": "from chat" } }]
        })))
        .mount(&srv)
        .await;

    for (responses_api, expected) in [(true, "from responses"), (false, "from chat")] {
        let resp = client_at(&srv, responses_api).create(&ask("hi")).await.unwrap();
        assert_eq!(resp.first_text(), Some(expected));
    }
    let mut with_tools = ask("hi");
    with_tools.tools = vec![json!({ "name": "read_file", "input_schema": { "type": "object" } })];
    client_at(&srv, false).create(&with_tools).await.unwrap();
    let sent = bodies(&srv).await;
    assert_eq!(sent[2]["reasoning_effort"], "none");
    assert!(sent[1].get("reasoning_effort").is_none());
    assert_eq!(sent[0]["store"], false);
    assert!(sent[1].get("store").is_none(), "compatible servers get the plain chat request");
    assert!(sent[1].get("messages").is_some());
}

#[tokio::test]
async fn responses_request_and_answer_follow_the_documented_shapes() {
    let (srv, client) = openai_answering(ResponseTemplate::new(200).set_body_json(json!({
        "status": "completed",
        "model": "gpt-6-luna-2026-10-01",
        "output": [
            { "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc" },
            { "type": "message", "role": "assistant", "phase": "commentary",
              "content": [{ "type": "output_text", "text": "Let me check." }] },
            { "type": "message", "role": "assistant", "phase": "final_answer",
              "content": [{ "type": "output_text", "text": "{\"ok\":true}" }] }
        ],
        "usage": {
            "input_tokens": 12_000,
            "input_tokens_details": { "cached_tokens": 4_000, "cache_write_tokens": 7_000 },
            "output_tokens": 500,
            "output_tokens_details": { "reasoning_tokens": 300 }
        }
    })))
    .await;
    let resp = client
        .create(&ModelRequest {
            system: Some(json!([{ "type": "text", "text": "Be brief." }])),
            effort: Some("max".to_owned()),
            tools: vec![json!({
                "name": "read_file",
                "description": "Reads a file",
                "input_schema": { "type": "object", "properties": { "path": { "type": "string" } } }
            })],
            output_schema: Some(json!({
                "type": "object",
                "properties": { "ok": { "type": "boolean" }, "note": { "type": "string" } },
                "required": ["ok"]
            })),
            ..ask("review this")
        })
        .await
        .unwrap();

    assert_eq!(
        bodies(&srv).await[0],
        json!({
            "model": "gpt-6-luna",
            "store": false,
            "instructions": "Be brief.",
            "input": [{ "role": "user", "content": "review this" }],
            "max_output_tokens": 32_000,
            "reasoning": { "effort": "max" },
            "tools": [{
                "type": "function",
                "name": "read_file",
                "description": "Reads a file",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } },
                "strict": false
            }],
            "text": { "format": {
                "type": "json_schema",
                "name": "centinela_output",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": {
                        "ok": { "type": "boolean" },
                        "note": { "type": ["string", "null"] }
                    },
                    "required": ["ok", "note"],
                    "additionalProperties": false
                }
            } }
        })
    );
    assert_eq!(resp.model, "gpt-6-luna-2026-10-01");
    assert_eq!(resp.stop_reason, "end_turn");
    assert_eq!(resp.first_text(), Some("{\"ok\":true}"));
    assert_eq!(resp.usage.input_tokens, 1_000);
    assert_eq!(resp.usage.cache_read_input_tokens, 4_000);
    assert_eq!(resp.usage.cache_creation_input_tokens, 7_000);
    assert_eq!(resp.usage.output_tokens, 500);

    let cost = estimate_cost_usd(
        &resp.model,
        Some(&RawUsage {
            input: Some(1_000.0),
            cache_read: Some(4_000.0),
            cache_write: Some(7_000.0),
            output: Some(500.0),
            ..Default::default()
        }),
        Some("openai"),
        0,
    )
    .unwrap();
    let expected = (1_000.0 * 0.1 + 4_000.0 * 0.01 + 7_000.0 * 0.125 + 500.0 * 0.5) / 1e6;
    assert!((cost.usd.unwrap() - expected).abs() < 1e-12);
}

#[tokio::test]
async fn the_explorer_replays_every_output_item_with_its_tool_results() {
    let srv = MockServer::start().await;
    let turn = json!([
        { "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc-1" },
        { "type": "function_call", "id": "fc_1", "call_id": "call_9", "name": "read_file",
          "arguments": "{\"path\":\"src/auth.ts\",\"ref\":\"base\"}", "status": "completed" }
    ]);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "status": "completed", "output": turn })),
        )
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed", "output": [message("auth.ts defines check()")]
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/repos/o/r/contents/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("export function check() {}\n"))
        .mount(&srv)
        .await;
    let gh = GitHubClient::with_base_url("t", "o/r", "centinela", srv.uri()).unwrap();
    let pr = pr();
    let config = resolve_config(&json!({})).unwrap();
    let prompt = prompt(&pr, &config);
    let model = client_at(&srv, true);
    let explored = explore_context(&model, &prompt, &gh, &pr, &[], &config, "deep").await;

    assert_eq!(explored.steps, 1);
    assert_eq!(explored.context, "auth.ts defines check()");
    let sent: Vec<Value> = srv
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v1/responses")
        .map(|r| r.body_json().unwrap())
        .collect();
    let input = sent[1]["input"].as_array().unwrap();
    assert_eq!(input[1..3], turn.as_array().unwrap()[..]);
    assert_eq!(input[3]["type"], "function_call_output");
    assert_eq!(input[3]["call_id"], "call_9");
    assert!(input[3]["output"].as_str().unwrap().contains("check()"));
    assert_eq!(input.len(), 4);
    assert_eq!(sent[0]["reasoning"]["effort"], "low");
    assert_eq!(sent[0]["max_output_tokens"], 25_000);
    assert_eq!(explored.error, None);
}

#[tokio::test]
async fn refused_and_truncated_answers_are_reported() {
    let refusal = json!({ "type": "message", "content": [{ "type": "refusal", "refusal": "No." }] });
    let call = json!({ "type": "function_call", "call_id": "c", "name": "read_file", "arguments": "{\"pa" });
    for (body, expected) in [
        (json!({ "status": "completed", "output": [refusal] }), "refusal"),
        (
            json!({ "status": "incomplete", "incomplete_details": { "reason": "content_filter" }, "output": [] }),
            "refusal",
        ),
        (
            json!({ "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "output": [message("{\"a")] }),
            "max_tokens",
        ),
        (
            json!({ "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "output": [call] }),
            "max_tokens",
        ),
    ] {
        let (_srv, client) =
            openai_answering(ResponseTemplate::new(200).set_body_json(&body)).await;
        let resp = client.create(&ask("x")).await.unwrap();
        assert_eq!(resp.stop_reason, expected, "{body}");
    }
}

#[tokio::test]
async fn failed_responses_http_errors_and_timeouts_are_errors() {
    let (_srv, client) = openai_answering(ResponseTemplate::new(200).set_body_json(json!({
        "status": "failed",
        "error": { "code": "server_error", "message": "try later" },
        "output": [],
        "usage": {
            "input_tokens": 100, "input_tokens_details": { "cached_tokens": 40 }, "output_tokens": 7
        }
    })))
    .await;
    let err = client.create(&ask("x")).await.unwrap_err();
    let usage = err.usage().unwrap();
    assert_eq!((usage.input_tokens, usage.cache_read_input_tokens, usage.output_tokens), (60, 40, 7));
    let (pr, config) = (pr(), resolve_config(&json!({})).unwrap());
    let gh = GitHubClient::with_base_url("t", "o/r", "centinela", "http://localhost:1").unwrap();
    let explored =
        explore_context(&client, &prompt(&pr, &config), &gh, &pr, &[], &config, "deep").await;
    assert_eq!(explored.usages.as_slice(), std::slice::from_ref(usage));
    let err = err.to_string();
    assert!(err.contains("failed") && err.contains("server_error: try later"), "{err}");

    let (_srv, client) =
        openai_answering(ResponseTemplate::new(429).set_body_string("slow down")).await;
    let err = client.create(&ask("x")).await.unwrap_err().to_string();
    assert_eq!(err, "centinela: openai API failed with 429: slow down");

    let (_srv, client) = openai_answering(
        ResponseTemplate::new(200)
            .set_body_json(json!({ "status": "completed", "output": [] }))
            .set_delay(Duration::from_secs(5)),
    )
    .await;
    let client = client.with_timeout(Duration::from_millis(100));
    let err = client.create(&ask("x")).await.unwrap_err();
    assert!(matches!(err, AiError::Transport(_)), "{err}");
}

#[tokio::test]
async fn github_models_is_rejected_instead_of_replaced() {
    let other = ("ANTHROPIC_API_KEY", "k");
    let token = ("GITHUB_MODELS_TOKEN", "t");
    let from_env = ("CENTINELA_AI_PROVIDER", " GitHub-Models ");
    for (pairs, pin, names) in [
        (vec![other, token], Some("github-models"), "ai.provider"),
        (vec![other, token, from_env], None, "CENTINELA_AI_PROVIDER"),
        (vec![other, from_env], Some("auto"), "CENTINELA_AI_PROVIDER"),
        (vec![token], None, "GITHUB_MODELS_TOKEN"),
        (vec![token, ("CENTINELA_AI_PROVIDER", "auto")], Some("auto"), "GITHUB_MODELS_TOKEN"),
    ] {
        let env = env(&pairs);
        let err = ModelClient::from_env(&env, pin).await.unwrap_err().to_string();
        assert!(err.contains(names), "{err}");
        assert!(err.ends_with("supported providers: auto, anthropic, openai, gemini"), "{err}");
    }

    // A leftover token or variable is harmless once another provider is really selected.
    let env = env(&[other, token, from_env]);
    assert_eq!(retired_provider_setting(&env, Some("anthropic")), None);
    assert_eq!(resolve_provider(&env, Some("anthropic")), Some(ProviderKind::Anthropic));
    let err = resolve_config(&json!({ "ai": { "provider": "github-models" } })).unwrap_err();
    assert!(err.contains("supported providers: auto, anthropic, openai, gemini"), "{err}");
}

#[test]
fn default_models_are_live_and_priced() {
    for (provider, deep, fast) in [
        (ProviderKind::OpenAi, ("gpt-6.2-sol", 2.0, 10.0, 0.1), ("gpt-6-luna", 0.1, 0.5, 0.01)),
        (
            ProviderKind::Gemini,
            ("gemini-3.8-flash", 0.75, 3.75, 0.075),
            ("gemini-3.5-flash-lite", 0.3, 2.5, 0.03),
        ),
    ] {
        let caps = provider_capabilities(provider);
        assert_eq!((caps.default_model, caps.default_fast_model), (deep.0, fast.0));
        for (model, input, output, cached) in [deep, fast] {
            for (usage, rate) in [
                (RawUsage { input: Some(1e5), ..Default::default() }, input),
                (RawUsage { output: Some(1e5), ..Default::default() }, output),
                (RawUsage { cache_read: Some(1e5), ..Default::default() }, cached),
            ] {
                let usd = estimate_cost_usd(model, Some(&usage), Some(provider.as_str()), 0)
                    .and_then(|c| c.usd)
                    .unwrap();
                assert!((usd - rate / 10.0).abs() < 1e-9, "{model}: {usd} vs {rate}");
            }
        }
    }
    // Long-context rates apply above 272K input tokens.
    let long = RawUsage { input: Some(300_000.0), output: Some(1_000.0), ..Default::default() };
    for (model, expected) in [("gpt-6.2-sol", 1.215), ("gpt-6-luna", 0.06075)] {
        let usd = estimate_cost_usd(model, Some(&long), None, 0).and_then(|c| c.usd).unwrap();
        assert!((usd - expected).abs() < 1e-9, "{model}: {usd}");
    }
    // The fast default keeps its tier when another provider takes over.
    assert_eq!(
        resolve_model_for_provider(Some("gpt-6-luna"), Some(ProviderKind::Gemini), None),
        "gemini-3.5-flash-lite"
    );
}

#[tokio::test]
async fn gemini_tool_results_carry_the_id_of_their_call() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{ "finishReason": "STOP", "content": { "parts": [
                { "functionCall": { "id": "fc-7", "name": "read_file", "args": {} } },
                { "functionCall": { "name": "search_code", "args": {} } }
            ] } }]
        })))
        .mount(&srv)
        .await;
    let client = ModelClient::new(
        ProviderKind::Gemini,
        srv.uri(),
        ModelAuth::ApiKey("k".to_owned()),
    );
    let first = client.create(&ask("x")).await.unwrap();
    let results: Vec<Value> = first
        .content
        .iter()
        .map(|b| json!({ "type": "tool_result", "tool_use_id": b["id"], "content": "out" }))
        .collect();
    let mut second = ask("x");
    second.messages.push(json!({ "role": "assistant", "content": first.content }));
    second.messages.push(json!({ "role": "user", "content": results }));
    client.create(&second).await.unwrap();

    let sent = &bodies(&srv).await[1]["contents"];
    assert_eq!(sent[1]["parts"][0]["functionCall"]["id"], "fc-7");
    assert_eq!(sent[2]["parts"][0]["functionResponse"]["id"], "fc-7");
    assert_eq!(sent[2]["parts"][0]["functionResponse"]["name"], "read_file");
    assert!(sent[2]["parts"][1]["functionResponse"].get("id").is_none());
}

#[tokio::test]
async fn every_parallel_tool_call_gets_a_result() {
    let calls: Vec<Value> = (0..6)
        .map(|i| json!({ "type": "tool_use", "id": format!("t{i}"), "name": "nope", "input": {} }))
        .collect();
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "claude-sonnet-5-5", "stop_reason": "tool_use", "content": calls,
            "usage": { "input_tokens": 10, "output_tokens": 5 }
        })))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&srv)
        .await;
    let gh = GitHubClient::with_base_url("t", "o/r", "centinela", srv.uri()).unwrap();
    let (pr, config) = (pr(), resolve_config(&json!({})).unwrap());
    let auth = ModelAuth::ApiKey("k".to_owned());
    let model = ModelClient::new(ProviderKind::Anthropic, srv.uri(), auth);
    let explored =
        explore_context(&model, &prompt(&pr, &config), &gh, &pr, &[], &config, "deep").await;

    let sent = bodies(&srv).await;
    let results = sent[1]["messages"][2]["content"].as_array().unwrap();
    let ids: Vec<&str> = results.iter().map(|r| r["tool_use_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["t0", "t1", "t2", "t3", "t4", "t5"]);
    let skipped = |r: &&Value| r["content"].as_str().unwrap().starts_with("Skipped");
    assert_eq!(results.iter().filter(skipped).count(), 2);
    assert_eq!(explored.steps, 4);
    assert!(sent[0].get("output_config").is_none(), "Anthropic keeps its default effort");

    // The failed second call keeps what the first one cost.
    assert_eq!(explored.usages.len(), 1);
    assert_eq!(explored.context, "");
    assert!(explored.error.unwrap().contains("boom"));
}

#[tokio::test]
async fn unusable_explorer_and_verifier_answers_are_reported() {
    let (pr, config) = (pr(), resolve_config(&json!({})).unwrap());
    let prompt = prompt(&pr, &config);
    let finding: AiFinding = serde_json::from_value(json!({
        "file": "a.ts", "startLine": 0, "line": 1, "category": "correctness",
        "severity": "suggestion", "title": "t", "detail": "d", "suggestion": ""
    }))
    .unwrap();
    let drop_it = r#"{"decisions":[{"index":0,"keep":false,"reason":"r","severity":"suggestion"}]}"#;
    let refusal = json!({ "type": "message", "content": [
        { "type": "output_text", "text": drop_it }, { "type": "refusal", "refusal": "No." }
    ] });
    let truncated = json!({ "reason": "max_output_tokens" });
    for (body, error, kept) in [
        (json!({ "status": "completed", "output": [message(drop_it)] }), None, 0),
        (json!({ "status": "completed", "output": [message("oops")] }), Some("unreadable"), 1),
        (json!({ "status": "completed", "output": [refusal] }), Some("refusal"), 1),
        (
            json!({ "status": "incomplete", "incomplete_details": truncated, "output": [] }),
            Some("truncated"),
            1,
        ),
    ] {
        let (srv, client) =
            openai_answering(ResponseTemplate::new(200).set_body_json(&body)).await;
        let audit = verify_findings(
            &client,
            &prompt,
            std::slice::from_ref(&finding),
            &[],
            &BTreeMap::new(),
            &[],
            &[],
            "",
            &config,
        )
        .await
        .unwrap();
        assert_eq!((audit.error, audit.findings.len()), (error, kept), "{body}");
        assert_eq!(bodies(&srv).await[0]["max_output_tokens"], 25_000);

        let gh = GitHubClient::with_base_url("t", "o/r", "centinela", srv.uri()).unwrap();
        let explored = explore_context(&client, &prompt, &gh, &pr, &[], &config, "deep").await;
        let ended_badly = matches!(error, Some("refusal" | "truncated"));
        assert_eq!(explored.error.is_some(), ended_badly, "{body}");
    }
}

#[tokio::test]
async fn older_models_and_compatible_servers_keep_the_lower_limits() {
    let answer = json!({
        "status": "completed",
        "output": [message("ok")],
        "choices": [{ "finish_reason": "stop", "message": { "content": "ok" } }],
        "usage": {
            "prompt_tokens": 100,
            "prompt_tokens_details": { "cached_tokens": 30, "cache_write_tokens": 50 }
        }
    });
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(&srv)
        .await;
    for (model, responses_api, limit) in [
        ("gpt-6.2-sol", true, 32_000),
        ("gpt-5.6-terra", true, 32_000),
        ("gpt-5.5", true, 16_384),
        ("gpt-5-2025-08-07", true, 16_384),
        ("gpt-4.1", true, 16_384),
        ("gpt-6.2-sol", false, 16_384),
    ] {
        let req = ModelRequest {
            model: model.to_owned(),
            effort: Some("xhigh".to_owned()),
            ..ask("x")
        };
        let resp = client_at(&srv, responses_api).create(&req).await.unwrap();
        let sent = bodies(&srv).await.pop().unwrap();
        let field = if responses_api { "max_output_tokens" } else { "max_completion_tokens" };
        assert_eq!(sent[field], limit, "{model}");
        assert_eq!(sent.get("reasoning").is_some(), limit == 32_000, "{model}");
        if !responses_api {
            assert_eq!(resp.usage.input_tokens, 20);
            assert_eq!(resp.usage.cache_read_input_tokens, 30);
            assert_eq!(resp.usage.cache_creation_input_tokens, 50);
        }
    }
}

#[test]
fn the_worst_case_estimate_covers_cache_writes_and_reasoning() {
    let estimate = |ai: Value, responses_api: bool| {
        let config = resolve_config(&json!({ "ai": ai })).unwrap();
        estimate_max_review_cost_usd(&EstimateReviewCostInput {
            prompt_tokens: 100_000,
            config: &config,
            provider: Some(ProviderKind::OpenAi),
            responses_api,
            tier: "deep",
            agentic: false,
            max_input_tokens: 180_000,
            now_ms: 0,
        })
        .unwrap()
    };
    // Input at 1.25x the $2 rate, plus the $10 output rate over the limit really sent.
    let review = json!({ "verify": false });
    assert!((estimate(review.clone(), true) - (0.25 + 0.32)).abs() < 1e-9);
    assert!((estimate(review, false) - (0.25 + 0.16384)).abs() < 1e-9);
    // gpt-4.1 writes no billed cache: $2.50 in, $10 out.
    let older = json!({ "verify": false, "model": "gpt-4.1" });
    assert!((estimate(older, true) - (0.25 + 0.16384)).abs() < 1e-9);

    let verified = estimate(json!({}), true) - estimate(json!({ "verify": false }), true);
    let expected = ((60_000.0_f64 / 2.3).ceil() + (30_000.0_f64 / 2.3).ceil()) * 0.125 / 1e6
        + 25_000.0 * 0.5 / 1e6;
    assert!((verified - expected).abs() < 2e-6, "{verified} vs {expected}");
}

#[tokio::test]
async fn a_redirect_never_carries_the_key_or_the_diff_to_another_host() {
    let elsewhere = MockServer::start().await;
    let gateway = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{}/x", elsewhere.uri())),
        )
        .mount(&gateway)
        .await;
    for provider in [ProviderKind::Anthropic, ProviderKind::Gemini, ProviderKind::OpenAi] {
        let auth = ModelAuth::ApiKey("secret".to_owned());
        let client = ModelClient::new(provider, gateway.uri(), auth);
        let err = client.create(&ask("diff")).await.unwrap_err().to_string();
        assert!(err.contains("307"), "{err}");
    }
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}
