//! Startup settings that decide who can reach the API and whether events survive a restart.

use crate::oidc::OidcSettings;
use centinela_github::cloud::cloud_target;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const DEFAULT_DB_PATH: &str = "centinela-server.db";

/// Reads `CENTINELA_API_TOKEN`. Without one the server needs a loopback address, or OIDC, which
/// authenticates event ingestion and closes the other `/v1` routes.
pub fn resolve_api_token(
    raw: Option<&str>,
    addr: SocketAddr,
    oidc: bool,
) -> Result<Option<String>, String> {
    match raw.map(str::trim) {
        Some("") => Err("CENTINELA_API_TOKEN is set but blank".to_owned()),
        Some(token) => Ok(Some(token.to_owned())),
        None if oidc || addr.ip().to_canonical().is_loopback() => Ok(None),
        None => Err(format!(
            "CENTINELA_API_TOKEN is required to listen on {addr}, which is not a loopback address"
        )),
    }
}

/// Reads `CENTINELA_OIDC_OWNER_IDS` and `CENTINELA_PUBLIC_URL`; OIDC is off only when both are unset.
/// The URL is the one reporters get as `CENTINELA_CLOUD_URL`, so both sides derive the same audience.
pub fn resolve_oidc(
    owner_ids: Option<&str>,
    public_url: Option<&str>,
) -> Result<Option<OidcSettings>, String> {
    let (owner_ids, public_url) = match (owner_ids, public_url) {
        (None, None) => return Ok(None),
        (Some(ids), Some(url)) => (ids, url),
        _ => {
            return Err(
                "CENTINELA_OIDC_OWNER_IDS and CENTINELA_PUBLIC_URL must be set together".to_owned(),
            );
        }
    };
    let owner_ids = owner_ids
        .split(',')
        .map(|id| id.trim().parse::<i64>().ok().filter(|id| *id > 0))
        .collect::<Option<_>>()
        .ok_or("CENTINELA_OIDC_OWNER_IDS must be a comma-separated list of numeric GitHub owner ids")?;
    let audience = cloud_target(public_url.trim())
        .map_err(|_| "CENTINELA_PUBLIC_URL must be an https URL without credentials")?
        .audience;
    Ok(Some(OidcSettings { audience, owner_ids }))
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
            assert_eq!(resolve_api_token(None, local.parse().unwrap(), false), Ok(None));
        }
        for open in ["0.0.0.0:8787", "[::]:8787", "10.0.0.5:8787"] {
            assert!(resolve_api_token(None, open.parse().unwrap(), false).is_err());
            assert_eq!(
                resolve_api_token(Some(" secret "), open.parse().unwrap(), false),
                Ok(Some("secret".to_owned()))
            );
        }
        assert!(resolve_api_token(Some("   "), "127.0.0.1:8787".parse().unwrap(), false).is_err());
    }

    #[test]
    fn oidc_replaces_the_token_off_loopback_but_a_blank_token_is_still_refused() {
        let open: SocketAddr = "0.0.0.0:8787".parse().unwrap();
        assert_eq!(resolve_api_token(None, open, true), Ok(None));
        assert!(resolve_api_token(Some(" "), open, true).is_err());
    }

    #[test]
    fn oidc_needs_numeric_owners_and_the_url_reporters_use() {
        assert_eq!(resolve_oidc(None, None), Ok(None));

        let settings = resolve_oidc(Some("42, 7"), Some(" https://Centinela.test:443/base/ "));
        let settings = settings.unwrap().unwrap();
        assert_eq!(settings.audience, "https://centinela.test");
        assert_eq!(settings.owner_ids, [42, 7].into());

        let url = Some("https://centinela.test");
        for owners in ["", " ", ",", "42,", "octo-org", "*", "0", "-1"] {
            assert!(resolve_oidc(Some(owners), url).is_err(), "{owners:?}");
        }
        for bad in ["", "centinela.test", "http://centinela.test", "https://u:p@centinela.test"] {
            assert!(resolve_oidc(Some("42"), Some(bad)).is_err(), "{bad:?}");
        }
        assert!(resolve_oidc(Some("42"), None).is_err());
        assert!(resolve_oidc(None, url).is_err());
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
