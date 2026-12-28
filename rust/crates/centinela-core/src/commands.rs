//! Slash-command parsing, permission checks, and EN/ES help copy matching `src/lib/commands.mjs`.

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const MAINTAINER_ASSOCIATIONS: &[&str] = &["OWNER", "MEMBER", "COLLABORATOR"];
pub const WRITE_PERMISSIONS: &[&str] = &["admin", "maintain", "write"];

pub const COMMANDS: &[&str] = &[
    "recheck",
    "review",
    "pause",
    "resume",
    "resolve",
    "triage",
    "learn",
    "draft-pr",
    "fix-nits",
    "help",
];

pub const MAINTAINER_ONLY: &[&str] = &[
    "review",
    "pause",
    "resume",
    "resolve",
    "triage",
    "learn",
    "draft-pr",
    "fix-nits",
];

fn command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^/centinela(?:[ \t]+([a-z][a-z-]*)(?:[ \t]+(?:--(?:again|full|all)|[0-9a-f]{40}))*)?[ \t]*(?:\r?\n|$)")
            .expect("command regex")
    })
}

fn flag_re(flag: &str) -> Regex {
    Regex::new(&format!(r"(?i)^\s*/centinela[ \t]+\S+(?:[ \t]+--\S+)*[ \t]+--{flag}\b"))
        .expect("flag regex")
}

/// Parses the `/centinela <name>` command on the first line of a comment, or `None`.
pub fn parse_command(body: &str) -> Option<String> {
    let head: String = body.chars().take(200).collect();
    let trimmed = head.trim_start();
    let caps = command_re().captures(trimmed)?;
    let name = caps.get(1).map_or("help", |m| m.as_str());
    Some(name.to_ascii_lowercase())
}

pub fn known_command(name: &str) -> bool {
    COMMANDS.contains(&name)
}

pub fn is_maintainer(login: Option<&str>, association: Option<&str>, config: &Value) -> bool {
    if association.is_some_and(|a| MAINTAINER_ASSOCIATIONS.contains(&a)) {
        return true;
    }
    let lower = login.unwrap_or("").to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    config
        .get("maintainers")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|m| m.to_ascii_lowercase() == lower)
        })
}

pub fn can_run(
    name: &str,
    login: Option<&str>,
    association: Option<&str>,
    item_author: Option<&str>,
    config: &Value,
) -> bool {
    if MAINTAINER_ONLY.contains(&name) {
        return is_maintainer(login, association, config);
    }
    (login.is_some() && login == item_author) || is_maintainer(login, association, config)
}

pub fn wants_again(body: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| flag_re("again")).is_match(body)
}

pub fn wants_full(body: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| flag_re("full")).is_match(body)
}

pub fn wants_all(body: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| flag_re("all")).is_match(body)
}

const HELP_EN: &[&str] = &[
    "Commands Centinela understands, from the author or a maintainer:",
    "",
    "- `/centinela recheck` runs the checks again.",
    "- `/centinela review` asks AI for a deep agentic review (maintainers only; pass `--full` or `--again`).",
    "- `/centinela pause` pauses automatic Centinela reviews on this pull request (maintainers only).",
    "- `/centinela resume` resumes automatic reviews and re-checks this pull request (maintainers only).",
    "- `/centinela resolve` resolves outdated or addressed Centinela review threads (maintainers only; pass `--all` for all open Centinela threads).",
    "- `/centinela triage` runs AI issue triage for duplicates, already-fixed checks and direction (maintainers only).",
    "- `/centinela learn` harvests recent maintainer reviews and post-merge regressions to propose learned rules (maintainers only).",
    "- `/centinela draft-pr` opens a Draft PR from an issue via Tier 2 execution (maintainers only).",
    "- `/centinela fix-nits <sha>` applies mechanical review fixes at the head commit you reviewed via Tier 2 (maintainers only).",
    "- `/centinela help` shows this list.",
];

const HELP_ES: &[&str] = &[
    "Comandos que Centinela entiende, del autor o de un mantenedor:",
    "",
    "- `/centinela recheck` ejecuta los chequeos de nuevo.",
    "- `/centinela review` pide una revisión agéntica profunda con IA (solo mantenedores; agregue `--full` o `--again`).",
    "- `/centinela pause` pausa las revisiones automáticas de Centinela en esta pull request (solo mantenedores).",
    "- `/centinela resume` reanuda las revisiones automáticas y vuelve a revisar esta pull request (solo mantenedores).",
    "- `/centinela resolve` resuelve los hilos de Centinela desactualizados o atendidos (solo mantenedores; agregue `--all` para resolver todos los hilos abiertos de Centinela).",
    "- `/centinela triage` ejecuta triage con IA en el issue: duplicados, ya resuelto en main y guía (solo mantenedores).",
    "- `/centinela learn` cosecha revisiones recientes y regresiones post-merge para proponer reglas aprendidas (solo mantenedores).",
    "- `/centinela draft-pr` abre un Draft PR desde un issue con Tier 2 (solo mantenedores).",
    "- `/centinela fix-nits <sha>` aplica correcciones mecánicas en el commit head que revisó con Tier 2 (solo mantenedores).",
    "- `/centinela help` muestra esta lista.",
];

pub fn help_text(language: &str, formality: &str) -> String {
    if language == "es" {
        if formality == "tu" {
            return HELP_ES
                .iter()
                .map(|line| {
                    line.replace("agregue `--", "agrega `--")
                        .replace("que revisó con", "que revisaste con")
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        return HELP_ES.join("\n");
    }
    HELP_EN.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_commands_flags_and_permissions() {
        assert_eq!(parse_command("/centinela recheck\nmore"), Some("recheck".to_owned()));
        assert_eq!(parse_command("  /centinela review --full --again"), Some("review".to_owned()));
        assert_eq!(parse_command("/centinela"), Some("help".to_owned()));
        assert_eq!(parse_command("hello /centinela review"), None);
        assert!(wants_again("/centinela review --full --again"));
        assert!(wants_full("/centinela review --full"));
        assert!(wants_all("/centinela resolve --all"));

        let cfg = json!({ "maintainers": ["alice"] });
        assert!(can_run("recheck", Some("bob"), Some("NONE"), Some("bob"), &cfg));
        assert!(!can_run("review", Some("bob"), Some("NONE"), Some("bob"), &cfg));
        assert!(can_run("review", Some("alice"), Some("NONE"), Some("bob"), &cfg));
        assert!(help_text("es", "tu").contains("agrega `--full`"));
    }
}
