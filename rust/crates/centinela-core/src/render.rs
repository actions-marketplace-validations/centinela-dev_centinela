//! Bilingual (EN / ES `usted` / ES `tu`) PR and issue comment renderer matching `src/lib/render.mjs`.

use crate::config::link_for;
use crate::core::{Finding, marker_for};
use crate::language::detect_language;
use crate::learnings::inline_code;
use crate::packs::pack_name;
use crate::walkthrough::{BudgetSection, MAX_COMMENT_CHARS, enforce_comment_budget};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

const HOME: &str = "https://github.com/centinela-dev/centinela";

const ALL_ES_FINDING_IDS: &[&str] = &[
    "title",
    "title-lines",
    "description",
    "size",
    "screenshots",
    "reproduction",
    "tests",
    "dialect",
    "locale-parity",
    "glossary",
    "typo",
    "sensitive-paths",
    "incomplete-diff",
    "binary",
    "lifecycle-script",
    "authorship",
    "hidden-unicode",
    "secret",
    "electron-hardening",
    "electron-preload-node",
    "electron-remote",
    "electron-sync-ipc",
    "electron-open-external",
    "electron-main-sync-io",
    "react-dangerous-html",
    "react-async-effect",
    "server-sync-io",
    "sql-interpolation",
    "swift-unchecked-sendable",
    "swift-nonisolated-unsafe",
    "swift-main-sync",
    "swift-force-try",
    "swift-untracked-task",
    "swift-silent-try-optional",
    "swift-sleep",
    "swift-xcodeproj-edit",
    "go-http-default-client",
    "go-sql-concat",
    "go-ignored-error",
    "go-goroutine-no-ctx",
    "shell-eval",
    "ui-left-accent-bar",
    "internal-comment-ref",
    "rust-unsafe",
    "workflow-injection",
    "workflow-pr-target-checkout",
    "workflow-unread",
    "workflow-write-all",
    "workflow-unpinned-action",
    "workflow-timeout",
    "dynamic-code",
    "process-spawn",
    "pipe-to-shell",
    "obfuscation",
    "impersonation",
    "dep-license",
    "dep-age",
    "dependency",
    "security-report",
    "issue-empty",
    "issue-incomplete",
    "issue-media",
    "merge-conflict",
    "branch-behind",
    "migration-collision",
    "pr-overlap",
    "ci-failure",
    "ast-grep-unchecked",
    "pattern-line-too-long",
];

/// Resolves UI comment language (`"en"` or `"es"`) honoring `language.output` override.
pub fn resolve_ui_language(title: &str, body: &str, config: &Value) -> &'static str {
    match config.pointer("/language/output").and_then(Value::as_str) {
        Some("en") => "en",
        Some("es") => "es",
        _ => detect_language(&[title, body]),
    }
}

/// Formats USD amounts without collapsing sub-cent spending caps to `$0.00`.
pub fn format_usd(value: f64) -> String {
    if !value.is_finite() || value == 0.0 {
        return "$0.00".into();
    }
    if value < 0.01 {
        format!("${value:.4}")
    } else {
        format!("${value:.2}")
    }
}

fn code(value: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let replaced = value.replace('`', "'");
    let flat = ws_re.replace_all(&replaced, " ");
    format!("`{flat}`")
}

fn list_code(values: &[String]) -> String {
    values.iter().map(|v| code(v)).collect::<Vec<_>>().join(", ")
}

fn str_param<'a>(p: &'a Map<String, Value>, key: &str) -> &'a str {
    p.get(key).and_then(Value::as_str).unwrap_or("")
}

fn str_list(p: &Map<String, Value>, key: &str) -> Vec<String> {
    p.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn num_display(p: &Map<String, Value>, key: &str) -> String {
    match p.get(key) {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "0".into(),
    }
}

fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn repo_blob_url(repo_url: &str, file: &str) -> String {
    let encoded = file
        .split('/')
        .map(encode_uri_component)
        .collect::<Vec<_>>()
        .join("/");
    format!("{repo_url}/blob/HEAD/{encoded}")
}

struct RenderContext<'a> {
    repo_url: String,
    product: Option<&'a str>,
    license: Option<&'a str>,
    security_link: Option<&'a Value>,
}

impl<'a> RenderContext<'a> {
    fn security_url(&self, lang: &str) -> String {
        if let Some(file) = link_for(self.security_link, lang) {
            repo_blob_url(&self.repo_url, file)
        } else {
            format!("{}/security/policy", self.repo_url)
        }
    }
}

fn incomplete_summary(p: &Map<String, Value>, files_label: &str, commits_label: &str) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = p.get("files").and_then(Value::as_array)
        && arr.len() >= 2
    {
        parts.push(format!("{}/{} {files_label}", arr[0], arr[1]));
    }
    if let Some(arr) = p.get("commits").and_then(Value::as_array)
        && arr.len() >= 2
    {
        parts.push(format!("{}/{} {commits_label}", arr[0], arr[1]));
    }
    let unread = str_list(p, "unread");
    if !unread.is_empty() {
        parts.push(list_code(&unread[..unread.len().min(5)]));
    }
    parts.join(", ")
}

