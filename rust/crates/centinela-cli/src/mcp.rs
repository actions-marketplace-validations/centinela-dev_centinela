//! Local-first MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
//!
//! Exposes deterministic Centinela review, tree-sitter symbol/caller context graph,
//! config validation, and repository diagnostics directly to coding agents.

use crate::doctor::{diagnose_repo, is_valid_repo_arg};
use crate::process::unicode_env;
use crate::review::{GitLocalSource, format_review_output, review_local_repo};
use centinela_context::{ChangedFileLines, ContextGraph, LanguageId, TouchedLines};
use centinela_core::config::parse_config_with_warn;
use centinela_core::core::{added_lines, deletion_gaps};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
const MAX_GRAPH_FILE_BYTES: usize = 256 * 1024;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_MCP_LINE_BYTES: usize = 1024 * 1024;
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
                        "description": "Optional explicit file paths, relative to dir or to the repository root, to compute impact for instead of git diff."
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

/// Checks tool arguments against the tool's own `inputSchema`, so a misspelled or mistyped one is
/// an error instead of an answer to a different question.
fn validate_args(tool: &str, args: &Value) -> Result<(), String> {
    let tools = tool_definitions();
    let schema = tools
        .as_array()
        .and_then(|list| list.iter().find(|t| t["name"] == tool))
        .map(|t| &t["inputSchema"]["properties"])
        .ok_or_else(|| format!("unknown tool: {tool}"))?;
    let given = args.as_object().ok_or("arguments must be an object")?;
    for (key, value) in given {
        let spec = schema
            .get(key)
            .ok_or_else(|| format!("unknown argument: {key}"))?;
        let expected = spec["type"].as_str().unwrap_or_default();
        let typed = match expected {
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.is_u64(),
            _ => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
        };
        if !typed {
            return Err(format!("invalid {key}: expected {expected}"));
        }
        if let Some(allowed) = spec["enum"].as_array()
            && !allowed.contains(value)
        {
            return Err(format!("invalid {key}: expected one of {}", spec["enum"]));
        }
        if let (Some(n), Some(min), Some(max)) = (
            value.as_u64(),
            spec["minimum"].as_u64(),
            spec["maximum"].as_u64(),
        ) && !(min..=max).contains(&n)
        {
            return Err(format!("invalid {key}: expected {min} to {max}"));
        }
    }
    Ok(())
}

/// Resolves `.` and `..` in a relative path; `None` when it is absolute or leaves the root.
fn normalize_relative(path: &Path) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

