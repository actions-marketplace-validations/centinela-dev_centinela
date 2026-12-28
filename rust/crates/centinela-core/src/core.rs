//! Core primitives: unified diff added lines, Markdown sections, comment markers, and findings.

use crate::hash::sha256_hex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const MARKER: &str = "centinela";
pub const SEVERITIES: &[&str] = &["blocking", "maintainer", "suggestion"];
pub const MAX_PATTERN_LINE_LENGTH: usize = 2000;
const MAX_HEADING: usize = 200;
const MAX_SEEN: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub severity: String,
    #[serde(default)]
    pub params: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(rename = "isNew", skip_serializing_if = "Option::is_none")]
    pub is_new: Option<bool>,
}

impl Finding {
    pub fn new(id: impl Into<String>, severity: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            severity: severity.into(),
            params: Map::new(),
            file: None,
            line: None,
            is_new: None,
        }
    }

    pub fn with_params(mut self, params: Map<String, Value>) -> Self {
        self.params = params;
        self
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedLine {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedMarker {
    pub key: String,
    pub approved: Option<String>,
    pub tree: Option<String>,
    pub seen: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComparedFindings {
    pub findings: Vec<Finding>,
    pub seen: Vec<String>,
    pub resolved: usize,
}

pub fn is_first_timer(association: Option<&str>) -> bool {
    matches!(
        association,
        Some("FIRST_TIME_CONTRIBUTOR" | "FIRST_TIMER")
    )
}

pub fn highest_severity<'a, I>(severities: I) -> Option<&'static str>
where
    I: IntoIterator<Item = &'a str>,
{
    let present: HashSet<&str> = severities.into_iter().collect();
    SEVERITIES.iter().copied().find(|s| present.contains(s))
}

/// Calls `on_change(raw_line, next_new_line)` for each `+` or `-` line of a unified diff patch.
fn walk_changes<'a>(patch: &'a str, mut on_change: impl FnMut(&'a str, usize)) {
    static HUNK_RE: OnceLock<Regex> = OnceLock::new();
    let hunk_re = HUNK_RE
        .get_or_init(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").expect("valid hunk"));
    let mut next: usize = 0;
    for raw in patch.split('\n') {
        if let Some(caps) = hunk_re.captures(raw) {
            next = caps[1].parse::<usize>().unwrap_or(0);
            continue;
        }
        if raw.starts_with(['+', '-']) {
            on_change(raw, next);
        }
        if !raw.starts_with(['-', '\\']) {
            next += 1;
        }
    }
}

/// Added lines of a unified diff patch with their 1-based line numbers in the new file.
pub fn added_lines(patch: Option<&str>) -> Vec<AddedLine> {
    let mut lines = Vec::new();
    walk_changes(patch.unwrap_or(""), |raw, line| {
        if let Some(text) = raw.strip_prefix('+') {
            lines.push(AddedLine {
                line,
                text: text.to_owned(),
            });
        }
    });
    lines
}

/// Where a patch removed lines: the number of the new-file line that follows each removal.
pub fn deletion_gaps(patch: Option<&str>) -> Vec<usize> {
    let mut gaps = Vec::new();
    walk_changes(patch.unwrap_or(""), |raw, line| {
        if raw.starts_with('-') && gaps.last() != Some(&line) {
            gaps.push(line);
        }
    });
    gaps
}

/// Strips HTML comments in a linear scan; an unclosed comment hides the rest.
pub fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < text.len() {
        let Some(rel_open) = text[index..].find("<!--") else {
            out.push_str(&text[index..]);
            return out;
        };
        let open = index + rel_open;
        out.push_str(&text[index..open]);
        let search_from = open + 4;
        let Some(rel_close) = text[search_from..].find("-->") else {
            return out;
        };
        index = search_from + rel_close + 3;
    }
    out
}

/// Truncates a string to at most `max_units` UTF-16 code units, matching JS `.slice(0, max)`.
pub fn slice_utf16(text: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let w = ch.len_utf16();
        if units + w > max_units {
            return &text[..byte_idx];
        }
        units += w;
    }
    text
}

/// Returns the UTF-16 code unit length of a string, matching JS `String.prototype.length`.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The text of a `##` or `###` Markdown heading, or `None`; parsed without backtracking regexes.
pub fn heading_of(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut level = 0usize;
    while level < bytes.len() && bytes[level] == b'#' {
        level += 1;
    }
    if !(2..=3).contains(&level) {
        return None;
    }
    let next = *bytes.get(level)?;
    if next != b' ' && next != b'\t' {
        return None;
    }
    let trimmed = line[level..].trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(slice_utf16(trimmed, MAX_HEADING).to_owned())
    }
}

fn trim_heading_punctuation(value: &str) -> &str {
    value.trim_end_matches(['?', ':', '.']).trim()
}

/// A heading reduced to what decides a match: `"What (v2)?"` and `"what"` are the same section.
pub fn normalize_heading(text: &str) -> String {
    let capped = slice_utf16(text, MAX_HEADING).trim().to_lowercase();
    let mut value = trim_heading_punctuation(&capped).to_owned();
    if value.ends_with(')')
        && let Some(open) = value.rfind('(')
        && open > 0
    {
        value = value[..open].trim().to_owned();
    }
    trim_heading_punctuation(&value).to_owned()
}

/// Markdown section bodies keyed by lowercased heading, preserving insertion order.
pub fn sections(body: &str) -> Vec<(String, String)> {
    let clean = strip_comments(body).replace("\r\n", "\n");
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, String> = HashMap::new();
    let mut current: Option<String> = None;
    for line in clean.split('\n') {
        if let Some(heading) = heading_of(line) {
            let key = heading.to_lowercase();
            if !map.contains_key(&key) {
                order.push(key.clone());
            }
            map.insert(key.clone(), String::new());
            current = Some(key);
        } else if let Some(ref key) = current
            && let Some(entry) = map.get_mut(key)
        {
            entry.push_str(line);
            entry.push('\n');
        }
    }
    order
        .into_iter()
        .map(|key| {
            let value = map.remove(&key).unwrap_or_default().trim().to_owned();
            (key, value)
        })
        .collect()
}

pub fn section<'a>(parsed: &'a [(String, String)], names: &[String]) -> Option<&'a str> {
    let wanted: HashSet<String> = names.iter().map(|n| normalize_heading(n)).collect();
    for (heading, content) in parsed {
        if heading
            .split(" / ")
            .any(|part| wanted.contains(&normalize_heading(part)))
        {
            return Some(content.as_str());
        }
    }
    None
}