fn section_names(p: &Map<String, Value>, language: &str) -> String {
    p.get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|label| {
                    let text = label
                        .get(language)
                        .or_else(|| label.get("en"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    format!("**{text}**")
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn issue_field(language: &str, name: &str, product: Option<&str>) -> String {
    match (language, name) {
        ("en", "steps") => "steps to reproduce".into(),
        ("en", "expected") => "expected behavior".into(),
        ("en", "actual") => "actual behavior".into(),
        ("en", "version") => match product.filter(|s| !s.is_empty()) {
            Some(prod) => format!("{prod} version"),
            None => "app version".into(),
        },
        ("en", "platform") => "operating system".into(),
        ("es", "steps") => "pasos para reproducir".into(),
        ("es", "expected") => "comportamiento esperado".into(),
        ("es", "actual") => "comportamiento actual".into(),
        ("es", "version") => match product.filter(|s| !s.is_empty()) {
            Some(prod) => format!("versión de {prod}"),
            None => "versión de la app".into(),
        },
        ("es", "platform") => "sistema operativo".into(),
        _ => name.to_owned(),
    }
}

fn render_message_en(id: &str, p: &Map<String, Value>, ctx: &RenderContext<'_>) -> Option<String> {
    let msg = match id {
        "title" => format!(
            "The title {} does not follow Conventional Commits, e.g. {}.",
            code(str_param(p, "title")),
            code("fix(parser): keep empty lines")
        ),
        "title-lines" => format!("Please put the title on one line: {}.", code(str_param(p, "title"))),
        "description" => format!(
            "Please fill in these sections of the pull request template: {}.",
            section_names(p, "en")
        ),
        "size" => format!(
            "This pull request changes {} lines ({}). If it can be split into smaller, independent pull requests, review will be faster; otherwise, please explain in **Why** why it needs to land together.",
            num_display(p, "lines"),
            str_param(p, "label")
        ),
        "screenshots" => {
            let files = str_list(p, "files");
            format!(
                "It changes user-facing UI ({}). Please attach before/after screenshots or a short recording.",
                list_code(&files[..files.len().min(5)])
            )
        }
        "reproduction" => "For a fix, please link the issue or add numbered steps to reproduce the bug in **How to test**.".into(),
        "tests" => format!(
            "It adds {} lines of source code without touching tests. Please add or update tests that cover the change.",
            num_display(p, "lines")
        ),
        "dialect" => {
            let reg = if str_param(p, "register") == "tu" { "tú" } else { "usted" };
            format!(
                "Spanish copy must use neutral Latin American Spanish in the {reg} register; found {}.",
                list_code(&str_list(p, "words"))
            )
        }
        "locale-parity" => format!(
            "The key {} exists in {} but not in {}. Every key needs to exist in each language.",
            code(str_param(p, "key")),
            code(str_param(p, "file")),
            code(str_param(p, "missingIn"))
        ),
        "glossary" => format!(
            "Project glossary prefers {} instead of {} in this module.",
            code(str_param(p, "prefer")),
            code(str_param(p, "avoid"))
        ),
        "typo" => {
            let corr = str_list(p, "corrections");
            let suffix = if corr.is_empty() {
                ".".into()
            } else {
                format!("; did you mean {}?", list_code(&corr))
            };
            format!("Possible typo {}{suffix}", code(str_param(p, "typo")))
        }
        "sensitive-paths" => {
            let files = str_list(p, "files");
            let more = if files.len() > 8 {
                format!(" and {} more", files.len() - 8)
            } else {
                String::new()
            };
            format!(
                "It touches files that need a maintainer's review: {}{more}.",
                list_code(&files[..files.len().min(8)])
            )
        }
        "incomplete-diff" => format!(
            "The diff is too large for the automated review to read in full ({}); a maintainer needs to review it by hand.",
            incomplete_summary(p, "files", "commits")
        ),
        "binary" => "It adds a binary file. Binaries cannot be reviewed; a maintainer needs to confirm where it comes from.".into(),
        "lifecycle-script" => "It adds a package install or prepare script, which runs on every contributor machine.".into(),
        "authorship" => "It changes authorship, copyright or package author metadata.".into(),
        "hidden-unicode" => "It contains invisible or bidirectional Unicode characters, which can hide what the code really does. Please remove them.".into(),
        "secret" => {
            let prov = p.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty());
            format!(
                "It looks like a credential {}. Please remove it and rotate it if it was real.",
                match prov {
                    Some(pr) => format!("for {pr}"),
                    None => "or private key".into(),
                }
            )
        }
        "electron-hardening" => "It disables an Electron security setting (sandbox, context isolation, web security or node integration). The renderer must stay sandboxed.".into(),
        "electron-preload-node" => "The preload script imports a Node.js module. The renderer is sandboxed, so the preload can only use `contextBridge` and `ipcRenderer.invoke`; move the work to the main process behind an IPC handler.".into(),
        "electron-remote" => "It uses the remote module, which gives the renderer direct access to the main process. Please use an IPC handler instead.".into(),
        "electron-sync-ipc" => "It uses synchronous IPC (`sendSync`), which freezes the window until the main process answers. Please use `ipcRenderer.invoke` instead.".into(),
        "electron-open-external" => "It opens an external URL. A maintainer needs to confirm the URL is validated, since `openExternal` can launch any protocol handler.".into(),
        "electron-main-sync-io" => "It adds synchronous file or process work to the main process, which freezes every window while it runs. Please use the async version.".into(),
        "react-dangerous-html" => "It renders raw HTML with `dangerouslySetInnerHTML`. A maintainer needs to confirm the content is sanitized.".into(),
        "react-async-effect" => "An `async` function passed straight to `useEffect` cannot return a cleanup, so late results can update an unmounted component. Please call an async function inside the effect and ignore stale results.".into(),
        "server-sync-io" => "It adds synchronous file or process work to server code, which blocks every request until it finishes. Please use the async version.".into(),
        "sql-interpolation" => "It builds raw SQL with template interpolation, which can allow SQL injection. Please use bound parameters.".into(),
        "swift-unchecked-sendable" => "It adds `@unchecked Sendable` without a comment. Please explain on the same line why the type is safe to share across threads.".into(),
        "swift-nonisolated-unsafe" => "It adds `nonisolated(unsafe)`, which turns off data-race checking for that declaration. A maintainer needs to confirm it is safe.".into(),
        "swift-main-sync" => "It calls `DispatchQueue.main.sync`, which deadlocks when it runs on the main thread and blocks the caller otherwise. Please use `await MainActor.run` or an async hop.".into(),
        "swift-force-try" => "It uses `try!` in production code, which crashes the app on error. Please handle or propagate the error.".into(),
        "swift-untracked-task" => "It launches a fire-and-forget `Task { ... }` without storing or cancelling the handle, which can race or outlive its owner.".into(),
        "swift-silent-try-optional" => "It swallows a persistence/write error with `try?`. Please log or propagate the failure instead of dropping it silently.".into(),
        "swift-sleep" => "It sleeps the thread. On the main actor this freezes the UI; please use `try await Task.sleep` instead.".into(),
        "swift-xcodeproj-edit" => "It edits the Xcode project, which is generated from `project.yml` by XcodeGen. Please make the change in `project.yml` and regenerate.".into(),
        "go-http-default-client" => "It uses `http.DefaultClient` or package-level helpers without a timeout. Please use an `http.Client` with an explicit timeout and request context.".into(),
        "go-sql-concat" => "It formats SQL with `fmt.Sprintf`, which can allow SQL injection. Please use bound query parameters.".into(),
        "go-ignored-error" => "It discards the error returned by a write/close/commit operation with `_ = ...`. Please check or log it.".into(),
        "go-goroutine-no-ctx" => "It spawns a goroutine without an explicit `context.Context` or cancellation path. Ensure it cannot leak on shutdown.".into(),
        "shell-eval" => "It uses `eval` in a shell script. Please avoid dynamic evaluation or confirm the input is strictly controlled.".into(),
        "ui-left-accent-bar" => "This adds a left accent bar. Please convey selection or emphasis with a subtle background tint, icon, font weight or full border instead.".into(),
        "internal-comment-ref" => "Source comments should not carry internal ticket or planning decision IDs; keep only the technical constraint.".into(),
        "rust-unsafe" => "It adds `unsafe` code. A maintainer needs to review it; please document the invariants that make it sound.".into(),
        "workflow-injection" => "It expands text a contributor controls (a title, body, branch name or message) inside a `run:` script, which allows command injection. Please pass it through `env:` and quote the variable.".into(),
        "workflow-pr-target-checkout" => match p.get("via").and_then(Value::as_str) {
            Some("action") => "This action checks out or references the pull request head. If a workflow with a write token calls it, contributed code runs with that token. A maintainer needs to confirm which workflows use it.".into(),
            Some("computed") => "A workflow that runs on comments checks out a ref from an earlier step, which is often the pull request head. That job can hold a write token and secrets, so a maintainer needs to confirm that no contributed code runs in it.".into(),
            _ => "A privileged workflow (`pull_request_target`, `workflow_run` or `issue_comment`) checks out or references the pull request head. That job can hold a write token, so contributed code must never run in it.".into(),
        },
        "workflow-unread" => "The workflow or action could not be read, so it was not checked. A maintainer needs to review it by hand.".into(),
        "workflow-write-all" => "It grants `permissions: write-all`. Please grant only the permissions the job needs.".into(),
        "workflow-unpinned-action" => "It uses a third-party action by tag or branch. Please pin it to a full commit SHA so a moved tag cannot change what runs.".into(),
        "workflow-timeout" => format!(
            "The job {} has no `timeout-minutes`, so a hung run can hold a runner for hours. Please set one.",
            code(str_param(p, "job"))
        ),
        "dynamic-code" => "It evaluates code dynamically (`eval` or `new Function`).".into(),
        "process-spawn" => "It spawns processes from new code.".into(),
        "pipe-to-shell" => "It pipes a download straight into a shell.".into(),
        "obfuscation" => "It contains a long encoded or escaped blob. Please explain what it is or replace it with readable code.".into(),
        "impersonation" => format!(
            "Commit {} carries a maintainer identity without a verified signature; a maintainer needs to confirm they wrote it.",
            code(str_param(p, "sha"))
        ),
        "dep-license" => format!(
            "The dependency {} is licensed {}, which is not compatible with {}.",
            code(str_param(p, "name")),
            code(str_param(p, "license")),
            match ctx.license.filter(|s| !s.is_empty()) {
                Some(lic) => format!("this {} project", code(lic)),
                None => "the licenses this project accepts".into(),
            }
        ),
        "dep-age" => format!(
            "The dependency {} was published {} days ago; the project waits at least {} days before adopting a release.",
            code(&format!("{}@{}", str_param(p, "name"), str_param(p, "version"))),
            num_display(p, "ageDays"),
            num_display(p, "minAgeDays")
        ),
        "dependency" => {
            let lic = p.get("license").and_then(Value::as_str).filter(|s| !s.is_empty());
            format!(
                "New or changed dependency {}{}.",
                code(&format!("{}@{}", str_param(p, "name"), str_param(p, "version"))),
                match lic {
                    Some(l) => format!(" ({})", code(l)),
                    None => String::new(),
                }
            )
        }
        "security-report" => format!(
            "If this describes a security vulnerability, please report it privately as explained in the [security policy]({}) and remove the details from this issue.",
            ctx.security_url("en")
        ),
        "issue-empty" => "Please describe the problem or idea in a few sentences so we can understand it.".into(),
        "issue-incomplete" => {
            let fields: Vec<String> = str_list(p, "missing")
                .iter()
                .map(|m| issue_field("en", m, ctx.product))
                .collect();
            format!("To reproduce it, please add: {}.", fields.join(", "))
        }
        "issue-media" => "A screenshot or short recording would help us a lot.".into(),
        "merge-conflict" => {
            let base = code(str_param(p, "base"));
            format!("This branch has merge conflicts with {base}. Please rebase or merge {base} and resolve them.")
        }
        "branch-behind" => {
            let base = code(str_param(p, "base"));
            format!(
                "This branch is {} commits behind {base}. Rebasing on {base} will reduce surprises during review.",
                num_display(p, "behindBy")
            )
        }
        "migration-collision" => format!(
            "Migration {} collides with or predates {} already on the base branch. Please rebase on main and regenerate it as {}.",
            code(str_param(p, "prefix")),
            code(str_param(p, "latest")),
            code(str_param(p, "next"))
        ),
        "pr-overlap" => format!(
            "This branch carries a commit ({}) that already appears in open pull request #{}. Please rebase so each pull request stays independent.",
            code(str_param(p, "subject")),
            num_display(p, "number")
        ),
        "ci-failure" => {
            let checks = str_list(p, "checks");
            let total = p.get("total").and_then(Value::as_u64).unwrap_or(checks.len() as u64) as usize;
            let more = if total > checks.len() {
                format!(" and {} more", total - checks.len())
            } else {
                String::new()
            };
            let highlights = str_list(p, "highlights");
            let digest = if highlights.is_empty() {
                String::new()
            } else {
                format!(
                    " — {}",
                    highlights.iter().map(|h| code(h)).collect::<Vec<_>>().join("; ")
                )
            };
            format!(
                "CI checks are failing ({}{more}){digest}. Please inspect the logs and push a fix.",
                list_code(&checks)
            )
        }
        "ast-grep-unchecked" => "Structural rules (ast-grep) could not check this: it is too large, past the 40-file limit, missing from the GitHub diff, or ast-grep failed. A maintainer should review it by hand.".into(),
        "pattern-line-too-long" => {
            let count = p.get("count").and_then(Value::as_u64).unwrap_or(0);
            let lines_text = if count == 1 {
                "1 line".into()
            } else {
                format!("{count} lines")
            };
            let rules = p
                .get("rules")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| r.get("id").and_then(Value::as_str).map(code))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "These project rules did not run on {lines_text} longer than {} characters: {rules}. Please check by hand.",
                num_display(p, "maxLength")
            )
        }
        _ => return None,
    };
    Some(msg)
}

fn render_message_es_tu(id: &str, p: &Map<String, Value>, ctx: &RenderContext<'_>) -> Option<String> {
    let msg = match id {
        "title-lines" => format!("Por favor escribe el título en una sola línea: {}.", code(str_param(p, "title"))),
        "description" => format!(
            "Por favor completa estas secciones de la plantilla: {}.",
            section_names(p, "es")
        ),
        "size" => format!(
            "Esta pull request cambia {} líneas ({}). Si puede dividirse en pull requests más pequeñas e independientes, la revisión será más rápida; si no, explica en **Por qué** la razón para integrarla junta.",
            num_display(p, "lines"),
            str_param(p, "label")
        ),
        "screenshots" => {
            let files = str_list(p, "files");
            format!(
                "Cambia la interfaz visible ({}). Por favor adjunta capturas de antes y después, o una grabación corta.",
                list_code(&files[..files.len().min(5)])
            )
        }
        "reproduction" => "Para una corrección, enlaza el issue o agrega pasos numerados para reproducir el error en **Cómo probar**.".into(),
        "tests" => format!(
            "Agrega {} líneas de código sin tocar pruebas. Por favor agrega o actualiza pruebas que cubran el cambio.",
            num_display(p, "lines")
        ),
        "security-report" => format!(
            "Si esto describe una vulnerabilidad de seguridad, por favor repórtala de forma privada como se explica en la [política de seguridad]({}) y retira los detalles de este issue.",
            ctx.security_url("es")
        ),
        "issue-empty" => "Por favor describe el problema o la idea en unas frases para poder entenderlo.".into(),
        "issue-incomplete" => {
            let fields: Vec<String> = str_list(p, "missing")
                .iter()
                .map(|m| issue_field("es", m, ctx.product))
                .collect();
            format!("Para reproducirlo, por favor agrega: {}.", fields.join(", "))
        }
        "merge-conflict" => {
            let base = code(str_param(p, "base"));
            format!("Esta rama tiene conflictos con {base}. Por favor haz rebase o merge de {base} y resuélvelos.")
        }
        "migration-collision" => format!(
            "La migración {} choca con o precede a {} en la rama base. Por favor haz rebase sobre main y regenérala como {}.",
            code(str_param(p, "prefix")),
            code(str_param(p, "latest")),
            code(str_param(p, "next"))
        ),
        "pr-overlap" => format!(
            "Esta rama trae un commit ({}) que ya está en la pull request abierta #{}. Por favor haz rebase para mantener cada pull request independiente.",
            code(str_param(p, "subject")),
            num_display(p, "number")
        ),
        "ci-failure" => {
            let checks = str_list(p, "checks");
            let total = p.get("total").and_then(Value::as_u64).unwrap_or(checks.len() as u64) as usize;
            let more = if total > checks.len() {
                format!(" y {} más", total - checks.len())
            } else {
                String::new()
            };
            let highlights = str_list(p, "highlights");
            let digest = if highlights.is_empty() {
                String::new()
            } else {
                format!(
                    " — {}",
                    highlights.iter().map(|h| code(h)).collect::<Vec<_>>().join("; ")
                )
            };
            format!(
                "Hay chequeos de CI fallando ({}{more}){digest}. Por favor revisa los logs y sube la corrección.",
                list_code(&checks)
            )
        }
        "typo" => {
            let corr = str_list(p, "corrections");
            let suffix = if corr.is_empty() {
                ".".into()
            } else {
                format!("; ¿quisiste decir {}?", list_code(&corr))
            };
            format!("Posible error de escritura {}{suffix}", code(str_param(p, "typo")))
        }
        "hidden-unicode" => "Contiene caracteres Unicode invisibles o bidireccionales, que pueden ocultar lo que realmente hace el código. Por favor elimínalos.".into(),
        "secret" => {
            let prov = p.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty());
            format!(
                "Parece una credencial {}. Por favor elimínala y revócala si era real.",
                match prov {
                    Some(pr) => format!("de {pr}"),
                    None => "o clave privada".into(),
                }
            )
        }
        "electron-preload-node" => "El script de preload importa un módulo de Node.js. El renderer está aislado, así que el preload solo puede usar `contextBridge` e `ipcRenderer.invoke`; mueve el trabajo al proceso principal detrás de un handler de IPC.".into(),
        "electron-remote" => "Usa el módulo remote, que da al renderer acceso directo al proceso principal. Por favor usa un handler de IPC.".into(),
        "electron-sync-ipc" => "Usa IPC síncrono (`sendSync`), que congela la ventana hasta que responde el proceso principal. Por favor usa `ipcRenderer.invoke`.".into(),
        "electron-main-sync-io" => "Agrega trabajo síncrono de archivos o procesos en el proceso principal, que congela todas las ventanas mientras corre. Por favor usa la versión asíncrona.".into(),
        "react-async-effect" => "Una función `async` pasada directamente a `useEffect` no puede devolver una limpieza, así que un resultado tardío puede actualizar un componente desmontado. Por favor llama una función asíncrona dentro del efecto e ignora los resultados viejos.".into(),
        "server-sync-io" => "Agrega trabajo síncrono de archivos o procesos en el servidor, que bloquea todas las peticiones hasta que termina. Por favor usa la versión asíncrona.".into(),
        "sql-interpolation" => "Arma SQL con interpolación de texto, lo que puede permitir inyección SQL. Por favor usa parámetros.".into(),
        "swift-unchecked-sendable" => "Agrega `@unchecked Sendable` sin comentario. Por favor explica en la misma línea por qué el tipo es seguro entre hilos.".into(),
        "swift-main-sync" => "Llama `DispatchQueue.main.sync`, que bloquea la app si corre en el hilo principal y detiene a quien lo llama en los demás casos. Por favor usa `await MainActor.run`.".into(),
        "swift-force-try" => "Usa `try!` en código de producción, lo que cierra la app si ocurre un error. Por favor maneja o propaga el error.".into(),
        "swift-silent-try-optional" => "Descarta en silencio un error de persistencia/escritura con `try?`. Por favor registra o propaga el fallo.".into(),
        "swift-sleep" => "Duerme el hilo. En el main actor esto congela la interfaz; por favor usa `try await Task.sleep`.".into(),
        "swift-xcodeproj-edit" => "Modifica el proyecto de Xcode, que se genera desde `project.yml` con XcodeGen. Por favor haz el cambio en `project.yml` y regenera el proyecto.".into(),
        "go-http-default-client" => "Usa `http.DefaultClient` o helpers del paquete sin timeout. Por favor usa un `http.Client` con timeout explícito y contexto.".into(),
        "go-sql-concat" => "Construye SQL con `fmt.Sprintf`, lo que puede permitir inyección SQL. Por favor usa parámetros enlazados.".into(),
        "go-ignored-error" => "Descarta con `_ = ...` el error de una operación de escritura/cierre/commit. Por favor verifica o registra el error.".into(),
        "go-goroutine-no-ctx" => "Lanza una goroutine sin `context.Context` ni cancelación explícita. Confirma que no pueda fugarse al cerrar.".into(),
        "shell-eval" => "Usa `eval` en un script de shell. Por favor evita la evaluación dinámica o confirma que la entrada está controlada.".into(),
        "ui-left-accent-bar" => "Agrega una barra de acento lateral izquierda. Por favor indica selección o énfasis con fondo sutil, ícono, peso tipográfico o borde completo.".into(),
        "internal-comment-ref" => "Los comentarios en el código no deben incluir IDs internos de tickets ni decisiones de planeación; deja solo la restricción técnica.".into(),
        "rust-unsafe" => "Agrega código `unsafe`. Un mantenedor debe revisarlo; por favor documenta las invariantes que lo hacen correcto.".into(),
        "workflow-injection" => "Expande texto que controla un colaborador (un título, cuerpo, nombre de rama o mensaje) dentro de un script `run:`, lo que permite inyectar comandos. Por favor pásalo por `env:` y usa la variable entre comillas.".into(),
        "workflow-write-all" => "Otorga `permissions: write-all`. Por favor otorga solo los permisos que el job necesita.".into(),
        "workflow-unpinned-action" => "Usa una action de terceros por tag o rama. Por favor fíjala a un SHA completo para que un tag movido no cambie lo que se ejecuta.".into(),
        "workflow-timeout" => format!(
            "El job {} no tiene `timeout-minutes`, así que una ejecución colgada puede ocupar un runner por horas. Por favor define uno.",
            code(str_param(p, "job"))
        ),
        "obfuscation" => "Contiene un bloque largo codificado o escapado. Por favor explica qué es o reemplázalo por código legible.".into(),
        _ => return None,
    };
    Some(msg)
}

