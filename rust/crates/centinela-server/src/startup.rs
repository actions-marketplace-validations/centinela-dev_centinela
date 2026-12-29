//! Startup settings that decide who can reach the API and whether events survive a restart.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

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
pub fn resolve_db_path(raw: Option<OsString>) -> Option<PathBuf> {
    let raw = raw.unwrap_or_default();
    match raw.to_str().map(str::trim) {
        Some("") => Some(DEFAULT_DB_PATH.into()),
        Some(":memory:") => None,
        Some(path) => Some(path.into()),
        // A path does not have to be UTF-8.
        None => Some(raw.into()),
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
        let resolve = |raw: &str| resolve_db_path(Some(raw.into()));
        assert_eq!(resolve_db_path(None), Some(DEFAULT_DB_PATH.into()));
        assert_eq!(resolve(" "), Some(DEFAULT_DB_PATH.into()));
        assert_eq!(resolve("/data/c.db"), Some("/data/c.db".into()));
        assert_eq!(resolve(":memory:"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_kept() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(b"/data/\xff.db".to_vec());
        assert_eq!(resolve_db_path(Some(raw.clone())), Some(raw.into()));
    }
}
