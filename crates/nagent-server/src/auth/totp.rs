//! RFC 6238 TOTP primitives and expiring second-factor challenges.
//!
//! Plaintext secrets and recovery codes are handled only in this module
//! and its HTTP handlers. They are never included in logs or audit rows.

use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use rand::RngCore;
use secrecy::{ExposeSecret, SecretString};
use sha1::Sha1;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::auth::error::AuthError;
use crate::credentials::crypto::{EncryptedSecret, decrypt, encrypt};
use crate::credentials::key::CredentialsKey;

pub const CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
pub const MAX_CHALLENGES: usize = 4 * 1024;
pub const MAX_LOGIN_ATTEMPTS: u8 = 5;
pub const RECOVERY_CODE_COUNT: usize = 10;
const SECRET_BYTES: usize = 20;
const PERIOD_SECS: u64 = 30;
const RECOVERY_CODE_BYTES: usize = 10;

type HmacSha1 = Hmac<Sha1>;

#[derive(Clone)]
pub struct TotpSecret(SecretString);

impl std::fmt::Debug for TotpSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TotpSecret(<redacted>)")
    }
}

impl TotpSecret {
    pub fn generate() -> Self {
        let mut bytes = [0u8; SECRET_BYTES];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        Self(SecretString::new(
            BASE32_NOPAD.encode(&bytes).into_boxed_str(),
        ))
    }

    pub fn from_base32(value: &str) -> Result<Self, AuthError> {
        let normalized = normalize_base32(value)?;
        decode_secret(&normalized)?;
        Ok(Self(SecretString::new(normalized.into_boxed_str())))
    }

    pub fn as_str(&self) -> &str {
        self.0.expose_secret()
    }

    pub fn decode(&self) -> Result<Vec<u8>, AuthError> {
        decode_secret(self.as_str())
    }

    pub fn provisioning_uri(&self, account_name: &str) -> String {
        let issuer = percent_encode("nagent");
        let account = percent_encode(account_name);
        format!(
            "otpauth://totp/{issuer}:{account}?secret={}&issuer={issuer}&algorithm=SHA1&digits=6&period=30",
            self.as_str()
        )
    }

    pub fn seal(&self, key: &CredentialsKey) -> Result<EncryptedSecret, AuthError> {
        encrypt(key, self.as_str())
            .map_err(|_| AuthError::Internal("failed to encrypt the TOTP enrollment secret".into()))
    }

    pub fn code_at(&self, unix_time: u64) -> Result<String, AuthError> {
        let counter = unix_time / PERIOD_SECS;
        Ok(hotp(&self.decode()?, counter))
    }
}

#[derive(Debug, Clone)]
pub struct PendingEnrollment {
    pub user_id: Uuid,
    pub secret: TotpSecret,
}

#[derive(Debug, Clone)]
pub struct LoginChallenge {
    pub user_id: Uuid,
    pub email: String,
    pub ip: IpAddr,
    pub attempts: u8,
}

pub struct TotpChallenges {
    pub enrollments: nagent_support::ttl_map::TtlMap<String, PendingEnrollment>,
    logins: nagent_support::ttl_map::TtlMap<String, LoginChallenge>,
    // TtlMap has no atomic conditional remove. Keep this lock only around
    // challenge map operations, never across cryptographic or database work.
    login_lock: std::sync::Mutex<()>,
}

impl std::fmt::Debug for TotpChallenges {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TotpChallenges(<redacted>)")
    }
}

impl TotpChallenges {
    pub fn new() -> Self {
        Self {
            enrollments: nagent_support::ttl_map::TtlMap::new(CHALLENGE_TTL, MAX_CHALLENGES),
            logins: nagent_support::ttl_map::TtlMap::new(CHALLENGE_TTL, MAX_CHALLENGES),
            login_lock: std::sync::Mutex::new(()),
        }
    }

    pub fn create_enrollment(&self, user_id: Uuid, secret: TotpSecret) -> String {
        let token = random_token();
        self.enrollments
            .insert(token.clone(), PendingEnrollment { user_id, secret });
        token
    }

    pub fn create_login(&self, user_id: Uuid, email: String, ip: IpAddr) -> String {
        let token = random_token();
        self.logins.insert(
            token.clone(),
            LoginChallenge {
                user_id,
                email,
                ip,
                attempts: 0,
            },
        );
        token
    }