fn render_message_es(id: &str, p: &Map<String, Value>, ctx: &RenderContext<'_>) -> Option<String> {
    let msg = match id {
        "title" => format!(
            "El título {} no sigue Conventional Commits; por ejemplo: {}.",
            code(str_param(p, "title")),
            code("fix(parser): conserva las líneas vacías")
        ),
        "title-lines" => format!("Por favor escriba el título en una sola línea: {}.", code(str_param(p, "title"))),
        "description" => format!(
            "Por favor complete estas secciones de la plantilla: {}.",
            section_names(p, "es")
        ),
        "size" => format!(
            "Esta pull request cambia {} líneas ({}). Si puede dividirse en pull requests más pequeñas e independientes, la revisión será más rápida; si no, explique en **Por qué** la razón para integrarla junta.",
            num_display(p, "lines"),
            str_param(p, "label")
        ),
        "screenshots" => {
            let files = str_list(p, "files");
            format!(
                "Cambia la interfaz visible ({}). Por favor adjunte capturas de antes y después, o una grabación corta.",
                list_code(&files[..files.len().min(5)])
            )
        }
        "reproduction" => "Para una corrección, enlace el issue o agregue pasos numerados para reproducir el error en **Cómo probar**.".into(),
        "tests" => format!(
            "Agrega {} líneas de código sin tocar pruebas. Por favor agregue o actualice pruebas que cubran el cambio.",
            num_display(p, "lines")
        ),
        "dialect" => {
            let reg = if str_param(p, "register") == "tu" { "tú" } else { "usted" };
            format!(
                "Los textos en español deben usar español latinoamericano neutro con registro {reg}; se encontró {}.",
                list_code(&str_list(p, "words"))
            )
        }
        "locale-parity" => format!(
            "La clave {} existe en {} pero no en {}. Cada clave debe existir en todos los idiomas.",
            code(str_param(p, "key")),
            code(str_param(p, "file")),
            code(str_param(p, "missingIn"))
        ),
        "glossary" => format!(
            "El glosario del proyecto prefiere {} en lugar de {} en este módulo.",
            code(str_param(p, "prefer")),
            code(str_param(p, "avoid"))
        ),
        "typo" => {
            let corr = str_list(p, "corrections");
            let suffix = if corr.is_empty() {
                ".".into()
            } else {
                format!("; ¿quiso decir {}?", list_code(&corr))
            };
            format!("Posible error de escritura {}{suffix}", code(str_param(p, "typo")))
        }
        "sensitive-paths" => {
            let files = str_list(p, "files");
            let more = if files.len() > 8 {
                format!(" y {} más", files.len() - 8)
            } else {
                String::new()
            };
            format!(
                "Modifica archivos que requieren revisión de un mantenedor: {}{more}.",
                list_code(&files[..files.len().min(8)])
            )
        }
        "incomplete-diff" => format!(
            "El diff es demasiado grande para que la revisión automática lo lea completo ({}); un mantenedor debe revisarlo a mano.",
            incomplete_summary(p, "archivos", "commits")
        ),
        "binary" => "Agrega un archivo binario. Los binarios no se pueden revisar; un mantenedor debe confirmar su origen.".into(),
        "lifecycle-script" => "Agrega un script de instalación o prepare, que se ejecuta en la máquina de cada colaborador.".into(),
        "authorship" => "Cambia autoría, copyright o los metadatos de autor del paquete.".into(),
        "hidden-unicode" => "Contiene caracteres Unicode invisibles o bidireccionales, que pueden ocultar lo que realmente hace el código. Por favor elimínelos.".into(),
        "secret" => {
            let prov = p.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty());
            format!(
                "Parece una credencial {}. Por favor elimínela y revóquela si era real.",
                match prov {
                    Some(pr) => format!("de {pr}"),
                    None => "o clave privada".into(),
                }
            )
        }
        "electron-hardening" => "Desactiva una protección de Electron (sandbox, aislamiento de contexto, seguridad web o integración con Node). El renderer debe seguir aislado.".into(),
        "electron-preload-node" => "El script de preload importa un módulo de Node.js. El renderer está aislado, así que el preload solo puede usar `contextBridge` e `ipcRenderer.invoke`; mueva el trabajo al proceso principal detrás de un handler de IPC.".into(),
        "electron-remote" => "Usa el módulo remote, que da al renderer acceso directo al proceso principal. Por favor use un handler de IPC.".into(),
        "electron-sync-ipc" => "Usa IPC síncrono (`sendSync`), que congela la ventana hasta que responde el proceso principal. Por favor use `ipcRenderer.invoke`.".into(),
        "electron-open-external" => "Abre una URL externa. Un mantenedor debe confirmar que la URL se valida, porque `openExternal` puede abrir cualquier protocolo.".into(),
        "electron-main-sync-io" => "Agrega trabajo síncrono de archivos o procesos en el proceso principal, que congela todas las ventanas mientras corre. Por favor use la versión asíncrona.".into(),
        "react-dangerous-html" => "Renderiza HTML sin procesar con `dangerouslySetInnerHTML`. Un mantenedor debe confirmar que el contenido está sanitizado.".into(),
        "react-async-effect" => "Una función `async` pasada directamente a `useEffect` no puede devolver una limpieza, así que un resultado tardío puede actualizar un componente desmontado. Por favor llame una función asíncrona dentro del efecto e ignore los resultados viejos.".into(),
        "server-sync-io" => "Agrega trabajo síncrono de archivos o procesos en el servidor, que bloquea todas las peticiones hasta que termina. Por favor use la versión asíncrona.".into(),
        "sql-interpolation" => "Arma SQL con interpolación de texto, lo que puede permitir inyección SQL. Por favor use parámetros.".into(),
        "swift-unchecked-sendable" => "Agrega `@unchecked Sendable` sin comentario. Por favor explique en la misma línea por qué el tipo es seguro entre hilos.".into(),
        "swift-nonisolated-unsafe" => "Agrega `nonisolated(unsafe)`, que desactiva la verificación de carreras de datos en esa declaración. Un mantenedor debe confirmar que es seguro.".into(),
        "swift-main-sync" => "Llama `DispatchQueue.main.sync`, que bloquea la app si corre en el hilo principal y detiene a quien lo llama en los demás casos. Por favor use `await MainActor.run`.".into(),
        "swift-force-try" => "Usa `try!` en código de producción, lo que cierra la app si ocurre un error. Por favor maneje o propague el error.".into(),
        "swift-untracked-task" => "Lanza un `Task { ... }` sin guardar ni cancelar su handle, lo que puede provocar carreras o trabajo huérfano.".into(),
        "swift-silent-try-optional" => "Descarta en silencio un error de persistencia/escritura con `try?`. Por favor registre o propague el fallo.".into(),
        "swift-sleep" => "Duerme el hilo. En el main actor esto congela la interfaz; por favor use `try await Task.sleep`.".into(),
        "swift-xcodeproj-edit" => "Modifica el proyecto de Xcode, que se genera desde `project.yml` con XcodeGen. Por favor haga el cambio en `project.yml` y regenere el proyecto.".into(),
        "go-http-default-client" => "Usa `http.DefaultClient` o helpers del paquete sin timeout. Por favor use un `http.Client` con timeout explícito y contexto.".into(),
        "go-sql-concat" => "Construye SQL con `fmt.Sprintf`, lo que puede permitir inyección SQL. Por favor use parámetros enlazados.".into(),
        "go-ignored-error" => "Descarta con `_ = ...` el error de una operación de escritura/cierre/commit. Por favor verifique o registre el error.".into(),
        "go-goroutine-no-ctx" => "Lanza una goroutine sin `context.Context` ni cancelación explícita. Confirme que no pueda fugarse al cerrar.".into(),
        "shell-eval" => "Usa `eval` en un script de shell. Por favor evite la evaluación dinámica o confirme que la entrada está controlada.".into(),
        "ui-left-accent-bar" => "Agrega una barra de acento lateral izquierda. Por favor indique selección o énfasis con fondo sutil, ícono, peso tipográfico o borde completo.".into(),
        "internal-comment-ref" => "Los comentarios en el código no deben incluir IDs internos de tickets ni decisiones de planeación; deje solo la restricción técnica.".into(),
        "rust-unsafe" => "Agrega código `unsafe`. Un mantenedor debe revisarlo; por favor documente las invariantes que lo hacen correcto.".into(),
        "workflow-injection" => "Expande texto que controla un colaborador (un título, cuerpo, nombre de rama o mensaje) dentro de un script `run:`, lo que permite inyectar comandos. Por favor páselo por `env:` y use la variable entre comillas.".into(),
        "workflow-pr-target-checkout" => match p.get("via").and_then(Value::as_str) {
            Some("action") => "Esta action descarga o referencia el head de la pull request. Si la usa un workflow con un token con permisos de escritura, el código contribuido se ejecuta con ese token. Un mantenedor debe confirmar qué workflows la usan.".into(),
            Some("computed") => "Un workflow que se ejecuta con comentarios descarga una ref calculada en un paso anterior, que suele ser el head de la pull request. Ese job puede tener un token con permisos de escritura y secretos, así que un mantenedor debe confirmar que no ejecuta código contribuido.".into(),
            _ => "Un workflow privilegiado (`pull_request_target`, `workflow_run` o `issue_comment`) descarga o referencia el head de la pull request. Ese job puede tener un token con permisos de escritura, así que nunca debe ejecutar código contribuido.".into(),
        },
        "workflow-unread" => "No se pudo leer el workflow o la action, así que no se revisó. Un mantenedor debe revisarlo a mano.".into(),
        "workflow-write-all" => "Otorga `permissions: write-all`. Por favor otorgue solo los permisos que el job necesita.".into(),
        "workflow-unpinned-action" => "Usa una action de terceros por tag o rama. Por favor fíjela a un SHA completo para que un tag movido no cambie lo que se ejecuta.".into(),
        "workflow-timeout" => format!(
            "El job {} no tiene `timeout-minutes`, así que una ejecución colgada puede ocupar un runner por horas. Por favor defina uno.",
            code(str_param(p, "job"))
        ),
        "dynamic-code" => "Evalúa código dinámicamente (`eval` o `new Function`).".into(),
        "process-spawn" => "Lanza procesos desde código nuevo.".into(),
        "pipe-to-shell" => "Envía una descarga directamente a una shell.".into(),
        "obfuscation" => "Contiene un bloque largo codificado o escapado. Por favor explique qué es o reemplácelo por código legible.".into(),
        "impersonation" => format!(
            "El commit {} lleva la identidad de un mantenedor sin firma verificada; un mantenedor debe confirmar que lo escribió.",
            code(str_param(p, "sha"))
        ),
        "dep-license" => format!(
            "La dependencia {} tiene licencia {}, que no es compatible con {}.",
            code(str_param(p, "name")),
            code(str_param(p, "license")),
            match ctx.license.filter(|s| !s.is_empty()) {
                Some(lic) => format!("este proyecto {}", code(lic)),
                None => "las licencias que acepta este proyecto".into(),
            }
        ),
        "dep-age" => format!(
            "La dependencia {} se publicó hace {} días; el proyecto espera al menos {} días antes de adoptar una versión.",
            code(&format!("{}@{}", str_param(p, "name"), str_param(p, "version"))),
            num_display(p, "ageDays"),
            num_display(p, "minAgeDays")
        ),
        "dependency" => {
            let lic = p.get("license").and_then(Value::as_str).filter(|s| !s.is_empty());
            format!(
                "Dependencia nueva o modificada {}{}.",
                code(&format!("{}@{}", str_param(p, "name"), str_param(p, "version"))),
                match lic {
                    Some(l) => format!(" ({})", code(l)),
                    None => String::new(),
                }
            )
        }
        "security-report" => format!(
            "Si esto describe una vulnerabilidad de seguridad, por favor repórtela de forma privada como se explica en la [política de seguridad]({}) y retire los detalles de este issue.",
            ctx.security_url("es")
        ),
        "issue-empty" => "Por favor describa el problema o la idea en unas frases para poder entenderlo.".into(),
        "issue-incomplete" => {
            let fields: Vec<String> = str_list(p, "missing")
                .iter()
                .map(|m| issue_field("es", m, ctx.product))
                .collect();
            format!("Para reproducirlo, por favor agregue: {}.", fields.join(", "))
        }
        "issue-media" => "Una captura o una grabación corta nos ayudaría mucho.".into(),
        "merge-conflict" => {
            let base = code(str_param(p, "base"));
            format!("Esta rama tiene conflictos con {base}. Por favor haga rebase o merge de {base} y resuélvalos.")
        }
        "branch-behind" => {
            let base = code(str_param(p, "base"));
            format!(
                "Esta rama está {} commits detrás de {base}. Hacer rebase sobre {base} evitará sorpresas en la revisión.",
                num_display(p, "behindBy")
            )
        }
        "migration-collision" => format!(
            "La migración {} choca con o precede a {} en la rama base. Por favor haga rebase sobre main y regenérela como {}.",
            code(str_param(p, "prefix")),
            code(str_param(p, "latest")),
            code(str_param(p, "next"))
        ),
        "pr-overlap" => format!(
            "Esta rama trae un commit ({}) que ya está en la pull request abierta #{}. Por favor haga rebase para mantener cada pull request independiente.",
            code(str_param(p, "subject")),
            num_display(p, "number")
        ),
        "ci-failure" => {
            let checks = str_list(p, "checks");
            let total = p.get("total").and_then(Value::as_u64).unwrap_or(checks.len() as u64) as usize;
            let more = if total > checks.len() {
                format!(" y {} más", total - checks.len())
            } else {
                String::new()
            };
            let highlights = str_list(p, "highlights");
            let digest = if highlights.is_empty() {
                String::new()
            } else {
                format!(
                    " — {}",
                    highlights.iter().map(|h| code(h)).collect::<Vec<_>>().join("; ")
                )
            };
            format!(
                "Hay chequeos de CI fallando ({}{more}){digest}. Por favor revise los logs y suba la corrección.",
                list_code(&checks)
            )
        }
        "ast-grep-unchecked" => "Las reglas estructurales (ast-grep) no pudieron revisar esto: es muy grande, supera el límite de 40 archivos, no viene en el diff de GitHub o ast-grep falló. Un mantenedor debe revisarlo a mano.".into(),
        "pattern-line-too-long" => {
            let count = p.get("count").and_then(Value::as_u64).unwrap_or(0);
            let lines_text = if count == 1 {
                "1 línea".into()
            } else {
                format!("{count} líneas")
            };
            let rules = p
                .get("rules")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| r.get("id").and_then(Value::as_str).map(code))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "Estas reglas del proyecto no se ejecutaron en {lines_text} de más de {} caracteres: {rules}. Hace falta una revisión manual.",
                num_display(p, "maxLength")
            )
        }
        _ => return None,
    };
    Some(msg)
}

