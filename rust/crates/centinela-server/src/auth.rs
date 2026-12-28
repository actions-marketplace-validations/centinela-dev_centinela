//! Constant-time webhook signature and bearer token verification.

use hmac::{Hmac, Mac};
use sha2::Sha256;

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

/// Verifies an `Authorization: Bearer <token>` header in constant time without leaking token length.
pub fn verify_bearer_token(expected: &str, auth_header: Option<&str>) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(header) = auth_header.map(str::trim) else {
        return false;
    };
    let Some((scheme, rest)) = header.split_once(char::is_whitespace) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let provided = rest.trim();
    if provided.is_empty() {
        return false;
    }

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