/// Builds the hidden first line of the Centinela comment.
pub fn marker_for(
    key: &str,
    approved: Option<&str>,
    tree: Option<&str>,
    seen: &[String],
) -> String {
    let mut fields = vec![format!("key={key}")];
    if let Some(app) = approved.filter(|s| !s.is_empty()) {
        fields.push(format!("approved={app}"));
        if let Some(tr) = tree.filter(|s| !s.is_empty()) {
            fields.push(format!("tree={tr}"));
        }
    }
    fields.push(format!("seen={}", seen.join(",")));
    format!("<!-- {MARKER} {} -->", fields.join(" "))
}

/// Parses a Centinela marker at the start of a comment body.
pub fn parse_marker(text: &str) -> Option<ParsedMarker> {
    static MARKER_RE: OnceLock<Regex> = OnceLock::new();
    let re = MARKER_RE.get_or_init(|| {
        Regex::new(r"^<!-- centinela key=([a-f0-9]+)((?: [a-z]+=[a-f0-9,]*)*) -->")
            .expect("valid marker regex")
    });
    let caps = re.captures(text)?;
    let key = caps[1].to_owned();
    let mut fields: HashMap<&str, &str> = HashMap::new();
    for pair in caps[2].trim().split(' ').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=') {
            fields.insert(k, v);
        }
    }
    let approved = fields
        .get("approved")
        .copied()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let tree = fields
        .get("tree")
        .copied()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let seen = fields.get("seen").map(|v| {
        v.split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });
    Some(ParsedMarker {
        key,
        approved,
        tree,
        seen,
    })
}

pub fn read_marker(text: &str) -> Option<String> {
    parse_marker(text).map(|m| m.key)
}

pub fn read_approval(text: &str) -> Option<String> {
    parse_marker(text).and_then(|m| m.approved)
}

/// Short 8-char fingerprint for a finding that survives line shifts.
pub fn fingerprint(finding: &Finding) -> String {
    let subject = finding
        .params
        .get("sha")
        .or_else(|| finding.params.get("name"))
        .or_else(|| finding.params.get("key"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let file = finding.file.as_deref().unwrap_or("");
    let joined = format!("{}\0{file}\0{subject}", finding.id);
    sha256_hex(&joined)[..8].to_owned()
}

/// Compares findings against previous seen fingerprints, marking new ones and counting resolved.
pub fn compare_findings(
    findings: &[Finding],
    previous_seen: Option<&[String]>,
) -> ComparedFindings {
    let mut seen = Vec::new();
    let mut seen_set = HashSet::new();
    for f in findings {
        let fp = fingerprint(f);
        if seen_set.insert(fp.clone()) && seen.len() < MAX_SEEN {
            seen.push(fp);
        }
    }
    let Some(prev) = previous_seen else {
        return ComparedFindings {
            findings: findings.to_vec(),
            seen,
            resolved: 0,
        };
    };
    let before: HashSet<&str> = prev.iter().map(String::as_str).collect();
    let now: HashSet<String> = findings.iter().map(fingerprint).collect();
    let marked = findings
        .iter()
        .map(|f| {
            if before.contains(fingerprint(f).as_str()) {
                f.clone()
            } else {
                let mut cloned = f.clone();
                cloned.is_new = Some(true);
                cloned
            }
        })
        .collect();
    let resolved = prev.iter().filter(|id| !now.contains(id.as_str())).count();
    ComparedFindings {
        findings: marked,
        seen,
        resolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_lines_tracks_new_file_line_numbers() {
        let patch = "@@ -10,3 +20,4 @@\n ctx\n-old\n+new1\n+new2\n\\ No newline\n ctx2";
        let lines = added_lines(Some(patch));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], AddedLine { line: 21, text: "new1".into() });
        assert_eq!(lines[1], AddedLine { line: 22, text: "new2".into() });
    }

    #[test]
    fn deletion_gaps_point_at_the_line_after_each_removal() {
        let patch = "@@ -1,5 +1,3 @@\n a\n-b\n-c\n d\n+e\n-f";
        assert_eq!(deletion_gaps(Some(patch)), vec![2, 4]);
        assert_eq!(deletion_gaps(None), Vec::<usize>::new());
    }

    #[test]
    fn marker_round_trips() {
        let m = marker_for("abcd1234", Some("feedface"), Some("12345678"), &["aa11".into(), "bb22".into()]);
        let parsed = parse_marker(&m).expect("parsed marker");
        assert_eq!(parsed.key, "abcd1234");
        assert_eq!(parsed.approved.as_deref(), Some("feedface"));
        assert_eq!(parsed.tree.as_deref(), Some("12345678"));
        assert_eq!(parsed.seen, Some(vec!["aa11".into(), "bb22".into()]));
    }
}
