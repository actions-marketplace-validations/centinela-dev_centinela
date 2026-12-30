//! Multi-project learnings, suppressions, post-merge regression detection, and planning matching `src/lib/learnings.mjs`.

use crate::config::compile_js_regex;
use crate::core::{Finding, highest_severity, slice_utf16, utf16_len};
use crate::glob::{GlobMatcher, escape_glob};
use crate::hash::sha256_hex;
use crate::regex_risk::regex_risk;
use crate::time_util::parse_iso8601_ms;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

const DAY_MS: i64 = 86_400_000;
const DEFAULT_REGRESSION_LOOKBACK_DAYS: i64 = 30;

const VALID_SCOPES: &[&str] = &["global", "stack", "repo"];
const VALID_STATUS: &[&str] = &["active", "candidate", "retired"];
pub const LEARNING_CATEGORIES: &[&str] = &[
    "freeze",
    "memory",
    "performance",
    "correctness",
    "security",
    "hack",
    "convention",
    "tests",
    "maintainability",
];
pub const AST_GREP_SEVERITIES: &[&str] = &["blocking", "maintainer", "suggestion"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoStats {
    #[serde(default)]
    pub shown: f64,
    #[serde(default)]
    pub accepted: f64,
    #[serde(default)]
    pub dismissed: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningStats {
    #[serde(default)]
    pub by_repo: BTreeMap<String, RepoStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AggregatedStats {
    pub shown: f64,
    pub accepted: f64,
    pub dismissed: f64,
    #[serde(rename = "confirmedRepos")]
    pub confirmed_repos: usize,
    #[serde(rename = "dismissRate")]
    pub dismiss_rate: f64,
}

pub fn empty_learnings() -> Value {
    json!({
        "version": 1,
        "lastHarvestAt": null,
        "learnings": [],
        "suppressions": [],
        "glossary": {}
    })
}

fn normalize_stats(stats: Option<&Value>) -> Value {
    // Counters keep their JSON form, so a rewritten store does not turn `5` into `5.0`.
    let counters = |raw: &Value| {
        let count = |key: &str| raw.get(key).filter(|v| v.is_number()).cloned().unwrap_or(json!(0));
        json!({ "shown": count("shown"), "accepted": count("accepted"), "dismissed": count("dismissed") })
    };
    let mut by_repo = Map::new();
    if let Some(raw) = stats.filter(|s| s.is_object()) {
        if let Some(repos) = raw.get("byRepo").and_then(Value::as_object) {
            by_repo.extend(repos.iter().map(|(name, counts)| (name.clone(), counters(counts))));
        } else {
            let legacy = counters(raw);
            let used = |key: &str| legacy[key].as_f64().is_some_and(|n| n != 0.0);
            if used("shown") || used("accepted") || used("dismissed") {
                by_repo.insert("_legacy".into(), legacy);
            }
        }
    }
    json!({ "byRepo": by_repo })
}

/// Parses and normalizes a learnings JSON document (or Value), returning an empty store when invalid.
pub fn parse_learnings_doc(input: Option<&Value>) -> Value {
    let Some(val) = input else {
        return empty_learnings();
    };
    let parsed_owned: Value;
    let raw = if let Some(s) = val.as_str() {
        if s.is_empty() {
            return empty_learnings();
        }
        match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                parsed_owned = v;
                &parsed_owned
            }
            Err(_) => return empty_learnings(),
        }
    } else if val.is_object() {
        val
    } else {
        return empty_learnings();
    };

    let Some(obj) = raw.as_object() else {
        return empty_learnings();
    };

    let learnings: Vec<Value> = obj
        .get("learnings")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    let e = entry.as_object()?;
                    let id = e.get("id")?.as_str()?;
                    let rule = e.get("rule")?.as_str()?;
                    let scope = e
                        .get("scope")
                        .and_then(Value::as_str)
                        .filter(|s| VALID_SCOPES.contains(s))
                        .unwrap_or("repo");
                    let stacks: Vec<Value> = e
                        .get("stacks")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let paths: Vec<Value> = e
                        .get("paths")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let category = e
                        .get("category")
                        .and_then(Value::as_str)
                        .unwrap_or("convention");
                    let severity = if e.get("severity").and_then(Value::as_str) == Some("maintainer")
                    {
                        "maintainer"
                    } else {
                        "suggestion"
                    };
                    let pattern = e
                        .get("pattern")
                        .and_then(Value::as_str)
                        .map(|s| Value::String(s.to_owned()))
                        .unwrap_or(Value::Null);
                    let origin = e.get("origin").cloned().unwrap_or(Value::Null);
                    let status = e
                        .get("status")
                        .and_then(Value::as_str)
                        .filter(|s| VALID_STATUS.contains(s))
                        .unwrap_or("active");
                    Some(json!({
                        "id": id,
                        "scope": scope,
                        "stacks": stacks,
                        "paths": paths,
                        "category": category,
                        "severity": severity,
                        "rule": rule.trim(),
                        "pattern": pattern,
                        "origin": origin,
                        "stats": normalize_stats(e.get("stats")),
                        "status": status,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();

    let suppressions: Vec<Value> = obj
        .get("suppressions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|s| {
                    s.as_object().is_some_and(|o| {
                        o.get("id").is_some_and(Value::is_string)
                            && (o.get("ruleId").is_some_and(Value::is_string)
                                || o.get("learningId").is_some_and(Value::is_string))
                    })
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let glossary = obj
        .get("glossary")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let last_harvest_at = obj
        .get("lastHarvestAt")
        .and_then(Value::as_str)
        .filter(|s| parse_iso8601_ms(s).is_some())
        .map(|s| Value::String(s.to_owned()))
        .unwrap_or(Value::Null);

    let version = obj.get("version").cloned().unwrap_or_else(|| json!(1));
    json!({
        "version": version,
        "lastHarvestAt": last_harvest_at,
        "learnings": learnings,
        "suppressions": suppressions,
        "glossary": glossary,
    })
}

pub fn aggregate_stats(learning: &Value) -> AggregatedStats {
    let mut shown = 0.0;
    let mut accepted = 0.0;
    let mut dismissed = 0.0;
    let mut confirmed_repos = 0usize;
    if let Some(by_repo) = learning.pointer("/stats/byRepo").and_then(Value::as_object) {
        for counts in by_repo.values() {
            let s = counts.get("shown").and_then(Value::as_f64).unwrap_or(0.0);
            let a = counts.get("accepted").and_then(Value::as_f64).unwrap_or(0.0);
            let d = counts.get("dismissed").and_then(Value::as_f64).unwrap_or(0.0);
            shown += s;
            accepted += a;
            dismissed += d;
            if a > 0.0 {
                confirmed_repos += 1;
            }
        }
    }
    AggregatedStats {
        shown,
        accepted,
        dismissed,
        confirmed_repos,
        dismiss_rate: if shown > 0.0 { dismissed / shown } else { 0.0 },
    }
}

pub fn learning_stacks_for(packs: &[String], paths: &[String]) -> Vec<String> {
    static TS_RE: OnceLock<Regex> = OnceLock::new();
    static JS_RE: OnceLock<Regex> = OnceLock::new();
    let ts_re = TS_RE.get_or_init(|| Regex::new(r"\.(?:[cm]?tsx?)$").unwrap());
    let js_re = JS_RE.get_or_init(|| Regex::new(r"\.(?:[cm]?jsx?)$").unwrap());

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for p in packs {
        if seen.insert(p.clone()) {
            out.push(p.clone());
        }
    }
    let has_ts = paths
        .iter()
        .any(|p| p == "tsconfig.json" || ts_re.is_match(p));
    let has_js = has_ts
        || packs
            .iter()
            .any(|p| matches!(p.as_str(), "electron" | "react" | "node-server"))
        || paths
            .iter()
            .any(|p| p == "package.json" || js_re.is_match(p));
    if has_js && seen.insert("javascript".into()) {
        out.push("javascript".into());
    }
    if has_ts && seen.insert("typescript".into()) {
        out.push("typescript".into());
    }
    out
}

/// Merges global -> stack -> local learning layers with local override and suppression precedence.
pub fn merge_learning_layers(layers: &[Value], active_stacks: &[String]) -> Value {
    let stack_set: HashSet<&str> = active_stacks.iter().map(String::as_str).collect();
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Value> = HashMap::new();
    let mut suppressions: Vec<Value> = Vec::new();
    let mut glossary = Map::new();

    for layer in layers {
        let doc = layer.get("doc").unwrap_or(layer);
        if let Some(arr) = doc.get("learnings").and_then(Value::as_array) {
            for entry in arr {
                if entry.get("status").and_then(Value::as_str) != Some("active") {
                    continue;
                }
                if entry.get("scope").and_then(Value::as_str) == Some("stack")
                    && let Some(st) = entry.get("stacks").and_then(Value::as_array)
                    && !st.is_empty()
                    && !st
                        .iter()
                        .any(|s| s.as_str().is_some_and(|n| stack_set.contains(n)))
                {
                    continue;
                }
                if let Some(id) = entry.get("id").and_then(Value::as_str) {
                    if !by_id.contains_key(id) {
                        order.push(id.to_owned());
                    }
                    by_id.insert(id.to_owned(), entry.clone());
                }
            }
        }
        if let Some(arr) = doc.get("suppressions").and_then(Value::as_array) {
            suppressions.extend(arr.iter().cloned());
        }
        if let Some(g) = doc.get("glossary").and_then(Value::as_object) {
            for (lang, entries) in g {
                let Some(arr) = entries.as_array() else {
                    continue;
                };
                let existing = glossary
                    .entry(lang.clone())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(list) = existing.as_array_mut() {
                    list.extend(arr.iter().cloned());
                }
            }
        }
    }

    let suppressed_ids: HashSet<String> = suppressions
        .iter()
        .filter(|s| {
            s.get("learningId").is_some_and(Value::is_string)
                && s.get("paths")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
        })
        .filter_map(|s| s.get("learningId").and_then(Value::as_str).map(str::to_owned))
        .collect();

    let learnings: Vec<Value> = order
        .into_iter()
        .filter(|id| !suppressed_ids.contains(id))
        .filter_map(|id| by_id.remove(&id))
        .collect();

    json!({
        "version": 1,
        "learnings": learnings,
        "suppressions": suppressions,
        "glossary": glossary,
    })
}

/// Shared documents a repository reads, relative to the shared directory, in layer order.
pub fn shared_learning_keys(stacks: &[String]) -> Vec<String> {
    let mut keys = vec!["global.json".to_owned()];
    keys.extend(stacks.iter().map(|id| format!("stacks/{id}.json")));
    keys
}

/// The hub rules a review of this repository applies, out of the shared documents in `docs`.
pub fn effective_hub_rules(docs: &Map<String, Value>, stacks: &[String]) -> Vec<Value> {
    let layers: Vec<Value> = shared_learning_keys(stacks)
        .iter()
        .filter_map(|key| docs.get(key))
        .map(|doc| parse_learnings_doc(Some(doc)))
        .collect();
    let merged = merge_learning_layers(&layers, stacks);
    merged["learnings"].as_array().cloned().unwrap_or_default()
}

/// Retired hub rules applicable to this repository that are not active in another layer.
pub fn retired_hub_rules(docs: &Map<String, Value>, stacks: &[String]) -> Vec<Value> {
    let stack_set: HashSet<&str> = stacks.iter().map(String::as_str).collect();
    let active_ids: HashSet<String> = effective_hub_rules(docs, stacks)
        .into_iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for key in shared_learning_keys(stacks) {
        let Some(raw_doc) = docs.get(&key) else {
            continue;
        };
        let doc = parse_learnings_doc(Some(raw_doc));
        let Some(arr) = doc.get("learnings").and_then(Value::as_array) else {
            continue;
        };
        for entry in arr {
            if entry.get("status").and_then(Value::as_str) != Some("retired") {
                continue;
            }
            if entry.get("scope").and_then(Value::as_str) == Some("stack")
                && let Some(st) = entry.get("stacks").and_then(Value::as_array)
                && !st.is_empty()
                && !st
                    .iter()
                    .any(|s| s.as_str().is_some_and(|n| stack_set.contains(n)))
            {
                continue;
            }
            if let Some(id) = entry.get("id").and_then(Value::as_str)
                && !active_ids.contains(id)
            {
                if !by_id.contains_key(id) {
                    order.push(id.to_owned());
                }
                by_id.insert(id.to_owned(), entry.clone());
            }
        }
    }
    order.into_iter().filter_map(|id| by_id.remove(&id)).collect()
}

/// Path-scoped retrieval selecting learnings relevant to the touched files.
pub fn select_learnings_for_files(
    learnings: &[Value],
    suppressions: &[Value],
    filenames: &[String],
    limit: usize,
) -> Vec<Value> {
    let path_suppressions: Vec<(&str, GlobMatcher)> = suppressions
        .iter()
        .filter_map(|s| {
            let lid = s.get("learningId")?.as_str()?;
            let paths: Vec<String> = s
                .get("paths")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if paths.is_empty() {
                return None;
            }
            Some((lid, GlobMatcher::new(&paths)))
        })
        .collect();

    let mut relevant: Vec<Value> = learnings
        .iter()
        .filter(|entry| {
            let entry_paths: Vec<String> = entry
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let matches_path = if entry_paths.is_empty() {
                true
            } else {
                let m = GlobMatcher::new(&entry_paths);
                filenames.iter().any(|name| m.is_match(name))
            };
            if !matches_path {
                return false;
            }
            let eid = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let suppressed = path_suppressions
                .iter()
                .any(|(lid, m)| *lid == eid && filenames.iter().all(|name| m.is_match(name)));
            !suppressed
        })
        .cloned()
        .collect();

    let score = |entry: &Value| -> f64 {
        let tier_weight = match entry.get("scope").and_then(Value::as_str) {
            Some("repo") => 3.0,
            Some("stack") => 2.0,
            _ => 1.0,
        };
        let stats = aggregate_stats(entry);
        tier_weight * 10.0 + (stats.confirmed_repos as f64) * 5.0 - stats.dismiss_rate * 10.0
    };

    relevant.sort_by(|a, b| {
        score(b)
            .partial_cmp(&score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    relevant.truncate(limit);
    relevant
}

/// Filters deterministic findings suppressed by repo or shared suppression entries.
pub fn apply_suppressions(findings: &[Finding], suppressions: &[Value]) -> Vec<Finding> {
    let active: Vec<(&str, Option<GlobMatcher>)> = suppressions
        .iter()
        .filter_map(|s| {
            let rule_id = s.get("ruleId")?.as_str()?;
            if rule_id.is_empty() {
                return None;
            }
            let paths: Vec<String> = s
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let matcher = (!paths.is_empty()).then(|| GlobMatcher::new(&paths));
            Some((rule_id, matcher))
        })
        .collect();
    if active.is_empty() {
        return findings.to_vec();
    }

    let is_suppressed = |f: &Finding, rule_id: &str| -> bool {
        for (rid, maybe_matcher) in &active {
            if *rid != rule_id {
                continue;
            }
            let Some(m) = maybe_matcher else {
                return true;
            };
            let targets: Vec<&str> = if let Some(ref file) = f.file {
                vec![file.as_str()]
            } else if let Some(unread) = f.params.get("unread").and_then(Value::as_array) {
                unread.iter().filter_map(Value::as_str).collect()
            } else if let Some(files) = f.params.get("files").and_then(Value::as_array) {
                files.iter().filter_map(Value::as_str).collect()
            } else {
                Vec::new()
            };
            if !targets.is_empty() && targets.iter().all(|file| m.is_match(file)) {
                return true;
            }
        }
        false
    };

    let mut out = Vec::new();
    for f in findings {
        if is_suppressed(f, &f.id) {
            continue;
        }
        if f.id == "pattern-line-too-long"
            && let Some(rules) = f.params.get("rules").and_then(Value::as_array)
        {
            let kept: Vec<Value> = rules
                .iter()
                .filter(|r| {
                    r.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !is_suppressed(f, id))
                })
                .cloned()
                .collect();
            if kept.is_empty() {
                continue;
            }
            let sev = highest_severity(
                kept.iter()
                    .filter_map(|r| r.get("severity").and_then(Value::as_str)),
            )
            .unwrap_or("suggestion");
            let mut cloned = f.clone();
            cloned.severity = sev.to_owned();
            cloned.params.insert("rules".into(), Value::Array(kept));
            out.push(cloned);
            continue;
        }
        out.push(f.clone());
    }
    out
}

fn is_ascii_alnum_lower(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Lookaround-free case-insensitive ASCII boundary match replacing `(?<![a-z0-9])<repo>(?![a-z0-9])`.
fn contains_repo_boundary(text: &str, repo_name: &str) -> bool {
    let needle = repo_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let hay = text.to_ascii_lowercase();
    let hay_bytes = hay.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = hay[start..].find(&needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let left_ok = pos == 0 || !is_ascii_alnum_lower(hay_bytes[pos - 1]);
        let right_ok = end == hay_bytes.len() || !is_ascii_alnum_lower(hay_bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Replaces case-insensitive ASCII-bounded occurrences of `repo_name` with `replacement`.
fn replace_repo_boundary(text: &str, repo_name: &str, replacement: &str) -> String {
    let needle = repo_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return text.to_owned();
    }
    // Lowercase ASCII bytes only so byte offsets align 1:1 with `text`.
    let hay_bytes: Vec<u8> = text.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let needle_bytes = needle.as_bytes();
    let nlen = needle_bytes.len();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + nlen <= hay_bytes.len() {
        if &hay_bytes[i..i + nlen] == needle_bytes {
            let left_ok = i == 0 || !is_ascii_alnum_lower(hay_bytes[i - 1]);
            let right_ok = i + nlen == hay_bytes.len() || !is_ascii_alnum_lower(hay_bytes[i + nlen]);
            if left_ok && right_ok && text.is_char_boundary(i) && text.is_char_boundary(i + nlen) {
                out.push_str(&text[last..i]);
                out.push_str(replacement);
                i += nlen;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Lowercase words of a text: split at symbols, camelCase humps and digits.
fn split_words(text: &str) -> Vec<String> {
    static HUMP: OnceLock<Regex> = OnceLock::new();
    static WORD: OnceLock<Regex> = OnceLock::new();
    let hump = HUMP.get_or_init(|| Regex::new(r"([a-z0-9])([A-Z])|([A-Z])([A-Z][a-z])").unwrap());
    let word = WORD.get_or_init(|| Regex::new(r"[A-Za-z]+|[0-9]+").unwrap());
    let spaced = hump.replace_all(text, "$1$3 $2$4");
    word.find_iter(&spaced).map(|w| w.as_str().to_ascii_lowercase()).collect()
}

/// A regex with escaped backslashes and class escapes, such as `\b` or `\s`, turned into spaces.
fn without_class_escapes(pattern: &str) -> String {
    static ESCAPE: OnceLock<Regex> = OnceLock::new();
    // `\\` is taken as a pair first, so the letter after it is never read as an escape.
    let escape = ESCAPE.get_or_init(|| Regex::new(r"\\[\\A-Za-z0-9]").unwrap());
    escape.replace_all(pattern, " ").into_owned()
}

/// `[Ss]` is one letter in either case.
fn fold_case_classes(text: &str) -> std::borrow::Cow<'_, str> {
    static CASE_CLASS: OnceLock<Regex> = OnceLock::new();
    let case_class = CASE_CLASS.get_or_init(|| Regex::new(r"\[([A-Za-z])([A-Za-z])\]").unwrap());
    case_class.replace_all(text, |c: &regex::Captures| {
        if c[1].eq_ignore_ascii_case(&c[2]) { c[2].to_owned() } else { c[0].to_owned() }
    })
}

/// What a regex may spell, with optional letters both kept and dropped. The flag says that a
/// quantifier leaves open how many times a letter repeats.
fn regex_readings(pattern: &str) -> ([String; 2], bool) {
    static QUANTIFIER: OnceLock<Regex> = OnceLock::new();
    let quantifier = QUANTIFIER
        .get_or_init(|| Regex::new(r"([A-Za-z])?(?:([?*])|\+|\{([0-9]+)(?:,[0-9]*)?\})").unwrap());
    let plain = without_class_escapes(&fold_case_classes(pattern));
    let repeats = quantifier.captures_iter(&plain).any(|c| c.get(1).is_some());
    let reading = |drop_optional: bool| {
        quantifier
            .replace_all(&plain, |c: &regex::Captures| {
                let optional = c.get(2).is_some() || c.get(3).is_some_and(|n| n.as_str() == "0");
                match c.get(1) {
                    Some(_) if optional && drop_optional => String::new(),
                    Some(letter) => letter.as_str().to_owned(),
                    None => " ".to_owned(),
                }
            })
            .into_owned()
    };
    ([reading(false), reading(true)], repeats)
}

/// Whether consecutive whole words join into `name`.
fn words_spell(words: &[String], name: &str) -> bool {
    (0..words.len()).any(|start| {
        let mut joined = String::new();
        words[start..].iter().any(|word| {
            if joined.len() < name.len() {
                joined.push_str(word);
            }
            joined == name
        })
    })
}

/// Whether the words name it. With `any_count`, runs of one letter count as a single one.
fn spells_name(words: &[String], name: &str, any_count: bool) -> bool {
    // Shorter names also appear inside unrelated words, so they must be whole words.
    const DISTINCTIVE_LEN: usize = 6;
    let squeeze = |text: &str| {
        let mut letters: Vec<char> = text.chars().collect();
        if any_count {
            letters.dedup();
        }
        letters.into_iter().collect::<String>()
    };
    if name.len() >= DISTINCTIVE_LEN {
        return squeeze(&words.concat()).contains(&squeeze(name));
    }
    let words: Vec<String> = words.iter().map(|word| squeeze(word)).collect();
    !name.is_empty() && words_spell(&words, &squeeze(name))
}

/// Whether an id or a regex names the repository, read as written or as a regex.
fn names_repo(text: &str, repo_name: &str) -> bool {
    let name = split_words(repo_name).concat();
    let (readings, any_count) = regex_readings(text);
    spells_name(&split_words(text), &name, false)
        || readings.iter().any(|reading| spells_name(&split_words(reading), &name, any_count))
}

/// Whether rule text or a path names the repository, as written or as a regex it quotes. A
/// one-word name inside a longer word is usually a coincidence, such as `server` in `observer`.
fn prose_names_repo(text: &str, repo_name: &str) -> bool {
    static REPEAT: OnceLock<Regex> = OnceLock::new();
    let repeat = REPEAT.get_or_init(|| Regex::new(r"\{[0-9]+(?:,[0-9]*)?\}").unwrap());
    let parts = split_words(repo_name);
    let unquoted = without_class_escapes(&fold_case_classes(text));
    let unquoted = repeat.replace_all(&unquoted, " ");
    [text, &unquoted].into_iter().any(|reading| {
        let words = split_words(reading);
        if parts.len() > 1 {
            return spells_name(&words, &parts.concat(), false);
        }
        parts.first().is_some_and(|name| words_spell(&words, name))
    })
}

/// How a repository is named in shared memory: a private one only by a stable hash.
pub fn shared_source_label(repo: &str, is_private: bool) -> String {
    if is_private {
        format!("private-{}", &sha256_hex(repo)[..8])
    } else {
        repo.rsplit('/').next().unwrap_or(repo).to_owned()
    }
}

fn matches_private_patterns(text: &str, patterns: &[String], private_repo_name: Option<&str>) -> bool {
    if let Some(repo) = private_repo_name
        && contains_repo_boundary(text, repo)
    {
        return true;
    }
    patterns
        .iter()
        .filter(|raw| !raw.trim().is_empty())
        // A pattern that does not compile protects nothing, so it keeps everything private.
        .any(|raw| compile_js_regex(raw, "i").map_or(true, |re| re.is_match(text)))
}

/// Positions of the private patterns this engine cannot compile. The text itself stays private.
pub fn unreadable_private_patterns(patterns: &[Value]) -> impl Iterator<Item = usize> {
    patterns.iter().enumerate().filter_map(|(index, raw)| {
        let raw = raw.as_str()?;
        (!raw.trim().is_empty() && compile_js_regex(raw, "i").is_err()).then_some(index)
    })
}

/// Whether a run may write to shared memory at all.
pub fn can_share(share_scope: &str, is_private: bool, shared_is_public: bool) -> bool {
    share_scope == "all" || (share_scope == "public-only" && (!is_private || !shared_is_public))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeClassification {
    pub scope: String,
    pub stacks: Vec<String>,
}

/// A rule's text followed by its paths.
fn rule_and_paths(candidate: &Value) -> String {
    let rule = candidate.get("rule").and_then(Value::as_str).unwrap_or("");
    let paths = candidate.get("paths").and_then(Value::as_array).into_iter().flatten();
    let paths = paths.filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
    format!("{rule} {paths}")
}

/// Whether a candidate holds a private pattern or the exact name of a private repository.
fn holds_private_terms(candidate: &Value, patterns: &[String], private_repo: Option<&str>) -> bool {
    static GENERATED_ID: OnceLock<Regex> = OnceLock::new();
    let generated = GENERATED_ID.get_or_init(|| Regex::new(r"^learned-[0-9a-f]{10}$").unwrap());
    let field = |key: &str| candidate.get(key).and_then(Value::as_str).unwrap_or("");
    let id = Some(field("id")).filter(|id| !generated.is_match(id)).unwrap_or("");
    let pattern = field("pattern");
    // Neither field is redacted on the way out; a regex may also escape what a pattern names.
    let unescaped = without_class_escapes(pattern).replace('\\', "");
    matches_private_patterns(&rule_and_paths(candidate), patterns, private_repo)
        || [id, pattern, &unescaped]
            .into_iter()
            .filter(|value| !value.is_empty())
            .any(|value| matches_private_patterns(value, patterns, None))
}

/// Classifies a candidate learning into repo, stack, or global scope while enforcing privacy boundaries.
pub fn classify_scope(
    candidate: &Value,
    stacks: &[String],
    is_private: bool,
    share_scope: &str,
    shared_is_public: bool,
    private_patterns: &[String],
    repo_name: Option<&str>,
) -> ScopeClassification {
    static STACK_HINTS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    static GLOBAL_HINTS: OnceLock<Regex> = OnceLock::new();
    static REPO_SPECIFIC: OnceLock<Regex> = OnceLock::new();

    let stack_hints = STACK_HINTS.get_or_init(|| {
        vec![
            ("electron", Regex::new(r"(?i)\b(electron|preload|ipcRenderer|ipcMain|contextBridge|openExternal|BrowserWindow)\b").unwrap()),
            ("react", Regex::new(r"(?i)\b(useEffect|useMemo|useCallback|useState|react|jsx|tsx|re-render|component|createImageBitmap|canvas|downscale|accessibility|aria-)\b").unwrap()),
            ("node-server", Regex::new(r"(?i)\b(sqlite|drizzle|sql|trpc|fastify|express|blob|transaction|mime|mimeType|magic bytes)\b").unwrap()),
            ("typescript", Regex::new(r"(?i)\b(@ts-ignore|@ts-expect-error|tsconfig|as unknown as|discriminated union|type assertion|type guard|typescript)\b").unwrap()),
            ("javascript", Regex::new(r"(?i)\b(AbortSignal\.timeout|unhandledRejection|EventEmitter|Promise\.all|engines\.node|node lts|setInterval|memory leak)\b").unwrap()),
            ("swift", Regex::new(r"(?i)\b(swift|swiftui|mainactor|sendable|task\.sleep|xcode|appkit|uikit|@unchecked)\b").unwrap()),
            ("go", Regex::new(r"(?i)\b(golang|goroutine|context\.context|http\.defaultclient|defer|mutex|channel)\b").unwrap()),
            ("rust", Regex::new(r"(?i)\b(rust|unsafe|unwrap|cargo|borrow|tokio)\b").unwrap()),
        ]
    });
    let global_hints = GLOBAL_HINTS.get_or_init(|| {
        Regex::new(r"(?i)\b(internal reference|decision d\d+|ticket|jira|comment|left accent|accent bar|filler copy|hollow test|assertion|always pass|co-authored-by|voseo|spanish register)\b").unwrap()
    });
    let repo_specific = REPO_SPECIFIC
        .get_or_init(|| Regex::new(r"(?i)\b(tenantId|organizationId|workspaceId|accountId)\b").unwrap());

    let text = rule_and_paths(candidate);
    let private_repo = is_private.then_some(repo_name).flatten();

    if !can_share(share_scope, is_private, shared_is_public)
        || repo_specific.is_match(&text)
        || holds_private_terms(candidate, private_patterns, private_repo)
    {
        return ScopeClassification {
            scope: "repo".into(),
            stacks: Vec::new(),
        };
    }
    if global_hints.is_match(&text) {
        return ScopeClassification {
            scope: "global".into(),
            stacks: Vec::new(),
        };
    }
    let matched: Vec<String> = stack_hints
        .iter()
        .filter(|(_, re)| re.is_match(&text))
        .map(|(id, _)| (*id).to_owned())
        .collect();
    if !matched.is_empty() {
        return ScopeClassification {
            scope: "stack".into(),
            stacks: matched,
        };
    }
    if let Some(sc) = candidate.get("scope").and_then(Value::as_str)
        && VALID_SCOPES.contains(&sc)
        // Without an active stack there is no shared stack file to route to.
        && (sc != "stack" || !stacks.is_empty())
    {
        return ScopeClassification {
            scope: sc.to_owned(),
            stacks: if sc == "stack" {
                stacks.to_vec()
            } else {
                Vec::new()
            },
        };
    }
    ScopeClassification {
        scope: "repo".into(),
        stacks: Vec::new(),
    }
}

pub fn sanitize_shared_candidate(
    candidate: &Value,
    is_private: bool,
    private_patterns: &[String],
    repo_name: Option<&str>,
) -> Value {
    static WORKSPACE_PREFIX: OnceLock<Regex> = OnceLock::new();
    let ws_prefix = WORKSPACE_PREFIX.get_or_init(|| Regex::new(r"^(?:apps|packages)/[^/]+/").unwrap());

    let private_repo = is_private.then_some(repo_name).flatten();
    let mut seen = HashSet::new();
    let mut generic_paths = Vec::new();
    if let Some(arr) = candidate.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(p) = item.as_str() {
                let normalized = ws_prefix.replace(p, "**/").into_owned();
                if !matches_private_patterns(&normalized, private_patterns, private_repo)
                    && seen.insert(normalized.clone())
                {
                    generic_paths.push(Value::String(normalized));
                }
            }
        }
    }

    let mut out = candidate.clone();
    if let Some(obj) = out.as_object_mut() {
        if let Some(repo) = private_repo
            && let Some(rule) = obj.get("rule").and_then(Value::as_str)
        {
            let cleaned = replace_repo_boundary(rule, repo, "the repository");
            obj.insert("rule".into(), Value::String(cleaned));
        }
        obj.insert("paths".into(), Value::Array(generic_paths));
        if is_private {
            obj.insert("origin".into(), json!({ "repo": "private" }));
        }
    }
    out
}

/// Whether a private rule's text or paths still name the repository once redacted.
fn still_names_repo(candidate: &Value, private_patterns: &[String], repo_name: &str) -> bool {
    let shared = sanitize_shared_candidate(candidate, true, private_patterns, Some(repo_name));
    let paths = shared["paths"].as_array().into_iter().flatten();
    std::iter::once(&shared["rule"])
        .chain(paths)
        .filter_map(Value::as_str)
        .any(|value| prose_names_repo(value, repo_name))
}

fn normalize_rule_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether two rules say the same. One held for privacy needs only the same text, because its hub
/// copy may have lost the rest when it was redacted.
fn same_rule(held: &Value, new: &Value, text_only: bool) -> bool {
    let same = |key: &str| {
        let text = |rule: &Value| rule[key].as_str().unwrap_or("").trim().to_owned();
        text(held) == text(new)
    };
    let paths = |rule: &Value| -> HashSet<String> {
        let list = rule["paths"].as_array().into_iter().flatten();
        list.filter_map(Value::as_str).map(str::to_owned).collect()
    };
    same("rule")
        && (text_only || (same("pattern") && same("severity") && paths(held) == paths(new)))
}

/// Trims what JS `trim()` trims, so both engines cut the same text.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Neutralizes mentions, images and raw HTML, code spans included.
fn neutralize(text: &str) -> String {
    static REFERENCE_RE: OnceLock<Regex> = OnceLock::new();
    static MENTION_RE: OnceLock<Regex> = OnceLock::new();
    static IMAGE_RE: OnceLock<Regex> = OnceLock::new();
    // GitHub decodes character references before it links mentions, so none may give `@` or a letter.
    let reference_re = REFERENCE_RE
        .get_or_init(|| Regex::new(r"(?i-u)&(#[0-9]+|#x[0-9a-f]+|commat|fjlig);").unwrap());
    let mention_re = MENTION_RE.get_or_init(|| Regex::new(r"@([0-9A-Za-z_])").unwrap());
    // The whole run of `!`: removing only one would turn `!![` into a live image.
    let image_re = IMAGE_RE.get_or_init(|| Regex::new(r"!+\[").unwrap());
    let references = reference_re.replace_all(text, |found: &Captures<'_>| {
        let name = &found[1];
        let code = match name.strip_prefix('#') {
            Some(hex) if hex.starts_with(['x', 'X']) => u32::from_str_radix(&hex[1..], 16),
            Some(decimal) => decimal.parse(),
            None => Ok(64),
        };
        let mention = code
            .ok()
            .and_then(char::from_u32)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
        if mention {
            format!("&amp;{name};")
        } else {
            found[0].to_owned()
        }
    });
    let mentions = mention_re.replace_all(&references, "@\u{200b}$1");
    image_re.replace_all(&mentions, "[").replace('<', "&lt;")
}

/// GitHub never opens a code span with a longer run.
const MAX_BACKTICK_RUN: usize = 80;

fn blank_at(text: &str, from: usize) -> usize {
    text[from..]
        .find([' ', '\t'])
        .map_or(text.len(), |at| from + at)
}

/// Where a link target that starts after `](` closes, title included, or `None` when it stays open.
fn link_target_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let skip_blanks = |mut from: usize| {
        while matches!(bytes.get(from), Some(b' ' | b'\t')) {
            from += 1;
        }
        from
    };
    let mut i = skip_blanks(start);
    let blank = blank_at(text, i);
    let mut depth = 0usize;
    while i < blank {
        match bytes[i] {
            b'\\' if i + 1 < blank => i += 1,
            b'(' => depth += 1,
            b')' if depth == 0 => return Some(i + 1),
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    i = skip_blanks(blank);
    let quote = match bytes.get(i)? {
        b'(' => ')',
        b'"' => '"',
        b'\'' => '\'',
        _ => return None,
    };
    let close = i + 1 + text[i + 1..].find(quote)?;
    if bytes[close - 1] == b'\\' {
        return None;
    }
    let end = skip_blanks(close + 1);
    (bytes.get(end) == Some(&b')')).then_some(end + 1)
}

/// Flattens prose to one line and neutralizes mentions, images and HTML outside code spans.
/// Nothing stays open at the end, so the text is also safe next to other text on the same line.
pub fn sanitize_prose(text: &str, max: usize) -> String {
    static CTRL_RE: OnceLock<Regex> = OnceLock::new();
    static NL_WS: OnceLock<Regex> = OnceLock::new();
    static TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static TICKS_RE: OnceLock<Regex> = OnceLock::new();
    static DEFINITION_RE: OnceLock<Regex> = OnceLock::new();
    let ctrl_re = CTRL_RE.get_or_init(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]").unwrap());
    let nl_ws = NL_WS.get_or_init(|| Regex::new(r"[ \t]*[\r\n][ \t\r\n]*").unwrap());
    let token_re = TOKEN_RE
        .get_or_init(|| Regex::new(r"`+|\\[\\`]|\]\(|(?i-u:(?:https?|ftp)://|www\.)").unwrap());
    let ticks_re = TICKS_RE.get_or_init(|| Regex::new("`+").unwrap());

    let printable = ctrl_re.replace_all(slice_utf16(text, max), " ");
    let flat = nl_ws.replace_all(&printable, " ");
    let mut out = String::with_capacity(flat.len());
    let mut from = 0usize;
    let mut scan = 0usize;
    // GitHub reads a backtick in a bare URL or a link target as text, not code.
    let mut target_end = 0usize;
    while let Some(found) = token_re.find_at(&flat, scan) {
        let (token, end) = (found.as_str(), found.end());
        scan = end;
        if token == "](" {
            if let Some(close) = link_target_end(&flat, end) {
                target_end = target_end.max(close);
            } else {
                out.push_str(&neutralize(&flat[from..found.start()]));
                out.push_str(r"]\(");
                from = end;
            }
        } else if token.starts_with(|c: char| c.is_ascii_alphabetic()) {
            target_end = target_end.max(blank_at(&flat, end));
        }
        if !token.starts_with('`') {
            continue;
        }
        out.push_str(&neutralize(&flat[from..found.start()]));
        let close = (found.start() >= target_end && token.len() <= MAX_BACKTICK_RUN)
            .then(|| {
                ticks_re
                    .find_iter(&flat[end..])
                    .find(|run| run.len() == token.len())
            })
            .flatten();
        if let Some(run) = close {
            scan = end + run.end();
            out.push_str(&flat[found.start()..scan]);
        } else {
            // Escaped, so it cannot pair with a backtick in the text next to it.
            out.push_str(&r"\`".repeat(token.len()));
        }
        from = scan;
    }
    out.push_str(&neutralize(&flat[from..]));
    let mut out = js_trim(&out).to_owned();
    // A definition such as `[x]: url` can make a later `][x]` a link, with any backtick in its label.
    let definition_re = DEFINITION_RE.get_or_init(|| {
        Regex::new(r"^((?:[ \t>]|[-+*][ \t]|[0-9]{1,9}[.)][ \t])*)\[(?:\\(?s:.)|[^\\\]])*\]:")
            .unwrap()
    });
    if let Some(prefix) = definition_re.captures(&out).map(|found| found[1].len()) {
        out.insert(prefix, '\\');
    }
    if out.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1 {
        out.push('\\');
    }
    out
}

/// Escapes model prose for a comment, code spans included, and keeps its line breaks.
pub fn escape_prose(text: &str, max: usize) -> String {
    js_trim(&neutralize(slice_utf16(text, max))).to_owned()
}

pub fn sanitize_xml_text(value: &str, max: usize) -> String {
    static CTRL_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let ctrl_re =
        CTRL_RE.get_or_init(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]").unwrap());
    let tag_re = TAG_RE.get_or_init(|| {
        Regex::new(r"(?i)<\s*/?\s*(?:existing_learnings|existing_ast_grep|existing_path_instructions|maintainer_comments|regression|regressed_pr|revert_or_hotfix_pr|pr_body|diff)\b[^>]*>").unwrap()
    });
    let no_ctrl = ctrl_re.replace_all(value, "");
    let no_tags = tag_re.replace_all(&no_ctrl, "[redacted-tag]");
    slice_utf16(&no_tags, max).to_owned()
}

/// Wraps untrusted text in a one-line code span that nothing inside it can close.
pub fn inline_code(text: &str, max: usize) -> String {
    static CTRL_RE: OnceLock<Regex> = OnceLock::new();
    let ctrl_re = CTRL_RE.get_or_init(|| Regex::new(r"[\x00-\x1f\x7f]").unwrap());
    let replaced = ctrl_re.replace_all(text, " ");
    let clean = js_trim(slice_utf16(&replaced, max));
    if clean.is_empty() {
        return String::new();
    }
    let longest = clean.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    if longest >= MAX_BACKTICK_RUN {
        return format!("`{}`", clean.replace('`', "'"));
    }
    let fence = "`".repeat(longest + 1);
    let pad = if clean.starts_with('`') || clean.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{clean}{pad}{fence}")
}

fn safe_json_fence(value: &Value) -> String {
    let json = serde_json::to_string_pretty(value).unwrap_or_else(|_| "[]".into());
    let fence = if json.contains("```") { "````" } else { "```" };
    format!("{fence}json\n{json}\n{fence}")
}

fn comment_path_glob(file: &str) -> String {
    match file.rfind('/') {
        None => escape_glob(file),
        Some(slash) => format!("{}/**", escape_glob(&file[..slash])),
    }
}

fn is_safe_glob(value: &str) -> bool {
    !value.trim().is_empty()
        && utf16_len(value) <= 200
        && !value.bytes().any(|b| b <= 0x1F || b == 0x7F)
        && !value.contains("..")
}

pub fn learning_id(text: &str) -> String {
    let normalized = text.trim().to_lowercase();
    format!("learned-{}", &sha256_hex(&normalized)[..10])
}

/// Checks a candidate pattern against length cap and static ReDoS analyzer.
fn checked_pattern(pattern: Option<&str>, prior_risk: Option<&str>) -> (Option<String>, Option<String>) {
    let trimmed = pattern.map(str::trim).filter(|s| !s.is_empty());
    let Some(pat) = trimmed else {
        return (None, prior_risk.map(str::to_owned));
    };
    let risk = if utf16_len(pat) > 200 {
        Some("it is longer than 200 characters".to_owned())
    } else {
        regex_risk(pat, "")
    };
    if risk.is_some() {
        (None, risk)
    } else {
        (Some(pat.to_owned()), None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegressionPull {
    pub pr: u64,
    pub kind: String,
    pub title: String,
    pub merged_at: Option<String>,
    pub target_pr: Option<u64>,
    pub reverted_commit: Option<String>,
    pub reason: String,
}

fn first_same_repo_match(
    text: &str,
    regex: &Regex,
    self_number: u64,
    lower_repo: &str,
) -> Option<u64> {
    for caps in regex.captures_iter(text) {
        let cross_repo = caps.get(1).or_else(|| caps.get(4)).map(|m| m.as_str());
        if let Some(cr) = cross_repo
            && (lower_repo.is_empty() || cr.to_lowercase() != lower_repo)
        {
            continue;
        }
        let num_str = caps
            .get(2)
            .or_else(|| caps.get(3))
            .or_else(|| caps.get(5))
            .map(|m| m.as_str())?;
        if let Ok(num) = num_str.parse::<u64>()
            && num > 0
            && num != self_number
        {
            return Some(num);
        }
    }
    None
}

/// Classifies a single pull request as a post-merge regression (`revert` or `hotfix`), or `None`.
pub fn parse_regression_pull(pr: &Value, repo: &str) -> Option<RegressionPull> {
    static REVERT_TITLE: OnceLock<Regex> = OnceLock::new();
    static REVERT_TITLE_DIRECT_PR: OnceLock<Regex> = OnceLock::new();
    static REVERT_TITLE_PAREN_PR: OnceLock<Regex> = OnceLock::new();
    static REVERT_BODY_PR: OnceLock<Regex> = OnceLock::new();
    static REVERT_COMMIT_SHA: OnceLock<Regex> = OnceLock::new();
    static REGRESSION_PR_REF: OnceLock<Regex> = OnceLock::new();
    static BROKEN_BY_PR_REF: OnceLock<Regex> = OnceLock::new();
    static HOTFIX_PR_REF: OnceLock<Regex> = OnceLock::new();
    static HOTFIX_TITLE: OnceLock<Regex> = OnceLock::new();
    static HOTFIX_FOLLOWUP_REF: OnceLock<Regex> = OnceLock::new();

    let revert_title = REVERT_TITLE.get_or_init(|| Regex::new(r"(?i)^revert\b").unwrap());
    let revert_title_direct = REVERT_TITLE_DIRECT_PR.get_or_init(|| {
        Regex::new(r"(?i)^revert\s+(?:(?:pull\s+request|pr)\s+)?(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+))\b").unwrap()
    });
    let revert_title_paren = REVERT_TITLE_PAREN_PR
        .get_or_init(|| Regex::new(r"(?i)^revert\b[^\n]{0,160}\(#(\d+)\)").unwrap());
    let revert_body = REVERT_BODY_PR.get_or_init(|| {
        Regex::new(r"(?i)\breverts\s+(?:(?:pull\s+request|pr)\s+)?(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+)|https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/(\d+))\b").unwrap()
    });
    let revert_sha = REVERT_COMMIT_SHA
        .get_or_init(|| Regex::new(r"(?i)\bthis\s+reverts\s+commit\s+([0-9a-f]{7,40})\b").unwrap());
    let regression_ref = REGRESSION_PR_REF.get_or_init(|| {
        Regex::new(r"(?i)\b(?:(?:fix(?:e[sd])?|resolv(?:e[sd]?|ing)|address(?:e[sd]|ing)?|patch(?:e[sd]|ing)?)\s+(?:a\s+|the\s+)?)?regression\s+(?:from|in|after|caused\s+by|introduced\s+(?:by|in))\s+(?:(?:pull\s+request|pr)\s+)?(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+)|https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/(\d+))\b").unwrap()
    });
    let broken_by_ref = BROKEN_BY_PR_REF.get_or_init(|| {
        Regex::new(r"(?i)\b(?:broken|regressed)\s+(?:by|in)\s+(?:(?:pull\s+request|pr)\s+)?(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+)|https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/(\d+))\b").unwrap()
    });
    let hotfix_ref = HOTFIX_PR_REF.get_or_init(|| {
        Regex::new(r"(?i)\bhotfix(?:\([^)]+\))?:?\s+(?:for|from|of|to|after)\s+(?:(?:pull\s+request|pr)\s+)?(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+)|https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/(\d+))\b").unwrap()
    });
    let hotfix_title = HOTFIX_TITLE.get_or_init(|| Regex::new(r"(?i)^hotfix(?:\([^)]+\))?:").unwrap());
    let hotfix_followup = HOTFIX_FOLLOWUP_REF.get_or_init(|| {
        Regex::new(r"(?i)\b(?:for|from|after|caused\s+by|introduced\s+(?:by|in)|pull\s+request|pr)\s+(?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)|#(\d+)|https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/(\d+))\b").unwrap()
    });

    let obj = pr.as_object()?;
    let number = obj.get("number")?.as_u64().filter(|&n| n > 0)?;
    let lower_repo = repo.to_lowercase();
    let title = slice_utf16(obj.get("title").and_then(Value::as_str).unwrap_or("").trim(), 300);
    let body = slice_utf16(obj.get("body").and_then(Value::as_str).unwrap_or(""), 6_000);
    let commit_messages: Vec<&str> = obj
        .get("commits")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(20)
                .map(|c| {
                    let msg = c
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| c.pointer("/commit/message").and_then(Value::as_str))
                        .unwrap_or("");
                    slice_utf16(msg, 400)
                })
                .collect()
        })
        .unwrap_or_default();

    let mut parts = Vec::new();
    if !title.is_empty() {
        parts.push(title);
    }
    if !body.is_empty() {
        parts.push(body);
    }
    for msg in &commit_messages {
        if !msg.is_empty() {
            parts.push(*msg);
        }
    }
    let combined = parts.join("\n");
    let merged_at = obj
        .get("merged_at")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let short_title = slice_utf16(title, 200).to_owned();

    let reverted_commit = revert_sha
        .captures(&combined)
        .map(|c| c[1].to_lowercase());
    let revert_body_pr = first_same_repo_match(&combined, revert_body, number, &lower_repo);
    let direct_revert_pr = revert_title_direct.captures(title).and_then(|caps| {
        let cross = caps.get(1).map(|m| m.as_str());
        if let Some(cr) = cross
            && (lower_repo.is_empty() || cr.to_lowercase() != lower_repo)
        {
            return None;
        }
        let num = caps
            .get(2)
            .or_else(|| caps.get(3))?
            .as_str()
            .parse::<u64>()
            .ok()?;
        (num > 0 && num != number).then_some(num)
    });
    let paren_revert_pr = revert_title_paren
        .captures(title)
        .and_then(|c| c[1].parse::<u64>().ok())
        .filter(|&n| n > 0 && n != number);

    let is_revert_title = revert_title.is_match(title);
    let has_revert_commit = commit_messages.iter().any(|msg| {
        let first_line = msg.split('\n').next().unwrap_or("").trim();
        revert_title.is_match(first_line)
    });

    if is_revert_title || revert_body_pr.is_some() || reverted_commit.is_some() || has_revert_commit {
        let target_pr = revert_body_pr.or(direct_revert_pr).or(paren_revert_pr);
        let reason = if is_revert_title {
            "revert-title"
        } else if revert_body_pr.is_some() {
            "revert-body"
        } else {
            "revert-commit"
        };
        return Some(RegressionPull {
            pr: number,
            kind: "revert".into(),
            title: short_title,
            merged_at,
            target_pr,
            reverted_commit,
            reason: reason.into(),
        });
    }

    let regression_target = first_same_repo_match(&combined, regression_ref, number, &lower_repo)
        .or_else(|| first_same_repo_match(&combined, broken_by_ref, number, &lower_repo));
    if let Some(target) = regression_target {
        return Some(RegressionPull {
            pr: number,
            kind: "hotfix".into(),
            title: short_title,
            merged_at,
            target_pr: Some(target),
            reverted_commit: None,
            reason: "regression-ref".into(),
        });
    }

    let hotfix_target = first_same_repo_match(&combined, hotfix_ref, number, &lower_repo).or_else(
        || {
            if hotfix_title.is_match(title) {
                first_same_repo_match(&combined, hotfix_followup, number, &lower_repo)
            } else {
                None
            }
        },
    );
    if let Some(target) = hotfix_target {
        return Some(RegressionPull {
            pr: number,
            kind: "hotfix".into(),
            title: short_title,
            merged_at,
            target_pr: Some(target),
            reverted_commit: None,
            reason: "hotfix-ref".into(),
        });
    }

    None
}

/// Deterministically scans merged pull requests within the lookback window to detect regressions.
pub fn detect_regression_pulls(
    pulls: &[Value],
    repo: &str,
    now_ms: i64,
    lookback_days: i64,
    max_pulls: usize,
    max_regressions: usize,
) -> Vec<RegressionPull> {
    static SHA_RE: OnceLock<Regex> = OnceLock::new();
    let sha_re = SHA_RE.get_or_init(|| Regex::new(r"^[0-9a-f]{7,40}$").unwrap());

    let bounded_len = max_pulls.clamp(1, 100);
    let merged: Vec<&Value> = pulls
        .iter()
        .take(bounded_len)
        .filter(|pr| {
            pr.get("merged_at")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || pr.get("merged").and_then(Value::as_bool) == Some(true)
        })
        .collect();

    let mut sha_index: Vec<(String, u64)> = Vec::new();
    let mut sha_pos: HashMap<String, usize> = HashMap::new();
    for pr in &merged {
        let sha = pr
            .get("merge_commit_sha")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if sha_re.is_match(&sha)
            && let Some(num) = pr.get("number").and_then(Value::as_u64)
        {
            if let Some(&idx) = sha_pos.get(&sha) {
                sha_index[idx].1 = num;
            } else {
                sha_pos.insert(sha.clone(), sha_index.len());
                sha_index.push((sha, num));
            }
        }
    }

    let days = if lookback_days <= 0 {
        DEFAULT_REGRESSION_LOOKBACK_DAYS
    } else {
        lookback_days.clamp(1, 180)
    };
    let cutoff = now_ms - days * DAY_MS;
    let cap = max_regressions.clamp(1, 10);
    let mut seen = HashSet::new();
    let mut detected = Vec::new();

    for pr in merged {
        let Some(pr_num) = pr.get("number").and_then(Value::as_u64) else {
            continue;
        };
        if seen.contains(&pr_num) {
            continue;
        }
        if let Some(merged_at) = pr.get("merged_at").and_then(Value::as_str)
            && let Some(ts) = parse_iso8601_ms(merged_at)
            && ts < cutoff
        {
            continue;
        }
        let Some(mut parsed) = parse_regression_pull(pr, repo) else {
            continue;
        };
        seen.insert(pr_num);
        if parsed.target_pr.is_none()
            && let Some(ref rev) = parsed.reverted_commit
            && let Some(&(_, target_num)) = sha_index
                .iter()
                .find(|(sha, _)| sha.starts_with(rev.as_str()) || rev.starts_with(sha.as_str()))
            && target_num != pr_num
        {
            parsed.target_pr = Some(target_num);
        }
        detected.push(parsed);
        if detected.len() >= cap {
            break;
        }
    }
    detected
}

#[derive(Debug, Clone)]
pub struct ValidatedRegressions {
    pub learnings: Vec<(Value, Option<String>)>, // (entry, dropped_pattern_reason)
    pub ast_grep_candidates: Vec<Value>,
    pub path_instruction_candidates: Vec<Value>,
}

/// Strictly validates and deduplicates regression-derived candidates.
pub fn validate_regression_candidates(
    raw: Option<&Value>,
    harvested_regressions: &[Value],
    existing_learnings: &[Value],
    existing_ast_grep: &[Value],
    existing_path_instructions: &[Value],
    repo_short: &str,
) -> ValidatedRegressions {
    static SAFE_RULE_ID: OnceLock<Regex> = OnceLock::new();
    static SAFE_AST_LANG: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let safe_rule_id = SAFE_RULE_ID.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,60}$").unwrap());
    let safe_ast_lang =
        SAFE_AST_LANG.get_or_init(|| Regex::new(r"(?i)^[a-z][a-z0-9_+-]{0,29}$").unwrap());
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

    let Some(raw_obj) = raw.and_then(Value::as_object) else {
        return ValidatedRegressions {
            learnings: Vec::new(),
            ast_grep_candidates: Vec::new(),
            path_instruction_candidates: Vec::new(),
        };
    };

    let known_fix_prs: HashSet<u64> = harvested_regressions
        .iter()
        .filter_map(|r| r.pointer("/fixPr/number").and_then(Value::as_u64))
        .filter(|&n| n > 0)
        .collect();
    let known_regressed_prs: HashSet<u64> = harvested_regressions
        .iter()
        .filter_map(|r| r.pointer("/regressedPr/number").and_then(Value::as_u64))
        .filter(|&n| n > 0)
        .collect();
    let norm_pr_ref = |val: Option<&Value>, allowed: &HashSet<u64>| -> u64 {
        val.and_then(Value::as_u64)
            .filter(|&n| n > 0 && allowed.contains(&n))
            .unwrap_or(0)
    };

    let mut seen_learning_ids: HashSet<String> = existing_learnings
        .iter()
        .filter_map(|l| l.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut learnings = Vec::new();
    if let Some(arr) = raw_obj.get("learnings").and_then(Value::as_array) {
        for c in arr {
            let Some(co) = c.as_object() else { continue };
            let rule_raw = co.get("rule").and_then(Value::as_str).unwrap_or("");
            let rule = ws_re.replace_all(rule_raw, " ").trim().to_owned();
            if rule.is_empty() || utf16_len(&rule) > 240 {
                continue;
            }
            let raw_id = co.get("id").and_then(Value::as_str).unwrap_or("");
            let id = if safe_rule_id.is_match(raw_id) {
                raw_id.to_owned()
            } else {
                learning_id(&rule)
            };
            if !seen_learning_ids.insert(id.clone()) {
                continue;
            }
            let paths: Vec<String> = co
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .filter(|p| is_safe_glob(p))
                        .map(|p| p.trim().to_owned())
                        .take(10)
                        .collect()
                })
                .unwrap_or_default();
            let stacks: Vec<String> = co
                .get("stacks")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| s.trim().to_lowercase())
                        .take(8)
                        .collect()
                })
                .unwrap_or_default();
            let source_pr = norm_pr_ref(co.get("sourcePr"), &known_fix_prs);
            let regressed_pr = norm_pr_ref(co.get("regressedPr"), &known_regressed_prs);
            let mut origin = Map::new();
            if !repo_short.is_empty() {
                origin.insert("repo".into(), json!(repo_short));
            }
            if source_pr > 0 {
                origin.insert("pr".into(), json!(source_pr));
            }
            if regressed_pr > 0 {
                origin.insert("regressedPr".into(), json!(regressed_pr));
            }
            origin.insert("kind".into(), json!("regression"));

            let scope = co
                .get("scope")
                .and_then(Value::as_str)
                .filter(|s| VALID_SCOPES.contains(s))
                .unwrap_or("repo");
            let category = co
                .get("category")
                .and_then(Value::as_str)
                .filter(|s| LEARNING_CATEGORIES.contains(s))
                .unwrap_or("correctness");
            let severity = if co.get("severity").and_then(Value::as_str) == Some("maintainer") {
                "maintainer"
            } else {
                "suggestion"
            };
            let (pattern, risk) = checked_pattern(co.get("pattern").and_then(Value::as_str), None);
            let entry = json!({
                "id": id,
                "scope": scope,
                "stacks": stacks,
                "paths": paths,
                "category": category,
                "severity": severity,
                "rule": rule,
                "pattern": pattern,
                "origin": Value::Object(origin),
            });
            learnings.push((entry, risk));
        }
    }

    let mut seen_ast_ids: HashSet<String> = existing_ast_grep
        .iter()
        .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut ast_grep_candidates = Vec::new();
    if let Some(arr) = raw_obj.get("astGrepCandidates").and_then(Value::as_array) {
        for item in arr {
            let Some(io) = item.as_object() else { continue };
            let candidate = io
                .get("rule")
                .and_then(Value::as_object)
                .unwrap_or(io);
            let id = candidate
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let severity = candidate.get("severity").and_then(Value::as_str).unwrap_or("");
            let language = candidate
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let pattern = candidate
                .get("pattern")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let message_raw = candidate.get("message").and_then(Value::as_str).unwrap_or("");
            let message = ws_re.replace_all(message_raw, " ").trim().to_owned();
            if !safe_rule_id.is_match(id)
                || seen_ast_ids.contains(id)
                || !AST_GREP_SEVERITIES.contains(&severity)
                || !safe_ast_lang.is_match(language)
                || pattern.is_empty()
                || utf16_len(pattern) > 2000
                || message.is_empty()
                || utf16_len(&message) > 300
            {
                continue;
            }
            let paths: Vec<String> = candidate
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .filter(|p| is_safe_glob(p))
                        .map(|p| p.trim().to_owned())
                        .take(10)
                        .collect()
                })
                .unwrap_or_default();
            seen_ast_ids.insert(id.to_owned());
            let mut rule_map = Map::new();
            rule_map.insert("id".into(), json!(id));
            rule_map.insert("severity".into(), json!(severity));
            rule_map.insert("language".into(), json!(language));
            rule_map.insert("pattern".into(), json!(pattern));
            rule_map.insert("message".into(), json!(message));
            if !paths.is_empty() {
                rule_map.insert("paths".into(), json!(paths));
            }
            ast_grep_candidates.push(json!({
                "rule": Value::Object(rule_map),
                "sourcePr": norm_pr_ref(io.get("sourcePr"), &known_fix_prs),
                "regressedPr": norm_pr_ref(io.get("regressedPr"), &known_regressed_prs),
            }));
        }
    }

    let path_key = |paths: &[String], instructions: &str| -> String {
        let mut sorted: Vec<String> = paths.iter().map(|p| p.trim().to_owned()).collect();
        sorted.sort();
        format!("{}::{}", sorted.join("|"), instructions.trim().to_lowercase())
    };
    let mut seen_path_keys: HashSet<String> = existing_path_instructions
        .iter()
        .map(|entry| {
            let paths: Vec<String> = entry
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let instr = entry
                .get("instructions")
                .and_then(Value::as_str)
                .unwrap_or("");
            path_key(&paths, instr)
        })
        .collect();
    let mut path_instruction_candidates = Vec::new();
    if let Some(arr) = raw_obj
        .get("pathInstructionCandidates")
        .and_then(Value::as_array)
    {
        for item in arr {
            let Some(io) = item.as_object() else { continue };
            let candidate = io
                .get("entry")
                .and_then(Value::as_object)
                .unwrap_or(io);
            let mut seen_p = HashSet::new();
            let mut paths = Vec::new();
            if let Some(pa) = candidate.get("paths").and_then(Value::as_array) {
                for p in pa.iter().filter_map(Value::as_str).filter(|p| is_safe_glob(p)).take(10) {
                    let t = p.trim().to_owned();
                    if seen_p.insert(t.clone()) {
                        paths.push(t);
                    }
                }
            }
            let instr_raw = candidate
                .get("instructions")
                .and_then(Value::as_str)
                .unwrap_or("");
            let instructions = ws_re.replace_all(instr_raw, " ").trim().to_owned();
            if paths.is_empty() || instructions.is_empty() || utf16_len(&instructions) > 4000 {
                continue;
            }
            let key = path_key(&paths, &instructions);
            if !seen_path_keys.insert(key) {
                continue;
            }
            path_instruction_candidates.push(json!({
                "entry": { "paths": paths, "instructions": instructions },
                "sourcePr": norm_pr_ref(io.get("sourcePr"), &known_fix_prs),
                "regressedPr": norm_pr_ref(io.get("regressedPr"), &known_regressed_prs),
            }));
        }
    }

    ValidatedRegressions {
        learnings,
        ast_grep_candidates,
        path_instruction_candidates,
    }
}

/// Turns harvested signals and existing stores into local/shared learning updates, retirements, promotions, and proposals.
pub fn plan_learning_updates(input: &Value) -> Value {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

    let obj = input.as_object();
    let repo = obj
        .and_then(|o| o.get("repo"))
        .and_then(Value::as_str)
        .unwrap_or("owner/repo");
    let repo_short = repo.rsplit('/').next().unwrap_or(repo);
    let config = obj.and_then(|o| o.get("config")).cloned().unwrap_or_else(|| json!({}));
    let threshold = config
        .pointer("/learnings/retireThreshold")
        .and_then(Value::as_f64)
        .unwrap_or(0.4);
    let min_samples = config
        .pointer("/learnings/retireMinSamples")
        .and_then(Value::as_f64)
        .unwrap_or(5.0);
    let share_scope = config
        .pointer("/learnings/shareScope")
        .and_then(Value::as_str)
        .unwrap_or("public-only");
    let private_patterns: Vec<String> = config
        .pointer("/learnings/privatePatterns")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();

    let is_private = obj
        .and_then(|o| o.get("isPrivate"))
        .and_then(Value::as_bool)
        == Some(true);
    let shared_is_public = obj
        .and_then(|o| o.get("sharedIsPublic"))
        .and_then(Value::as_bool)
        != Some(false);
    let stacks: Vec<String> = obj
        .and_then(|o| o.get("stacks"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();

    let mut next_local = parse_learnings_doc(obj.and_then(|o| o.get("currentLocal")));
    let signals = obj.and_then(|o| o.get("signals"));
    if let Some(harvested_at) = signals.and_then(|s| s.get("harvestedAt")).and_then(Value::as_str)
        && let Some(nl_obj) = next_local.as_object_mut()
    {
        nl_obj.insert("lastHarvestAt".into(), json!(harvested_at));
    }

    let mut retirements = Vec::new();
    let mut promotions = Vec::new();
    let mut dropped_patterns = Vec::new();
    let mut local_ids = HashSet::new();

    if let Some(learnings_arr) = next_local.get_mut("learnings").and_then(Value::as_array_mut) {
        for entry in learnings_arr.iter_mut() {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                local_ids.insert(id.to_owned());
            }
            let stats = aggregate_stats(entry);
            let is_active = entry.get("status").and_then(Value::as_str) == Some("active");
            if is_active && stats.shown >= min_samples && stats.dismiss_rate >= threshold {
                if let Some(eo) = entry.as_object_mut() {
                    eo.insert("status".into(), json!("retired"));
                }
                retirements.push(json!({
                    "id": entry["id"],
                    "scope": "repo",
                    "dismissRate": stats.dismiss_rate,
                }));
            }
            let still_active = entry.get("status").and_then(Value::as_str) == Some("active");
            if still_active
                && entry.get("pattern").and_then(Value::as_str).is_some_and(|p| !p.is_empty())
                && stats.accepted >= 2.0
                && stats.dismissed == 0.0
            {
                let (checked, reason) =
                    checked_pattern(entry.get("pattern").and_then(Value::as_str), None);
                if let Some(r) = reason {
                    dropped_patterns.push(json!({ "id": entry["id"], "reason": r }));
                }
                if checked.is_none() {
                    continue;
                }
                promotions.push(json!({
                    "id": entry["id"],
                    "severity": entry["severity"],
                    "paths": entry["paths"],
                    "pattern": entry["pattern"],
                    "message": entry["rule"],
                }));
            }
        }
    }

    let current_shared_map = obj
        .and_then(|o| o.get("currentShared"))
        .and_then(Value::as_object);
    let hub_rules =
        current_shared_map.map(|docs| effective_hub_rules(docs, &stacks)).unwrap_or_default();
    let mut hub_all_ids: HashSet<String> = HashSet::new();
    let mut hub_all_texts: HashSet<String> = HashSet::new();
    if let Some(docs) = current_shared_map {
        for raw_doc in docs.values() {
            let doc = parse_learnings_doc(Some(raw_doc));
            if let Some(arr) = doc.get("learnings").and_then(Value::as_array) {
                for entry in arr {
                    if let Some(stored_id) = entry.get("id").and_then(Value::as_str)
                        && !stored_id.is_empty()
                    {
                        hub_all_ids.insert(stored_id.to_owned());
                    }
                    if let Some(stored_rule) = entry.get("rule").and_then(Value::as_str) {
                        let norm = normalize_rule_text(stored_rule);
                        if !norm.is_empty() {
                            hub_all_texts.insert(norm);
                        }
                    }
                }
            }
        }
    }

    let harvested_regs: Vec<Value> = signals
        .and_then(|s| s.get("regressions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let existing_ast: Vec<Value> = config
        .pointer("/rules/astGrep")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let existing_pi: Vec<Value> = config
        .pointer("/ai/pathInstructions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let validated_regs = validate_regression_candidates(
        obj.and_then(|o| o.get("regressionCandidates")),
        &harvested_regs,
        // Hub rules are compared by content below: the same id alone may be a local override.
        next_local["learnings"].as_array().map_or(&[], Vec::as_slice),
        &existing_ast,
        &existing_pi,
        repo_short,
    );

    let comment_candidates: Vec<(Value, Option<String>)> = match obj.and_then(|o| o.get("candidates")) {
        Some(Value::Array(arr)) => arr.iter().map(|c| (c.clone(), None)).collect(),
        _ => signals
            .and_then(|s| s.get("maintainerComments"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        let cpath = c.get("path").and_then(Value::as_str);
                        let cbody = c.get("body").and_then(Value::as_str).unwrap_or("");
                        let id = learning_id(&format!("{}:{cbody}", cpath.unwrap_or("")));
                        let flat = ws_re.replace_all(cbody, " ");
                        let rule = slice_utf16(&flat, 220).to_owned();
                        let paths = match cpath.filter(|p| !p.is_empty()) {
                            Some(p) => vec![comment_path_glob(p)],
                            None => Vec::new(),
                        };
                        (
                            json!({
                                "id": id,
                                "rule": rule,
                                "paths": paths,
                                "category": "convention",
                                "severity": "maintainer",
                                "origin": { "repo": repo_short, "pr": c.get("pr").cloned().unwrap_or(Value::Null) },
                            }),
                            None,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };

    let all_candidates = comment_candidates
        .into_iter()
        .chain(validated_regs.learnings);

    let mut shared_updates = Map::new();
    let mut added_local = Vec::new();
    let mut added_shared = Vec::new();
    let mut skipped_known = 0u64;

    for (raw, prior_risk) in all_candidates {
        let rule_str = raw.get("rule").and_then(Value::as_str).unwrap_or("");
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| learning_id(rule_str));
        let mut routed = classify_scope(
            &raw,
            &stacks,
            is_private,
            share_scope,
            shared_is_public,
            &private_patterns,
            Some(repo_short),
        );
        let (pattern, reason) = checked_pattern(
            raw.get("pattern").and_then(Value::as_str),
            prior_risk.as_deref(),
        );
        // Hashing the id, not the rule, keeps it stable when the wording changes.
        let shared_id = if is_private && names_repo(&id, repo_short) {
            learning_id(&id)
        } else {
            id.clone()
        };
        // Redacting a regex would change what it matches, and other spellings of the name survive
        // redaction, so either keeps the rule in the repository.
        let names_private = is_private
            && (pattern.as_deref().is_some_and(|p| names_repo(p, repo_short))
                || still_names_repo(&raw, &private_patterns, repo_short));
        if names_private && routed.scope != "repo" {
            routed = ScopeClassification {
                scope: "repo".into(),
                stacks: Vec::new(),
            };
        }
        let paths = raw
            .get("paths")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let category = raw
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("convention");
        let severity = if raw.get("severity").and_then(Value::as_str) == Some("maintainer") {
            "maintainer"
        } else {
            "suggestion"
        };
        let origin = raw
            .get("origin")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({ "repo": repo_short }));
        let mut by_repo = Map::new();
        by_repo.insert(
            shared_source_label(repo, is_private && routed.scope != "repo"),
            json!({ "shown": 0, "accepted": 1, "dismissed": 0 }),
        );
        let mut entry = json!({
            "id": id,
            "scope": routed.scope,
            "stacks": routed.stacks,
            "paths": paths,
            "category": category,
            "severity": severity,
            "rule": rule_str,
            "pattern": pattern,
            "origin": origin,
            "stats": { "byRepo": Value::Object(by_repo) },
            "status": "active",
        });

        let private = names_private
            || holds_private_terms(&raw, &private_patterns, is_private.then_some(repo_short));
        // The hub stores what left its source redacted.
        let mut redacted =
            sanitize_shared_candidate(&entry, is_private, &private_patterns, Some(repo_short));
        let held: Vec<&Value> = hub_rules
            .iter()
            .filter(|rule| rule["id"] == json!(id) || rule["id"] == json!(shared_id))
            .collect();
        if held.iter().any(|rule| {
            same_rule(rule, &entry, private) || same_rule(rule, &redacted, private)
        }) {
            skipped_known += 1;
            continue;
        }

        if routed.scope == "repo" {
            if local_ids.contains(&id) || local_ids.contains(&shared_id) {
                continue;
            }
            // Layers merge by id, so an override must carry the one the hub uses.
            if let Some(rule) = held.first() {
                entry["id"] = rule["id"].clone();
            }
            local_ids.extend(entry["id"].as_str().map(str::to_owned));
            if let Some(arr) = next_local.get_mut("learnings").and_then(Value::as_array_mut) {
                arr.push(entry.clone());
            }
            added_local.push(entry);
        } else {
            let target_key = if routed.scope == "global" {
                "global.json".to_owned()
            } else {
                format!(
                    "stacks/{}.json",
                    routed.stacks.first().map(String::as_str).unwrap_or("undefined")
                )
            };
            let norm_raw = normalize_rule_text(rule_str);
            let norm_redacted = normalize_rule_text(
                redacted.get("rule").and_then(Value::as_str).unwrap_or(""),
            );
            // Check every loaded hub file (retired included) so a stack write never overrides an
            // existing global/cross-file id or resurrects a retired rule under a new id.
            let hub_conflict = hub_all_ids.contains(&id)
                || hub_all_ids.contains(&shared_id)
                || (!norm_raw.is_empty() && hub_all_texts.contains(&norm_raw))
                || (!norm_redacted.is_empty() && hub_all_texts.contains(&norm_redacted));
            if hub_conflict {
                skipped_known += 1;
                continue;
            }
            let mut doc = shared_updates
                .get(&target_key)
                .cloned()
                .unwrap_or_else(|| {
                    parse_learnings_doc(current_shared_map.and_then(|m| m.get(&target_key)))
                });
            redacted["id"] = json!(shared_id);
            hub_all_ids.insert(id.clone());
            hub_all_ids.insert(shared_id.clone());
            if !norm_raw.is_empty() {
                hub_all_texts.insert(norm_raw);
            }
            if !norm_redacted.is_empty() {
                hub_all_texts.insert(norm_redacted);
            }
            if let Some(arr) = doc.get_mut("learnings").and_then(Value::as_array_mut) {
                arr.push(redacted.clone());
            }
            shared_updates.insert(target_key.clone(), doc);
            added_shared.push(json!({ "targetKey": target_key, "entry": redacted }));
        }
        if let Some(r) = reason {
            dropped_patterns.push(json!({ "id": id, "reason": r }));
        }
    }

    let post_merge_fixes = signals
        .and_then(|s| s.get("postMergeFixes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut plan = json!({
        "nextLocal": next_local,
        "sharedUpdates": Value::Object(shared_updates),
        "addedLocal": added_local,
        "addedShared": added_shared,
        "retirements": retirements,
        "promotions": promotions,
        "droppedPatterns": dropped_patterns,
        "regressions": harvested_regs,
        "astGrepProposals": validated_regs.ast_grep_candidates,
        "pathInstructionProposals": validated_regs.path_instruction_candidates,
        "postMergeFixes": post_merge_fixes,
    });
    // A count only: an id may itself name something private.
    if skipped_known > 0 {
        plan["skippedKnown"] = json!(skipped_known);
    }
    plan
}

fn format_origin_tag(origin: Option<&Value>, es: bool) -> String {
    let Some(o) = origin.and_then(Value::as_object) else {
        return String::new();
    };
    if o.get("kind").and_then(Value::as_str) != Some("regression") {
        return String::new();
    }
    let pr = o.get("pr").and_then(Value::as_u64).filter(|&n| n > 0);
    let reg_pr = o.get("regressedPr").and_then(Value::as_u64).filter(|&n| n > 0);
    match (pr, reg_pr) {
        (Some(p), Some(r)) => {
            if es {
                format!(" · desde regresión #{p} → #{r}")
            } else {
                format!(" · from regression #{p} → #{r}")
            }
        }
        (Some(p), None) => {
            if es {
                format!(" · desde regresión #{p}")
            } else {
                format!(" · from regression #{p}")
            }
        }
        _ => {
            if es {
                " · desde regresión".into()
            } else {
                " · from regression".into()
            }
        }
    }
}

fn format_proposal_source(item: &Value) -> String {
    let sp = item.get("sourcePr").and_then(Value::as_u64).filter(|&n| n > 0);
    let rp = item.get("regressedPr").and_then(Value::as_u64).filter(|&n| n > 0);
    match (sp, rp) {
        (Some(s), Some(r)) => format!(" (PR #{s} → #{r})"),
        (Some(s), None) => format!(" (PR #{s})"),
        _ => String::new(),
    }
}

/// Renders the learning PR body in English or Spanish (`usted` / `tu`).
pub fn render_learning_pr_body(plan: &Value, repo: &str, language: &str, formality: &str) -> String {
    let es = language == "es";
    let tu = es && formality == "tu";
    let safe_repo = sanitize_prose(repo, 120);
    let mut lines = vec![
        if es {
            format!("Actualización automática de aprendizajes de Centinela para `{safe_repo}`.")
        } else {
            format!("Automated Centinela learnings update for `{safe_repo}`.")
        },
        String::new(),
    ];

    if let Some(arr) = plan.get("addedLocal").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(if es { "### Nuevas reglas locales" } else { "### New local learnings" }.into());
        lines.push(String::new());
        for item in arr {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let cat = item.get("category").and_then(Value::as_str).unwrap_or("");
            let rule = sanitize_prose(item.get("rule").and_then(Value::as_str).unwrap_or(""), 260);
            lines.push(format!(
                "- `{id}` ({cat}{}): {rule}",
                format_origin_tag(item.get("origin"), es)
            ));
        }
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("addedShared").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Candidatas promovidas al hub multiproyecto"
            } else {
                "### Promoted to shared multi-project hub"
            }
            .into(),
        );
        lines.push(String::new());
        for item in arr {
            let tk = item.get("targetKey").and_then(Value::as_str).unwrap_or("");
            let entry = &item["entry"];
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let rule = sanitize_prose(entry.get("rule").and_then(Value::as_str).unwrap_or(""), 260);
            lines.push(format!("- `{tk}` · `{id}`: {rule}"));
        }
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("retirements").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(if es { "### Reglas retiradas por ruido" } else { "### Retired noisy rules" }.into());
        lines.push(String::new());
        for r in arr {
            let id = r.get("id").and_then(Value::as_str).unwrap_or("");
            let pct = (r.get("dismissRate").and_then(Value::as_f64).unwrap_or(0.0) * 100.0).round()
                as i64;
            lines.push(format!(
                "- `{id}` ({pct}% {})",
                if es { "descartadas" } else { "dismissed" }
            ));
        }
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("promotions").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Listas para promover a `rules.custom` (regla determinística gratis)"
            } else {
                "### Ready to promote to deterministic `rules.custom`"
            }
            .into(),
        );
        lines.push(String::new());
        let mut snippets = Vec::new();
        for p in arr {
            let id = p.get("id").and_then(Value::as_str).unwrap_or("");
            let pat = p.get("pattern").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("- `{id}`: pattern {}", inline_code(pat, 200)));
            let mut m = Map::new();
            m.insert("id".into(), p["id"].clone());
            m.insert("severity".into(), p["severity"].clone());
            if p.get("paths").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
                m.insert("paths".into(), p["paths"].clone());
            }
            m.insert("pattern".into(), p["pattern"].clone());
            m.insert("message".into(), p["message"].clone());
            snippets.push(Value::Object(m));
        }
        lines.push(String::new());
        lines.push(safe_json_fence(&Value::Array(snippets)));
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("regressions").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Regresiones post-merge analizadas"
            } else {
                "### Post-merge regressions analyzed"
            }
            .into(),
        );
        lines.push(String::new());
        for reg in arr.iter().take(8) {
            let fix_num = reg.pointer("/fixPr/number").and_then(Value::as_u64).unwrap_or(0);
            let orig_num = reg.pointer("/regressedPr/number").and_then(Value::as_u64);
            let is_revert = reg.get("kind").and_then(Value::as_str) == Some("revert");
            let kind_label = if is_revert { "Revert" } else { "Hotfix" };
            let target_note = match orig_num {
                Some(n) if es && is_revert => format!(" (revierte #{n})"),
                Some(n) if es => format!(" (regresión de #{n})"),
                Some(n) if is_revert => format!(" (reverts #{n})"),
                Some(n) => format!(" (regression from #{n})"),
                None => String::new(),
            };
            let path_list: Vec<String> = reg
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .take(4)
                        .filter_map(Value::as_str)
                        .map(|p| inline_code(p, 120))
                        .collect()
                })
                .unwrap_or_default();
            let path_suffix = if path_list.is_empty() {
                String::new()
            } else {
                format!(
                    " · {}: {}",
                    if es { "rutas" } else { "paths" },
                    path_list.join(", ")
                )
            };
            let title = sanitize_prose(
                reg.pointer("/fixPr/title").and_then(Value::as_str).unwrap_or(""),
                180,
            );
            lines.push(format!("- **{kind_label}** PR #{fix_num}{target_note}: {title}{path_suffix}"));
        }
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("astGrepProposals").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Reglas estructurales `rules.astGrep` propuestas (revisar antes de activar)"
            } else {
                "### Proposed structural `rules.astGrep` rules (review before enabling)"
            }
            .into(),
        );
        lines.push(String::new());
        lines.push(
            if es {
                if tu {
                    "Revisa y copia las entradas aprobadas en `rules.astGrep` dentro de `.github/centinela.json`; Centinela nunca activa reglas estructurales automáticamente."
                } else {
                    "Revise y copie las entradas aprobadas en `rules.astGrep` dentro de `.github/centinela.json`; Centinela nunca activa reglas estructurales automáticamente."
                }
            } else {
                "Review and copy approved entries into `rules.astGrep` in `.github/centinela.json`; Centinela never enables structural rules automatically."
            }
            .into(),
        );
        lines.push(String::new());
        let mut rules_only = Vec::new();
        for item in arr {
            let rule = &item["rule"];
            let id = rule.get("id").and_then(Value::as_str).unwrap_or("");
            let lang = rule.get("language").and_then(Value::as_str).unwrap_or("");
            let sev = rule.get("severity").and_then(Value::as_str).unwrap_or("");
            let msg = sanitize_prose(rule.get("message").and_then(Value::as_str).unwrap_or(""), 240);
            lines.push(format!(
                "- `{id}` (`{lang}`, {sev}){}: {msg}",
                format_proposal_source(item)
            ));
            rules_only.push(rule.clone());
        }
        lines.push(String::new());
        lines.push(safe_json_fence(&Value::Array(rules_only)));
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("pathInstructionProposals").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Actualizaciones propuestas para `ai.pathInstructions` (revisar antes de activar)"
            } else {
                "### Proposed `ai.pathInstructions` updates (review before enabling)"
            }
            .into(),
        );
        lines.push(String::new());
        lines.push(
            if es {
                if tu {
                    "Revisa y copia las entradas aprobadas en `ai.pathInstructions` dentro de `.github/centinela.json`."
                } else {
                    "Revise y copie las entradas aprobadas en `ai.pathInstructions` dentro de `.github/centinela.json`."
                }
            } else {
                "Review and copy approved entries into `ai.pathInstructions` in `.github/centinela.json`."
            }
            .into(),
        );
        lines.push(String::new());
        let mut entries_only = Vec::new();
        for item in arr {
            let entry = &item["entry"];
            let globs: Vec<String> = entry
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|p| inline_code(p, 120))
                        .collect()
                })
                .unwrap_or_default();
            let instr = sanitize_prose(
                entry.get("instructions").and_then(Value::as_str).unwrap_or(""),
                260,
            );
            lines.push(format!(
                "- {}{}: {instr}",
                globs.join(", "),
                format_proposal_source(item)
            ));
            entries_only.push(entry.clone());
        }
        lines.push(String::new());
        lines.push(safe_json_fence(&Value::Array(entries_only)));
        lines.push(String::new());
    }

    if let Some(arr) = plan.get("postMergeFixes").and_then(Value::as_array)
        && !arr.is_empty()
    {
        lines.push(
            if es {
                "### Fixes / reverts post-merge recientes (posibles falsos negativos)"
            } else {
                "### Recent post-merge fixes / reverts (potential false negatives)"
            }
            .into(),
        );
        lines.push(String::new());
        for f in arr.iter().take(8) {
            let sha = sanitize_prose(f.get("sha").and_then(Value::as_str).unwrap_or(""), 20);
            let subj = sanitize_prose(f.get("subject").and_then(Value::as_str).unwrap_or(""), 160);
            lines.push(format!("- `{sha}`: {subj}"));
        }
        lines.push(String::new());
    }

    lines.join("\n").trim().to_owned()
}