const ES_NEUTRAL: &[&str] = &[
    "ast-grep-unchecked",
    "pattern-line-too-long",
    "title",
    "dialect",
    "locale-parity",
    "glossary",
    "sensitive-paths",
    "incomplete-diff",
    "binary",
    "lifecycle-script",
    "authorship",
    "electron-hardening",
    "electron-open-external",
    "react-dangerous-html",
    "swift-nonisolated-unsafe",
    "swift-untracked-task",
    "workflow-pr-target-checkout",
    "workflow-unread",
    "dynamic-code",
    "process-spawn",
    "pipe-to-shell",
    "impersonation",
    "dep-license",
    "dep-age",
    "dependency",
    "issue-media",
    "branch-behind",
];

/// Returns Spanish finding IDs lacking a `tú` or neutral entry; must always be empty.
pub fn tu_coverage_gaps() -> Vec<&'static str> {
    let dummy_p = Map::new();
    let dummy_ctx = RenderContext {
        repo_url: "https://github.com/o/r".into(),
        product: None,
        license: None,
        security_link: None,
    };
    ALL_ES_FINDING_IDS
        .iter()
        .copied()
        .filter(|id| {
            !ES_NEUTRAL.contains(id) && render_message_es_tu(id, &dummy_p, &dummy_ctx).is_none()
        })
        .collect()
}

