//! OpenAI Responses adapter, its routing against chat completions, and the live provider defaults.

use centinela_ai::providers::{
    AiError, ModelAuth, ModelClient, ModelRequest, ProviderEnv, ProviderKind,
    provider_capabilities, resolve_model_for_provider, resolve_provider, retired_provider_setting,
};
use centinela_ai::review::{BuildPromptInput, PrContext, build_prompt, explore_context};
use centinela_core::config::resolve_config;
use centinela_core::pricing::{RawUsage, estimate_cost_usd};
use centinela_github::client::GitHubClient;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A client whose base URL names `host`, with that host resolved to the mock server.
fn client_at(srv: &MockServer, host: &str, suffix: &str) -> ModelClient {
    let http = reqwest::Client::builder()
        .no_proxy()
        .resolve(host, *srv.address())
        .build()
        .unwrap();
    ModelClient::new(
        ProviderKind::OpenAi,
        format!("http://{host}:{}/v1{suffix}", srv.address().port()),
        ModelAuth::ApiKey("oai-key".to_owned()),
    )
    .with_http(http)
}

async fn openai_answering(template: ResponseTemplate) -> (MockServer, ModelClient) {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("authorization", "Bearer oai-key"))
        .respond_with(template)
        .mount(&srv)
        .await;
    let client = client_at(&srv, "api.openai.com", "");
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
        (Some("https://api.openai.com.example.test/v1"), false),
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

    for (host, suffix, expected) in [
        ("api.openai.com", "", "from responses"),
        ("api.openai.com", "/", "from responses"),
        ("openrouter.ai", "", "from chat"),
        ("openrouter.ai", "/", "from chat"),
        ("api.openai.com.example.test", "", "from chat"),
    ] {
        let resp = client_at(&srv, host, suffix).create(&ask("hi")).await.unwrap();
        assert_eq!(resp.first_text(), Some(expected), "host={host} suffix={suffix}");
    }
    let mut with_tools = ask("hi");
    with_tools.tools = vec![json!({ "name": "read_file", "input_schema": { "type": "object" } })];
    client_at(&srv, "openrouter.ai", "").create(&with_tools).await.unwrap();
    let sent = bodies(&srv).await;
    assert_eq!(sent[5]["reasoning_effort"], "none");
    assert!(sent[2].get("reasoning_effort").is_none());
    assert_eq!(sent[0]["store"], false);
    assert!(sent[2].get("store").is_none(), "compatible servers get the plain chat request");
    assert!(sent[2].get("messages").is_some());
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
            "max_output_tokens": 16_384,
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
    let pr = PrContext {
        number: 5,
        title: "feat: login".to_owned(),
        body: String::new(),
        base_sha: "base1".to_owned(),
        base_ref: "main".to_owned(),
        head_sha: "head1".to_owned(),
    };
    let config = resolve_config(&json!({})).unwrap();
    let prompt = build_prompt(&BuildPromptInput {
        pr: &pr,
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
        config: &config,
    });
    let model = client_at(&srv, "api.openai.com", "");
    let explored = explore_context(&model, &prompt, &gh, &pr, &[], &config, "deep")
        .await
        .unwrap();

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
        "output": []
    })))
    .await;
    let err = client.create(&ask("x")).await.unwrap_err().to_string();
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
