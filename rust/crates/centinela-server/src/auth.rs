//! Constant-time webhook signature and bearer token verification.

use axum::http::uri::Authority;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::IpAddr;

type HmacSha256 = Hmac<Sha256>;

/// Computes the GitHub `X-Hub-Signature-256` header value (`sha256=<hex>`).
pub fn sign_github_payload(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(body);
    let tag = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(tag))
}

/// Verifies `X-Hub-Signature-256` in constant time. Fails closed on any malformed header.
pub fn verify_github_signature(secret: &str, signature_header: Option<&str>, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(header) = signature_header.map(str::trim) else {
        return false;
    };
    let Some(hex_sig) = header.strip_prefix("sha256=") else {
        return false;
    };
    if hex_sig.len() != 64 {
        return false;
    }
    let Ok(provided) = hex::decode(hex_sig) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

/// The non-empty token of an `Authorization: Bearer <token>` header.
pub fn bearer_token(auth_header: Option<&str>) -> Option<&str> {
    let (scheme, rest) = auth_header?.trim().split_once(char::is_whitespace)?;
    let token = rest.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Verifies an `Authorization: Bearer <token>` header in constant time without leaking token length.
pub fn verify_bearer_token(expected: &str, auth_header: Option<&str>) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(provided) = bearer_token(auth_header) else {
        return false;
    };

    // Compare fixed-size HMAC digests so secret length is never leaked by timing.
    let mut expected_mac =
        HmacSha256::new_from_slice(b"centinela-bearer-auth").expect("fixed key valid");
    expected_mac.update(expected.as_bytes());
    let expected_tag = expected_mac.finalize().into_bytes();

    let mut provided_mac =
        HmacSha256::new_from_slice(b"centinela-bearer-auth").expect("fixed key valid");
    provided_mac.update(provided.as_bytes());
    provided_mac.verify_slice(&expected_tag).is_ok()
}

/// Whether a `Host` header names this machine: `localhost` or a loopback address, on any port.
pub fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(authority) = host.and_then(|h| h.trim().parse::<Authority>().ok()) else {
        return false;
    };
    let name = authority.host().trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_of_this_machine_are_loopback_hosts() {
        for host in ["localhost", "LOCALHOST:8787", "127.0.0.1:8787", "127.9.9.9", "[::1]:8787"] {
            assert!(is_loopback_host(Some(host)), "{host}");
        }
        for host in ["evil.test:8787", "127.0.0.1.evil.test", "localhost.evil.test", "10.0.0.5", ""] {
            assert!(!is_loopback_host(Some(host)), "{host}");
        }
        assert!(!is_loopback_host(None));
    }
}
