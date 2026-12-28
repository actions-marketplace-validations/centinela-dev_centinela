//! External identity-checked subprocess wrappers for `typos` and `ast-grep`.

use crate::process::{Captured, capture};
use centinela_core::checks::{PrFile, TypoInfo};
use centinela_core::core::{Finding, added_lines};
use centinela_core::glob::GlobMatcher;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const LOCKFILES: &[&str] = &[
    "**/package-lock.json",
    "**/pnpm-lock.yaml",
    "**/yarn.lock",
    "**/bun.lock",
    "**/go.sum",
    "**/Cargo.lock",
];

const SPANISH_COMMON_TYPO_FP: &[&str] = &[
    "foto", "fotos", "numero", "fecha", "orden", "total", "cambio", "usuario",
];

const MAX_AST_GREP_BYTES: usize = 500 * 1024;
const MAX_AST_GREP_FILES: usize = 40;
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> std::io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // The name is guessable in a shared temp dir, so never adopt a directory or link already there.
        loop {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(fs::canonicalize(&dir).unwrap_or(dir))),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_safe_relative_file(filename: &str) -> bool {
    if filename.is_empty()
        || filename.contains('\0')
        || filename.contains('\\')
        || filename.starts_with('/')
    {
        return false;
    }
    filename.split('/').all(|p| p != ".." && p != ".")
}

/// Pins a relative tool path to where it was given, because scans run in a temp directory.
/// Symlinks stay as they are: a multi-call shim picks its tool from the name it is called by.
fn pin_binary(requested: &str) -> String {
    if !requested.contains(['/', '\\']) {
        return requested.to_owned();
    }
    std::path::absolute(requested).map_or_else(
        |_| requested.to_owned(),
        |p| p.to_string_lossy().into_owned(),
    )
}

/// Runs external `typos` on added lines only, mapping findings back to PR/diff line numbers.
/// `Ok(None)` means no binary; one that runs but fails is an error, never a clean result.
pub fn find_typos(
    files: &[PrFile],
    exclude: &[String],
    ignore_words: &[String],
    spanish_enabled: bool,
    binary: Option<&str>,
) -> Result<Option<Vec<TypoInfo>>, String> {
    let mut skip_globs: Vec<String> = LOCKFILES.iter().map(|s| (*s).to_owned()).collect();
    skip_globs.push("**/*.svg".into());
    skip_globs.extend(exclude.iter().cloned());
    let skip = GlobMatcher::new(&skip_globs);

    let mut ignored: HashSet<String> = ignore_words.iter().map(|w| w.to_lowercase()).collect();
    if spanish_enabled {
        for &w in SPANISH_COMMON_TYPO_FP {
            ignored.insert(w.to_owned());
        }
    }

    let tmp = TempDirGuard::new("centinela-typos").map_err(|e| format!("centinela review: {e}"))?;
    let mut line_map: HashMap<String, Vec<usize>> = HashMap::new();

    for file in files {
        if skip.is_match(&file.filename) || !is_safe_relative_file(&file.filename) {
            continue;
        }
        let lines = added_lines(file.patch.as_deref());
        if lines.is_empty() {
            continue;
        }
        let target = tmp.path().join(&file.filename);
        if let Some(parent) = target.parent()
            && fs::create_dir_all(parent).is_err()
        {
            continue;
        }
        let content = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if fs::write(&target, content).is_err() {
            continue;
        }
        line_map.insert(
            file.filename.clone(),
            lines.into_iter().map(|l| l.line).collect(),
        );
    }

    if line_map.is_empty() {
        return Ok(Some(Vec::new()));
    }

    let bin = binary
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var("TYPOS_BIN").ok().filter(|s| !s.is_empty()))
        .map_or_else(|| "typos".into(), |s| pin_binary(&s));

    let failed = |why: String| Err(format!("centinela review: {bin} failed: {why}"));
    let out = match capture(
        Command::new(&bin)
            // The scanned files are untrusted, so none of them may act as typos config or ignore list.
            .args(["--isolated", "--no-ignore", "--format", "json", "."])
            .current_dir(tmp.path()),
        SCAN_TIMEOUT,
    ) {
        Ok(Captured { status: None, .. }) => return failed("timed out".into()),
        // Exit 2 means typos were found, so only a failure without output is an error.
        Ok(out) if !out.success() && out.stdout.is_empty() => {
            return failed(out.stderr.trim().to_owned());
        }
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return failed(err.to_string()),
    };

    let mut results = Vec::new();
    for raw_line in out.stdout.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(entry) = serde_json::from_str::<Value>(raw_line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("typo") {
            continue;
        }
        let Some(typo) = entry.get("typo").and_then(Value::as_str) else {
            continue;
        };
        if ignored.contains(&typo.to_lowercase()) {
            continue;
        }
        let rel = entry
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start_matches("./");
        // A typo in the file name has no line.
        let orig_line = entry
            .get("line_num")
            .and_then(Value::as_u64)
            .and_then(|n| line_map.get(rel)?.get((n as usize).checked_sub(1)?).copied());
        let corrections: Vec<String> = entry
            .get("corrections")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        results.push(TypoInfo {
            file: rel.to_owned(),
            line: orig_line,
            typo: typo.to_owned(),
            corrections,
        });
    }
    Ok(Some(results))
}

