//! Credential detector matching `src/lib/secrets.mjs` with linear-time, lookaround-free regexes.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMatch {
    pub provider: Option<String>,
}

enum FormatKind {
    Whole,
    CaptureBody,
    /// Google AIza key: match `AIza[A-Za-z0-9_-]{35,}` and require exact length 39 (lookaround-free).
    GoogleExact39,
}

struct CompiledFormat {
    provider: Option<&'static str>,
    regex: Regex,
    kind: FormatKind,
}

fn formats() -> &'static [CompiledFormat] {
    static FORMATS: OnceLock<Vec<CompiledFormat>> = OnceLock::new();
    FORMATS.get_or_init(|| {
        // ASCII word/digit classes (`(?-u)`) are scoped per secret format so non-ASCII letters
        // never spoof word boundaries or token characters.
        let defs: &[(Option<&'static str>, &str, FormatKind)] = &[
            (Some("AWS"), r"(?-u)AKIA[0-9A-Z]{16}", FormatKind::Whole),
            (Some("GitHub"), r"(?-u)gh[pousr]_[A-Za-z0-9]{36}", FormatKind::Whole),
            (
                Some("GitHub"),
                r"(?-u)\bgithub_pat_([A-Za-z0-9]{22}_[A-Za-z0-9]{59})",
                FormatKind::CaptureBody,
            ),
            (Some("Anthropic"), r"(?-u)sk-ant-[\w-]{20,}", FormatKind::Whole),
            (None, r"(?-u)-----BEGIN [A-Z ]*PRIVATE KEY-----", FormatKind::Whole),
            (
                Some("OpenAI"),
                r"(?-u)\bsk-(?:proj|svcacct|admin)-([\w-]{40,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("OpenAI"),
                r"(?-u)\bsk-([A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20})",
                FormatKind::CaptureBody,
            ),
            (
                Some("Google"),
                r"(?-u)\bAIza([\w-]{35,})",
                FormatKind::GoogleExact39,
            ),
            (
                Some("Google"),
                r"(?-u)\bAQ\.(Ab[\w-]{30,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("npm"),
                r"(?-u)\bnpm_([A-Za-z0-9]{36})\b",
                FormatKind::CaptureBody,
            ),
            (
                Some("Slack"),
                r"(?-u)\b(?:xox[abeoprs]|xapp)-(\d[\w-]{20,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("Slack"),
                r"(?-u)https://hooks\.slack\.com/(?:services|workflows|triggers)/([\w+/-]{40,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("Stripe"),
                r"(?-u)\b[rs]k_live_([A-Za-z0-9]{16,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("GitLab"),
                r"(?-u)\bglpat-([\w-]{20,})",
                FormatKind::CaptureBody,
            ),
            (
                Some("Hugging Face"),
                r"(?-u)\bhf_([A-Za-z]{34})\b",
                FormatKind::CaptureBody,
            ),
            (
                Some("Discord"),
                r"(?-u)https://(?:ptb\.|canary\.)?discord(?:app)?\.com/api/(?:v\d{1,2}/)?webhooks/\d{17,20}/([\w-]{60,})",
                FormatKind::CaptureBody,
            ),
        ];
        defs.iter()
            .map(|(provider, pat, kind)| CompiledFormat {
                provider: *provider,
                regex: Regex::new(pat).expect("valid built-in secret regex"),
                kind: match kind {
                    FormatKind::Whole => FormatKind::Whole,
                    FormatKind::CaptureBody => FormatKind::CaptureBody,
                    FormatKind::GoogleExact39 => FormatKind::GoogleExact39,
                },
            })
            .collect()
    })
}

fn is_placeholder(body: &str) -> bool {
    let unique: HashSet<char> = body.chars().collect();
    if unique.len() < 8 {
        return true;
    }
    let has_lower = body.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = body.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = body.bytes().any(|b| b.is_ascii_digit());
    let classes = usize::from(has_lower) + usize::from(has_upper) + usize::from(has_digit);
    classes < 2
}

/// Returns the first non-placeholder credential on a line without ever returning the matched secret.
pub fn find_secret(text: &str) -> Option<SecretMatch> {
    for fmt in formats() {
        for caps in fmt.regex.captures_iter(text) {
            match fmt.kind {
                FormatKind::Whole => {
                    return Some(SecretMatch {
                        provider: fmt.provider.map(str::to_owned),
                    });
                }
                FormatKind::CaptureBody => {
                    if let Some(body) = caps.get(1)
                        && !is_placeholder(body.as_str())
                    {
                        return Some(SecretMatch {
                            provider: fmt.provider.map(str::to_owned),
                        });
                    }
                }
                FormatKind::GoogleExact39 => {
                    // Reject tokens longer than 39 chars (replaces JS negative lookahead `(?![\w-])`).
                    if let Some(body) = caps.get(1)
                        && body.as_str().len() == 35
                        && !is_placeholder(body.as_str())
                    {
                        return Some(SecretMatch {
                            provider: fmt.provider.map(str::to_owned),
                        });
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_google_exact_length_and_rejects_longer_or_placeholder() {
        let valid = format!(
            "GEMINI_API_KEY={}{}",
            "AIza", "aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zaB3d"
        );
        assert_eq!(
            find_secret(&valid),
            Some(SecretMatch {
                provider: Some("Google".into())
            })
        );
        let too_long = format!("{valid}X");
        assert_eq!(find_secret(&too_long), None);
        let placeholder = format!(
            "OPENAI_API_KEY={}{}",
            "sk-proj-",
            "x".repeat(48)
        );
        assert_eq!(find_secret(&placeholder), None);
    }
}
