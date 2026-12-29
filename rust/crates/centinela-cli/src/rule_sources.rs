//! The sources whose changes make open pull requests and issues due for a fresh review.

use centinela_core::hash::rules_version;
use serde_json::Value;

const DEFAULTS: &str = include_str!("../../../../src/defaults.json");

macro_rules! embed {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../../", $path)))),*]
    };
}

/// Sorted by path; a test fails when a file is missing.
const RULE_SOURCES: &[(&str, &str)] = embed![
    "centinela-ai/src/budget.rs",
    "centinela-ai/src/conversation.rs",
    "centinela-ai/src/issues.rs",
    "centinela-ai/src/learnings.rs",
    "centinela-ai/src/lib.rs",
    "centinela-ai/src/providers.rs",
    "centinela-ai/src/review.rs",
    "centinela-cli/src/action.rs",
    "centinela-cli/src/external_tools.rs",
    "centinela-core/src/bridge.rs",
    "centinela-core/src/checks.rs",
    "centinela-core/src/commands.rs",
    "centinela-core/src/config.rs",
    "centinela-core/src/core.rs",
    "centinela-core/src/diff.rs",
    "centinela-core/src/enrich.rs",
    "centinela-core/src/event_policy.rs",
    "centinela-core/src/glob.rs",
    "centinela-core/src/hash.rs",
    "centinela-core/src/hygiene.rs",
    "centinela-core/src/language.rs",
    "centinela-core/src/learnings.rs",
    "centinela-core/src/lib.rs",
    "centinela-core/src/lifecycle.rs",
    "centinela-core/src/packs.rs",
    "centinela-core/src/pricing.rs",
    "centinela-core/src/regex_risk.rs",
    "centinela-core/src/render.rs",
    "centinela-core/src/run_event.rs",
    "centinela-core/src/secrets.rs",
    "centinela-core/src/template.rs",
    "centinela-core/src/time_util.rs",
    "centinela-core/src/walkthrough.rs",
    "centinela-core/src/workflows.rs",
    "centinela-github/src/registry.rs",
];

/// Version of the rules in force: the embedded sources and defaults plus the resolved config.
pub fn version(config: &Value) -> Result<String, String> {
    let mut texts = vec![DEFAULTS];
    texts.extend(RULE_SOURCES.iter().map(|(_, text)| *text));
    rules_version(&texts, config).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn crates_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn every_rule_source_on_disk_is_embedded() {
        let root = crates_dir();
        let mut found = vec![
            root.join("centinela-cli/src/action.rs"),
            root.join("centinela-cli/src/external_tools.rs"),
            root.join("centinela-github/src/registry.rs"),
        ];
        rust_files(&root.join("centinela-ai/src"), &mut found);
        rust_files(&root.join("centinela-core/src"), &mut found);
        let mut on_disk: Vec<String> = found
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/")
            })
            .collect();
        on_disk.sort();
        let embedded: Vec<&str> = RULE_SOURCES.iter().map(|(path, _)| *path).collect();
        assert_eq!(embedded, on_disk, "update RULE_SOURCES");
    }

    #[test]
    fn any_changed_source_changes_the_version_and_line_endings_do_not() {
        let config = json!({ "b": 1, "a": 2 });
        let current = version(&config).unwrap();
        let mut texts = vec![DEFAULTS.to_owned()];
        texts.extend(RULE_SOURCES.iter().map(|(_, text)| (*text).to_owned()));
        let digest = |texts: &[String]| {
            let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
            rules_version(&refs, &config).unwrap()
        };
        assert_eq!(digest(&texts), current);

        let crlf: Vec<String> = texts
            .iter()
            .map(|t| t.replace("\r\n", "\n").replace('\n', "\r\n"))
            .collect();
        assert_eq!(digest(&crlf), current);

        for i in 0..texts.len() {
            let mut edited = texts.clone();
            edited[i].push_str("// new rule\n");
            assert_ne!(digest(&edited), current, "source {i} is not hashed");
        }
        assert_ne!(version(&json!({ "a": 2 })).unwrap(), current);
    }
}
