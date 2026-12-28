//! Startup settings that decide who can reach the API and whether events survive a restart.

use std::net::SocketAddr;

pub const DEFAULT_DB_PATH: &str = "centinela-server.db";

/// Reads `CENTINELA_API_TOKEN`. Only a loopback address may serve the API without one.
pub fn resolve_api_token(raw: Option<&str>, addr: SocketAddr) -> Result<Option<String>, String> {
    match raw.map(str::trim) {
        Some("") => Err("CENTINELA_API_TOKEN is set but blank".to_owned()),
        Some(token) => Ok(Some(token.to_owned())),
        None if addr.ip().to_canonical().is_loopback() => Ok(None),
        None => Err(format!(
            "CENTINELA_API_TOKEN is required to listen on {addr}, which is not a loopback address"
        )),
    }
}

/// Reads `CENTINELA_DB_PATH`. `None` means in-memory storage, used only for an explicit `:memory:`.
pub fn resolve_db_path(raw: Option<&str>) -> Option<String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(":memory:") => None,
        path => Some(path.unwrap_or(DEFAULT_DB_PATH).to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_serves_without_a_token_and_a_blank_one_never_does() {
        for local in ["127.0.0.1:8787", "[::1]:8787", "[::ffff:127.0.0.1]:8787"] {
            assert_eq!(resolve_api_token(None, local.parse().unwrap()), Ok(None));
        }
        for open in ["0.0.0.0:8787", "[::]:8787", "10.0.0.5:8787"] {
            assert!(resolve_api_token(None, open.parse().unwrap()).is_err());
            assert_eq!(
                resolve_api_token(Some(" secret "), open.parse().unwrap()),
                Ok(Some("secret".to_owned()))
            );
        }
        assert!(resolve_api_token(Some("   "), "127.0.0.1:8787".parse().unwrap()).is_err());
    }

    #[test]
    fn events_go_to_a_file_unless_memory_is_asked_for() {
        assert_eq!(resolve_db_path(None).as_deref(), Some(DEFAULT_DB_PATH));
        assert_eq!(resolve_db_path(Some(" ")).as_deref(), Some(DEFAULT_DB_PATH));
        assert_eq!(resolve_db_path(Some("/data/c.db")).as_deref(), Some("/data/c.db"));
        assert_eq!(resolve_db_path(Some(":memory:")), None);
    }
}