fn resolve_ast_grep_binary(binary: Option<&str>) -> (Option<String>, bool) {
    let requested = binary
        .map(str::to_owned)
        .or_else(|| std::env::var("AST_GREP_BIN").ok());
    let check_ident = |bin: &str| -> Result<bool, std::io::Error> {
        let out = capture(Command::new(bin).arg("--version"), VERSION_TIMEOUT)?;
        let combined = format!("{}{}", out.stdout, out.stderr).to_ascii_lowercase();
        Ok(out.success() && combined.contains("ast-grep"))
    };

    if let Some(req) = requested.as_deref().filter(|s| !s.is_empty()) {
        let bin = pin_binary(req);
        return match check_ident(&bin) {
            Ok(true) => (Some(bin), false),
            Ok(false) => (None, true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, false),
            Err(_) => (None, true),
        };
    }

    // A broken `ast-grep` is still used: its failing scans report every file as unchecked.
    match check_ident("ast-grep") {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return (Some("ast-grep".into()), false),
    }
    if let Ok(true) = check_ident("sg") {
        return (Some("sg".into()), false);
    }
    (None, false)
}

fn match_rules<'a>(files: &'a [PrFile], rules: &'a [Value]) -> Vec<(&'a Value, Vec<&'a PrFile>)> {
    let globs = |rule: &Value, key: &str| -> Vec<String> {
        let list = rule
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        list.filter_map(Value::as_str).map(str::to_owned).collect()
    };
    rules
        .iter()
        .map(|rule| {
            let has_paths = rule
                .get("paths")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            let in_paths = has_paths.then(|| GlobMatcher::new(&globs(rule, "paths")));
            let excluded = GlobMatcher::new(&globs(rule, "exclude"));
            let matched = files
                .iter()
                .filter(|f| !f.filename.is_empty() && f.status.as_deref() != Some("removed"))
                .filter(|f| in_paths.as_ref().is_none_or(|m| m.is_match(&f.filename)))
                .filter(|f| !excluded.is_match(&f.filename))
                .collect();
            (rule, matched)
        })
        .collect()
}

fn wanted_files<'a>(matched_by_rule: &[(&'a Value, Vec<&'a PrFile>)]) -> Vec<&'a PrFile> {
    let mut seen = HashSet::new();
    matched_by_rule
        .iter()
        .flat_map(|(_, matched)| matched.iter().copied())
        .filter(|f| seen.insert(f.filename.as_str()))
        .collect()
}

fn is_scannable(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    is_safe_relative_file(filename) && lower != "sgconfig.yml" && lower != "sgconfig.yaml"
}

/// The files `find_ast_grep_findings` will read, for callers that must fetch them first.
/// None when there is no binary to scan them with.
pub fn ast_grep_targets(files: &[PrFile], rules: &[Value], binary: Option<&str>) -> Vec<String> {
    let targets: Vec<String> = wanted_files(&match_rules(files, rules))
        .into_iter()
        .filter(|f| is_scannable(&f.filename) && !added_lines(f.patch.as_deref()).is_empty())
        .take(MAX_AST_GREP_FILES)
        .map(|f| f.filename.clone())
        .collect();
    if targets.is_empty() || resolve_ast_grep_binary(binary).0.is_none() {
        return Vec::new();
    }
    targets
}

