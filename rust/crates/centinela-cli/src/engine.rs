use std::env;
use std::path::{Path, PathBuf};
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

/// Locates `src/cli.mjs` via `CENTINELA_NODE_CLI` or walking up from cwd / executable directory.
pub fn locate_node_cli() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("CENTINELA_NODE_CLI") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            return candidate.is_file().then_some(candidate);
        }
    }

    let search_roots = [
        env::current_dir().ok(),
        env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf)),
    ];

    for root in search_roots.into_iter().flatten() {
        for ancestor in root.ancestors() {
            let candidate = ancestor.join("src").join("cli.mjs");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Delegates CLI arguments verbatim to the legacy Node entrypoint before any side effects.
pub fn delegate_to_node(args: &[String]) -> ExitCode {
    let Some(script) = locate_node_cli() else {
        eprintln!(
            "centinela: unable to locate legacy Node CLI (src/cli.mjs); set CENTINELA_NODE_CLI"
        );
        return ExitCode::from(1);
    };

    let node_bin = env::var("CENTINELA_NODE_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "node".to_owned());

    match Command::new(&node_bin).arg(&script).args(args).status() {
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
