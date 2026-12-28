//! Deterministic pull request and issue checks matching `src/lib/checks.mjs`.

use crate::config::compile_js_regex;
use crate::core::{
    Finding, MAX_PATTERN_LINE_LENGTH, added_lines, highest_severity, normalize_heading, section,
    sections, utf16_len,
};
use crate::glob::GlobMatcher;
use crate::language::{find_word_matches, has_word_match};
use crate::packs::{PackRule, RuleMatcher};
use crate::secrets::find_secret;
use crate::workflows::{ChangedFileRef, WorkflowFile, check_workflows};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

const VOSEO_WORDS: &[&str] = &[
    "tenés",
    "podés",
    "querés",
    "sabés",
    "hacés",
    "decís",
    "sos",
    "vos",
    "ingresá",
    "seleccioná",
    "elegí",
    "agregá",
    "guardá",
    "buscá",
    "escaneá",
    "verificá",
    "probá",
    "mirá",
    "andá",
    "confirmá",
    "intentá",
    "revisá",
    "tocá",
    "hacé",
    "poné",
    "tené",
    "configurá",
    "creá",
    "indicá",
];

const TUTEO_WORDS: &[&str] = &[
    "tienes",
    "puedes",
    "quieres",
    "deseas",
    "necesitas",
    "debes",
    "eres",
    "estás",
    "tu",
    "tus",
    "contigo",
    "elige",
    "haz",
];

const BUG_TITLE_TERMS: &[&str] = &[
    "bug",
    "bugs",
    "error",
    "errores",
    "crash",
    "crashes",
    "crashed",
    "crashea",
    "falla",
    "falló",
    "fallo",
    "problema",
    "broken",
    "fails",
    "failing",
    "freeze",
    "freezes",
    "frozen",
    "congela",
    "hangs",
    "exception",
    "excepción",
    "regression",
    "regresión",
    "roto",
    "rota",
    "wrong",
    "incorrecto",
    "no funciona",
    "deja de funcionar",
    "se cierra",
    "se cuelga",
    "se traba",
    "se bloquea",
    "no abre",
    "no carga",
    "no inicia",
    "no arranca",
    "no imprime",
    "no guarda",
    "pantalla en blanco",
    "not working",
    "doesn't work",
    "does not work",
    "stopped working",
    "won't open",
    "won't start",
    "blank screen",
    "stack trace",
];

const SECURITY_TERMS: &[&str] = &[
    "vulnerability",
    "vulnerabilidad",
    "exploit",
    "cve",
    "xss",
    "injection",
    "inyección",
    "rce",
    "bypass",
];

const REPRO: &[&str] = &[
    "steps to reproduce",
    "pasos para reproducir",
    "reproduction",
    "reproducción",
];
const EXPECTED: &[&str] = &[
    "expected behavior",
    "comportamiento esperado",
    "expected",
    "esperado",
    "what did you expect",
    "what you expected",
    "qué esperaba",
    "¿qué esperaba",
];
const HAPPENED: &[&str] = &[
    "what happened",
    "what went wrong",
    "qué pasó",
    "¿qué pasó",
    "que paso",
    "qué ocurrió",
    "¿qué ocurrió",
    "qué sucedió",
    "¿qué sucedió",
];
const ACTUAL: &[&str] = &["actual behavior", "comportamiento actual", "actual"];
const VERSION: &[&str] = &["version", "versión", "app version", "versión de la app"];
const PLATFORM: &[&str] = &[
    "operating system",
    "sistema operativo",
    "platform",
    "plataforma",
    "os",
];

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PrFile {
    pub filename: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub additions: Option<usize>,
    #[serde(default)]
    pub deletions: Option<usize>,
    #[serde(default)]
    pub patch: Option<String>,
    #[serde(default)]
    pub previous_filename: Option<String>,
    #[serde(default)]
    pub sha: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCommit {
    #[serde(default)]
    pub sha: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub author_login: Option<String>,
    #[serde(default)]
    pub committer_login: Option<String>,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PrTotals {
    pub files: Option<usize>,
    pub commits: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocaleGap {
    pub file: String,
    pub key: String,
    pub missing_in: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyInfo {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub age_days: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TypoInfo {
    pub file: String,
    pub line: Option<usize>,
    pub typo: String,
    #[serde(default)]
    pub corrections: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlossaryEntry {
    pub avoid: String,
    pub prefer: String,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeSummary {
    pub lines: usize,
    pub label: String,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct PullRequestCheckInput<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub author: &'a str,
    pub repo: Option<&'a str>,
    pub files: &'a [PrFile],
    pub commits: &'a [PrCommit],
    pub totals: Option<&'a PrTotals>,
    pub config: &'a Value,
    pub rules: &'a [PackRule],
    pub workflows: &'a [WorkflowFile],
    pub locale_gaps: &'a [LocaleGap],
    pub dependencies: &'a [DependencyInfo],
    pub typos: &'a [TypoInfo],
    pub glossary: &'a BTreeMap<String, Vec<GlossaryEntry>>,
}

fn string_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn conventional_title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(feat|fix|refactor|docs|build|chore|ci|test|perf|style|revert)(\([A-Za-z0-9_./-]+\))?!?: \S",
        )
        .unwrap()
    })
}

fn media_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)!\[[^\]]*\]\([^)]+\)|<img\s|<video\s|https://github\.com/user-attachments/")
            .unwrap()
    })
}