    pub fn take_enrollment(&self, token: &str, user_id: Uuid) -> Option<PendingEnrollment> {
        let _guard = self
            .login_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let key = token.to_string();
        let challenge = self.enrollments.get(&key)?;
        if challenge.user_id != user_id {
            return None;
        }
        self.enrollments.remove(&key)
    }

    pub fn take_login(&self, token: &str, ip: IpAddr) -> Result<LoginChallenge, AuthError> {
        let _guard = self
            .login_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let key = token.to_string();
        let challenge = self.logins.get(&key).ok_or(AuthError::InvalidCredentials)?;
        if challenge.ip != ip || challenge.attempts >= MAX_LOGIN_ATTEMPTS {
            return Err(AuthError::InvalidCredentials);
        }
        self.logins
            .remove(&key)
            .ok_or(AuthError::InvalidCredentials)
    }

    pub fn retry_login(
        &self,
        token: &str,
        challenge: LoginChallenge,
        ip: IpAddr,
    ) -> Result<(), AuthError> {
        let _guard = self
            .login_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if challenge.ip != ip {
            return Err(AuthError::InvalidCredentials);
        }
        let mut challenge = challenge;
        challenge.attempts = challenge.attempts.saturating_add(1);
        if challenge.attempts >= MAX_LOGIN_ATTEMPTS {
            self.logins.remove(&token.to_string());
            return Err(AuthError::InvalidCredentials);
        }
        self.logins.insert(token.to_string(), challenge);
        Ok(())
    }
}

impl Default for TotpChallenges {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedTotp {
    pub counter: u64,
}

pub fn verify_totp(
    secret: &TotpSecret,
    code: &str,
    unix_time: u64,
    last_counter: Option<u64>,
) -> Result<Option<VerifiedTotp>, AuthError> {
    let code = normalize_totp(code)?;
    let counter = unix_time / PERIOD_SECS;
    let first = counter.saturating_sub(1);
    let last = counter.saturating_add(1);
    let expected = secret.decode()?;
    for candidate in first..=last {
        if last_counter.is_some_and(|previous| candidate <= previous) {
            continue;
        }
        let candidate_code = hotp(&expected, candidate);
        if bool::from(candidate_code.as_bytes().ct_eq(code.as_bytes())) {
            return Ok(Some(VerifiedTotp { counter: candidate }));
        }
    }
    Ok(None)
}

pub fn open_secret(
    key: &CredentialsKey,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
) -> Result<TotpSecret, AuthError> {
    let plaintext = decrypt(key, &EncryptedSecret::from_parts(nonce, ciphertext))
        .map_err(|_| AuthError::Internal("failed to decrypt the stored TOTP secret".into()))?;
    TotpSecret::from_base32(plaintext.expose_secret())
}

pub fn generate_recovery_codes(user_id: Uuid) -> (Vec<String>, Vec<[u8; 32]>) {
    let mut codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut hashes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _ in 0..RECOVERY_CODE_COUNT {
        let mut bytes = [0u8; RECOVERY_CODE_BYTES];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let code = BASE32_NOPAD.encode(&bytes);
        let formatted = format!("{}-{}-{}", &code[0..4], &code[4..8], &code[8..16]);
        hashes.push(recovery_code_hash(user_id, &formatted));
        codes.push(formatted);
    }
    (codes, hashes)
}

pub fn recovery_code_hash(user_id: Uuid, code: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let normalized = normalize_recovery_code(code);
    let mut hasher = Sha256::new();
    hasher.update(b"nagent-totp-recovery-v1\0");
    hasher.update(user_id.as_bytes());
    hasher.update(normalized.as_bytes());
    hasher.finalize().into()
}

pub fn normalize_totp(code: &str) -> Result<String, AuthError> {
    let normalized: String = code
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .collect();
    if normalized.len() != 6 || !normalized.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AuthError::InvalidCredentials);
    }
    Ok(normalized)
}