/// Leading directories two repository paths share.
fn shared_dirs(a: &str, b: &str) -> usize {
    let dirs = |p: &str| p.matches('/').count();
    a.split('/')
        .zip(b.split('/'))
        .take(dirs(a).min(dirs(b)))
        .take_while(|(x, y)| x == y)
        .count()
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
    let limit = |name: &str, default: usize| {
        args.get(name)
            .and_then(Value::as_u64)
            .map_or(default, |v| v as usize)
    };
    let max_files = limit("maxFiles", DEFAULT_MAX_GRAPH_FILES);

    let source = GitLocalSource::open(Path::new(dir_str), staged, base)?;
    let explicit_files: Vec<&str> = args
        .get("files")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let changes: Vec<ChangedFileLines> = if !explicit_files.is_empty() {
        let dir = fs::canonicalize(dir_str).map_err(|e| format!("{dir_str}: {e}"))?;
        let prefix = dir.strip_prefix(&source.root).unwrap_or(Path::new(""));
        let resolve = |file: &str| -> Result<String, String> {
            // Callers pass paths relative to `dir`, or to the root as other tools report them.
            [prefix.join(file), PathBuf::from(file)]
                .iter()
                .filter_map(|p| normalize_relative(p))
                .find(|p| source.file_at(p, "head").is_some())
                .ok_or_else(|| format!("cannot read file: {file}"))
        };
        if explicit_files.len() > max_files {
            return Err(format!("too many files: pass at most {max_files} (maxFiles)"));
        }
        explicit_files
            .into_iter()
            .map(|file| {
                Ok(ChangedFileLines {
                    file: resolve(file)?,
                    touched: None,
                })
            })
            .collect::<Result<_, String>>()?
    } else {
        source
            .pull_files()?
            .into_iter()
            .filter(|f| f.status != "removed")
            .map(|f| ChangedFileLines {
                touched: Some(TouchedLines {
                    added: added_lines(f.patch.as_deref())
                        .into_iter()
                        .map(|l| l.line)
                        .collect(),
                    gaps: deletion_gaps(f.patch.as_deref()),
                }),
                file: f.filename,
            })
            .collect()
    };

    // Changed files first, then tracked files nearest to them, so a cut index keeps likely callers.
    let supported = |path: &String| LanguageId::from_path(path).is_some();
    let mut seen = HashSet::new();
    let mut candidates: Vec<String> = changes
        .iter()
        .map(|c| c.file.clone())
        .filter(|p| supported(p) && seen.insert(p.clone()))
        .collect();
    let changed = candidates.clone();
    let mut tracked: Vec<String> = source
        .tree()
        .into_iter()
        .filter(|p| supported(p) && seen.insert(p.clone()))
        .collect();
    if changed.len() + tracked.len() > max_files {
        tracked.sort_by_cached_key(|p| {
            Reverse(changed.iter().map(|c| shared_dirs(c, p)).max().unwrap_or(0))
        });
    }
    candidates.append(&mut tracked);
    let candidate_count = candidates.len();
    let mut skipped: Vec<String> = changed.iter().skip(max_files).cloned().collect();
    candidates.truncate(max_files);

    let mut indexed_sources: Vec<(String, String)> = Vec::with_capacity(candidates.len());
    for (i, path) in candidates.into_iter().enumerate() {
        match source.file_at(&path, "head") {
            Some(content) if content.len() <= MAX_GRAPH_FILE_BYTES => {
                indexed_sources.push((path, content));
            }
            _ if i < changed.len() => skipped.push(path),
            _ => {}
        }
    }

    let graph = ContextGraph::build(&indexed_sources);
    let report = graph.impact(&changes, limit("maxCallers", 40), limit("maxRelated", 20));
    let mut report = serde_json::to_value(report).map_err(|e| e.to_string())?;
    report["index"] = json!({
        "candidateFiles": candidate_count,
        "truncated": candidate_count > max_files,
        "skippedChangedFiles": skipped,
    });
    Ok(report)
}

/// Resolves the canonical workspace root (nearest ancestor with `.git`, else current dir).
fn workspace_root() -> Result<PathBuf, String> {
    let cwd = env::current_dir()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("centinela: cannot determine workspace root: {e}"))?;
    for ancestor in cwd.ancestors() {
        if ancestor.join(".git").exists() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Ok(cwd)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Canonicalizes the longest existing ancestor and appends any missing tail lexically.
fn resolve_best_effort(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut tail = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(existing) {
            let mut resolved = canon;
            for part in tail.into_iter().rev() {
                resolved.push(part);
            }
            return normalize_lexical(&resolved);
        }
        let (Some(parent), Some(comp)) = (existing.parent(), existing.components().next_back())
        else {
            return normalize_lexical(path);
        };
        if parent == existing {
            return normalize_lexical(path);
        }
        tail.push(comp.as_os_str().to_os_string());
        existing = parent;
    }
}

