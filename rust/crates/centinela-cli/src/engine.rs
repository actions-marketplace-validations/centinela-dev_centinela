use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineMode {
    Rust,
    Node,
}

/// Parses the `CENTINELA_ENGINE` kill-switch (`rust` default, `node` forces legacy Node CLI).
/// Fails closed on any unknown value so misconfiguration never silently picks an engine.
pub fn resolve_engine_mode(raw: Option<&str>) -> Result<EngineMode, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(EngineMode::Rust),
        Some(v) if v.eq_ignore_ascii_case("rust") => Ok(EngineMode::Rust),
        Some(v) if v.eq_ignore_ascii_case("node") => Ok(EngineMode::Node),
        Some(other) => Err(format!(
            "centinela: invalid CENTINELA_ENGINE={other:?} (expected \"rust\" or \"node\")"
        )),
    }
}

/// Locates `src/cli.mjs` via `CENTINELA_NODE_CLI` or walking up from the executable's directory.
/// Never searches the cwd: the repository under review must not supply code that runs with the user's keys.
pub fn locate_node_cli() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("CENTINELA_NODE_CLI") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            return candidate.is_file().then_some(candidate);
        }
    }
    let exe = env::current_exe().ok()?;
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("src").join("cli.mjs"))
        .find(|candidate| candidate.is_file())
}

/// Delegates CLI arguments to the legacy Node entrypoint before any side effects.
/// `action` is not a `cli.mjs` command: Node runs it from the sibling `centinela.mjs`.
/// Variables named in `hidden_env` are not passed on.
pub fn delegate_to_node(args: &[String], hidden_env: &[&str]) -> ExitCode {
    let Some(cli) = locate_node_cli() else {
        eprintln!(
            "centinela: unable to locate legacy Node CLI (src/cli.mjs); set CENTINELA_NODE_CLI"
        );
        return ExitCode::from(1);
    };
    let (script, args) = match args.split_first() {
        Some((cmd, rest)) if cmd == "action" => (cli.with_file_name("centinela.mjs"), rest),
        _ => (cli, args),
    };

    let node_bin = env::var("CENTINELA_NODE_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "node".to_owned());

    let mut command = Command::new(&node_bin);
    command.arg(&script).args(args);
    for name in hidden_env {
        command.env_remove(name);
    }
    match command.status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::from(1),
        },
        Err(err) => {
            eprintln!("centinela: failed to execute {node_bin}: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_mode_defaults_to_rust_and_rejects_unknown_values() {
        assert_eq!(resolve_engine_mode(None), Ok(EngineMode::Rust));
        assert_eq!(resolve_engine_mode(Some("")), Ok(EngineMode::Rust));
        assert_eq!(resolve_engine_mode(Some("rust")), Ok(EngineMode::Rust));
        assert_eq!(resolve_engine_mode(Some("NODE")), Ok(EngineMode::Node));
        assert!(resolve_engine_mode(Some("python")).is_err());
    }
}
