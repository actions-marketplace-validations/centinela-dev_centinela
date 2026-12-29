//! Local-first MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
//!
//! Exposes deterministic Centinela review, tree-sitter symbol/caller context graph,
//! config validation, and repository diagnostics directly to coding agents.

use crate::doctor::{diagnose_repo, is_valid_repo_arg};
use crate::process::unicode_env;
use crate::review::{ConfigInput, GitLocalSource, format_review_output, review_local_repo};
use centinela_context::{ChangedFileLines, ContextGraph, LanguageId, TouchedLines};
use centinela_core::config::parse_config_with_warn;
use centinela_core::core::{added_lines, deletion_gaps};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

/// Newest first.
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];
const MAX_GRAPH_FILE_BYTES: usize = 256 * 1024;
const DEFAULT_CONFIG_PATH: &str = ".github/centinela.json";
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
                    "config": { "type": "string", "description": "Optional config file inside the git repository that contains dir, relative to dir, at most 256 KiB." },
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
                    "dir": { "type": "string", "description": "Repository directory (defaults to current working directory)." },
                    "path": { "type": "string", "description": "Config file path inside that repository, relative to dir (defaults to .github/centinela.json at the repository root)." }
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
                    "config": { "type": "string", "description": "Optional config file inside the git repository that contains dir, relative to dir, at most 256 KiB." },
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

/// Git's own test of a `.git` directory: a ref or object id in `HEAD`, plus `objects` and `refs`.
fn is_git_dir(git: &Path) -> bool {
    let head = git.join("HEAD");
    let valid_head = match fs::read_link(&head) {
        Ok(target) => target.starts_with("refs"),
        Err(_) => {
            let mut start = Vec::new();
            head.is_file()
                && fs::File::open(&head)
                    .and_then(|file| file.take(256).read_to_end(&mut start))
                    .is_ok()
                && match start.strip_prefix(b"ref:") {
                    Some(name) => name.trim_ascii_start().starts_with(b"refs/"),
                    None => start.len() >= 40 && start[..40].iter().all(u8::is_ascii_hexdigit),
                }
        }
    };
    valid_head && git.join("objects").is_dir() && git.join("refs").is_dir()
}

/// A valid `.git` directory, or a `gitdir:` file, so that a stray `.git` marks no root.
fn has_git_entry(at: &Path) -> bool {
    let git = at.join(".git");
    let Ok(meta) = fs::metadata(&git) else {
        return false;
    };
    if meta.is_dir() {
        return is_git_dir(&git);
    }
    let mut start = [0; 7];
    meta.is_file()
        && fs::File::open(git).and_then(|mut file| file.read_exact(&mut start)).is_ok()
        && &start == b"gitdir:"
}

/// Nearest directory at or above `dir` with a git entry. Git is not asked, because repository
/// config and `GIT_DIR` can move the root it reports.
fn repo_root_of(dir: &str) -> Option<PathBuf> {
    let dir = fs::canonicalize(dir).ok()?;
    let root = dir.ancestors().find(|at| has_git_entry(at))?;
    Some(root.to_path_buf())
}

/// Reads a config file of at most `MAX_CONFIG_BYTES` inside the git repository that contains `dir`,
/// returning its real path and contents. A missing path and one that resolves outside get the same
/// error; a path that leaves and comes back still shows whether the outside directories exist.
fn read_repo_config(dir: &str, path: Option<&str>) -> Result<(PathBuf, String), String> {
    let root = repo_root_of(dir).ok_or_else(|| {
        format!("centinela: no git repository contains {dir}: pass dir with a directory inside one")
    })?;
    let target = match path {
        Some(path) => Path::new(dir).join(path),
        None => root.join(DEFAULT_CONFIG_PATH),
    };
    let path = path.unwrap_or(DEFAULT_CONFIG_PATH);
    let real = fs::canonicalize(target)
        .ok()
        .filter(|real| real.starts_with(&root))
        .ok_or_else(|| format!("centinela: config file not found in the repository: {path}"))?;
    if !real.is_file() {
        return Err(format!("centinela: not a config file: {path}"));
    }
    let mut raw = Vec::new();
    fs::File::open(&real)
        .and_then(|file| file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut raw))
        .map_err(|e| format!("centinela: {e}"))?;
    if raw.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("centinela: config file exceeds {MAX_CONFIG_BYTES} bytes: {path}"));
    }
    let text = String::from_utf8(raw).map_err(|e| format!("centinela: {e}"))?;
    Ok((real, text))
}