/// Resolves and confines a config path inside the canonical workspace root without leaking
/// whether paths outside the workspace exist.
fn resolve_confined_config_path(path: &str) -> Result<PathBuf, String> {
    let root = workspace_root()?;
    let cwd = env::current_dir()
        .and_then(fs::canonicalize)
        .unwrap_or_else(|_| root.clone());

    let raw = PathBuf::from(path);
    let candidate = if raw.is_absolute() {
        raw
    } else {
        let from_cwd = cwd.join(&raw);
        let cwd_resolved = resolve_best_effort(&from_cwd);
        if !cwd_resolved.starts_with(&root) {
            return Err(format!(
                "centinela: config path must stay inside the workspace: {path}"
            ));
        }
        if from_cwd.symlink_metadata().is_ok() || root == cwd {
            from_cwd
        } else {
            let from_root = root.join(&raw);
            if resolve_best_effort(&from_root).starts_with(&root)
                && from_root.symlink_metadata().is_ok()
            {
                from_root
            } else {
                from_cwd
            }
        }
    };

    if !resolve_best_effort(&candidate).starts_with(&root) {
        return Err(format!(
            "centinela: config path must stay inside the workspace: {path}"
        ));
    }

    let canonical = fs::canonicalize(&candidate)
        .map_err(|_| format!("centinela: config file not found: {path}"))?;
    if !canonical.starts_with(&root) {
        return Err(format!(
            "centinela: config path must stay inside the workspace: {path}"
        ));
    }
    Ok(canonical)
}

/// Opens a confined regular config file once and reads at most `MAX_CONFIG_BYTES`.
fn read_confined_config(path: &str) -> Result<String, String> {
    let canonical = resolve_confined_config_path(path)?;
    let pre_meta = fs::metadata(&canonical)
        .map_err(|_| format!("centinela: config file not found: {path}"))?;
    if !pre_meta.is_file() {
        return Err(format!("centinela: not a config file: {path}"));
    }
    if pre_meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "centinela: config file exceeds {MAX_CONFIG_BYTES} bytes limit: {path}"
        ));
    }
    let file = fs::File::open(&canonical)
        .map_err(|_| format!("centinela: config file not found: {path}"))?;
    let meta = file
        .metadata()
        .map_err(|_| format!("centinela: config file not found: {path}"))?;
    if !meta.is_file() {
        return Err(format!("centinela: not a config file: {path}"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("centinela: {e}"))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "centinela: config file exceeds {MAX_CONFIG_BYTES} bytes limit: {path}"
        ));
    }
    String::from_utf8(bytes).map_err(|e| format!("centinela: {e}"))
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    validate_args(name, args)?;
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
            // Clients may show only the text, so checks that did not run must be there too.
            let mut content = vec![json!({ "type": "text", "text": text })];
            if !warnings.is_empty() {
                content.push(json!({ "type": "text", "text": warnings.join("\n") }));
            }
            Ok(json!({
                "content": content,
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
            let raw = read_confined_config(path)?;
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
            if let Some(r) = repo
                && !is_valid_repo_arg(r)
            {
                return Err(format!(r#"invalid repo "{r}" (expected owner/name)"#));
            }
            let offline = args.get("offline").and_then(Value::as_bool).unwrap_or(true);
            let report = diagnose_repo(dir, config, repo, offline, &unicode_env());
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

struct McpSession {
    protocol_version: &'static str,
}

impl Default for McpSession {
    fn default() -> Self {
        Self {
            protocol_version: DEFAULT_PROTOCOL_VERSION,
        }
    }
}

impl McpSession {
    fn negotiate(&mut self, requested: Option<&str>) -> &'static str {
        let negotiated = requested
            .and_then(|req| {
                SUPPORTED_PROTOCOL_VERSIONS
                    .iter()
                    .copied()
                    .find(|v| *v == req)
            })
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);
        self.protocol_version = negotiated;
        negotiated
    }

    fn supports_structured_content(&self) -> bool {
        self.protocol_version != "2024-11-05"
    }
}

fn error_response(id: Value, code: i32, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn handle_request(req: &Value, session: &mut McpSession) -> Option<Value> {
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        return Some(error_response(id, -32600, "Invalid Request".into()));
    };
    let id = req.get("id").cloned();

    // JSON-RPC notifications (no `id`) receive no response.
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id_val = id.unwrap();

    let response = match method {
        "initialize" => {
            let requested = req.pointer("/params/protocolVersion").and_then(Value::as_str);
            let version = session.negotiate(requested);
            json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "centinela",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            })
        }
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
                Ok(mut result) => {
                    if !session.supports_structured_content()
                        && let Some(obj) = result.as_object_mut()
                    {
                        obj.remove("structuredContent");
                    }
                    json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": result
                    })
                }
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
        _ => error_response(id_val, -32601, format!("Method not found: {method}")),
    };
    Some(response)
}

