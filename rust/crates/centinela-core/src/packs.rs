//! Stack detection and stack rule packs matching `src/lib/packs.mjs`.

use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

const NODE_SERVERS: &[&str] = &[
    "fastify",
    "express",
    "@trpc/server",
    "koa",
    "hono",
    "@nestjs/core",
];

#[derive(Debug, Clone)]
pub enum RuleMatcher {
    None,
    Regex(Regex),
    /// Lookaround-free replacement for `/\bThread\.sleep\b|\busleep\s*\(|(?<![\w.])sleep\s*\(/`.
    SwiftSleep,
}

impl RuleMatcher {
    pub fn is_match(&self, text: &str) -> bool {
        match self {
            RuleMatcher::None => false,
            RuleMatcher::Regex(re) => re.is_match(text),
            RuleMatcher::SwiftSleep => matches_swift_sleep(text),
        }
    }

    pub fn is_some(&self) -> bool {
        !matches!(self, RuleMatcher::None)
    }
}

/// Linear scan replacing `(?<![\w.])sleep\s*\(` without regex lookbehind.
fn matches_swift_sleep(text: &str) -> bool {
    static THREAD_OR_USLEEP: OnceLock<Regex> = OnceLock::new();
    static SLEEP_CALL: OnceLock<Regex> = OnceLock::new();
    let direct = THREAD_OR_USLEEP
        .get_or_init(|| Regex::new(r"(?-u)\bThread\.sleep\b|\busleep\s*\(").unwrap());
    if direct.is_match(text) {
        return true;
    }
    let sleep_re = SLEEP_CALL.get_or_init(|| Regex::new(r"(?-u)sleep\s*\(").unwrap());
    let bytes = text.as_bytes();
    for m in sleep_re.find_iter(text) {
        let start = m.start();
        if start == 0 {
            return true;
        }
        let prev = bytes[start - 1];
        if !prev.is_ascii_alphanumeric() && prev != b'_' && prev != b'.' {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct PackRule {
    pub id: String,
    pub severity: String,
    pub tests: bool,
    pub paths: Option<Vec<String>>,
    pub exclude: Vec<String>,
    pub pattern: RuleMatcher,
    pub unless: Option<Regex>,
    pub message: Option<Value>,
    pub is_custom: bool,
}

#[derive(Debug, Clone)]
pub struct AppliedStack {
    pub config: Value,
    pub rules: Vec<PackRule>,
}

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("valid built-in pack regex")
}

fn rule(
    id: &str,
    severity: &str,
    tests: bool,
    paths: Option<&[&str]>,
    pattern: RuleMatcher,
    unless: Option<&str>,
) -> PackRule {
    PackRule {
        id: id.into(),
        severity: severity.into(),
        tests,
        paths: paths.map(|p| p.iter().map(|s| (*s).to_owned()).collect()),
        exclude: Vec::new(),
        pattern,
        unless: unless.map(re),
        message: None,
        is_custom: false,
    }
}

fn pack_rules(pack_id: &str, repo_paths: &[String]) -> Vec<PackRule> {
    match pack_id {
        "electron" => vec![
            rule(
                "electron-hardening",
                "blocking",
                true,
                None,
                RuleMatcher::Regex(re(
                    r"(?-u)\b(sandbox|contextIsolation|webSecurity)\s*:\s*false\b|\bnodeIntegration\s*:\s*true\b",
                )),
                None,
            ),
            rule(
                "electron-preload-node",
                "blocking",
                true,
                Some(&["**/preload/**", "**/preload.*"]),
                RuleMatcher::Regex(re(
                    r#"(?-u)\brequire\(\s*['"](node:)?(fs|child_process|net|os|path|http|https)['"]|\bfrom\s+['"](node:)?(fs|child_process|net|os|http|https)(/promises)?['"]"#,
                )),
                None,
            ),
            rule(
                "electron-remote",
                "blocking",
                true,
                None,
                RuleMatcher::Regex(re(r"(?-u)@electron/remote|\benableRemoteModule\b")),
                None,
            ),
            rule(
                "electron-sync-ipc",
                "maintainer",
                false,
                None,
                RuleMatcher::Regex(re(r"(?-u)\bsendSync\s*\(")),
                None,
            ),
            rule(
                "electron-open-external",
                "maintainer",
                true,
                None,
                RuleMatcher::Regex(re(r"(?-u)\bopenExternal\s*\(")),
                None,
            ),
            rule(
                "electron-main-sync-io",
                "suggestion",
                false,
                Some(&["**/main/**", "**/electron/**"]),
                RuleMatcher::Regex(re(
                    r"(?-u)\b(readFileSync|writeFileSync|execSync|spawnSync|readdirSync)\s*\(",
                )),
                None,
            ),
        ],
        "react" => vec![
            rule(
                "react-dangerous-html",
                "maintainer",
                true,
                None,
                RuleMatcher::Regex(re(r"dangerouslySetInnerHTML")),
                None,
            ),
            rule(
                "react-async-effect",
                "suggestion",
                false,
                None,
                RuleMatcher::Regex(re(r"(?-u)\buseEffect\(\s*async\b")),
                None,
            ),
        ],
        "node-server" => vec![
            rule(
                "server-sync-io",
                "suggestion",
                false,
                Some(&[
                    "**/server/**",
                    "**/api/**",
                    "**/routes/**",
                    "**/routers/**",
                    "**/handlers/**",
                    "**/services/**",
                ]),
                RuleMatcher::Regex(re(
                    r"(?-u)\b(readFileSync|writeFileSync|execSync|spawnSync|readdirSync)\s*\(",
                )),
                None,
            ),
            rule(
                "sql-interpolation",
                "maintainer",
                true,
                None,
                RuleMatcher::Regex(re(
                    r"\b(sql\.raw|\.raw|\.exec|\.prepare|\.query)\(\s*`[^`]*\$\{",
                )),
                None,
            ),
        ],
        "swift" => {
            let mut list = vec![
                rule(
                    "swift-unchecked-sendable",
                    "maintainer",
                    false,
                    None,
                    RuleMatcher::Regex(re(r"@unchecked\s+Sendable")),
                    Some(r"//"),
                ),
                rule(
                    "swift-nonisolated-unsafe",
                    "maintainer",
                    false,
                    None,
                    RuleMatcher::Regex(re(r"nonisolated\(unsafe\)")),
                    None,
                ),
                rule(
                    "swift-main-sync",
                    "maintainer",
                    false,
                    None,
                    RuleMatcher::Regex(re(r"(?-u)DispatchQueue\.main\.sync\b")),
                    None,
                ),
                rule(
                    "swift-force-try",
                    "maintainer",
                    false,
                    None,
                    RuleMatcher::Regex(re(r"(?-u)\btry!\s")),
                    None,
                ),
                rule(
                    "swift-untracked-task",
                    "suggestion",
                    false,
                    None,
                    RuleMatcher::Regex(re(
                        r"(?:^|[;{]\s*)Task(?:\.detached)?\s*(?:\([^)]*\))?\s*\{",
                    )),
                    Some(r"(?-u)=\s*Task|return\s+Task|\.task\b"),
                ),
                rule(
                    "swift-silent-try-optional",
                    "suggestion",
                    false,
                    None,
                    RuleMatcher::Regex(re(
                        r"(?i)\btry\?\s+(?:await\s+)?[^\n]*\b(?:save|write|delete|persist|migrate|commit|execute|encode)\b",
                    )),
                    None,
                ),
                rule(
                    "swift-sleep",
                    "suggestion",
                    false,
                    None,
                    RuleMatcher::SwiftSleep,
                    None,
                ),
            ];
            if repo_paths.iter().any(|p| p == "project.yml") {
                list.push(rule(
                    "swift-xcodeproj-edit",
                    "maintainer",
                    true,
                    Some(&["**/*.xcodeproj/**"]),
                    RuleMatcher::None,
                    None,
                ));
            }
            list
        }
        "go" => vec![
            rule(
                "go-http-default-client",
                "suggestion",
                false,
                Some(&["**/*.go"]),
                RuleMatcher::Regex(re(r"(?-u)\bhttp\.(Get|Post|PostForm|Head|DefaultClient)\b")),
                None,
            ),
            rule(
                "go-sql-concat",
                "maintainer",
                true,
                Some(&["**/*.go"]),
                RuleMatcher::Regex(re(
                    r"\.(Query|QueryRow|Exec)(Context)?\s*\([^)]*fmt\.Sprintf\b",
                )),
                None,
            ),
            rule(
                "go-ignored-error",
                "suggestion",
                false,
                Some(&["**/*.go"]),
                RuleMatcher::Regex(re(
                    r"(?-u)\b_\s*=\s*[A-Za-z_][\w.]*\.(?:Close|Write|Flush|Commit|Rollback|Exec|Save|Remove)\s*\(",
                )),
                None,
            ),
            rule(
                "go-goroutine-no-ctx",
                "suggestion",
                false,
                Some(&["**/*.go"]),
                RuleMatcher::Regex(re(r"(?-u)\bgo\s+func\s*\(\s*\)\s*\{")),
                Some(r"(?-u)\b(?:ctx|context|Done\()"),
            ),
        ],
        "rust" => vec![rule(
            "rust-unsafe",
            "maintainer",
            true,
            None,
            RuleMatcher::Regex(re(r"(?-u)\bunsafe\s*(\{|fn\b|impl\b|extern\b)")),
            None,
        )],
        "shell" => vec![rule(
            "shell-eval",
            "maintainer",
            true,
            Some(&["**/*.sh", "bin/**"]),
            RuleMatcher::Regex(re(r"(?:^|[;&|]\s*)eval\s+")),
            None,
        )],
        _ => Vec::new(),
    }
}

fn pack_paths(pack_id: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match pack_id {
        "electron" => &[(
            "sensitive",
            &[
                "**/preload/**",
                "**/preload.*",
                "**/electron-builder.yml",
                "**/forge.config.*",
            ],
        )],
        "swift" => &[
            ("ui", &["**/*View.swift", "**/Views/**/*.swift"]),
            ("source", &["**/*.swift"]),
            ("tests", &["**/*Tests.swift", "**/*Tests/**", "**/UITests/**"]),
            ("sensitive", &["**/*.entitlements"]),
        ],
        "go" => &[
            ("source", &["**/*.go"]),
            ("tests", &["**/*_test.go"]),
            ("sensitive", &["go.mod", "go.sum"]),
        ],
        "rust" => &[
            ("source", &["**/*.rs"]),
            ("sensitive", &["build.rs", "**/build.rs"]),
        ],
        "shell" => &[("source", &["**/*.sh", "bin/**"])],
        _ => &[],
    }
}

pub fn extra_ui_rules() -> Vec<PackRule> {
    vec![rule(
        "ui-left-accent-bar",
        "suggestion",
        false,
        Some(&["**/*.tsx", "**/*.jsx", "**/*.css", "**/*.scss", "**/*.swift"]),
        RuleMatcher::Regex(re(
            r"(?-u)\bborder-(?:l|s)-(?:2|4|8)\b|\bborder-(?:left|inline-start)\s*:\s*[2-6]px\b|\.overlay\s*\(\s*alignment:\s*\.leading\s*\)",
        )),
        None,
    )]
}

pub fn extra_comment_rules() -> Vec<PackRule> {
    vec![rule(
        "internal-comment-ref",
        "suggestion",
        false,
        None,
        RuleMatcher::Regex(re(
            r"(?i)//.*\b(?:owner\s+decision\s+D\d+|sprint\s+\d+|[A-Z]{2,6}-\d{2,5})\b",
        )),
        None,
    )]
}

/// Package manifests worth reading: root and workspace packages, skipping fixtures/vendor.
pub fn manifest_paths(paths: &[String], limit: usize) -> Vec<String> {
    static SKIP_RE: OnceLock<Regex> = OnceLock::new();
    let skip_re = SKIP_RE.get_or_init(|| {
        Regex::new(r"(^|/)(node_modules|fixtures|examples|test|tests|e2e|vendor)/").unwrap()
    });
    paths
        .iter()
        .filter(|p| {
            (p.as_str() == "package.json" || p.ends_with("/package.json"))
                && !skip_re.is_match(p)
                && p.split('/').count() <= 3
        })
        .take(limit)
        .cloned()
        .collect()
}

pub fn dependency_names(manifests: &[Value]) -> HashSet<String> {
    let mut deps = HashSet::new();
    for manifest in manifests {
        let Some(obj) = manifest.as_object() else {
            continue;
        };
        for field in [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ] {
            if let Some(map) = obj.get(field).and_then(Value::as_object) {
                for name in map.keys() {
                    deps.insert(name.clone());
                }
            }
        }
    }
    deps
}

/// Detects active stack pack IDs from repository tracked paths and parsed package manifests.
pub fn detect_packs(paths: &[String], manifests: &[Value]) -> Vec<String> {
    static ROOT_SH: OnceLock<Regex> = OnceLock::new();
    let root_sh = ROOT_SH.get_or_init(|| Regex::new(r"^[^/]+\.sh$").unwrap());
    let deps = dependency_names(manifests);
    let has_path = |name: &str| paths.iter().any(|p| p == name);

    let mut detected = Vec::new();
    if deps.contains("electron") {
        detected.push("electron".into());
    }
    if deps.contains("react") {
        detected.push("react".into());
    }
    if NODE_SERVERS.iter().any(|&s| deps.contains(s)) {
        detected.push("node-server".into());
    }
    if paths
        .iter()
        .any(|p| p == "Package.swift" || p.ends_with(".xcodeproj/project.pbxproj"))
        || has_path("project.yml")
    {
        detected.push("swift".into());
    }
    if has_path("go.mod") {
        detected.push("go".into());
    }
    if has_path("Cargo.toml") {
        detected.push("rust".into());
    }
    if paths.iter().any(|p| root_sh.is_match(p))
        && !has_path("package.json")
        && !has_path("go.mod")
        && !has_path("Cargo.toml")
    {
        detected.push("shell".into());
    }
    detected
}

/// Applies stack packs and opt-in `rules.ui` / `rules.comments` onto a resolved config.
pub fn apply_stack(config: &Value, packs: &[String], repo_paths: &[String]) -> AppliedStack {
    let mut next_config = config.clone();
    let mut rules = Vec::new();

    if let Some(paths_obj) = next_config.get_mut("paths").and_then(Value::as_object_mut) {
        for pack_id in packs {
            for &(key, globs) in pack_paths(pack_id) {
                let mut seen: HashSet<String> = HashSet::new();
                let mut merged = Vec::new();
                if let Some(existing) = paths_obj.get(key).and_then(Value::as_array) {
                    for item in existing {
                        if let Some(s) = item.as_str()
                            && seen.insert(s.to_owned())
                        {
                            merged.push(Value::String(s.to_owned()));
                        }
                    }
                }
                for &g in globs {
                    if seen.insert(g.to_owned()) {
                        merged.push(Value::String(g.to_owned()));
                    }
                }
                paths_obj.insert(key.to_owned(), Value::Array(merged));
            }
            rules.extend(pack_rules(pack_id, repo_paths));
        }
    } else {
        for pack_id in packs {
            rules.extend(pack_rules(pack_id, repo_paths));
        }
    }

    if next_config
        .get("rules")
        .and_then(|r| r.get("ui"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        rules.extend(extra_ui_rules());
    }
    if next_config
        .get("rules")
        .and_then(|r| r.get("comments"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        rules.extend(extra_comment_rules());
    }

    AppliedStack {
        config: next_config,
        rules,
    }
}

pub fn pack_name(id: &str) -> &str {
    match id {
        "electron" => "Electron",
        "react" => "React",
        "node-server" => "Node server",
        "swift" => "Swift",
        "go" => "Go",
        "rust" => "Rust",
        "shell" => "Shell",
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swift_sleep_matches_without_lookbehind() {
        assert!(matches_swift_sleep("sleep(5)"));
        assert!(matches_swift_sleep("  sleep(5)"));
        assert!(matches_swift_sleep("Thread.sleep(forTimeInterval: 1)"));
        assert!(matches_swift_sleep("usleep(100)"));
        assert!(!matches_swift_sleep("try await Task.sleep(for: .seconds(1))"));
        assert!(!matches_swift_sleep("mysleep(5)"));
    }

    #[test]
    fn all_packs_and_extra_rules_compile_cleanly() {
        let cfg = crate::config::resolve_config(&serde_json::json!({
            "rules": { "ui": true, "comments": true }
        }))
        .unwrap();
        let all_packs: Vec<String> = [
            "electron",
            "react",
            "node-server",
            "swift",
            "go",
            "rust",
            "shell",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let applied = apply_stack(&cfg, &all_packs, &["project.yml".into()]);
        assert!(applied.rules.len() >= 20);
    }
}
