//! HS256 (HMAC-SHA256) JSON Web Token facade over the `jsonwebtoken`
//! crate.
//!
//! Shared by `nagent-server` (mints voice tokens in
//! `GET /api/voice/token`) and `nagent-voice-service` (verifies them
//! on `/ws` and `/v1/audio/*`). The typed facade lives here so both binaries share
//! one `Claims` shape and one verification policy instead of two
//! drifting copies; the actual crypto (HMAC, constant-time compare,
//! alg-confusion protection) is delegated to `jsonwebtoken` 9, whose
//! `ring` backend is already in the workspace dependency graph.
//!
//! Only HS256 is accepted on decode — `alg: none` and every
//! asymmetric algorithm are rejected by `jsonwebtoken` because the
//! validation's algorithm list contains HS256 only.

use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};

/// Registered JWT claims this codec reads and writes. Unknown extra
/// claims are ignored on decode (forward compatibility) and never
/// emitted on encode.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JwtClaims {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<u64>,
}

/// Verification policy for [`decode_hs256`].
#[derive(Debug, Clone)]
pub struct JwtValidation<'a> {
    /// Required `aud` value. `None` skips the audience check.
    pub audience: Option<&'a str>,
    /// Required `iss` value. `None` skips the issuer check.
    pub issuer: Option<&'a str>,
    /// Clock-skew tolerance in seconds applied to `exp` / `nbf` (and
    /// to the manual `iat` future check).
    pub leeway_seconds: u64,
    /// When `true` (the default) a missing `exp` claim is rejected.
    pub require_exp: bool,
}

impl Default for JwtValidation<'_> {
    fn default() -> Self {
        Self {
            audience: None,
            issuer: None,
            leeway_seconds: 0,
            require_exp: true,
        }
    }
}

/// Errors produced by [`encode_hs256`] / [`decode_hs256`]. Mapped
/// from `jsonwebtoken::errors::ErrorKind` so callers do not depend
/// on that crate's error type.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JwtError {
    #[error("token is malformed")]
    Malformed,
    #[error("unsupported alg; only HS256 is accepted: {0}")]
    UnsupportedAlg(String),
    #[error("signature verification failed")]
    BadSignature,
    #[error("missing required claim (exp)")]
    MissingExp,
    #[error("token expired")]
    Expired,
    #[error("token not yet valid / iat in the future beyond the leeway window")]
    NotYetValid,
    #[error("audience mismatch")]
    AudienceMismatch,
    #[error("issuer mismatch")]
    IssuerMismatch,
    #[error("jwt error: {0}")]
    Other(String),
}

/// Encode `claims` as an HS256 JWT signed with `secret`.
///
/// The header is fixed to `{"alg":"HS256","typ":"JWT"}`.
pub fn encode_hs256(claims: &JwtClaims, secret: &[u8]) -> Result<String, JwtError> {
    encode(
        &Header::new(Algorithm::HS256),
        claims,
        &EncodingKey::from_secret(secret),
    )
    .map_err(map_err)
}

