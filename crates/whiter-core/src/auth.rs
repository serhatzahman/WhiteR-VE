//! Authentication, RBAC roles, JIT approval records, Argon2id password hashing, and RFC 6238 TOTP.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::vault::EncryptedBlob;
use crate::{CoreError, CoreResult};

type HmacSha1 = Hmac<Sha1>;

const MIN_PASSWORD_CHARS: usize = 8;
const MAX_USERNAME_CHARS: usize = 128;
const MIN_TOTP_SECRET_BYTES: usize = 16;
const TOTP_STEP_SECS: u64 = 30;

/// RBAC role assigned to a user account or API identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Admin,
    Operator,
    ReadOnly,
}

/// Stored user account record. Never return this directly from public API responses;
/// convert to `UserPublicView` to avoid leaking password hashes or TOTP secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAccount {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
    pub role: UserRole,
    pub allowed_projects: Vec<String>,
    /// TOTP secret sealed by the vault and bound to this account.
    pub totp_secret_encrypted: Option<EncryptedBlob>,
    pub created_utc: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub must_change_password: bool,
    /// Incremented on credential or status changes so previously issued tokens can be rejected.
    #[serde(default)]
    pub token_version: u64,
    /// Highest TOTP time step already accepted for this account (replay protection).
    #[serde(default)]
    pub last_totp_counter: Option<u64>,
}

/// Safe public representation of a user account (omits secret material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPublicView {
    pub id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub allowed_projects: Vec<String>,
    pub mfa_enabled: bool,
    pub disabled: bool,
    pub must_change_password: bool,
    pub created_utc: String,
}

impl From<&UserAccount> for UserPublicView {
    fn from(user: &UserAccount) -> Self {
        Self {
            id: user.id,
            username: user.username.clone(),
            role: user.role,
            allowed_projects: user.allowed_projects.clone(),
            mfa_enabled: user.totp_secret_encrypted.is_some(),
            disabled: user.disabled,
            must_change_password: user.must_change_password,
            created_utc: user.created_utc.clone(),
        }
    }
}

/// Lifecycle state of a Just-In-Time approval request for destructive operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JitApprovalStatus {
    Pending,
    Approved,
    Denied,
    Consumed,
    Expired,
}

/// Just-In-Time approval ticket guarding destructive operations (`stop`, `delete`, `isolate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JitApproval {
    pub id: Uuid,
    pub requested_by: String,
    pub project_id: String,
    pub action: String,
    pub target: String,
    pub status: JitApprovalStatus,
    pub approved_by: Option<String>,
    pub created_utc: String,
    pub expires_utc: String,
    /// The cluster lets an administrator approve what they asked for themselves. Filled in for
    /// every answer, so that programs can say who has to act.
    #[serde(default)]
    pub self_approval: bool,
}

/// Returns the canonical (trimmed, lowercase) form of a username used as its storage key.
pub fn normalize_username(username: &str) -> CoreResult<String> {
    let normalized = username.trim().to_lowercase();
    if normalized.is_empty() {
        return Err(CoreError::Validation(
            "username must not be empty".to_owned(),
        ));
    }
    if normalized.chars().count() > MAX_USERNAME_CHARS {
        return Err(CoreError::Validation(format!(
            "username must be at most {MAX_USERNAME_CHARS} characters"
        )));
    }
    if normalized
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(CoreError::Validation(
            "username must not contain whitespace or control characters".to_owned(),
        ));
    }
    Ok(normalized)
}

/// Rejects anything that is not an Argon2id PHC string, so plaintext can never be stored.
pub(crate) fn validate_password_hash(phc_hash: &str) -> CoreResult<()> {
    let parsed = PasswordHash::new(phc_hash)
        .map_err(|err| CoreError::Validation(format!("invalid password hash format: {err}")))?;
    if parsed.algorithm != argon2::ARGON2ID_IDENT || parsed.hash.is_none() {
        return Err(CoreError::Validation(
            "password hash must be a complete Argon2id PHC string".to_owned(),
        ));
    }
    Ok(())
}