fn normalize_recovery_code(code: &str) -> String {
    code.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

fn normalize_base32(value: &str) -> Result<String, AuthError> {
    let normalized: String = value
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .flat_map(char::to_uppercase)
        .collect();
    if normalized.is_empty() || normalized.len() > 128 {
        return Err(AuthError::InvalidCredentials);
    }
    Ok(normalized)
}

fn decode_secret(value: &str) -> Result<Vec<u8>, AuthError> {
    let decoded = BASE32_NOPAD
        .decode(value.as_bytes())
        .map_err(|_| AuthError::Internal("stored TOTP secret is malformed".into()))?;
    if decoded.len() < SECRET_BYTES {
        return Err(AuthError::Internal(
            "stored TOTP secret is too short".into(),
        ));
    }
    Ok(decoded)
}

fn hotp(secret: &[u8], counter: u64) -> String {
    let mut mac =
        <HmacSha1 as Mac>::new_from_slice(secret).expect("HMAC-SHA1 accepts keys of every length");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    format!("{:06}", binary % 1_000_000)
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    data_encoding::BASE64URL_NOPAD.encode(&bytes)
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub fn unix_time_now() -> Result<u64, AuthError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| AuthError::Internal("system clock is before the Unix epoch".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RFC_SECRET_ASCII: &str = "12345678901234567890";

    fn rfc_secret() -> TotpSecret {
        TotpSecret(SecretString::new(
            BASE32_NOPAD
                .encode(RFC_SECRET_ASCII.as_bytes())
                .into_boxed_str(),
        ))
    }

    #[test]
    fn rfc_6238_sha1_vectors_match() {
        let secret = rfc_secret();
        let vectors = [
            (59, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000, "65353130"),
        ];
        for (timestamp, expected_eight_digits) in vectors {
            let six_digits = &expected_eight_digits[2..];
            assert_eq!(secret.code_at(timestamp).unwrap(), six_digits);
            assert!(
                verify_totp(&secret, six_digits, timestamp, None)
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn verification_rejects_malformed_and_replayed_codes() {
        let secret = rfc_secret();
        assert!(normalize_totp("12a456").is_err());
        assert!(normalize_totp("12345").is_err());
        let verified = verify_totp(&secret, "287082", 59, None).unwrap().unwrap();
        assert_eq!(verified.counter, 1);
        assert_eq!(
            verify_totp(&secret, "287082", 59, Some(verified.counter)).unwrap(),
            None
        );
    }

    #[test]
    fn provisioning_uri_contains_google_authenticator_parameters() {
        let secret = rfc_secret();
        let uri = secret.provisioning_uri("alice+test@example.com");
        assert!(uri.starts_with("otpauth://totp/nagent:alice%2Btest%40example.com?"));
        assert!(uri.contains("&issuer=nagent&algorithm=SHA1&digits=6&period=30"));
        assert!(uri.contains(&format!("secret={}", secret.as_str())));
    }

    #[test]
    fn recovery_codes_are_normalized_and_user_scoped() {
        let user = Uuid::new_v4();
        let other = Uuid::new_v4();
        let (codes, hashes) = generate_recovery_codes(user);
        assert_eq!(codes.len(), RECOVERY_CODE_COUNT);
        assert_eq!(hashes.len(), RECOVERY_CODE_COUNT);
        assert_eq!(
            recovery_code_hash(user, &codes[0].to_lowercase()),
            recovery_code_hash(user, &codes[0])
        );
        assert_ne!(recovery_code_hash(other, &codes[0]), hashes[0]);
    }

    #[test]
    fn login_challenges_are_single_use_and_ip_scoped() {
        let challenges = TotpChallenges::new();
        let user = Uuid::new_v4();
        let ip = "192.0.2.1".parse().unwrap();
        let token = challenges.create_login(user, "alice@example.com".into(), ip);
        assert!(
            challenges
                .take_login(&token, "192.0.2.2".parse().unwrap())
                .is_err()
        );
        let challenge = challenges.take_login(&token, ip).unwrap();
        assert_eq!(challenge.user_id, user);
        assert!(challenges.take_login(&token, ip).is_err());
    }

    #[test]
    fn failed_login_retries_are_bounded() {
        let challenges = TotpChallenges::new();
        let user = Uuid::new_v4();
        let ip = "192.0.2.1".parse().unwrap();
        let token = challenges.create_login(user, "alice@example.com".into(), ip);
        for _ in 1..MAX_LOGIN_ATTEMPTS {
            let challenge = challenges.take_login(&token, ip).unwrap();
            challenges.retry_login(&token, challenge, ip).unwrap();
        }
        let challenge = challenges.take_login(&token, ip).unwrap();
        assert!(challenges.retry_login(&token, challenge, ip).is_err());
        assert!(challenges.take_login(&token, ip).is_err());
    }
}
