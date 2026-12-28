//! Pure enrichment helpers (dependency diff, pinned versions, locale key parity) matching `src/lib/enrich.mjs`.

use crate::checks::{LocaleGap, PrFile};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

const DEP_FIELDS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepChange {
    pub name: String,
    pub spec: String,
    pub field: String,
}

/// Flattens nested JSON object keys into dot-delimited leaf paths.
pub fn flat_keys(value: &Value, prefix: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    if let Some(obj) = value.as_object() {
        for (k, child) in obj {
            let next = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            flat_keys(child, &next, out, seen);
        }
    } else if !prefix.is_empty() && seen.insert(prefix.to_owned()) {
        out.push(prefix.to_owned());
    }
}

fn read_dep_map<'a>(
    doc: Option<&'a Value>,
    field: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    let root = doc?;
    if field == "pnpm.overrides" {
        root.pointer("/pnpm/overrides").and_then(Value::as_object)
    } else {
        root.get(field).and_then(Value::as_object)
    }
}

/// Pure dependency diff across `dependencies`, `devDependencies`, `optionalDependencies`, `peerDependencies`, and overrides/resolutions.
pub fn changed_dependencies(base: Option<&Value>, head: Option<&Value>) -> Vec<DepChange> {
    let mut changes = Vec::new();
    let value_str = |v: &Value| -> String {
        match v {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        }
    };

    for &field in DEP_FIELDS
        .iter()
        .chain(["overrides", "pnpm.overrides", "resolutions"].iter())
    {
        let before = read_dep_map(base, field);
        let Some(after) = read_dep_map(head, field) else {
            continue;
        };
        for (name, val) in after {
            let spec = value_str(val);
            let prev = before.and_then(|b| b.get(name)).map(value_str);
            if prev.as_deref() != Some(spec.as_str()) {
                changes.push(DepChange {
                    name: name.clone(),
                    spec,
                    field: field.to_owned(),
                });
            }
        }
    }
    changes
}

/// Extracts a pinned semver version from an npm dependency spec, or `None` for protocol/workspace specs.
pub fn pinned_version(spec: &str) -> Option<String> {
    static SKIP_PROTO: OnceLock<Regex> = OnceLock::new();
    static SEMVER: OnceLock<Regex> = OnceLock::new();
    let skip = SKIP_PROTO.get_or_init(|| {
        Regex::new(r"^(workspace:|npm:|file:|link:|git|https?:|github:|catalog:)").unwrap()
    });
    let semver = SEMVER.get_or_init(|| Regex::new(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9_.]+)?").unwrap());
    if skip.is_match(spec) {
        return None;
    }
    semver.find(spec).map(|m| m.as_str().to_owned())
}

/// Pure locale key parity check using an injected synchronous reader closure `file_at(path) -> Option<String>`.
pub fn locale_gaps_with_reader<F>(
    files: &[PrFile],
    parity: Option<&Value>,
    limit: usize,
    mut file_at: F,
) -> Vec<LocaleGap>
where
    F: FnMut(&str) -> Option<String>,
{
    let Some(p_obj) = parity.and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(dir_raw) = p_obj.get("dir").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let languages: Vec<&str> = p_obj
        .get("languages")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if languages.len() <= 1 {
        return Vec::new();
    }
    let dir = dir_raw.trim_end_matches('/');
    let prefix = format!("{dir}/");
    let mut gaps = Vec::new();

    for file in files {
        if file.status.as_deref() == Some("removed") {
            continue;
        }
        let Some(rest) = file.filename.strip_prefix(&prefix) else {
            continue;
        };
        let Some((lang, suffix)) = rest.split_once('/') else {
            continue;
        };
        if !languages.contains(&lang) || !suffix.ends_with(".json") {
            continue;
        }
        let mine_text = file_at(&file.filename).unwrap_or_default();
        let mine_val: Value = serde_json::from_str(&mine_text).unwrap_or(Value::Null);
        let mut mine_keys = Vec::new();
        let mut mine_seen = HashSet::new();
        flat_keys(&mine_val, "", &mut mine_keys, &mut mine_seen);

        for &other_lang in &languages {
            if other_lang == lang {
                continue;
            }
            let other_path = format!("{dir}/{other_lang}/{suffix}");
            let their_text = file_at(&other_path).unwrap_or_default();
            let their_val: Value = serde_json::from_str(&their_text).unwrap_or(Value::Null);
            let mut their_keys = Vec::new();
            let mut their_seen = HashSet::new();
            flat_keys(&their_val, "", &mut their_keys, &mut their_seen);

            for key in &mine_keys {
                if !their_seen.contains(key) {
                    gaps.push(LocaleGap {
                        file: file.filename.clone(),
                        missing_in: other_path.clone(),
                        key: key.clone(),
                    });
                    if gaps.len() >= limit {
                        return gaps;
                    }
                }
            }
        }
    }
    gaps
}
