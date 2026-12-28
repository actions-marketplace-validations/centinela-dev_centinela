//! Local-first MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
//!
//! Exposes deterministic Centinela review, tree-sitter symbol/caller context graph,
//! config validation, and repository diagnostics directly to coding agents.

use crate::doctor::diagnose_repo;
use crate::review::{GitLocalSource, format_review_output, review_local_repo};
use centinela_context::{ChangedFileLines, ContextGraph, LanguageId};
use centinela_core::config::parse_config_with_warn;
use centinela_core::core::added_lines;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_GRAPH_FILE_BYTES: usize = 256 * 1024;
const DEFAULT_MAX_GRAPH_FILES: usize = 300;

fn tool_definitions() -> Value {
    json!([
        {
            "name": "centinela_review",
            "description": "Run Centinela deterministic pre-PR code review on local git changes (worktree, --staged, or --base <ref>).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Repository directory (defaults to current working directory)." },
                    "staged": { "type": "boolean", "description": "Review only staged index changes." },
                    "base": { "type": "string", "description": "Review changes against a base git ref (e.g. main)." },
                    "config": { "type": "string", "description": "Optional path to a centinela.json config file." },
                    "format": { "type": "string", "enum": ["json", "text", "prompt"], "description": "Output format (defaults to json)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "centinela_context_graph",
            "description": "Build a fast embedded tree-sitter symbol and caller/callee impact graph for local git changes or specified files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Repository directory (defaults to current working directory)." },
                    "staged": { "type": "boolean", "description": "Analyze staged diff lines instead of uncommitted worktree diff." },
                    "base": { "type": "string", "description": "Analyze diff against a base git ref." },
                    "files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional explicit relative file paths to compute impact for instead of git diff."
                    },
                    "maxFiles": { "type": "integer", "minimum": 1, "maximum": 2000 },
                    "maxCallers": { "type": "integer", "minimum": 1, "maximum": 200 },
                    "maxRelated": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "centinela_check_config",
            "description": "Validate a .github/centinela.json config file and report any ReDoS or schema warnings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Config file path (defaults to .github/centinela.json)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "centinela_doctor",
            "description": "Run local Centinela repository and environment diagnostics without printing secrets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Repository directory (defaults to current working directory)." },
                    "config": { "type": "string", "description": "Optional config file path." },
                    "repo": { "type": "string", "description": "Optional owner/name override for event policy checks." },
                    "offline": { "type": "boolean", "description": "Skip GitHub API checks (defaults to true in MCP mode)." }
                },
                "additionalProperties": false
            }
        }
    ])
}