fn binary_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.(node|exe|dll|so|dylib|wasm|bin|zip|tgz|gz|jar|dmg|msi|appimage)$")
            .unwrap()
    })
}

/// Computes PR line count, size bucket label, and non-ignored file count.
pub fn size_of(files: &[PrFile], config: &Value) -> SizeSummary {
    let ignore = string_vec(config.pointer("/size/ignore"));
    let ignored = GlobMatcher::new(&ignore);
    let counted: Vec<&PrFile> = files
        .iter()
        .filter(|f| !ignored.is_match(&f.filename))
        .collect();
    let has_missing_counts = counted
        .iter()
        .any(|f| f.additions.is_none() || f.deletions.is_none());
    let lines: usize = counted
        .iter()
        .map(|f| f.additions.unwrap_or(0) + f.deletions.unwrap_or(0))
        .sum();

    let mut label = "XXL".to_owned();
    if let Some(buckets) = config.pointer("/labels/size").and_then(Value::as_object) {
        for (name, bucket) in buckets {
            let max = bucket.get("max").and_then(Value::as_u64);
            // Match JS `NaN <= max === false` when a synthetic file omits additions/deletions.
            if max.is_none() || (!has_missing_counts && (lines as u64) <= max.unwrap()) {
                label = name.clone();
                break;
            }
        }
    }
    SizeSummary {
        lines,
        label,
        files: counted.len(),
    }
}

pub fn check_size(files: &[PrFile], config: &Value) -> Vec<Finding> {
    let summary = size_of(files, config);
    let order: Vec<&str> = config
        .pointer("/labels/size")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let justify = config
        .pointer("/size/justifyFrom")
        .and_then(Value::as_str)
        .unwrap_or("XL");
    let pos_label = order.iter().position(|&k| k == summary.label);
    let pos_justify = order.iter().position(|&k| k == justify);
    if let (Some(pl), Some(pj)) = (pos_label, pos_justify)
        && pl < pj
    {
        return Vec::new();
    }
    let severity = if order.last().copied() == Some(summary.label.as_str()) {
        "maintainer"
    } else {
        "suggestion"
    };
    let mut params = Map::new();
    params.insert("lines".into(), json!(summary.lines));
    params.insert("label".into(), json!(summary.label));
    vec![Finding::new("size", severity).with_params(params)]
}

pub fn check_description(title_raw: &str, body: &str, config: &Value) -> Vec<Finding> {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

    let mut results = Vec::new();
    let rules = config.get("pullRequest");
    let multiline = title_raw.trim().contains(['\r', '\n']);
    let title = ws_re.replace_all(title_raw, " ").trim().to_owned();
    let title_lines_mode = rules
        .and_then(|r| r.get("singleLineTitle"))
        .and_then(Value::as_str)
        .unwrap_or("blocking");
    if multiline && title_lines_mode != "off" {
        let mut params = Map::new();
        params.insert("title".into(), json!(title));
        results.push(Finding::new("title-lines", title_lines_mode).with_params(params));
    }
    let conventional = rules
        .and_then(|r| r.get("conventionalTitle"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if conventional && !conventional_title_re().is_match(&title) {
        let mut params = Map::new();
        params.insert("title".into(), json!(title));
        results.push(Finding::new("title", "blocking").with_params(params));
    }

    let parsed = sections(body);
    if let Some(req_sections) = rules
        .and_then(|r| r.get("sections"))
        .and_then(Value::as_array)
    {
        let mut missing_ids = Vec::new();
        let mut missing_labels = Vec::new();
        for sec in req_sections {
            let names = string_vec(sec.get("names"));
            if section(&parsed, &names).is_none_or(str::is_empty) {
                let id = sec.get("id").and_then(Value::as_str).unwrap_or("");
                missing_ids.push(Value::String(id.to_owned()));
                let label = sec.get("label").cloned().unwrap_or_else(|| {
                    json!({ "en": names.first().map(String::as_str).unwrap_or("") })
                });
                missing_labels.push(label);
            }
        }
        if !missing_ids.is_empty() {
            let mut params = Map::new();
            params.insert("missing".into(), Value::Array(missing_ids));
            params.insert("labels".into(), Value::Array(missing_labels));
            results.push(Finding::new("description", "blocking").with_params(params));
        }
    }
    results
}

pub fn check_evidence(title: &str, body: &str, files: &[PrFile], config: &Value) -> Vec<Finding> {
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();
    static ISSUE_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static STEPS_RE: OnceLock<Regex> = OnceLock::new();

    let type_re = TYPE_RE.get_or_init(|| Regex::new(r"^([A-Za-z0-9_]+)").unwrap());
    let issue_link_re = ISSUE_LINK_RE.get_or_init(|| {
        Regex::new(r"(?:^|\s)#\d+\b|github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+")
            .unwrap()
    });
    let steps_re = STEPS_RE.get_or_init(|| Regex::new(r"(?m)^\s*(\d+\.|-)\s+\S").unwrap());

    let mut results = Vec::new();
    let is_ui = GlobMatcher::new(&string_vec(config.pointer("/paths/ui")));
    let is_source = GlobMatcher::new(&string_vec(config.pointer("/paths/source")));
    let is_test = GlobMatcher::new(&string_vec(config.pointer("/paths/tests")));
    let pr_type = type_re
        .captures(title)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str());

    let ui_files: Vec<String> = files
        .iter()
        .filter(|f| {
            is_ui.is_match(&f.filename)
                && !is_test.is_match(&f.filename)
                && f.status.as_deref() != Some("removed")
        })
        .map(|f| f.filename.clone())
        .collect();
    let screenshots_mode = config
        .pointer("/pullRequest/requireScreenshots")
        .and_then(Value::as_str)
        .unwrap_or("blocking");
    if screenshots_mode != "off" && !ui_files.is_empty() && !media_re().is_match(body) {
        let mut params = Map::new();
        params.insert("files".into(), json!(ui_files));
        results.push(Finding::new("screenshots", screenshots_mode).with_params(params));
    }

    if pr_type == Some("fix") && !issue_link_re.is_match(body) {
        let how_to_names: Option<Vec<String>> = config
            .pointer("/pullRequest/sections")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|s| s.get("id").and_then(Value::as_str) == Some("howToTest"))
                    .map(|s| string_vec(s.get("names")))
            });
        let parsed = sections(body);
        let steps = match how_to_names {
            Some(ref names) => section(&parsed, names).unwrap_or(""),
            None => body,
        };
        if !steps_re.is_match(steps) {
            results.push(Finding::new("reproduction", "suggestion"));
        }
    }

    let source_files: Vec<&PrFile> = files
        .iter()
        .filter(|f| is_source.is_match(&f.filename) && !is_test.is_match(&f.filename))
        .collect();
    let source_has_missing = source_files.iter().any(|f| f.additions.is_none());
    let source_added: usize = if source_has_missing {
        0
    } else {
        source_files.iter().map(|f| f.additions.unwrap_or(0)).sum()
    };
    let tests_touched = files.iter().any(|f| is_test.is_match(&f.filename));
    if source_added > 0 && !tests_touched {
        let severity = if matches!(pr_type, Some("feat" | "fix")) && source_added > 20 {
            "blocking"
        } else {
            "suggestion"
        };
        let mut params = Map::new();
        params.insert("lines".into(), json!(source_added));
        results.push(Finding::new("tests", severity).with_params(params));
    }
    results
}