/// Concise PR/issue reply posted when a maintainer runs `/centinela learn`.
pub fn render_learn_command_reply(
    plan: &Value,
    repo: &str,
    language: &str,
    formality: &str,
    local_pr_url: Option<&str>,
    shared_pr_url: Option<&str>,
) -> String {
    let es = language == "es";
    let tu = es && formality == "tu";
    let len_of = |k: &str| plan.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let local_count = len_of("addedLocal");
    let shared_count = len_of("addedShared");
    let retired_count = len_of("retirements");
    let reg_count = len_of("regressions");
    let ast_count = len_of("astGrepProposals");
    let path_count = len_of("pathInstructionProposals");

    if local_count + shared_count + retired_count + reg_count + ast_count + path_count == 0 {
        return if es {
            "No se encontraron nuevos aprendizajes ni regresiones post-merge en la ventana reciente."
        } else {
            "No new learnings or post-merge regressions were found in the recent window."
        }
        .into();
    }

    let summary = if es {
        format!(
            "**Aprendizaje de Centinela**: +{local_count} locales, +{shared_count} compartidas, -{retired_count} retiradas, {reg_count} {} post-merge ({ast_count} `rules.astGrep`, {path_count} `ai.pathInstructions`).",
            if reg_count == 1 { "regresión" } else { "regresiones" }
        )
    } else {
        format!(
            "**Centinela learn**: +{local_count} local, +{shared_count} shared, -{retired_count} retired, {reg_count} post-merge {} ({ast_count} `rules.astGrep`, {path_count} `ai.pathInstructions`).",
            if reg_count == 1 { "regression" } else { "regressions" }
        )
    };

    let mut lines = vec![summary];
    if let Some(url) = local_pr_url.filter(|s| !s.is_empty()) {
        lines.push(if es {
            if tu {
                format!("- PR de aprendizajes locales actualizada: {url} (revisa ahí las propuestas antes de hacer merge).")
            } else {
                format!("- PR de aprendizajes locales actualizada: {url} (revise ahí las propuestas antes de hacer merge).")
            }
        } else {
            format!("- Local learnings PR updated: {url} (review proposals there before merging).")
        });
    }
    if let Some(url) = shared_pr_url.filter(|s| !s.is_empty()) {
        lines.push(if es {
            format!("- PR del hub compartido actualizada: {url}")
        } else {
            format!("- Shared hub PR updated: {url}")
        });
    }
    if local_pr_url.is_none() && (reg_count > 0 || ast_count > 0 || path_count > 0) {
        let sub_plan = json!({
            "addedLocal": [],
            "addedShared": [],
            "retirements": [],
            "promotions": [],
            "regressions": plan.get("regressions").cloned().unwrap_or_else(|| json!([])),
            "astGrepProposals": plan.get("astGrepProposals").cloned().unwrap_or_else(|| json!([])),
            "pathInstructionProposals": plan.get("pathInstructionProposals").cloned().unwrap_or_else(|| json!([])),
            "postMergeFixes": [],
        });
        lines.push(String::new());
        lines.push(render_learning_pr_body(&sub_plan, repo, language, formality));
    }
    lines.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stack_rule_without_an_active_stack_stays_in_the_repository() {
        let rule = json!({ "rule": "Never shadow builtins.", "scope": "stack" });
        let classify = |stacks: &[String]| {
            classify_scope(&rule, stacks, false, "public-only", true, &[], Some("app")).scope
        };
        assert_eq!(classify(&[]), "repo");
        assert_eq!(classify(&["python".to_owned()]), "stack");
    }

    #[test]
    fn repository_names_are_found_in_any_spelling() {
        for text in [
            "secret-billing-no-accent",
            r"\bsecret_billing\b",
            r"SecretBilling\w+",
            r"SECRET[-_]?BILLING",
            r"[Ss]ecret[Bb]illing",
            "secretbilling",
            "secret[-_]{0,1}billing",
            r"SECRET\W{1,}BILLING",
            r"secret_{2}bil{2}ing",
            "secret-bil{1,2}ing",
            "secret-bil+ing",
            "secret-bil*ing",
            "secrets{0,1}-billing",
            r"secretx?-billing\(",
            r"src\\SecretBilling",
            "secretBilling2",
        ] {
            assert!(names_repo(text, "secret-billing"), "{text}");
        }
        assert!(!names_repo("secret-storage", "secret-billing"));
        assert!(names_repo(r"\bapi\.get", "api"));
        assert!(names_repo("useAPIClient", "api"));
        assert!(!names_repo("rapid-capitals", "api"));
        assert!(!names_repo("secret-bil{1,2}s", "secret-billing"));
        assert!(!names_repo("aps?", "apps-x"));
    }

    #[test]
    fn prose_names_a_one_word_repository_only_as_whole_words() {
        for text in ["SecretBillingTable", "src/secret_billing/**", "the secretbillings table"] {
            assert!(prose_names_repo(text, "secret-billing"), "{text}");
        }
        assert!(prose_names_repo("Start the HttpServer last.", "server"));
        assert!(prose_names_repo("src/portavoz_core/**", "portavoz"));
        assert!(!prose_names_repo("Disconnect every observer.", "server"));
        assert!(!prose_names_repo("Capitalize rapid replies.", "api"));
        assert!(prose_names_repo("Close every Portavoz2Client.", "portavoz"));
        assert!(prose_names_repo(r"Keep src\Portavoz\Api thin.", "portavoz"));
        assert!(prose_names_repo(r"src\secret_billing\api", "secret-billing"));
        // Quantifier signs in prose are punctuation, not a regex.
        assert!(!prose_names_repo("Why retry? Bill once.", "whbill"));
    }

    #[test]
    fn private_terms_stay_local_and_ordinary_rules_are_shared() {
        let billing = "acme/secret-billing";
        let voice = "acme/portavoz";
        let yak: &[&str] = &[r"\bzebra\b"];
        let internal: &[&str] = &[r"zebra\.internal"];
        let ticket: &[&str] = &[r"\b[A-Z]{2,}-\d+"];
        let broken: &[&str] = &["zebra(?!fish)"];
        let ask = "Keep it small.";
        // (repository, private patterns, id, rule, pattern, path, shared)
        for (repo, private, id, rule, pattern, path, shared) in [
            (billing, &[][..], "r", "Lock rows of SecretBillingTable first.", "", "db/**", false),
            (billing, &[], "r", ask, "", "src/secret_billing/**", false),
            (billing, &[], "r", ask, "secret[-_]{0,1}billing", "src/**", false),
            (billing, &[], "r", ask, "secret-bil{1,2}ing", "src/**", false),
            (billing, &[], "r", ask, "secrets{0,1}-billing", "src/**", false),
            (billing, &[], "r", ask, "secret-bil+ing", "src/**", false),
            (billing, &[], "r", ask, "secret-bil{2}ing", "src/**", false),
            (billing, &[], "r", ask, r"src\\SecretBilling", "src/**", false),
            (billing, &[], "r", r"Keep src\SecretBilling\Api thin.", "", "src/**", false),
            (billing, &[], "r", r"Keep src\secret_billing\api thin.", "", "src/**", false),
            (billing, &[], "r", "Match `[Ss]ecret[Bb]illing` in logs.", "", "src/**", false),
            (billing, &[], "r", r"Match `secret\sbilling` in logs.", "", "src/**", false),
            (billing, &[], "r", "Match `secret[-_]{0,1}billing` in logs.", "", "src/**", false),
            (voice, &[], "r", r"Never match `\bportavoz\b` in a comment.", "", "src/**", false),
            (voice, &[], "r", "Close every Portavoz2Client.", "", "src/**", false),
            (billing, yak, "r", ask, r"\bZebra\b\(", "src/**", false),
            (billing, yak, "r", ask, r"\bzebra\.query\(", "src/**", false),
            (billing, yak, "r", ask, r"zebra\.query\(", "src/**", false),
            (billing, internal, "r", ask, r"src\\Zebra\.Internal\(", "src/**", false),
            (billing, internal, "r", ask, r"Zebra\.Internal\(", "src/**", false),
            (billing, ticket, "r", "Explain ABC-123 in the code.", "", "src/**", false),
            (billing, broken, "r", "Never write a hollow test.", "", "src/**", false),
            (billing, ticket, "learned-3a2d000000", "Never use left accent bars.", "", "src/**", true),
            (billing, ticket, "learned-e8f5000000", "Never write a hollow test.", "", "src/**", true),
            (billing, yak, "r", "Close every client.", r"\bclient\.close\(", "src/**", true),
            (billing, internal, "r", ask, r"src\\Client\.Internal\(", "src/**", true),
            (billing, &[], "r", "Disconnect every observer on teardown.", "", "src/**", true),
            (billing, &[], "r", "Why retry? Check the list once.", r"items?\.length", "src/**", true),
            (billing, &[], "r", r"Anchor words with `\bsecret\b`.", "", "src/**", true),
            (billing, &[], "r", r"Use C:\Users\build as the cache.", "", "src/**", true),
            (voice, &[], "r", r"Match `[Ss]erver\s+name` once.", "", "src/**", true),
        ] {
            let plan = plan_learning_updates(&json!({
                "repo": repo,
                "isPrivate": true,
                "candidates": [{
                    "id": id, "scope": "global", "rule": rule, "pattern": pattern, "paths": [path]
                }],
                "config": { "learnings": { "shareScope": "all", "privatePatterns": private } },
            }));
            let count = |key: &str| plan[key].as_array().unwrap().len();
            let got = (count("addedShared"), count("addedLocal"));
            assert_eq!(got, (usize::from(shared), usize::from(!shared)), "{rule} {pattern} {path}");
        }
    }

    #[test]
    fn a_local_rule_is_skipped_only_when_the_hub_already_gives_it() {
        let rule = "Set a timeout on every tenantId query.";
        let hub_rule = |change: (&str, Value)| {
            let mut held = json!({
                "id": "client-timeout", "scope": "global", "status": "active", "stacks": [],
                "severity": "maintainer", "rule": rule, "paths": ["src/**"]
            });
            held[change.0] = change.1;
            held
        };
        let added = |held: Value, private: &[&str]| {
            let plan = plan_learning_updates(&json!({
                "repo": "acme/app-one",
                "stacks": ["go"],
                "currentShared": { "global.json": { "learnings": [held] } },
                "candidates": [{
                    "id": "client-timeout", "rule": rule, "severity": "maintainer", "paths": ["src/**"]
                }],
                "config": { "learnings": { "privatePatterns": private } },
            }));
            plan["addedLocal"].as_array().unwrap().len()
        };
        assert_eq!(added(hub_rule(("status", json!("active"))), &[]), 0);
        for change in [
            ("status", json!("retired")),
            ("status", json!("candidate")),
            ("rule", json!("Retry every query once.")),
            ("paths", json!(["lib/**"])),
            ("pattern", json!("query\\(")),
            ("severity", json!("suggestion")),
        ] {
            assert_eq!(added(hub_rule(change.clone()), &[]), 1, "{change:?}");
        }
        let mut other_stack = hub_rule(("scope", json!("stack")));
        other_stack["stacks"] = json!(["swift"]);
        assert_eq!(added(other_stack.clone(), &[]), 1);
        other_stack["stacks"] = json!(["go"]);
        assert_eq!(added(other_stack, &[]), 0);
        // Held for privacy, the same rule in the hub is enough, whatever else changed there.
        assert_eq!(added(hub_rule(("paths", json!([]))), &["timeout"]), 0);
        assert_eq!(added(hub_rule(("rule", json!("Other."))), &["timeout"]), 1);
    }

    /// Plans one repository-bound candidate against a hub and returns the plan.
    fn plan_beside_hub(hub: Value, stacks: &[&str], private: &[&str]) -> Value {
        plan_learning_updates(&json!({
            "repo": "acme/app-one",
            "stacks": stacks,
            "currentShared": hub,
            "candidates": [{
                "id": "client-timeout", "rule": TENANT_RULE, "severity": "maintainer",
                "paths": ["src/**", "lib/**"]
            }],
            "config": { "learnings": { "privatePatterns": private } },
        }))
    }

    const TENANT_RULE: &str = "Set a timeout on every tenantId query.";

    fn tenant_rule(change: Value) -> Value {
        let mut held = json!({
            "id": "client-timeout", "scope": "global", "severity": "maintainer",
            "rule": TENANT_RULE, "paths": ["src/**", "lib/**"]
        });
        held.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        held
    }

    fn local_ids(plan: &Value) -> Vec<&str> {
        plan["addedLocal"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str()).collect()
    }

    #[test]
    fn a_private_rule_stays_local_when_reviews_do_not_apply_the_hub_copy() {
        for change in [
            json!({ "status": "retired" }),
            json!({ "status": "candidate" }),
            json!({ "scope": "stack", "stacks": ["swift"] }),
        ] {
            let hub = json!({ "global.json": { "learnings": [tenant_rule(change.clone())] } });
            let plan = plan_beside_hub(hub, &["go"], &["timeout"]);
            assert_eq!(local_ids(&plan), ["client-timeout"], "{change}");
        }
    }

    #[test]
    fn a_regression_rule_is_dropped_only_when_the_hub_already_gives_it() {
        let learn = |held: Value, file: &str, scope: &str| {
            plan_learning_updates(&json!({
                "repo": "acme/app-one",
                "stacks": ["go"],
                "currentShared": { file: { "learnings": [held] } },
                "regressionCandidates": { "learnings": [{
                    "id": "bound-cache-size", "rule": "Bound every cache.", "scope": "global"
                }] },
                "config": { "learnings": { "shareScope": scope } },
            }))
        };
        let same = json!({ "id": "bound-cache-size", "rule": "Bound every cache." });
        let mut retired = same.clone();
        retired["status"] = json!("retired");
        let mut reworded = same.clone();
        reworded["rule"] = json!("Limit caches to one entry.");
        for held in [retired, reworded] {
            let plan = learn(held.clone(), "global.json", "off");
            assert_eq!(local_ids(&plan), ["bound-cache-size"], "{held}");
        }
        for scope in ["off", "all"] {
            let plan = learn(same.clone(), "stacks/go.json", scope);
            assert!(local_ids(&plan).is_empty(), "{scope}: {plan}");
            assert_eq!(plan["sharedUpdates"], json!({}), "{scope}");
            assert_eq!(plan["skippedKnown"], 1, "{scope}");
        }
    }

    #[test]
    fn a_local_rule_is_compared_with_the_hub_layer_that_wins() {
        let hub = json!({
            "global.json": { "learnings": [tenant_rule(json!({}))] },
            "stacks/go.json": { "learnings": [tenant_rule(json!({ "severity": "suggestion" }))] },
        });
        assert_eq!(local_ids(&plan_beside_hub(hub.clone(), &["go"], &[])), ["client-timeout"]);
        assert!(local_ids(&plan_beside_hub(hub, &["swift"], &[])).is_empty());
    }

    #[test]
    fn a_hub_file_of_an_inactive_stack_gives_nothing() {
        let held = tenant_rule(json!({ "scope": "stack", "stacks": ["react", "typescript"] }));
        let hub = |file: &str| json!({ file: { "learnings": [held] } });
        let plan = plan_beside_hub(hub("stacks/react.json"), &["typescript"], &[]);
        assert_eq!(local_ids(&plan), ["client-timeout"]);
        let plan = plan_beside_hub(hub("stacks/typescript.json"), &["typescript"], &[]);
        assert!(local_ids(&plan).is_empty());
    }

    #[test]
    fn a_local_override_replaces_a_hub_rule_stored_under_a_hashed_id() {
        let id = "secret-billing-timeout";
        let hub = json!({ "version": 1, "learnings": [{
            "id": learning_id(id), "scope": "global", "status": "active", "rule": "Use a 5s timeout."
        }] });
        let learn = |local: &Value, hub: &Value| {
            plan_learning_updates(&json!({
                "repo": "acme/secret-billing",
                "isPrivate": true,
                "currentLocal": local,
                "currentShared": { "global.json": hub },
                "candidates": [{ "id": id, "rule": "Use a 10s timeout in SecretBillingTable." }],
                "config": { "learnings": { "shareScope": "all" } },
            }))
        };
        let plan = learn(&json!({}), &hub);
        let applied = merge_learning_layers(&[hub.clone(), plan["nextLocal"].clone()], &[]);
        let rules: Vec<&Value> =
            applied["learnings"].as_array().unwrap().iter().map(|l| &l["rule"]).collect();
        assert_eq!(rules, ["Use a 10s timeout in SecretBillingTable."]);
        // The stored override is found again, even in a run that could not read the hub.
        for hub in [&hub, &json!({})] {
            assert!(local_ids(&learn(&plan["nextLocal"], hub)).is_empty());
        }
    }

    #[test]
    fn an_equivalent_hub_rule_is_not_copied() {
        for change in [json!({ "pattern": "" }), json!({ "paths": ["lib/**", "src/**", "lib/**"] })] {
            let hub = json!({ "global.json": { "learnings": [tenant_rule(change.clone())] } });
            assert!(local_ids(&plan_beside_hub(hub, &[], &[])).is_empty(), "{change}");
        }
    }

    #[test]
    fn shared_writes_never_collide_across_hub_files_or_resurrect_retired_rules() {
        let hub = json!({
            "global.json": {
                "learnings": [
                    {
                        "id": "shared-timeout",
                        "scope": "global",
                        "status": "active",
                        "rule": "Set an explicit timeout on outbound calls."
                    },
                    {
                        "id": "retired-noisy",
                        "scope": "global",
                        "status": "retired",
                        "rule": "Avoid   deep nesting in Go handlers."
                    }
                ]
            },
            "stacks/go.json": {
                "learnings": [
                    {
                        "id": "retired-go-only",
                        "scope": "stack",
                        "stacks": ["go"],
                        "status": "retired",
                        "rule": "Never use http.DefaultClient in goroutines."
                    }
                ]
            }
        });
        let plan = plan_learning_updates(&json!({
            "repo": "acme/open-service",
            "stacks": ["go"],
            "currentShared": hub,
            "candidates": [
                {
                    "id": "shared-timeout",
                    "scope": "stack",
                    "stacks": ["go"],
                    "rule": "Use context.Context timeouts in Go calls."
                },
                {
                    "id": "retired-noisy",
                    "scope": "stack",
                    "stacks": ["go"],
                    "rule": "Use defer to close Go channels."
                },
                {
                    "id": "brand-new-id",
                    "scope": "stack",
                    "stacks": ["go"],
                    "rule": "avoid deep nesting in go handlers."
                },
                {
                    "id": "renamed-go-rule",
                    "scope": "stack",
                    "stacks": ["go"],
                    "rule": "Never use http.DefaultClient in goroutines."
                },
                {
                    "id": "fresh-go-rule",
                    "scope": "stack",
                    "stacks": ["go"],
                    "rule": "Always pass context.Context to Go database queries."
                }
            ],
            "config": { "learnings": { "shareScope": "all" } },
        }));
        let shared_ids: Vec<&str> = plan["addedShared"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item.pointer("/entry/id").and_then(Value::as_str))
            .collect();
        assert_eq!(shared_ids, ["fresh-go-rule"], "{plan}");
        assert_eq!(plan["skippedKnown"], 4, "{plan}");
        assert!(plan["addedLocal"].as_array().unwrap().is_empty(), "{plan}");
    }

    #[test]
    fn retired_hub_rules_returns_only_unoverridden_retired_entries_for_active_stacks() {
        let mut docs = Map::new();
        docs.insert(
            "global.json".into(),
            json!({
                "learnings": [
                    { "id": "retired-global", "scope": "global", "status": "retired", "rule": "Old global." },
                    { "id": "revived-in-stack", "scope": "global", "status": "retired", "rule": "Revived." },
                    { "id": "live-global", "scope": "global", "status": "active", "rule": "Live." }
                ]
            }),
        );
        docs.insert(
            "stacks/go.json".into(),
            json!({
                "learnings": [
                    { "id": "revived-in-stack", "scope": "stack", "stacks": ["go"], "status": "active", "rule": "Live in Go." },
                    { "id": "retired-go", "scope": "stack", "stacks": ["go"], "status": "retired", "rule": "Old Go." },
                    { "id": "retired-swift-in-go-file", "scope": "stack", "stacks": ["swift"], "status": "retired", "rule": "Old Swift." }
                ]
            }),
        );
        let retired = retired_hub_rules(&docs, &["go".into()]);
        let ids: Vec<&str> = retired.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(ids, ["retired-global", "retired-go"]);
    }

    #[test]
    fn repo_boundary_matches_without_lookaround() {
        assert!(contains_repo_boundary("Never leak SecretApp tables", "secretapp"));
        assert!(!contains_repo_boundary("Never leak SecretApp2 tables", "secretapp"));
        assert_eq!(
            replace_repo_boundary("In SecretApp, keep SecretApp2 safe", "secretapp", "the repository"),
            "In the repository, keep SecretApp2 safe"
        );
    }

    #[test]
    fn sanitize_prose_neutralizes_mentions_images_and_html_outside_code() {
        let out = sanitize_prose("Hi @alice `keep @bob <tag>` ![img](x) <script>", 400);
        assert_eq!(out, "Hi @\u{200b}alice `keep @bob <tag>` [img](x) &lt;script>");
    }

    #[test]
    fn sanitize_prose_leaves_no_live_image_and_keeps_real_code() {
        let long = "`".repeat(81);
        for text in [
            "!!![x](u)".to_owned(),
            "`` ` ``![x](u)`".to_owned(),
            "\\` ![x](u) `".to_owned(),
            "www.e.test/` ![x](u) `".to_owned(),
            "[l](/`) ![x](u) `".to_owned(),
            "[l](/u \"`\") ![x](u) `".to_owned(),
            format!("{long}![x](u){long}"),
        ] {
            let out = sanitize_prose(&text, 400);
            assert!(!out.contains("!["), "{out}");
        }
        for code in ["`![x](u)`", "`` a`b ![x](u) <td> ``", "\\\\`![x](u)`"] {
            assert_eq!(sanitize_prose(code, 400), code);
        }
        // An unpaired backtick must not pair with one in the next field.
        assert_eq!(sanitize_prose("a ` b", 400), "a \\` b");
    }

    #[test]
    fn sanitize_prose_flattens_controls_escapes_references_and_keeps_ordinary_prose() {
        for (text, expected) in [
            ("a `x\r\r![x](u) y` b", "a `x ![x](u) y` b"),
            ("www.e.test/\u{c}` ![x](u) `", "www.e.test/ ` ![x](u) `"),
            ("www.e.test/\u{b}` ![x](u) `", "www.e.test/ ` ![x](u) `"),
            (
                "&#64;x &#x40;x &commat;x @&#111;x",
                "&amp;#64;x &amp;#x40;x &amp;commat;x @&amp;#111;x",
            ),
        ] {
            assert_eq!(sanitize_prose(text, 400), expected);
        }
        for text in [
            "See [docs](https://e.test/a) (or run `npm i @scope/pkg`) and `a <b> c`.",
            "See [docs](https://e.test/a_(b)) 'or `<b>`' and \"`@x`\".",
            "See [docs](https://e.test/a \"the title\") `<b>` and https://e.test/b (`@x`).",
            "R&D, a && b, `&lt;` and /?a=1&b=2.",
            "See [q](https://e.test/?a=1&amp;b=2), &lt;b> and arr[0].",
        ] {
            assert_eq!(sanitize_prose(text, 400), text);
        }
    }

    #[test]
    fn sanitize_prose_leaves_nothing_open_for_the_next_field() {
        for (text, expected) in [
            ("[l](/u \"", "[l]\\(/u \""),
            ("[l](/u 'a\\' b", "[l]\\(/u 'a\\' b"),
            ("[l](", "[l]\\("),
            ("> [`]: /u \"`\"", "> \\[`]: /u \"`\""),
            ("tail \\", "tail \\\\"),
        ] {
            assert_eq!(sanitize_prose(text, 400), expected);
        }
        let plan = json!({ "regressions": [{
            "kind": "hotfix", "fixPr": { "number": 2, "title": "[l](/u \"" }, "paths": ["\") ![x](u) .js"]
        }] });
        let body = render_learning_pr_body(&plan, "o/r", "en", "usted");
        assert!(
            body.contains("PR #2: [l]\\(/u \" · paths: `\") ![x](u) .js`"),
            "{body}"
        );
    }

    #[test]
    fn inline_code_keeps_untrusted_text_in_one_span() {
        assert_eq!(
            inline_code("a.js\n\n![x](u) `@o`\n\nb", 200),
            "``a.js  ![x](u) `@o`  b``"
        );
        assert_eq!(inline_code(" \n", 200), "");
        assert_eq!(
            inline_code(&format!("{}x", "`".repeat(90)), 200),
            format!("`{}x`", "'".repeat(90))
        );
    }
}
