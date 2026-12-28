//! Pure git unified diff parser and C-quoted path decoder matching `src/cli-review.mjs`.

use crate::checks::PrFile;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub changes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

impl DiffFile {
    pub fn to_pr_file(&self) -> PrFile {
        PrFile {
            filename: self.filename.clone(),
            status: Some(self.status.clone()),
            additions: Some(self.additions),
            deletions: Some(self.deletions),
            patch: self.patch.clone(),
            previous_filename: self.previous_filename.clone(),
            sha: None,
        }
    }
}

/// Decodes a git C-quoted path (`"a\tb"`, octal UTF-8 bytes) back to the real file name.
pub fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if !(trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"')) {
        return trimmed.to_owned();
    }
    let inner: Vec<char> = trimmed[1..trimmed.len() - 1].chars().collect();
    let mut bytes: Vec<u8> = Vec::with_capacity(inner.len());
    let mut i = 0usize;
    while i < inner.len() {
        let ch = inner[i];
        if ch != '\\' || i == inner.len() - 1 {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            i += 1;
            continue;
        }
        let next = inner[i + 1];
        if i + 3 < inner.len()
            && matches!(inner[i + 1], '0'..='7')
            && matches!(inner[i + 2], '0'..='7')
            && matches!(inner[i + 3], '0'..='7')
        {
            let oct = (inner[i + 1] as u8 - b'0') * 64
                + (inner[i + 2] as u8 - b'0') * 8
                + (inner[i + 3] as u8 - b'0');
            bytes.push(oct);
            i += 4;
            continue;
        }
        match next {
            'a' => bytes.push(7),
            'b' => bytes.push(8),
            't' => bytes.push(9),
            'n' => bytes.push(10),
            'v' => bytes.push(11),
            'f' => bytes.push(12),
            'r' => bytes.push(13),
            '"' => bytes.push(34),
            '\\' => bytes.push(92),
            other => {
                bytes.push(b'\\');
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
        }
        i += 2;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parse_diff_header_paths(header: &str) -> Option<(String, String)> {
    static QUOTED_RE: OnceLock<Regex> = OnceLock::new();
    let quoted_re = QUOTED_RE
        .get_or_init(|| Regex::new(r#"^"a/((?:[^"\\]|\\.)+)"\s+"b/((?:[^"\\]|\\.)+)"$"#).unwrap());
    if let Some(caps) = quoted_re.captures(header) {
        let prev = unquote_git_path(&format!(r#""{}""#, &caps[1]));
        let file = unquote_git_path(&format!(r#""{}""#, &caps[2]));
        return Some((prev, file));
    }
    if header.starts_with("a/")
        && let Some(sep) = header.rfind(" b/")
        && sep > 2
    {
        return Some((header[2..sep].to_owned(), header[sep + 3..].to_owned()));
    }
    None
}

/// Parses `git diff --unified=3 --no-color` output into structured `DiffFile` entries.
pub fn parse_unified_diff(diff_text: &str) -> Vec<DiffFile> {
    if diff_text.trim().is_empty() {
        return Vec::new();
    }
    // Split on lines beginning with `diff --git `
    let mut sections: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;
    let mut pos = 0usize;
    for line in diff_text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            if let Some(s) = start {
                sections.push(&diff_text[s..pos]);
            }
            start = Some(pos + "diff --git ".len());
        }
        pos += line.len();
    }
    if let Some(s) = start {
        sections.push(&diff_text[s..]);
    }

    let mut files = Vec::new();
    for section in sections {
        let lines: Vec<&str> = section
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let header = lines.first().copied().unwrap_or("");
        let (mut previous, mut filename) = match parse_diff_header_paths(header) {
            Some((p, f)) => (Some(p), Some(f)),
            None => (None, None),
        };
        let mut status = "modified".to_owned();
        let mut is_binary = false;
        let mut hunk_start: Option<usize> = None;

        for (i, &line) in lines.iter().enumerate().skip(1) {
            if line.starts_with("@@ ") {
                hunk_start = Some(i);
                break;
            }
            if line.starts_with("new file mode ") {
                status = "added".into();
            } else if line.starts_with("deleted file mode ") {
                status = "removed".into();
            } else if let Some(rest) = line.strip_prefix("rename from ") {
                status = "renamed".into();
                previous = Some(unquote_git_path(rest));
            } else if let Some(rest) = line.strip_prefix("rename to ") {
                status = "renamed".into();
                filename = Some(unquote_git_path(rest));
            } else if line.starts_with("--- a/") || line.starts_with("--- \"a/") {
                let decoded = unquote_git_path(&line[4..]);
                previous = Some(decoded.strip_prefix("a/").unwrap_or(&decoded).to_owned());
            } else if line.starts_with("+++ b/") || line.starts_with("+++ \"b/") {
                let decoded = unquote_git_path(&line[4..]);
                filename = Some(decoded.strip_prefix("b/").unwrap_or(&decoded).to_owned());
            } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                is_binary = true;
            }
        }
        let Some(fname) = filename.filter(|s| !s.is_empty()) else {
            continue;
        };
        let patch = hunk_start
            .map(|idx| lines[idx..].join("\n").trim_end().to_owned())
            .filter(|s| !s.is_empty());
        let mut additions = 0usize;
        let mut deletions = 0usize;
        if let Some(ref p) = patch {
            for line in p.split('\n') {
                if line.starts_with("@@ ") {
                    continue;
                }
                if line.starts_with('+') {
                    additions += 1;
                } else if line.starts_with('-') {
                    deletions += 1;
                }
            }
        }
        let prev_out = if status == "renamed" {
            previous.filter(|p| !p.is_empty() && p != &fname)
        } else {
            None
        };
        files.push(DiffFile {
            filename: fname,
            previous_filename: prev_out,
            status,
            additions,
            deletions,
            changes: additions + deletions,
            binary: is_binary.then_some(true),
            patch,
        });
    }
    files
}

/// Builds a `DiffFile` entry for an untracked file in worktree review mode.
pub fn untracked_entry(filename: &str, content: Option<&str>) -> DiffFile {
    let Some(text) = content.filter(|c| !c.contains('\0')) else {
        return DiffFile {
            filename: filename.to_owned(),
            previous_filename: None,
            status: "added".into(),
            additions: 0,
            deletions: 0,
            changes: 0,
            binary: Some(true),
            patch: None,
        };
    };
    let trimmed = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let lines: Vec<&str> = trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let additions = if text.is_empty() { 0 } else { lines.len() };
    let patch = if additions > 0 {
        let body = lines
            .iter()
            .map(|l| format!("+{l}"))
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!("@@ -0,0 +1,{additions} @@\n{body}"))
    } else {
        None
    };
    DiffFile {
        filename: filename.to_owned(),
        previous_filename: None,
        status: "added".into(),
        additions,
        deletions: 0,
        changes: additions,
        binary: None,
        patch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquotes_git_c_paths_and_parses_diff() {
        assert_eq!(unquote_git_path(r#""a\tb.js""#), "a\tb.js");
        assert_eq!(unquote_git_path(r#""caf\303\251.js""#), "café.js");
        let files = parse_unified_diff(
            "diff --git \"a/a\\tb.js\" \"b/a\\tb.js\"\nnew file mode 100644\n--- /dev/null\n+++ \"b/a\\tb.js\"\n@@ -0,0 +1 @@\n+x\n",
        );
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "a\tb.js");
        assert_eq!(files[0].status, "added");
        assert_eq!(files[0].additions, 1);
    }
}