/// Hashes a password with Argon2id (v0x13) and a cryptographically random 16-byte salt.
pub fn hash_password_argon2id(password: &str) -> CoreResult<String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(CoreError::Validation(format!(
            "password must be at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    let password = Zeroizing::new(password.as_bytes().to_vec());
    let mut salt_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|err| CoreError::Crypto(format!("failed to encode argon2 salt: {err}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::default());
    let phc = argon2
        .hash_password(&password, &salt)
        .map_err(|err| CoreError::Crypto(format!("failed to hash password: {err}")))?;
    Ok(phc.to_string())
}

/// Verifies a plaintext password against an Argon2id PHC hash string.
/// Returns `Ok(false)` on password mismatch and `Err(CoreError::Crypto)` on malformed hash.
pub fn verify_password_argon2id(password: &str, phc_hash: &str) -> CoreResult<bool> {
    let parsed = PasswordHash::new(phc_hash)
        .map_err(|err| CoreError::Crypto(format!("invalid password hash format: {err}")))?;
    let password = Zeroizing::new(password.as_bytes().to_vec());
    match Argon2::default().verify_password(&password, &parsed) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(err) => Err(CoreError::Crypto(format!(
            "password verification failed: {err}"
        ))),
    }
}

/// Generates a 6-digit RFC 6238 TOTP code using HMAC-SHA1 with a 30-second step.
pub fn generate_totp_code(secret_base32: &str, unix_secs: u64) -> CoreResult<String> {
    let secret = decode_base32(secret_base32)?;
    let counter = unix_secs / TOTP_STEP_SECS;
    let code = totp_hotp(&secret, counter)?;
    Ok(format!("{code:06}"))
}

/// Verifies a 6-digit RFC 6238 TOTP code with a +/- 1 time-step skew window using constant-time comparison.
/// This does not prevent replay; use [`verify_totp_code_with_counter`] for logins.
pub fn verify_totp_code(secret_base32: &str, code: &str, unix_secs: u64) -> CoreResult<bool> {
    Ok(verify_totp_code_with_counter(secret_base32, code, unix_secs)?.is_some())
}

/// Like [`verify_totp_code`], but returns the matched time step so the caller can record it as
/// used. If the code is valid for several steps in the window, the latest one is returned:
/// recording an earlier step would leave the same code usable again.
pub fn verify_totp_code_with_counter(
    secret_base32: &str,
    code: &str,
    unix_secs: u64,
) -> CoreResult<Option<u64>> {
    let trimmed = code.trim();
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let secret = decode_base32(secret_base32)?;
    let base_counter = unix_secs / TOTP_STEP_SECS;
    let candidate = trimmed.as_bytes();
    let mut matched = None;
    for offset in [-1i64, 0i64, 1i64] {
        let Some(counter) = base_counter.checked_add_signed(offset) else {
            continue;
        };
        let expected = Zeroizing::new(format!("{:06}", totp_hotp(&secret, counter)?));
        if bool::from(candidate.ct_eq(expected.as_bytes())) {
            matched = Some(counter);
        }
    }
    Ok(matched)
}

/// Validates that a TOTP secret is well-formed base32 carrying at least 128 bits.
pub fn validate_totp_secret_base32(secret_base32: &str) -> CoreResult<()> {
    if decode_base32(secret_base32)?.len() < MIN_TOTP_SECRET_BYTES {
        return Err(CoreError::Validation(format!(
            "TOTP secret must be at least {} bits",
            MIN_TOTP_SECRET_BYTES * 8
        )));
    }
    Ok(())
}

fn totp_hotp(secret: &[u8], counter: u64) -> CoreResult<u32> {
    let mut mac = HmacSha1::new_from_slice(secret)
        .map_err(|err| CoreError::Crypto(format!("invalid TOTP HMAC key: {err}")))?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[19] & 0x0f);
    let binary = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    Ok(binary % 1_000_000)
}

/// Decodes base32, ignoring the spaces and hyphens authenticator apps use for grouping.
/// Padding is accepted only at the end.
fn decode_base32(input: &str) -> CoreResult<Zeroizing<Vec<u8>>> {
    // Sized up front so growth never leaves unzeroized copies behind.
    let mut out = Zeroizing::new(Vec::with_capacity(input.len()));
    let mut padded = false;
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;

    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => (ch - b'2') + 26,
            b' ' | b'-' => continue,
            b'=' => {
                padded = true;
                continue;
            }
            _ => {
                return Err(CoreError::Validation(
                    "TOTP secret contains invalid base32 character".to_owned(),
                ));
            }
        };
        if padded {
            return Err(CoreError::Validation(
                "TOTP secret has data after base32 padding".to_owned(),
            ));
        }
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }

    if out.is_empty() {
        return Err(CoreError::Validation(
            "TOTP secret must not be empty".to_owned(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_password_round_trip() -> CoreResult<()> {
        let hash = hash_password_argon2id("correct-horse-battery")?;
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password_argon2id("correct-horse-battery", &hash)?);
        assert!(!verify_password_argon2id("wrong-password-123", &hash)?);
        assert!(hash_password_argon2id("short").is_err());
        // Eight bytes, but only four characters.
        assert!(hash_password_argon2id("\u{015f}\u{015f}\u{015f}\u{015f}").is_err());
        assert!(validate_password_hash(&hash).is_ok());
        assert!(validate_password_hash("plaintext-password").is_err());
        assert!(validate_password_hash("$argon2id$v=19$m=19456,t=2,p=1").is_err());
        Ok(())
    }

    #[test]
    fn totp_matches_rfc6238_test_vectors() -> CoreResult<()> {
        // RFC 6238 Appendix B SHA-1 secret "12345678901234567890"
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(generate_totp_code(secret, 59)?, "287082");
        assert_eq!(generate_totp_code(secret, 1_111_111_109)?, "081804");
        assert!(verify_totp_code(secret, "287082", 59)?);
        // Adjacent 30-second window accepted
        assert!(verify_totp_code(secret, "287082", 89)?);
        assert!(!verify_totp_code(secret, "000000", 59)?);
        assert!(!verify_totp_code(secret, "12ab56", 59)?);
        Ok(())
    }

    #[test]
    fn totp_counter_identifies_matched_step() -> CoreResult<()> {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        // Code for step 1 is accepted from steps 0 to 2 and always reports step 1.
        for unix_secs in [0, 29, 30, 59, 60, 89] {
            assert_eq!(
                verify_totp_code_with_counter(secret, "287082", unix_secs)?,
                Some(1)
            );
        }
        assert_eq!(verify_totp_code_with_counter(secret, "287082", 90)?, None);
        Ok(())
    }

    #[test]
    fn totp_secret_requires_valid_base32_with_128_bits() {
        // 15 bytes (120 bits), then exactly 16 bytes.
        assert!(validate_totp_secret_base32(&"A".repeat(24)).is_err());
        assert!(validate_totp_secret_base32(&"A".repeat(26)).is_ok());
        assert!(validate_totp_secret_base32("gezd gnbv gy3t qojq gezd gnbv gy3t qojq").is_ok());
        assert!(validate_totp_secret_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY======").is_ok());
        assert!(validate_totp_secret_base32("GEZDGNBV=GY3TQOJQGEZDGNBVGY3TQOJQ").is_err());
        assert!(validate_totp_secret_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJ1").is_err());
        assert!(validate_totp_secret_base32("").is_err());
    }

    #[test]
    fn usernames_normalize_to_lowercase() -> CoreResult<()> {
        assert_eq!(normalize_username(" Admin ")?, "admin");
        for invalid in ["", "  ", "a b", "a\nb"] {
            assert!(normalize_username(invalid).is_err(), "{invalid:?}");
        }
        Ok(())
    }
}