/// Whether something stands where the default config goes, counting a dangling or outside link so
/// that it is reported instead of silently replaced by the defaults.
fn has_default_config(dir: &str) -> bool {
    let root = repo_root_of(dir)
        .or_else(|| fs::canonicalize(dir).ok())
        .unwrap_or_else(|| PathBuf::from(dir));
    let parent = root.join(".github");
    let parent_leaves = parent.is_symlink()
        && !fs::canonicalize(&parent).is_ok_and(|real| real.starts_with(&root));
    parent_leaves || root.join(DEFAULT_CONFIG_PATH).symlink_metadata().is_ok()
}

fn config_arg(args: &Value) -> Option<&str> {
    args.get("config")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The config of review and doctor, read here so nothing opens a path again.
fn config_input(dir: &str, args: &Value) -> Result<ConfigInput<'static>, String> {
    let path = config_arg(args);
    if path.is_none() && !has_default_config(dir) {
        return Ok(ConfigInput::Absent);
    }
    read_repo_config(dir, path).map(|(path, text)| ConfigInput::Read { path, text })
}

/// Clients may show only the text, so warnings must be there too.
fn text_content(text: &str, warnings: &[String]) -> Value {
    let mut content = vec![json!({ "type": "text", "text": text })];
    if !warnings.is_empty() {
        content.push(json!({ "type": "text", "text": warnings.join("\n") }));
    }
    Value::Array(content)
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
            let config = config_input(dir_str, args)?;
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
                "content": text_content(&text, &warnings),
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
            let dir = args
                .get("dir")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let (_, raw) = read_repo_config(dir, path)?;
            let path = path.unwrap_or(DEFAULT_CONFIG_PATH);
            let mut warnings = Vec::new();
            let config = parse_config_with_warn(&raw, &mut |w| warnings.push(w))?;
            let summary = format!(
                "OK {path} (mode={}, ai.provider={}, ai.autoReview={})",
                config["mode"].as_str().unwrap_or(""),
                config["ai"]["provider"].as_str().unwrap_or(""),
                config["ai"]["autoReview"].as_str().unwrap_or("")
            );
            Ok(json!({
                "content": text_content(&summary, &warnings),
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
            // A bad default is a finding to report; a bad `config` argument is a bad request.
            let config = match config_input(dir, args) {
                Err(error) if config_arg(args).is_none() => ConfigInput::Refused(error),
                config => config?,
            };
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

impl McpSession {
    /// Picks the newest supported revision the client can know; revisions are ISO dates, so they
    /// compare as text.
    fn negotiate(&mut self, requested: Option<&str>) -> &'static str {
        let [latest, .., oldest] = SUPPORTED_PROTOCOL_VERSIONS;
        let requested = requested.unwrap_or(latest);
        self.protocol_version = SUPPORTED_PROTOCOL_VERSIONS
            .into_iter()
            .find(|version| *version <= requested)
            .unwrap_or(oldest);
        self.protocol_version
    }

    fn supports_structured_content(&self) -> bool {
        self.protocol_version >= "2025-06-18"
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
    let limit = max_bytes as u64 + 1;
    buf.clear();
    if reader.take(limit).read_until(b'\n', buf)? == 0 {
        return Ok(LineRead::Eof);
    }
    if buf.len() <= max_bytes {
        return Ok(LineRead::Line);
    }
    while !buf.ends_with(b"\n") {
        buf.clear();
        if reader.take(limit).read_until(b'\n', buf)? == 0 {
            break;
        }
    }
    Ok(LineRead::TooLong)
}

/// Runs the stdio MCP JSON-RPC loop reading one JSON message per line from stdin.
pub fn run_mcp() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    let mut input = stdin.lock();
    let mut line = Vec::new();
    let mut session = McpSession { protocol_version: SUPPORTED_PROTOCOL_VERSIONS[0] };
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
