//! Pull request template section extraction matching `src/lib/template.mjs`.

use crate::core::{heading_of, normalize_heading};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const CANDIDATES: &[&str] = &[
    ".github/pull_request_template.md",
    "pull_request_template.md",
    "docs/pull_request_template.md",
];

const CONTRIBUTING: &[&str] = &[
    "CONTRIBUTING.md",
    ".github/CONTRIBUTING.md",
    "docs/CONTRIBUTING.md",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionLabel {
    pub en: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub es: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSection {
    pub id: String,
    pub names: Vec<String>,
    pub label: SectionLabel,
}

pub fn known_sections() -> Vec<TemplateSection> {
    vec![
        TemplateSection {
            id: "what".into(),
            names: [
                "what",
                "summary",
                "description",
                "what does this change",
                "qué",
                "que",
                "resumen",
                "descripción",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            label: SectionLabel {
                en: "What".into(),
                es: Some("Qué".into()),
            },
        },
        TemplateSection {
            id: "why".into(),
            names: ["why", "motivation", "por qué", "por que", "motivación"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            label: SectionLabel {
                en: "Why".into(),
                es: Some("Por qué".into()),
            },
        },
        TemplateSection {
            id: "howToTest".into(),
            names: [
                "how to test",
                "testing",
                "tests",
                "verification",
                "validation",
                "test plan",
                "how was this tested",
                "how to verify",
                "checks",
                "evidence",
                "evidencia",
                "cómo probar",
                "como probar",
                "pruebas",
                "verificación",
                "validación",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            label: SectionLabel {
                en: "How to test".into(),
                es: Some("Cómo probar".into()),
            },
        },
    ]
}

/// Extracts required sections from a PR template (headings with an HTML comment prompt).
pub fn template_sections(template: &str) -> Vec<TemplateSection> {
    static OPTIONAL_RE: OnceLock<Regex> = OnceLock::new();
    static NON_ALNUM_RE: OnceLock<Regex> = OnceLock::new();
    let optional_re = OPTIONAL_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(optional|notes?|screenshots?|additional|others?|checklist|linked issues?|related|references?)\b").unwrap()
    });
    let non_alnum_re = NON_ALNUM_RE.get_or_init(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap());

    let mut raw_sections: Vec<(String, bool)> = Vec::new();
    for line in template.replace("\r\n", "\n").split('\n') {
        if let Some(heading) = heading_of(line) {
            raw_sections.push((heading, false));
        } else if let Some(last) = raw_sections.last_mut()
            && line.contains("<!--")
        {
            last.1 = true;
        }
    }

    let known = known_sections();
    raw_sections
        .into_iter()
        .filter(|(heading, prompt)| *prompt && !optional_re.is_match(heading))
        .map(|(heading, _)| {
            let name = normalize_heading(&heading);
            if let Some(k) = known.iter().find(|s| s.names.contains(&name)) {
                let mut cloned = k.clone();
                cloned.label.en = heading.trim().to_owned();
                return cloned;
            }
            let slug = non_alnum_re.replace_all(&name, "-");
            let id = slug.trim_matches('-');
            let id = if id.is_empty() {
                "section".to_owned()
            } else {
                id.to_owned()
            };
            let lower = heading.trim().to_lowercase();
            let mut names = vec![name];
            if !names.contains(&lower) {
                names.push(lower);
            }
            TemplateSection {
                id,
                names,
                label: SectionLabel {
                    en: heading.trim().to_owned(),
                    es: None,
                },
            }
        })
        .collect()
}

pub fn find_template(paths: &[String]) -> Option<String> {
    let mut by_lower: HashMap<String, &str> = HashMap::new();
    for p in paths {
        by_lower.insert(p.to_lowercase(), p.as_str());
    }
    for candidate in CANDIDATES {
        if let Some(found) = by_lower.get(*candidate) {
            return Some((*found).to_owned());
        }
    }
    None
}

pub fn find_contributing(paths: &[String]) -> Option<String> {
    let mut by_lower: HashMap<String, &str> = HashMap::new();
    for p in paths {
        by_lower.insert(p.to_lowercase(), p.as_str());
    }
    let _ = HashSet::<()>::new();
    for candidate in CONTRIBUTING {
        if let Some(found) = by_lower.get(&candidate.to_lowercase()) {
            return Some((*found).to_owned());
        }
    }
    None
}