/// Decode and verify an HS256 JWT against the current wall clock.
///
/// The signature is verified (constant-time, inside `jsonwebtoken`)
/// before any claim is trusted, and the header `alg` must be HS256.
pub fn decode_hs256(
    token: &str,
    secret: &[u8],
    validation: &JwtValidation<'_>,
) -> Result<JwtClaims, JwtError> {
    let mut v = Validation::new(Algorithm::HS256);
    v.leeway = validation.leeway_seconds;
    if let Some(aud) = validation.audience {
        v.set_audience(&[aud]);
    }
    if let Some(iss) = validation.issuer {
        v.set_issuer(&[iss]);
    }
    if !validation.require_exp {
        v.required_spec_claims.clear();
    }
    let data =
        decode::<JwtClaims>(token, &DecodingKey::from_secret(secret), &v).map_err(map_err)?;
    // `jsonwebtoken` checks exp/nbf with the leeway but does not reject
    // a future `iat`; do it here so a token minted "in the future" is
    // refused beyond the leeway window.
    if let Some(iat) = data.claims.iat {
        let now = now_secs();
        if iat > now.saturating_add(validation.leeway_seconds) {
            return Err(JwtError::NotYetValid);
        }
    }
    Ok(data.claims)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn map_err(e: jsonwebtoken::errors::Error) -> JwtError {
    use jsonwebtoken::errors::ErrorKind::*;
    match e.kind() {
        ExpiredSignature => JwtError::Expired,
        ImmatureSignature => JwtError::NotYetValid,
        InvalidSignature => JwtError::BadSignature,
        InvalidAlgorithm | InvalidAlgorithmName | MissingAlgorithm => {
            JwtError::UnsupportedAlg(e.to_string())
        }
        InvalidAudience => JwtError::AudienceMismatch,
        InvalidIssuer => JwtError::IssuerMismatch,
        MissingRequiredClaim(_) => JwtError::MissingExp,
        InvalidToken | Base64(_) | Json(_) | Utf8(_) | Crypto(_) => JwtError::Malformed,
        other => JwtError::Other(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    fn now() -> u64 {
        now_secs()
    }

    /// RFC 7515 Appendix A.1 HS256 example token.
    #[test]
    fn rfc7515_hs256_vector_verifies() {
        let key = URL_SAFE_NO_PAD
            .decode("AyM1SysPpbyDfgZld3umj1qzKObwVMkoqQ-EstJQLr_T-1qS0gZH75aKtMN3Yj0iPS4hcgUuTwjAzZr1Z9CAow")
            .unwrap();
        let token = "eyJ0eXAiOiJKV1QiLA0KICJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ.dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        // The vector's exp (1300819380) is long past, so skip exp.
        let v = JwtValidation {
            require_exp: false,
            ..Default::default()
        };
        let mut v2 = Validation::new(Algorithm::HS256);
        v2.required_spec_claims.clear();
        v2.validate_exp = false;
        let data =
            decode::<serde_json::Value>(token, &DecodingKey::from_secret(&key), &v2).unwrap();
        assert_eq!(data.claims["iss"], "joe");
        assert_eq!(data.claims["exp"], 1_300_819_380);
        // And through our facade with exp validation disabled via a
        // token we re-mint: just check our own round trip below.
        let _ = v;
    }

    #[test]
    fn round_trip_mint_and_verify() {
        let secret = b"test-secret-test-secret-test-secret-32";
        let claims = JwtClaims {
            iss: Some("nagent-server".into()),
            aud: Some("nagent-voice".into()),
            sub: Some("session-123".into()),
            iat: Some(now()),
            exp: Some(now() + 3_600),
        };
        let token = encode_hs256(&claims, secret).unwrap();
        assert_eq!(token.split('.').count(), 3);
        let v = JwtValidation {
            audience: Some("nagent-voice"),
            issuer: Some("nagent-server"),
            leeway_seconds: 30,
            require_exp: true,
        };
        let decoded = decode_hs256(&token, secret, &v).unwrap();
        assert_eq!(decoded.sub.as_deref(), Some("session-123"));
        assert_eq!(decoded.aud.as_deref(), Some("nagent-voice"));
    }

    #[test]
    fn expired_token_is_rejected() {
        let secret = b"secret";
        let token = encode_hs256(
            &JwtClaims {
                iat: Some(now() - 7_200),
                exp: Some(now() - 3_600),
                ..Default::default()
            },
            secret,
        )
        .unwrap();
        let v = JwtValidation {
            leeway_seconds: 30,
            ..Default::default()
        };
        assert_eq!(
            decode_hs256(&token, secret, &v).unwrap_err(),
            JwtError::Expired
        );
        // With a leeway larger than the overshoot, it passes.
        let v = JwtValidation {
            leeway_seconds: 7_200,
            ..Default::default()
        };
        assert!(decode_hs256(&token, secret, &v).is_ok());
    }

    #[test]
    fn wrong_secret_is_rejected() {
        let token = encode_hs256(
            &JwtClaims {
                exp: Some(now() + 60),
                ..Default::default()
            },
            b"secret-a",
        )
        .unwrap();
        let v = JwtValidation::default();
        assert_eq!(
            decode_hs256(&token, b"secret-b", &v).unwrap_err(),
            JwtError::BadSignature
        );
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let token = encode_hs256(
            &JwtClaims {
                sub: Some("alice".into()),
                exp: Some(now() + 60),
                ..Default::default()
            },
            b"secret",
        )
        .unwrap();
        let mut parts: Vec<&str> = token.split('.').collect();
        let forged = URL_SAFE_NO_PAD.encode(br#"{"sub":"mallory","exp":99999999999}"#);
        parts[1] = &forged;
        let forged_token = parts.join(".");
        let v = JwtValidation::default();
        assert_eq!(
            decode_hs256(&forged_token, b"secret", &v).unwrap_err(),
            JwtError::BadSignature
        );
    }

    #[test]
    fn alg_none_is_rejected() {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":99999999999}"#);
        let token = format!("{header}.{payload}.");
        let v = JwtValidation::default();
        assert!(matches!(
            decode_hs256(&token, b"secret", &v).unwrap_err(),
            JwtError::UnsupportedAlg(_) | JwtError::BadSignature | JwtError::Malformed
        ));
    }

    #[test]
    fn audience_and_issuer_mismatches_are_rejected() {
        let secret = b"secret";
        let token = encode_hs256(
            &JwtClaims {
                iss: Some("someone-else".into()),
                aud: Some("other-aud".into()),
                exp: Some(now() + 60),
                ..Default::default()
            },
            secret,
        )
        .unwrap();
        let v = JwtValidation {
            audience: Some("nagent-voice"),
            issuer: Some("nagent-server"),
            ..Default::default()
        };
        // jsonwebtoken checks iss before aud; either mismatch is a rejection.
        assert!(matches!(
            decode_hs256(&token, secret, &v).unwrap_err(),
            JwtError::AudienceMismatch | JwtError::IssuerMismatch
        ));
        let v = JwtValidation {
            audience: Some("other-aud"),
            issuer: Some("nagent-server"),
            ..Default::default()
        };
        assert_eq!(
            decode_hs256(&token, secret, &v).unwrap_err(),
            JwtError::IssuerMismatch
        );
    }

    #[test]
    fn missing_exp_is_rejected_by_default() {
        let token = encode_hs256(&JwtClaims::default(), b"secret").unwrap();
        let v = JwtValidation::default();
        assert_eq!(
            decode_hs256(&token, b"secret", &v).unwrap_err(),
            JwtError::MissingExp
        );
    }

    #[test]
    fn malformed_tokens_are_rejected() {
        let v = JwtValidation::default();
        for bad in ["", "a.b", "a.b.c.d", "!!!.!!!.!!!"] {
            assert!(decode_hs256(bad, b"secret", &v).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn iat_in_the_future_beyond_leeway_is_rejected() {
        let token = encode_hs256(
            &JwtClaims {
                iat: Some(now() + 10_000),
                exp: Some(now() + 20_000),
                ..Default::default()
            },
            b"secret",
        )
        .unwrap();
        let v = JwtValidation {
            leeway_seconds: 30,
            ..Default::default()
        };
        assert_eq!(
            decode_hs256(&token, b"secret", &v).unwrap_err(),
            JwtError::NotYetValid
        );
    }
}