/// Runs external `ast-grep` structural rules inside an isolated temp directory with fail-visible unchecked reporting.
pub fn find_ast_grep_findings<F>(
    files: &[PrFile],
    rules: &[Value],
    binary: Option<&str>,
    mut file_at: F,
) -> Option<Vec<Finding>>
where
    F: FnMut(&str) -> Option<String>,
{
    if rules.is_empty() || files.is_empty() {
        return Some(Vec::new());
    }
    let matched_by_rule = match_rules(files, rules);
    let wanted_order = wanted_files(&matched_by_rule);
    if wanted_order.is_empty() {
        return Some(Vec::new());
    }

    let mut unchecked_order: Vec<String> = Vec::new();
    let mut unchecked_sevs: HashMap<String, Vec<String>> = HashMap::new();
    let mut miss = |filename: &str, missed: &[&Value]| {
        if !unchecked_sevs.contains_key(filename) {
            unchecked_order.push(filename.to_owned());
        }
        let entry = unchecked_sevs.entry(filename.to_owned()).or_default();
        for r in missed {
            if let Some(sev) = r.get("severity").and_then(Value::as_str) {
                entry.push(sev.to_owned());
            }
        }
    };
    let wanted_by = |filename: &str| -> Vec<&Value> {
        matched_by_rule
            .iter()
            .filter(|(_, m)| m.iter().any(|f| f.filename == filename))
            .map(|(r, _)| *r)
            .collect()
    };

    let (resolved_bin, rejected) = resolve_ast_grep_binary(binary);
    let Some(bin) = resolved_bin else {
        if !rejected {
            return None;
        }
        for f in &wanted_order {
            miss(&f.filename, &wanted_by(&f.filename));
        }
        return Some(build_unchecked_findings(unchecked_order, unchecked_sevs));
    };

    let mut checkable: Vec<(&PrFile, HashSet<usize>)> = Vec::new();
    for f in &wanted_order {
        if !is_scannable(&f.filename) {
            miss(&f.filename, &wanted_by(&f.filename));
            continue;
        }
        let added: HashSet<usize> = added_lines(f.patch.as_deref())
            .into_iter()
            .map(|l| l.line)
            .collect();
        if !added.is_empty() {
            checkable.push((*f, added));
        } else if f.patch.is_none() && f.additions.unwrap_or(0) > 0 {
            miss(&f.filename, &wanted_by(&f.filename));
        }
    }
    for (f, _) in checkable.iter().skip(MAX_AST_GREP_FILES) {
        miss(&f.filename, &wanted_by(&f.filename));
    }

    let tmp = TempDirGuard::new("centinela-sg").ok()?;
    let mut added_by_file: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut materialized: HashSet<String> = HashSet::new();

    for (f, added) in checkable.into_iter().take(MAX_AST_GREP_FILES) {
        let Some(content) = file_at(&f.filename) else {
            miss(&f.filename, &wanted_by(&f.filename));
            continue;
        };
        if content.len() > MAX_AST_GREP_BYTES {
            miss(&f.filename, &wanted_by(&f.filename));
            continue;
        }
        let target = tmp.path().join(&f.filename);
        if let Some(parent) = target.parent()
            && fs::create_dir_all(parent).is_err()
        {
            miss(&f.filename, &wanted_by(&f.filename));
            continue;
        }
        if fs::write(&target, content).is_err() {
            miss(&f.filename, &wanted_by(&f.filename));
            continue;
        }
        materialized.insert(f.filename.clone());
        added_by_file.insert(f.filename.clone(), added);
    }

    let mut findings = Vec::new();
    for (rule, matched) in &matched_by_rule {
        let targets: Vec<&str> = matched
            .iter()
            .filter(|f| materialized.contains(&f.filename))
            .map(|f| f.filename.as_str())
            .collect();
        if targets.is_empty() {
            continue;
        }
        let pattern = rule.get("pattern").and_then(Value::as_str).unwrap_or("");
        let language = rule.get("language").and_then(Value::as_str).unwrap_or("");
        let id = rule.get("id").and_then(Value::as_str).unwrap_or("");
        let severity = rule
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("suggestion");

        let mut args = vec![
            "run".to_owned(),
            format!("--pattern={pattern}"),
            format!("--lang={language}"),
            "--json=stream".to_owned(),
            "--".to_owned(),
        ];
        args.extend(targets.iter().map(|t| (*t).to_owned()));

        let out = match capture(
            Command::new(&bin).args(&args).current_dir(tmp.path()),
            SCAN_TIMEOUT,
        ) {
            Ok(o) => o,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => {
                for t in &targets {
                    miss(t, &[*rule]);
                }
                continue;
            }
        };
        // Exit 1 only means no match; after any other failure the matches already streamed still count.
        if !matches!(out.status.and_then(|s| s.code()), Some(0 | 1)) {
            for t in &targets {
                miss(t, &[*rule]);
            }
        }
        for raw_line in out.stdout.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(m) = serde_json::from_str::<Value>(raw_line) else {
                continue;
            };
            let file = m
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace('\\', "/")
                .trim_start_matches("./")
                .to_owned();
            let line = m
                .pointer("/range/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize
                + 1;
            if added_by_file
                .get(&file)
                .is_some_and(|set| set.contains(&line))
            {
                let mut params = Map::new();
                if let Some(msg) = rule.get("message") {
                    params.insert("message".into(), msg.clone());
                }
                findings.push(
                    Finding::new(id, severity)
                        .with_params(params)
                        .with_file(file)
                        .with_line(line),
                );
            }
        }
    }

    findings.extend(build_unchecked_findings(unchecked_order, unchecked_sevs));
    Some(findings)
}

fn build_unchecked_findings(
    order: Vec<String>,
    sevs: HashMap<String, Vec<String>>,
) -> Vec<Finding> {
    order
        .into_iter()
        .map(|file| {
            let sev = if sevs
                .get(&file)
                .is_some_and(|list| list.iter().any(|s| s != "suggestion"))
            {
                "maintainer"
            } else {
                "suggestion"
            };
            Finding::new("ast-grep-unchecked", sev).with_file(file)
        })
        .collect()
}
