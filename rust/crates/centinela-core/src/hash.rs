use crate::CoreError;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// Computes the lowercase hex SHA-256 digest of UTF-8 input.
pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Normalizes CRLF line endings to LF so source hashes stay identical across OSes.
pub fn normalize_lf(input: &str) -> String {
    if input.contains('\r') {
        input.replace("\r\n", "\n")
    } else {
        input.to_owned()
    }
}

/// Deterministic cross-platform rules version: hashes LF-normalized rule sources and
/// key-order-preserving config JSON joined by NUL bytes (never the compiled binary).
pub fn rules_version(sources: &[&str], config: &Value) -> Result<String, CoreError> {
    let serialized_config = serde_json::to_string(config)?;
    let mut payload = String::new();
    for source in sources {
        payload.push_str(&normalize_lf(source));
        payload.push('\0');
    }
    payload.push_str(&serialized_config);
    Ok(sha256_hex(&payload))
}

/// Sorts labels in UTF-16 code-unit order to match JavaScript `Array.prototype.sort()`.
fn cmp_utf16(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Computes the 32-character review cache key matching `src/lib/core.mjs:reviewKey`.
pub fn review_key(
    rules_version: &str,
    kind: &str,
    head_sha: &str,
    title: Option<&str>,
    body: Option<&str>,
    labels: &[String],
) -> Result<String, CoreError> {
    let mut sorted_labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    sorted_labels.sort_by(|a, b| cmp_utf16(a, b));
    let tuple = serde_json::json!([
        rules_version,
        kind,
        head_sha,
        title.unwrap_or(""),
        body.unwrap_or(""),
        sorted_labels,
    ]);
    let digest = sha256_hex(&serde_json::to_string(&tuple)?);
    Ok(digest[..32].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex("centinela"),
            "07e69766576d3e476238803007838897cd27c34f33a5293d0374b9a1c9bfa57a"
        );
    }

    #[test]
    fn rules_version_preserves_json_key_order_and_normalizes_crlf() {
        let cfg_ab: Value = serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap();
        let cfg_ba: Value = serde_json::from_str(r#"{"b":2,"a":1}"#).unwrap();
        let v_lf = rules_version(&["line1\nline2\n"], &cfg_ab).unwrap();
        let v_crlf = rules_version(&["line1\r\nline2\r\n"], &cfg_ab).unwrap();
        let v_reordered = rules_version(&["line1\nline2\n"], &cfg_ba).unwrap();
        assert_eq!(v_lf, v_crlf);
        assert_ne!(v_lf, v_reordered);
    }

    #[test]
    fn review_key_is_32_hex_chars_and_sorts_labels() {
        let a = review_key(
            "abc",
            "pr",
            "deadbeef",
            Some("feat: add"),
            None,
            &["z".into(), "a".into()],
        )
        .unwrap();
        let b = review_key(
            "abc",
            "pr",
            "deadbeef",
            Some("feat: add"),
            Some(""),
            &["a".into(), "z".into()],
        )
        .unwrap();
        assert_eq!(a.len(), 32);
        assert_eq!(a, b);
    }
}