enum LineRead {
    Eof,
    Line,
    TooLong,
}

/// Reads up to `max_bytes` of a newline-delimited frame; drains any excess bytes through `\n`.
fn read_capped_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<LineRead> {
    buf.clear();
    let n = reader.take((max_bytes + 1) as u64).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(LineRead::Eof);
    }
    if buf.len() > max_bytes {
        let ended = buf.ends_with(b"\n");
        buf.clear();
        if !ended {
            loop {
                let chunk = match reader.fill_buf() {
                    Ok(chunk) => chunk,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                };
                if chunk.is_empty() {
                    break;
                }
                if let Some(pos) = chunk.iter().position(|b| *b == b'\n') {
                    reader.consume(pos + 1);
                    break;
                }
                let len = chunk.len();
                reader.consume(len);
            }
        }
        return Ok(LineRead::TooLong);
    }
    Ok(LineRead::Line)
}

/// Runs the stdio MCP JSON-RPC loop reading one JSON message per line from stdin.
pub fn run_mcp() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    let mut input = stdin.lock();
    let mut line = Vec::new();
    let mut session = McpSession::default();
    loop {
        match read_capped_line(&mut input, &mut line, MAX_MCP_LINE_BYTES) {
            Ok(LineRead::Eof) => break,
            Ok(LineRead::TooLong) => {
                let resp = error_response(
                    Value::Null,
                    -32600,
                    format!("Request exceeds maximum size of {MAX_MCP_LINE_BYTES} bytes"),
                );
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                continue;
            }
            Ok(LineRead::Line) => {}
            Err(err) => {
                eprintln!("centinela mcp: {err}");
                return ExitCode::from(1);
            }
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_slice(&line) {
            Ok(v) => v,
            Err(err) => {
                let resp = error_response(Value::Null, -32700, format!("Parse error: {err}"));
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                continue;
            }
        };
        if let Some(resp) = handle_request(&req, &mut session) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EintrDrainReader {
        chunks: Vec<Result<Vec<u8>, io::ErrorKind>>,
        idx: usize,
        offset: usize,
    }

    impl Read for EintrDrainReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let data = self.fill_buf()?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            self.consume(n);
            Ok(n)
        }
    }

    impl BufRead for EintrDrainReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            while self.idx < self.chunks.len() {
                match &self.chunks[self.idx] {
                    Err(kind) => {
                        let k = *kind;
                        self.idx += 1;
                        return Err(io::Error::new(k, "interrupted"));
                    }
                    Ok(bytes) if self.offset >= bytes.len() => {
                        self.idx += 1;
                        self.offset = 0;
                    }
                    Ok(bytes) => return Ok(&bytes[self.offset..]),
                }
            }
            Ok(&[])
        }

        fn consume(&mut self, amt: usize) {
            self.offset += amt;
        }
    }

    #[test]
    fn read_capped_line_retries_eintr_while_draining_oversized_frame() {
        let mut reader = EintrDrainReader {
            chunks: vec![
                Ok(b"123456".to_vec()),
                Err(io::ErrorKind::Interrupted),
                Ok(b"789\nok\n".to_vec()),
            ],
            idx: 0,
            offset: 0,
        };
        let mut buf = Vec::new();
        let first = read_capped_line(&mut reader, &mut buf, 4).expect("drain retries EINTR");
        assert!(matches!(first, LineRead::TooLong));
        let second = read_capped_line(&mut reader, &mut buf, 16).expect("reads next line");
        assert!(matches!(second, LineRead::Line));
        assert_eq!(buf, b"ok\n");
    }
}