fn render_finding_lines(
    items: &[&Finding],
    language: &str,
    ctx: &RenderContext<'_>,
    formality: &str,
) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, (Vec<String>, bool)> = HashMap::new();

    for item in items {
        let text = if let Some(custom) = item.params.get("message") {
            if let Some(s) = custom.as_str() {
                s.to_owned()
            } else if let Some(obj) = custom.as_object() {
                obj.get(language)
                    .or_else(|| obj.get("en"))
                    .or_else(|| obj.values().next())
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            } else {
                String::new()
            }
        } else if language == "es" {
            if formality == "tu" {
                render_message_es_tu(&item.id, &item.params, ctx)
                    .or_else(|| render_message_es(&item.id, &item.params, ctx))
                    .unwrap_or_default()
            } else {
                render_message_es(&item.id, &item.params, ctx).unwrap_or_default()
            }
        } else {
            render_message_en(&item.id, &item.params, ctx).unwrap_or_default()
        };

        if !groups.contains_key(&text) {
            order.push(text.clone());
            groups.insert(text.clone(), (Vec::new(), false));
        }
        let (locs, is_new) = groups.get_mut(&text).unwrap();
        if item.is_new == Some(true) {
            *is_new = true;
        }
        if let Some(ref file) = item.file
            && !file.is_empty()
        {
            match item.line {
                Some(line) if line > 0 => locs.push(format!("{file}:{line}")),
                _ => locs.push(file.clone()),
            }
        }
    }

    let tag = if language == "es" { "nuevo" } else { "new" };
    order
        .into_iter()
        .map(|text| {
            let (locs, is_new) = groups.remove(&text).unwrap();
            let flag = if is_new { format!("**{tag}** · ") } else { String::new() };
            if locs.is_empty() {
                format!("- {flag}{text}")
            } else {
                let shown = list_code(&locs[..locs.len().min(5)]);
                let more = if locs.len() > 5 {
                    format!(" (+{})", locs.len() - 5)
                } else {
                    String::new()
                };
                format!("- {flag}{shown}{more}: {text}")
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRef {
    pub path: String,
    pub line: Option<usize>,
    pub url: Option<String>,
    #[serde(default)]
    pub is_outdated: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadProgress {
    #[serde(default)]
    pub sha: String,
    #[serde(default)]
    pub resolved_now: Vec<Value>,
    #[serde(default)]
    pub own_open: Vec<ThreadRef>,
    #[serde(default)]
    pub other_open: Vec<ThreadRef>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBudgetNotice {
    pub reason: String,
    #[serde(default)]
    pub spent_usd: f64,
    #[serde(default)]
    pub limit_usd: f64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WelcomeInfo {
    pub link: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WalkthroughRef {
    pub markdown: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderCommentInput {
    pub kind: String,
    pub repo: String,
    pub config: Value,
    pub author: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
    pub language: String,
    pub key: String,
    pub rules_version: String,
    #[serde(default)]
    pub approved: bool,
    pub approved_sha: Option<String>,
    pub tree: Option<String>,
    #[serde(default)]
    pub seen: Vec<String>,
    #[serde(default)]
    pub resolved: usize,
    pub thread_progress: Option<ThreadProgress>,
    pub welcome: Option<WelcomeInfo>,
    pub walkthrough: Option<WalkthroughRef>,
    #[serde(default)]
    pub stack: Vec<String>,
    pub ai_budget_notice: Option<AiBudgetNotice>,
}

/// Renders a complete GitHub comment for a PR or issue review in EN or ES (`usted` / `tu`).
pub fn render_comment(input: &RenderCommentInput) -> String {
    let lang = if input.language == "es" { "es" } else { "en" };
    let formality = if input.config.pointer("/language/formality").and_then(Value::as_str) == Some("tu") {
        "tu"
    } else {
        "usted"
    };
    let es = lang == "es";
    let tu = es && formality == "tu";
    let pr = input.kind == "pr";
    let repo_url = format!("https://github.com/{}", input.repo);

    let ctx = RenderContext {
        repo_url: repo_url.clone(),
        product: input.config.pointer("/issues/productName").and_then(Value::as_str),
        license: input.config.get("license").and_then(Value::as_str),
        security_link: input.config.pointer("/links/security"),
    };

    let thanks = if pr {
        if tu {
            format!("¡Gracias por tu contribución, @{}! Ejecuté los chequeos automáticos sobre esta pull request.", input.author)
        } else if es {
            format!("¡Gracias por su contribución, @{}! Ejecuté los chequeos automáticos sobre esta pull request.", input.author)
        } else {
            format!("Thanks for your contribution, @{}! I ran the automated checks on this pull request.", input.author)
        }
    } else if es {
        format!("¡Gracias por abrir este issue, @{}!", input.author)
    } else {
        format!("Thanks for opening this issue, @{}!", input.author)
    };

    let mut sections = vec![BudgetSection {
        key: "header".into(),
        text: format!(
            "{}\n{thanks}",
            marker_for(
                &input.key,
                input.approved_sha.as_deref(),
                input.tree.as_deref(),
                &input.seen
            )
        ),
        optional: false,
        keep_priority: 0,
    }];

    if let Some(ref welcome) = input.welcome {
        let resolved_link = link_for(welcome.link.as_ref(), lang).map(|l| {
            if l.starts_with("http://") || l.starts_with("https://") {
                l.to_owned()
            } else {
                repo_blob_url(&repo_url, l)
            }
        });
        let welcome_text = if tu {
            format!(
                "¡Te damos la bienvenida y gracias por tu primera contribución aquí!{}",
                match resolved_link {
                    Some(u) => format!(" La [guía de contribución]({u}) explica cómo trabajamos."),
                    None => String::new(),
                }
            )
        } else if es {
            format!(
                "¡Le damos la bienvenida y gracias por su primera contribución aquí!{}",
                match resolved_link {
                    Some(u) => format!(" La [guía de contribución]({u}) explica cómo trabajamos."),
                    None => String::new(),
                }
            )
        } else {
            format!(
                "Welcome, and thanks for your first contribution here!{}",
                match resolved_link {
                    Some(u) => format!(" The [contributing guide]({u}) explains how we work."),
                    None => String::new(),
                }
            )
        };
        sections.push(BudgetSection {
            key: "welcome".into(),
            text: welcome_text,
            optional: false,
            keep_priority: 0,
        });
    }

    if input.resolved > 0 {
        let r = input.resolved;
        let text = if es {
            format!(
                "{} de la revisión anterior {}.",
                if r == 1 { "Un punto".into() } else { format!("{r} puntos") },
                if r == 1 { "quedó resuelto" } else { "quedaron resueltos" }
            )
        } else {
            format!(
                "{} from the last review {} resolved.",
                if r == 1 { "One item".into() } else { format!("{r} items") },
                if r == 1 { "is" } else { "are" }
            )
        };
        sections.push(BudgetSection {
            key: "resolved".into(),
            text,
            optional: false,
            keep_priority: 0,
        });
    }

    if input.findings.is_empty() {
        let text = match (es, pr) {
            (true, true) => "Todo está en orden según los chequeos automáticos. Un mantenedor la revisará pronto.",
            (true, false) => "Tiene todo lo necesario. Un mantenedor lo revisará pronto.",
            (false, true) => "Everything looks good to the automated checks. A maintainer will review it soon.",
            (false, false) => "It has everything we need. A maintainer will look at it soon.",
        };
        sections.push(BudgetSection {
            key: "clean".into(),
            text: text.into(),
            optional: false,
            keep_priority: 0,
        });
    }

    if input.approved {
        sections.push(BudgetSection {
            key: "approved".into(),
            text: if es {
                "> Un mantenedor aprobó los puntos pendientes.".into()
            } else {
                "> A maintainer approved the open items.".into()
            },
            optional: false,
            keep_priority: 0,
        });
    }

    if let Some(ref notice) = input.ai_budget_notice {
        let notice_text = if notice.reason == "monthly-budget" {
            if es {
                format!(
                    "Revisión automática con IA omitida: se alcanzó el límite mensual de gasto ({} / {}). Un mantenedor puede ejecutar `/centinela review`.",
                    format_usd(notice.spent_usd),
                    format_usd(notice.limit_usd)
                )
            } else {
                format!(
                    "Automatic AI review skipped: monthly spending cap ({} / {}) reached. Maintainers can still run `/centinela review`.",
                    format_usd(notice.spent_usd),
                    format_usd(notice.limit_usd)
                )
            }
        } else if es {
            format!(
                "Revisión automática con IA en pausa: no se pudo verificar el gasto mensual frente al límite de {}. Un mantenedor puede ejecutar `/centinela review`.",
                format_usd(notice.limit_usd)
            )
        } else {
            format!(
                "Automatic AI review paused: monthly spend could not be verified against the {} cap. Maintainers can still run `/centinela review`.",
                format_usd(notice.limit_usd)
            )
        };
        sections.push(BudgetSection {
            key: "ai-budget".into(),
            text: format!("> {notice_text}"),
            optional: false,
            keep_priority: 0,
        });
    }

    for severity in ["blocking", "maintainer", "suggestion"] {
        let items: Vec<&Finding> = input
            .findings
            .iter()
            .filter(|f| f.severity == severity)
            .collect();
        if items.is_empty() {
            continue;
        }
        let heading = match (es, severity) {
            (true, "blocking") => "Para avanzar",
            (true, "maintainer") => "Requiere revisión de un mantenedor",
            (true, _) => "Sugerencias",
            (false, "blocking") => "To move forward",
            (false, "maintainer") => "Needs a maintainer review",
            (false, _) => "Suggestions",
        };
        let mut block = vec![format!("**{heading}**"), String::new()];
        block.extend(render_finding_lines(&items, lang, &ctx, formality));
        sections.push(BudgetSection {
            key: severity.into(),
            optional: severity == "suggestion",
            keep_priority: 2,
            text: block.join("\n"),
        });
    }

    if pr
        && let Some(ref tp) = input.thread_progress
        && (!tp.resolved_now.is_empty() || !tp.own_open.is_empty() || !tp.other_open.is_empty())
    {
        let mut t_lines = Vec::new();
        if !tp.resolved_now.is_empty() {
            let n = tp.resolved_now.len();
            let msg = if es {
                format!(
                    "{n} {} en `{}`.",
                    if n == 1 {
                        "hilo de Centinela verificado y resuelto"
                    } else {
                        "hilos de Centinela verificados y resueltos"
                    },
                    tp.sha
                )
            } else {
                format!(
                    "{n} Centinela {} verified as addressed and resolved in `{}`.",
                    if n == 1 { "thread" } else { "threads" },
                    tp.sha
                )
            };
            t_lines.push(format!("- {msg}"));
        }
        if !tp.own_open.is_empty() {
            let n = tp.own_open.len();
            let refs: Vec<String> = tp
                .own_open
                .iter()
                .take(5)
                .map(|t| {
                    let label = match t.line {
                        Some(l) if l > 0 => format!("{}:{l}", t.path),
                        _ => t.path.clone(),
                    };
                    let label = inline_code(&label, usize::MAX);
                    match t.url.as_deref().filter(|u| !u.is_empty()) {
                        Some(u) => format!("[{label}]({u})"),
                        None => label,
                    }
                })
                .collect();
            let extra = if n > 5 {
                format!(" (+{})", n - 5)
            } else {
                String::new()
            };
            let prefix = if es {
                format!(
                    "{n} {}",
                    if n == 1 {
                        "hilo de Centinela sigue abierto"
                    } else {
                        "hilos de Centinela siguen abiertos"
                    }
                )
            } else {
                format!(
                    "{n} Centinela {} still open",
                    if n == 1 { "thread" } else { "threads" }
                )
            };
            t_lines.push(format!("- {prefix}: {}{extra}", refs.join(", ")));
        }
        if !tp.other_open.is_empty() {
            let n = tp.other_open.len();
            let outdated = tp.other_open.iter().filter(|t| t.is_outdated).count();
            let msg = if es {
                format!(
                    "{n} {} de otros revisores{}.",
                    if n == 1 { "hilo abierto" } else { "hilos abiertos" },
                    if outdated > 0 {
                        format!(" ({outdated} desactualizados)")
                    } else {
                        String::new()
                    }
                )
            } else {
                format!(
                    "{n} open {} from other reviewers{}.",
                    if n == 1 { "thread" } else { "threads" },
                    if outdated > 0 {
                        format!(" ({outdated} outdated)")
                    } else {
                        String::new()
                    }
                )
            };
            t_lines.push(format!("- {msg}"));
        }
        let heading = if es { "Hilos de revisión" } else { "Review threads" };
        let mut block = vec![format!("**{heading}**"), String::new()];
        block.extend(t_lines);
        sections.push(BudgetSection {
            key: "threads".into(),
            optional: true,
            keep_priority: 3,
            text: block.join("\n"),
        });
    }

    if pr
        && let Some(ref wt) = input.walkthrough
        && let Some(ref md) = wt.markdown
        && !md.is_empty()
    {
        sections.push(BudgetSection {
            key: "walkthrough".into(),
            optional: true,
            keep_priority: 1,
            text: md.clone(),
        });
    }

    let rules_label = if es { "reglas" } else { "rules" };
    let short_ver: String = input.rules_version.chars().take(8).collect();
    let rules_text = match link_for(input.config.pointer("/links/rules"), lang) {
        Some(file) => format!("[{rules_label} {short_ver}]({})", repo_blob_url(&repo_url, file)),
        None => format!("{rules_label} {short_ver}"),
    };
    let detected = if input.stack.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = input.stack.iter().map(|s| pack_name(s)).collect();
        format!(" · stack: {}", names.join(", "))
    };
    let footer_body = match (es, tu, pr) {
        (true, true, true) => "Al subir un commit nuevo o editar la descripción, los chequeos se ejecutan de nuevo. Si algo aquí parece incorrecto, responde abajo y un mantenedor lo revisará.",
        (true, true, false) => "Al editar el issue, los chequeos se ejecutan de nuevo. Si algo aquí parece incorrecto, responde abajo y un mantenedor lo revisará.",
        (true, false, true) => "Al subir un commit nuevo o editar la descripción, los chequeos se ejecutan de nuevo. Si algo aquí parece incorrecto, responda abajo y un mantenedor lo revisará.",
        (true, false, false) => "Al editar el issue, los chequeos se ejecutan de nuevo. Si algo aquí parece incorrecto, responda abajo y un mantenedor lo revisará.",
        (false, _, true) => "Pushing a new commit or editing the description runs the checks again. If something here looks wrong, reply below and a maintainer will take a look.",
        (false, _, false) => "Editing the issue runs the checks again. If something here looks wrong, reply below and a maintainer will take a look.",
    };
    sections.push(BudgetSection {
        key: "footer".into(),
        optional: false,
        keep_priority: 0,
        text: format!("<sub>[Centinela]({HOME}) · {rules_text}{detected} · {footer_body}</sub>"),
    });

    enforce_comment_budget(&sections, MAX_COMMENT_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tu_formality_has_zero_coverage_gaps() {
        assert!(tu_coverage_gaps().is_empty());
    }

    #[test]
    fn format_usd_preserves_subcent_precision() {
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(0.0025), "$0.0025");
        assert_eq!(format_usd(0.02), "$0.02");
        assert_eq!(format_usd(12.345), "$12.35");
    }
}