fn build_context_graph_for_repo(args: &Value) -> Result<Value, String> {
    let dir_str = args
        .get("dir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(".");
    let staged = args.get("staged").and_then(Value::as_bool) == Some(true);
    let base = args.get("base").and_then(Value::as_str).filter(|s| !s.is_empty());
    if staged && base.is_some() {
        return Err("pass either staged or base, not both".into());
    }
    let max_files = args
        .get("maxFiles")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_MAX_GRAPH_FILES, |v| (v as usize).clamp(1, 2000));
    let max_callers = args
        .get("maxCallers")
        .and_then(Value::as_u64)
        .map_or(40, |v| (v as usize).clamp(1, 200));
    let max_related = args
        .get("maxRelated")
        .and_then(Value::as_u64)
        .map_or(20, |v| (v as usize).clamp(1, 100));

    let source = GitLocalSource::open(Path::new(dir_str), staged, base)?;
    let explicit_files: Vec<String> = args
        .get("files")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let changes: Vec<ChangedFileLines> = if !explicit_files.is_empty() {
        explicit_files
            .into_iter()
            .map(|file| ChangedFileLines {
                file,
                lines: Vec::new(),
            })
            .collect()
    } else {
        source
            .pull_files()?
            .into_iter()
            .filter(|f| f.status != "removed")
            .map(|f| ChangedFileLines {
                file: f.filename,
                lines: added_lines(f.patch.as_deref())
                    .into_iter()
                    .map(|l| l.line)
                    .collect(),
            })
            .collect()
    };

    // Collect candidate files from tracked tree + changed files (bounded to `max_files`).
    let mut candidate_paths: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for ch in &changes {
        if LanguageId::from_path(&ch.file).is_some() && seen.insert(ch.file.clone()) {
            candidate_paths.push(ch.file.clone());
        }
    }
    for path in source.tree() {
        if candidate_paths.len() >= max_files {
            break;
        }
        if LanguageId::from_path(&path).is_some() && seen.insert(path.clone()) {
            candidate_paths.push(path);
        }
    }

    let mut indexed_sources: Vec<(String, String)> = Vec::with_capacity(candidate_paths.len());
    for path in candidate_paths {
        if let Some(content) = source.file_at(&path, "head")
            && content.len() <= MAX_GRAPH_FILE_BYTES
        {
            indexed_sources.push((path, content));
        }
    }

    let graph = ContextGraph::build(&indexed_sources);
    let report = graph.impact(&changes, max_callers, max_related);
    serde_json::to_value(report).map_err(|e| e.to_string())
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "centinela_review" => {
            let dir_str = args
                .get("dir")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let staged = args.get("staged").and_then(Value::as_bool) == Some(true);
            let base = args.get("base").and_then(Value::as_str).filter(|s| !s.is_empty());
            if staged && base.is_some() {
                return Err("pass either staged or base, not both".into());
            }
            let config = args
                .get("config")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let format = args
                .get("format")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("json");
            let mut warnings = Vec::new();
            let result = review_local_repo(
                Path::new(dir_str),
                staged,
                base,
                config,
                &mut |w| warnings.push(w),
            )?;
            let text = format_review_output(&result, format);
            let structured = json!({
                "review": result,
                "warnings": warnings,
            });
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": structured,
                "isError": false
            }))
        }
        "centinela_context_graph" => {
            let report = build_context_graph_for_repo(args)?;
            let text = serde_json::to_string_pretty(&report).unwrap_or_default();
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": report,
                "isError": false
            }))
        }
        "centinela_check_config" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(".github/centinela.json");
            let p = PathBuf::from(path);
            let meta = fs::metadata(&p)
                .map_err(|_| format!("centinela: config file not found: {path}"))?;
            if !meta.is_file() {
                return Err(format!("centinela: not a config file: {path}"));
            }
            let raw = fs::read_to_string(&p).map_err(|e| format!("centinela: {e}"))?;
            let mut warnings = Vec::new();
            let config = parse_config_with_warn(&raw, &mut |w| warnings.push(w))?;
            let summary = format!(
                "OK {path} (mode={}, ai.provider={}, ai.autoReview={})",
                config["mode"].as_str().unwrap_or(""),
                config["ai"]["provider"].as_str().unwrap_or(""),
                config["ai"]["autoReview"].as_str().unwrap_or("")
            );
            Ok(json!({
                "content": [{ "type": "text", "text": summary }],
                "structuredContent": { "ok": true, "path": path, "warnings": warnings, "config": config },
                "isError": false
            }))
        }
        "centinela_doctor" => {
            let dir = args
                .get("dir")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let config = args
                .get("config")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let repo = args
                .get("repo")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let offline = args.get("offline").and_then(Value::as_bool).unwrap_or(true);
            let env: HashMap<String, String> = std::env::vars().collect();
            let report = diagnose_repo(dir, config, repo, offline, &env);
            let text = serde_json::to_string_pretty(&report).unwrap_or_default();
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": report,
                "isError": false
            }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn handle_request(req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str)?;
    let id = req.get("id").cloned();

    // JSON-RPC notifications (no `id`) receive no response.
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id_val = id.unwrap();

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "centinela",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(tool_name, &tool_args) {
                Ok(result) => json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": result
                }),
                Err(msg) => json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}")
            }
        }),
    };
    Some(response)
}

/// Runs the stdio MCP JSON-RPC loop reading one JSON message per line from stdin.
pub fn run_mcp() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {err}")
                    }
                });
                let _ = writeln!(out, "{err_resp}");
                let _ = out.flush();
                continue;
            }
        };
        if let Some(resp) = handle_request(&req) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    ExitCode::SUCCESS
}