pub fn check_language(
    files: &[PrFile],
    config: &Value,
    locale_gaps: &[LocaleGap],
    glossary: &BTreeMap<String, Vec<GlossaryEntry>>,
    typos: &[TypoInfo],
) -> Vec<Finding> {
    static JSON_STR_RE: OnceLock<Regex> = OnceLock::new();
    let json_str_re =
        JSON_STR_RE.get_or_init(|| Regex::new(r#":\s*"((?:[^"\\]|\\.)*)""#).unwrap());

    let mut results = Vec::new();
    if let Some(reg) = config
        .pointer("/language/spanishRegister")
        .filter(|v| v.is_object())
    {
        let reg_paths = string_vec(reg.get("paths"));
        let is_spanish = GlobMatcher::new(&reg_paths);
        let reg_mode = reg
            .get("register")
            .and_then(Value::as_str)
            .unwrap_or("usted");
        let forms: &[&[&str]] = if reg_mode == "tu" {
            &[VOSEO_WORDS]
        } else {
            &[VOSEO_WORDS, TUTEO_WORDS]
        };
        for file in files {
            if !is_spanish.is_match(&file.filename) {
                continue;
            }
            for added in added_lines(file.patch.as_deref()) {
                let Some(val) = json_str_re
                    .captures(&added.text)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str())
                else {
                    continue;
                };
                if val.is_empty() {
                    continue;
                }
                let mut found: Vec<String> = Vec::new();
                for list in forms {
                    for hit in find_word_matches(val, list) {
                        found.push(hit.to_owned());
                    }
                }
                if !found.is_empty() {
                    let mut params = Map::new();
                    params.insert("words".into(), json!(found));
                    params.insert("register".into(), json!(reg_mode));
                    results.push(
                        Finding::new("dialect", "blocking")
                            .with_params(params)
                            .with_file(&file.filename)
                            .with_line(added.line),
                    );
                }
            }
        }
    }

    for gap in locale_gaps {
        let mut params = Map::new();
        params.insert("file".into(), json!(gap.file));
        params.insert("key".into(), json!(gap.key));
        params.insert("missingIn".into(), json!(gap.missing_in));
        results.push(
            Finding::new("locale-parity", "blocking")
                .with_params(params)
                .with_file(&gap.file),
        );
    }

    let entries: Vec<&GlossaryEntry> = glossary
        .values()
        .flat_map(|v| v.iter())
        .filter(|g| !g.avoid.trim().is_empty())
        .collect();
    if !entries.is_empty() {
        let is_test = GlobMatcher::new(&string_vec(config.pointer("/paths/tests")));
        for entry in entries {
            let path_matcher = entry.paths.as_ref().filter(|p| !p.is_empty()).map(|p| GlobMatcher::new(p));
            let avoid = entry.avoid.trim();
            let prefer = entry.prefer.trim();
            for file in files {
                if is_test.is_match(&file.filename) {
                    continue;
                }
                if let Some(ref pm) = path_matcher
                    && !pm.is_match(&file.filename)
                {
                    continue;
                }
                for added in added_lines(file.patch.as_deref()) {
                    let value = json_str_re
                        .captures(&added.text)
                        .and_then(|c| c.get(1))
                        .map_or(added.text.as_str(), |m| m.as_str());
                    if has_word_match(value, &[avoid]) {
                        let mut params = Map::new();
                        params.insert("avoid".into(), json!(avoid));
                        params.insert("prefer".into(), json!(prefer));
                        results.push(
                            Finding::new("glossary", "suggestion")
                                .with_params(params)
                                .with_file(&file.filename)
                                .with_line(added.line),
                        );
                    }
                }
            }
        }
    }

    for typo in typos.iter().take(15) {
        let mut params = Map::new();
        params.insert("typo".into(), json!(typo.typo));
        params.insert("corrections".into(), json!(typo.corrections));
        let mut finding = Finding::new("typo", "suggestion")
            .with_params(params)
            .with_file(&typo.file);
        finding.line = typo.line;
        results.push(finding);
    }

    results
}

pub fn check_sensitive(
    files: &[PrFile],
    commits: &[PrCommit],
    totals: Option<&PrTotals>,
    config: &Value,
) -> Vec<Finding> {
    static AUTHOR_MANIFEST: OnceLock<GlobMatcher> = OnceLock::new();
    static OBFUSCATION_EXEMPT: OnceLock<GlobMatcher> = OnceLock::new();
    static LIFECYCLE_RE: OnceLock<Regex> = OnceLock::new();
    static COPYRIGHT_RE: OnceLock<Regex> = OnceLock::new();
    static AUTHOR_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static SUSPICIOUS: OnceLock<Vec<(&'static str, &'static str, Regex)>> = OnceLock::new();

    let author_manifest = AUTHOR_MANIFEST.get_or_init(|| {
        GlobMatcher::new(&[
            "**/package.json",
            "**/manifest.json",
            "**/plugin.json",
            "**/marketplace.json",
        ])
    });
    let obfuscation_exempt = OBFUSCATION_EXEMPT.get_or_init(|| {
        GlobMatcher::new(&[
            "**/package-lock.json",
            "**/pnpm-lock.yaml",
            "**/yarn.lock",
            "**/bun.lock",
            "**/go.sum",
            "**/Cargo.lock",
            "**/*.svg",
            "**/*.snap",
            "**/__snapshots__/**",
        ])
    });
    let lifecycle_re = LIFECYCLE_RE
        .get_or_init(|| Regex::new(r#""(pre|post)?install"\s*:|"prepare"\s*:|"prepublish(Only)?"\s*:"#).unwrap());
    let copyright_re =
        COPYRIGHT_RE.get_or_init(|| Regex::new(r"(?i)copyright\s*(\(c\)|©)|©\s*\d{4}").unwrap());
    let author_key_re =
        AUTHOR_KEY_RE.get_or_init(|| Regex::new(r#"(?i)"(author|contributors|maintainers)"\s*:"#).unwrap());
    let suspicious = SUSPICIOUS.get_or_init(|| {
        vec![
            (
                "hidden-unicode",
                "blocking",
                Regex::new(r"[\u{202a}-\u{202e}\u{2066}-\u{2069}\u{200b}-\u{200d}\u{2060}\u{feff}]")
                    .unwrap(),
            ),
            (
                "dynamic-code",
                "maintainer",
                Regex::new(r"\beval\s*\(|\bnew\s+Function\s*\(").unwrap(),
            ),
            (
                "process-spawn",
                "maintainer",
                Regex::new(r"\bchild_process\b|\bexecSync\s*\(|\bspawnSync\s*\(").unwrap(),
            ),
            (
                "pipe-to-shell",
                "maintainer",
                Regex::new(r"\b(curl|wget)\b[^|\n]*\|\s*(ba|z)?sh\b").unwrap(),
            ),
            (
                "obfuscation",
                "maintainer",
                Regex::new(
                    r"(\\x[0-9a-fA-F]{2}){8,}|String\.fromCharCode\((\s*\d+\s*,){6,}|[A-Za-z0-9+/]{200,}={0,2}",
                )
                .unwrap(),
            ),
        ]
    });

    let mut results = Vec::new();
    let is_sensitive = GlobMatcher::new(&string_vec(config.pointer("/paths/sensitive")));
    let touched: Vec<String> = files
        .iter()
        .filter(|f| {
            is_sensitive.is_match(&f.filename)
                || f.previous_filename
                    .as_deref()
                    .is_some_and(|prev| is_sensitive.is_match(prev))
        })
        .map(|f| f.filename.clone())
        .collect();
    if !touched.is_empty() {
        let mut params = Map::new();
        params.insert("files".into(), json!(touched));
        results.push(Finding::new("sensitive-paths", "maintainer").with_params(params));
    }

    let is_generated = GlobMatcher::new(&string_vec(config.pointer("/paths/generated")));
    let unread: Vec<String> = files
        .iter()
        .filter(|f| {
            f.patch.as_deref().is_none_or(str::is_empty)
                && f.status.as_deref() != Some("removed")
                && !binary_re().is_match(&f.filename)
                && !(is_generated.is_match(&f.filename) && !is_sensitive.is_match(&f.filename))
        })
        .map(|f| f.filename.clone())
        .collect();

    let files_gap = totals
        .and_then(|t| t.files)
        .filter(|&tot| tot > files.len())
        .map(|tot| vec![files.len(), tot]);
    let commits_gap = totals
        .and_then(|t| t.commits)
        .filter(|&tot| tot > commits.len())
        .map(|tot| vec![commits.len(), tot]);
    if files_gap.is_some() || commits_gap.is_some() || !unread.is_empty() {
        let mut params = Map::new();
        params.insert("files".into(), json!(files_gap));
        params.insert("commits".into(), json!(commits_gap));
        params.insert("unread".into(), json!(unread));
        results.push(Finding::new("incomplete-diff", "maintainer").with_params(params));
    }

    for file in files {
        if file.patch.as_deref().is_none_or(str::is_empty)
            && file.status.as_deref() != Some("removed")
            && binary_re().is_match(&file.filename)
        {
            results.push(Finding::new("binary", "maintainer").with_file(&file.filename));
        }
        let is_manifest =
            file.filename == "package.json" || file.filename.ends_with("/package.json");
        let has_author_keys = author_manifest.is_match(&file.filename);
        for added in added_lines(file.patch.as_deref()) {
            if is_manifest && lifecycle_re.is_match(&added.text) {
                results.push(
                    Finding::new("lifecycle-script", "maintainer")
                        .with_file(&file.filename)
                        .with_line(added.line),
                );
            }
            if copyright_re.is_match(&added.text)
                || (has_author_keys && author_key_re.is_match(&added.text))
            {
                results.push(
                    Finding::new("authorship", "maintainer")
                        .with_file(&file.filename)
                        .with_line(added.line),
                );
            }
            if let Some(secret) = find_secret(&added.text) {
                let mut params = Map::new();
                params.insert("provider".into(), json!(secret.provider));
                results.push(
                    Finding::new("secret", "blocking")
                        .with_params(params)
                        .with_file(&file.filename)
                        .with_line(added.line),
                );
            }
            for (id, severity, pat) in suspicious {
                if *id == "obfuscation" && obfuscation_exempt.is_match(&file.filename) {
                    continue;
                }
                if pat.is_match(&added.text) {
                    results.push(
                        Finding::new(*id, *severity)
                            .with_file(&file.filename)
                            .with_line(added.line),
                    );
                }
            }
        }
    }

    results
}

pub fn check_identity(author: &str, commits: &[PrCommit], config: &Value) -> Vec<Finding> {
    static TRAILER_RE: OnceLock<Regex> = OnceLock::new();
    let trailer_re = TRAILER_RE.get_or_init(|| Regex::new(r"(?im)^co-authored-by:(.*)$").unwrap());

    let mode = config
        .pointer("/pullRequest/verifyMaintainerSignatures")
        .and_then(Value::as_str)
        .unwrap_or("maintainer");
    if mode == "off" {
        return Vec::new();
    }
    let maintainers: HashSet<String> = string_vec(config.get("maintainers"))
        .into_iter()
        .map(|m| m.to_lowercase())
        .collect();
    if maintainers.contains(&author.to_lowercase()) {
        return Vec::new();
    }
    let mut results = Vec::new();
    for commit in commits {
        let c_author = commit.author_login.as_deref().map(str::to_lowercase);
        let c_committer = commit.committer_login.as_deref().map(str::to_lowercase);
        let signed_by = if commit.verified {
            c_committer.as_deref()
        } else {
            None
        };
        let trailers: Vec<String> = trailer_re
            .captures_iter(&commit.message)
            .map(|c| c[1].to_lowercase())
            .collect();
        let spoofed_author = c_author
            .as_deref()
            .is_some_and(|a| maintainers.contains(a) && signed_by != Some(a));
        let spoofed_trailer = !signed_by.is_some_and(|s| maintainers.contains(s))
            && trailers
                .iter()
                .any(|t| maintainers.iter().any(|m| t.contains(m.as_str())));
        if spoofed_author || spoofed_trailer {
            let short_sha: String = commit.sha.chars().take(7).collect();
            let mut params = Map::new();
            params.insert("sha".into(), json!(short_sha));
            results.push(Finding::new("impersonation", mode).with_params(params));
        }
    }
    results
}

pub fn check_dependencies(dependencies: &[DependencyInfo], config: &Value) -> Vec<Finding> {
    let blocked = string_vec(config.pointer("/deps/blockedLicenses"));
    let min_age_days = config
        .pointer("/deps/minAgeDays")
        .and_then(Value::as_i64)
        .unwrap_or(14);
    let mut results = Vec::new();
    for dep in dependencies {
        let lic = dep.license.as_deref().unwrap_or("");
        let lic_upper = lic.to_uppercase();
        let mut params = Map::new();
        params.insert("name".into(), json!(dep.name));
        params.insert("version".into(), json!(dep.version));
        params.insert("license".into(), json!(dep.license));
        params.insert("ageDays".into(), json!(dep.age_days));
        if blocked.iter().any(|prefix| lic_upper.starts_with(prefix)) {
            results.push(Finding::new("dep-license", "blocking").with_params(params));
        } else if let Some(age) = dep.age_days
            && age < min_age_days
        {
            params.insert("minAgeDays".into(), json!(min_age_days));
            results.push(Finding::new("dep-age", "blocking").with_params(params));
        } else {
            results.push(Finding::new("dependency", "maintainer").with_params(params));
        }
    }
    results
}

/// Compiled custom rules, then the ones whose JS-only regex syntax this engine cannot run.
fn compile_custom_rules(
    config: &Value,
    warn: &mut dyn FnMut(String),
) -> (Vec<PackRule>, Vec<PackRule>) {
    let mut out = Vec::new();
    let mut unsupported = Vec::new();
    let Some(arr) = config.pointer("/rules/custom").and_then(Value::as_array) else {
        return (out, unsupported);
    };
    for (idx, rule) in arr.iter().enumerate() {
        let Some(obj) = rule.as_object() else {
            continue;
        };
        let id = obj.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        let severity = obj
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("suggestion")
            .to_owned();
        let tests = obj.get("tests").and_then(Value::as_bool).unwrap_or(false);
        let paths = obj.get("paths").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
        let exclude = string_vec(obj.get("exclude"));
        let flags = obj.get("flags").and_then(Value::as_str).unwrap_or("");
        let mut supported = true;
        let pattern = match obj.get("pattern").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            None => RuleMatcher::None,
            Some(pat) => match compile_js_regex(pat, flags) {
                Ok(re) => RuleMatcher::Regex(re),
                Err(err) => {
                    warn(format!(
                        "centinela: warning: rules.custom[{idx}].pattern is not supported by the Rust engine: {err}"
                    ));
                    supported = false;
                    RuleMatcher::None
                }
            },
        };
        let unless = match obj.get("unless").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            None => None,
            Some(pat) => match compile_js_regex(pat, "") {
                Ok(re) => Some(re),
                Err(err) => {
                    warn(format!(
                        "centinela: warning: rules.custom[{idx}].unless is not supported by the Rust engine: {err}"
                    ));
                    supported = false;
                    None
                }
            },
        };
        let list = if supported {
            &mut out
        } else {
            &mut unsupported
        };
        list.push(PackRule {
            id,
            severity,
            tests,
            paths,
            exclude,
            pattern,
            unless,
            message: obj.get("message").cloned(),
            is_custom: true,
        });
    }
    (out, unsupported)
}

struct SkippedFileInfo {
    lines: HashSet<usize>,
    custom: HashSet<usize>,
    rules: Vec<(String, String)>,
}

/// Runs stack pack rules and custom config rules over added lines.
/// Whether a rule looks at a file, from its paths, excludes and test setting.
fn rule_scope<'a>(rule: &'a PackRule, is_test: &'a GlobMatcher) -> impl Fn(&PrFile) -> bool + 'a {
    let in_paths = rule.paths.as_ref().map(|p| GlobMatcher::new(p));
    let excluded = GlobMatcher::new(&rule.exclude);
    move |file| {
        let name = &file.filename;
        file.status.as_deref() != Some("removed")
            && in_paths.as_ref().is_none_or(|m| m.is_match(name))
            && !excluded.is_match(name)
            && (rule.tests || !is_test.is_match(name))
    }
}

/// Diagnostics for `rules.custom` patterns that are valid in Node but cannot run in this engine.
pub fn unsupported_pattern_warnings(config: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    compile_custom_rules(config, &mut |w| warnings.push(w));
    warnings
}

pub fn check_patterns_with_warn(
    files: &[PrFile],
    config: &Value,
    pack_rules: &[PackRule],
    warn: &mut dyn FnMut(String),
) -> Vec<Finding> {
    let mut results = Vec::new();
    let is_test = GlobMatcher::new(&string_vec(config.pointer("/paths/tests")));
    let (custom, unsupported) = compile_custom_rules(config, warn);
    let mut skipped_order: Vec<String> = Vec::new();
    let mut skipped_by_file: BTreeMap<String, SkippedFileInfo> = BTreeMap::new();

    for rule in pack_rules.iter().chain(custom.iter()) {
        let applies = rule_scope(rule, &is_test);
        let mut params = Map::new();
        if let Some(ref msg) = rule.message {
            params.insert("message".into(), msg.clone());
        }
        let enforce_line_limit = rule.is_custom || rule.severity == "suggestion";

        for file in files {
            let name = &file.filename;
            if !applies(file) {
                continue;
            }
            if !rule.pattern.is_some() {
                results.push(
                    Finding::new(&rule.id, &rule.severity)
                        .with_params(params.clone())
                        .with_file(name),
                );
                continue;
            }
            for added in added_lines(file.patch.as_deref()) {
                if enforce_line_limit && utf16_len(&added.text) > MAX_PATTERN_LINE_LENGTH {
                    let entry = skipped_by_file.entry(name.clone()).or_insert_with(|| {
                        skipped_order.push(name.clone());
                        SkippedFileInfo {
                            lines: HashSet::new(),
                            custom: HashSet::new(),
                            rules: Vec::new(),
                        }
                    });
                    entry.lines.insert(added.line);
                    if !rule.is_custom {
                        continue;
                    }
                    entry.custom.insert(added.line);
                    if !entry
                        .rules
                        .iter()
                        .any(|(id, sev)| id == &rule.id && sev == &rule.severity)
                    {
                        entry.rules.push((rule.id.clone(), rule.severity.clone()));
                    }
                    continue;
                }
                if rule.pattern.is_match(&added.text)
                    && !rule
                        .unless
                        .as_ref()
                        .is_some_and(|u| u.is_match(&added.text))
                {
                    results.push(
                        Finding::new(&rule.id, &rule.severity)
                            .with_params(params.clone())
                            .with_file(name)
                            .with_line(added.line),
                    );
                }
            }
        }
    }

    for rule in &unsupported {
        let applies = rule_scope(rule, &is_test);
        if files
            .iter()
            .any(|f| applies(f) && !added_lines(f.patch.as_deref()).is_empty())
        {
            let id = &rule.id;
            let mut params = Map::new();
            params.insert("message".into(), json!({
                "en": format!("Project rule `{id}` did not run: its pattern uses syntax the Rust engine does not support. Check by hand or run with CENTINELA_ENGINE=node."),
                "es": format!("La regla del proyecto `{id}` no se ejecutó: su patrón usa sintaxis que el motor Rust no admite. Revise a mano o ejecute con CENTINELA_ENGINE=node.")
            }));
            results.push(Finding::new("pattern-unsupported", "maintainer").with_params(params));
        }
    }

    for file in skipped_order {
        let Some(info) = skipped_by_file.remove(&file) else {
            continue;
        };
        let safe_file = serde_json::to_string(&file).unwrap_or_else(|_| format!("{file:?}"));
        warn(format!(
            "centinela: pattern checks skipped {} line(s) over {MAX_PATTERN_LINE_LENGTH} characters in {safe_file}",
            info.lines.len()
        ));
        if info.rules.is_empty() {
            continue;
        }
        let sev = highest_severity(info.rules.iter().map(|(_, s)| s.as_str()))
            .unwrap_or("suggestion");
        let rules_json: Vec<Value> = info
            .rules
            .iter()
            .map(|(id, severity)| json!({ "id": id, "severity": severity }))
            .collect();
        let mut params = Map::new();
        params.insert("count".into(), json!(info.custom.len()));
        params.insert("maxLength".into(), json!(MAX_PATTERN_LINE_LENGTH));
        params.insert("rules".into(), Value::Array(rules_json));
        results.push(
            Finding::new("pattern-line-too-long", sev)
                .with_params(params)
                .with_file(file),
        );
    }

    results
}

pub fn check_pull_request_with_warn(
    input: &PullRequestCheckInput<'_>,
    warn: &mut dyn FnMut(String),
) -> Vec<Finding> {
    let owner = input.repo.and_then(|r| r.split('/').next());
    let mut findings = Vec::new();
    findings.extend(check_description(input.title, input.body, input.config));
    findings.extend(check_size(input.files, input.config));
    findings.extend(check_evidence(input.title, input.body, input.files, input.config));
    findings.extend(check_language(
        input.files,
        input.config,
        input.locale_gaps,
        input.glossary,
        input.typos,
    ));
    findings.extend(check_sensitive(
        input.files,
        input.commits,
        input.totals,
        input.config,
    ));
    findings.extend(check_patterns_with_warn(
        input.files,
        input.config,
        input.rules,
        warn,
    ));
    if input
        .config
        .pointer("/rules/workflows")
        .and_then(Value::as_bool)
        != Some(false)
    {
        let file_refs: Vec<ChangedFileRef> = input
            .files
            .iter()
            .map(|f| ChangedFileRef {
                filename: f.filename.clone(),
                status: f.status.clone(),
                patch: f.patch.clone(),
            })
            .collect();
        findings.extend(check_workflows(&file_refs, input.workflows, owner));
    }
    findings.extend(check_identity(input.author, input.commits, input.config));
    findings.extend(check_dependencies(input.dependencies, input.config));
    findings
}

pub fn check_pull_request(input: &PullRequestCheckInput<'_>) -> Vec<Finding> {
    check_pull_request_with_warn(input, &mut |_| {})
}

fn report_field<'a>(parsed: &'a [(String, String)], names: &[String]) -> Option<&'a str> {
    static NO_ANSWER: OnceLock<Regex> = OnceLock::new();
    let no_answer = NO_ANSWER.get_or_init(|| Regex::new(r"(?i)^(?:_no response_|none)$").unwrap());
    let phrases: Vec<&String> = names.iter().filter(|n| n.contains(' ')).collect();
    let mut found: Option<&str> = None;
    for (heading, content) in parsed {
        let matches = heading.split(" / ").any(|part| {
            let title = normalize_heading(part);
            names.iter().any(|n| n == &title)
                || phrases
                    .iter()
                    .any(|phrase| title.starts_with(&format!("{phrase} ")))
        });
        if !matches {
            continue;
        }
        if !content.is_empty() && !no_answer.is_match(content) {
            return Some(content.as_str());
        }
        found = Some("");
    }
    found
}

/// Engineering bug reports cite source locations directly and do not need end-user OS/version forms.
pub fn is_code_bug_report(title: &str, body: &str) -> bool {
    static CODE_REF_LINE: OnceLock<Regex> = OnceLock::new();
    static STRUCTURED_RE: OnceLock<Regex> = OnceLock::new();
    static CONV_FIX_RE: OnceLock<Regex> = OnceLock::new();

    let code_ref = CODE_REF_LINE.get_or_init(|| {
        Regex::new(r"[A-Za-z0-9_./-]+\.(?:[cm]?[jt]sx?|swift|go|rs|py|sql|sh):\d+").unwrap()
    });
    let structured = STRUCTURED_RE.get_or_init(|| {
        Regex::new(r"(?im)^##\s+(where|impact|root cause|suggested direction|context)\b").unwrap()
    });
    let conv_fix = CONV_FIX_RE
        .get_or_init(|| Regex::new(r"(?i)^fix(\([A-Za-z0-9_./-]+\))?:").unwrap());

    if utf16_len(body.trim()) < 120 {
        return false;
    }
    let has_code_ref = code_ref.is_match(body);
    let has_structured = structured.is_match(body);
    let is_conv_fix = conv_fix.is_match(title.trim());
    has_code_ref && (has_structured || is_conv_fix)
}

/// Checks a GitHub issue for empty body, missing bug report fields, security keywords, and media.
pub fn check_issue(title: &str, body: &str, labels: &[String], config: &Value) -> Vec<Finding> {
    static CONV_FIX_RE: OnceLock<Regex> = OnceLock::new();
    static BOLD_HEADING_RE: OnceLock<Regex> = OnceLock::new();
    static NUMBERED_LIST_RE: OnceLock<Regex> = OnceLock::new();
    static SEMVER_RE: OnceLock<Regex> = OnceLock::new();
    static OS_RE: OnceLock<Regex> = OnceLock::new();

    let conv_fix = CONV_FIX_RE
        .get_or_init(|| Regex::new(r"(?i)^fix(\([A-Za-z0-9_./-]+\))?:").unwrap());
    let bold_heading = BOLD_HEADING_RE
        .get_or_init(|| Regex::new(r"(?m)^\*\*([^*\n]{1,200})\*\*:?[ \t]*\r?$").unwrap());
    let numbered_list = NUMBERED_LIST_RE.get_or_init(|| Regex::new(r"(?m)^\s*\d+\.\s+\S").unwrap());
    let semver_re = SEMVER_RE.get_or_init(|| Regex::new(r"\bv?\d+\.\d+\.\d+\b").unwrap());
    let os_re = OS_RE.get_or_init(|| Regex::new(r"(?i)\b(windows|macos|mac os|linux|ubuntu)\b").unwrap());

    let mut results = Vec::new();
    let product = config
        .pointer("/issues/productName")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let mut version_names: Vec<String> = VERSION.iter().map(|s| (*s).to_owned()).collect();
    if let Some(ref prod) = product {
        version_names.push(format!("{prod} version"));
        version_names.push(format!("versión de {prod}"));
    }

    let text = format!("{title}\n{body}");
    if has_word_match(&text, SECURITY_TERMS) {
        results.push(Finding::new("security-report", "suggestion"));
    }

    let bug_label = config
        .pointer("/issues/bugLabel")
        .and_then(Value::as_str)
        .unwrap_or("bug");
    let is_bug = labels.iter().any(|l| l == bug_label)
        || has_word_match(title, BUG_TITLE_TERMS)
        || conv_fix.is_match(title.trim());

    if utf16_len(body.trim()) < 30 {
        results.push(Finding::new("issue-empty", "blocking"));
        return results;
    }
    if !is_bug || is_code_bug_report(title, body) {
        return results;
    }

    let repro: Vec<String> = REPRO.iter().map(|s| (*s).to_owned()).collect();
    let expected: Vec<String> = EXPECTED.iter().map(|s| (*s).to_owned()).collect();
    let actual: Vec<String> = ACTUAL.iter().map(|s| (*s).to_owned()).collect();
    let happened_names: Vec<String> = HAPPENED.iter().map(|s| (*s).to_owned()).collect();
    let platform: Vec<String> = PLATFORM.iter().map(|s| (*s).to_owned()).collect();
    let all_fields: [&[String]; 6] = [
        &repro,
        &expected,
        &actual,
        &happened_names,
        &version_names,
        &platform,
    ];

    let normalized_body = bold_heading.replace_all(body, |caps: &regex::Captures<'_>| {
        let heading_title = &caps[1];
        let probe = vec![(heading_title.to_lowercase().trim().to_owned(), String::new())];
        if all_fields
            .iter()
            .any(|names| report_field(&probe, names).is_some())
        {
            format!("### {heading_title}")
        } else {
            caps[0].to_owned()
        }
    });
    let parsed = sections(&normalized_body);

    let has_list = numbered_list.is_match(body);
    let happened = report_field(&parsed, &happened_names).is_some_and(|v| !v.is_empty());
    let has_version = semver_re.is_match(body);
    let has_os = os_re.is_match(body);

    let checks: [(&str, &[String], bool); 5] = [
        ("steps", &repro, has_list),
        (
            "expected",
            &expected,
            happened && report_field(&parsed, &expected).is_none(),
        ),
        (
            "actual",
            &actual,
            happened && report_field(&parsed, &actual).is_none(),
        ),
        ("version", &version_names, has_version),
        ("platform", &platform, has_os),
    ];

    let missing: Vec<String> = checks
        .iter()
        .filter(|(_, names, fallback)| {
            !report_field(&parsed, names).is_some_and(|v| !v.is_empty()) && !fallback
        })
        .map(|(name, _, _)| (*name).to_owned())
        .collect();

    if !missing.is_empty() {
        let mut params = Map::new();
        params.insert("missing".into(), json!(missing));
        results.push(Finding::new("issue-incomplete", "blocking").with_params(params));
    }
    if !media_re().is_match(body) {
        results.push(Finding::new("issue-media", "suggestion"));
    }
    results
}
