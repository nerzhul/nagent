//! HMAC-SHA256 verification for inbound webhooks (plan 1796658886857
//! Axis 3 §3.4 item 1).
//!
//! Hand-rolled on the already-direct `sha2` dependency (RFC 2104:
//! `H((K ^ opad) || H((K ^ ipad) || msg))`, 64-byte block) so no new
//! crate enters the tree; comparison is constant-time. The secret is
//! only ever used as HMAC input — never formatted into an error, log
//! or audit row (AGENTS.md §6).

use sha2::{Digest, Sha256};

const BLOCK: usize = 64;

/// RFC 2104 HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let h = Sha256::digest(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner);
    let out = outer.finalize();
    let mut r = [0u8; 32];
    r.copy_from_slice(&out);
    r
}

/// Hex-encoded HMAC-SHA256 (the shape GitHub sends in
/// `X-Hub-Signature-256`).
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    hex::encode(hmac_sha256(key, msg))
}

/// Constant-time byte comparison (same shape as
/// `http::llm_guards::constant_time_eq`).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        acc |= x ^ y;
    }
    acc == 0
}

/// Verify a GitHub `X-Hub-Signature-256` header (`sha256=<64 hex>`)
/// against the raw request body. Any malformed header is a rejection.
pub fn verify_github_signature(secret: &str, body: &[u8], header: &str) -> bool {
    let Some(hex_part) = header.strip_prefix("sha256=") else {
        return false;
    };
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let expected = hmac_sha256(secret.as_bytes(), body);
    let provided = match hex::decode(hex_part) {
        Ok(b) => b,
        Err(_) => return false,
    };
    constant_time_eq(&expected, &provided)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4231_test_case_1() {
        let key = [0x0bu8; 20];
        let got = hmac_sha256_hex(&key, b"Hi There");
        assert_eq!(
            got,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn rfc4231_test_case_2() {
        let got = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            got,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn rfc4231_test_case_3() {
        let key = [0xaau8; 20];
        let data = [0xddu8; 50];
        let got = hmac_sha256_hex(&key, &data);
        assert_eq!(
            got,
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
    }

    #[test]
    fn rfc4231_test_case_6_long_key_hashing() {
        // Key longer than the 64-byte block must be hashed first.
        let key = [0xaau8; 131];
        let got = hmac_sha256_hex(
            &key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            got,
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn verify_accepts_valid_signature_header() {
        let secret = "it's a secret";
        let body = br#"{"zen":"Keep it logically awesome."}"#;
        let sig = format!("sha256={}", hmac_sha256_hex(secret.as_bytes(), body));
        assert!(verify_github_signature(secret, body, &sig));
    }

    #[test]
    fn verify_rejects_wrong_secret_body_and_malformed_headers() {
        let secret = "it's a secret";
        let body = br#"{"zen":"x"}"#;
        let sig = format!("sha256={}", hmac_sha256_hex(secret.as_bytes(), body));
        assert!(!verify_github_signature("other-secret", body, &sig));
        assert!(!verify_github_signature(secret, b"tampered", &sig));
        assert!(!verify_github_signature(
            secret,
            body,
            &sig[..sig.len() - 1]
        ));
        assert!(!verify_github_signature(secret, body, "sha1=abcd"));
        assert!(!verify_github_signature(secret, body, "sha256=zz"));
        assert!(!verify_github_signature(secret, body, ""));
    }
}
