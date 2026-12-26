//! Core cryptographic and authentication services for TESSERA.
//!
//! Contains `AuthService` with JWT signing/verification, Argon2id password hashing,
//! AES-256-GCM TOTP encryption, Redis-backed token rotation, WebSocket tickets,
//! and rate limiting.

use crate::error::AppError;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use data_encoding::BASE32_NOPAD;
use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use ed25519_dalek::SigningKey;
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm as JwtAlg, DecodingKey, EncodingKey, Header, Validation};
use rand::rngs::OsRng;
use rand::RngCore;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{OrgRole, SessionDto};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;
use uuid::Uuid;

// =============================================================================
// TTL & Configuration Constants
// =============================================================================

/// Access token TTL = 15 minutes (900 seconds).
pub const ACCESS_TOKEN_TTL_SECS: i64 = 900;
/// Refresh token TTL = 14 days.
pub const REFRESH_TOKEN_TTL_SECS: u64 = 14 * 24 * 3600;
/// One-time WebSocket ticket TTL = 30 seconds.
pub const WS_TICKET_TTL_SECS: u64 = 30;
/// Refresh cookie name.
pub const REFRESH_COOKIE_NAME: &str = "tessera_refresh_token";
/// Password reset token TTL = 15 minutes (900 seconds).
pub const PASSWORD_RESET_TOKEN_TTL_SECS: u64 = 900;

/// Maximum accepted email byte length (RFC 5321 path limit).
pub const MAX_EMAIL_LENGTH: usize = 254;
/// Maximum accepted password byte length before Argon2id hashing.
pub const MAX_PASSWORD_BYTES: usize = 256;

/// Minimum password length for registration (upgraded to 8 per OWASP).
pub(super) const MIN_PASSWORD_LENGTH_REGISTRATION: usize = 8;
/// Minimum password length for password reset.
pub(super) const MIN_PASSWORD_LENGTH_RESET: usize = 8;

/// How long a consumed refresh token is retained for reuse detection.
const CONSUMED_REFRESH_RETENTION_SECS: u64 = 300;

/// Process-wide bound on concurrent Argon2id hashes/verifications (8 × 64 MiB
/// worst-case memory) so unauthenticated bursts cannot OOM or block Tokio workers.
const MAX_CONCURRENT_PASSWORD_KDF: usize = 8;

fn password_kdf_semaphore() -> &'static Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::const_new(MAX_CONCURRENT_PASSWORD_KDF)))
}

/// Pre-computed valid Argon2id PHC hash used to equalize login timing when an
/// email does not exist (prevents account-enumeration via Argon2id timing delta).
/// The plaintext is a fixed non-secret string and is never used for any account.
pub(super) const DUMMY_ARGON2ID_PHC_HASH: &str =
    "$argon2id$v=19$m=65536,t=3,p=4$qJC5fEdR6mZtKoMgmh8yhQ$YXZVEEvg5Atg+HjdPYqgGYsXRaopdjXiF2q1n05jzv0";

// =============================================================================
// Environment & Input Validation Helpers
// =============================================================================

/// Pure resolver for production-mode detection.
///
/// - Any of `TESSERA_ENV` / `APP_ENV` / `RUST_ENV` equal to `production`/`prod`
///   forces production mode.
/// - An explicit `development`/`dev`/`test`/`testing`/`local` value opts out of
///   production mode.
/// - In release builds (`is_release_build == true`), an unset/unknown
///   environment fails closed into production mode unless
///   `ALLOW_DEV_AUTH_KEYS=true` is explicitly set.
pub fn resolve_production_env(
    is_release_build: bool,
    tessera_env: Option<&str>,
    app_env: Option<&str>,
    rust_env: Option<&str>,
    allow_dev_auth_keys: Option<&str>,
) -> bool {
    let values = [tessera_env, app_env, rust_env];
    for val in values.iter().flatten() {
        let norm = val.trim().to_ascii_lowercase();
        if norm == "production" || norm == "prod" {
            return true;
        }
    }

    let explicit_non_prod = values.iter().flatten().any(|val| {
        matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "development" | "dev" | "test" | "testing" | "local"
        )
    });
    if explicit_non_prod {
        return false;
    }

    if !is_release_build {
        return false;
    }

    let allow_dev = allow_dev_auth_keys
        .map(|val| val.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    !allow_dev
}

/// Returns `true` when running in a production environment (`TESSERA_ENV`, `APP_ENV`, or `RUST_ENV`).
///
/// Release builds fail closed: unset/unknown environment variables are treated
/// as production unless `ALLOW_DEV_AUTH_KEYS=true` is explicitly configured.
pub fn is_production_env() -> bool {
    let tessera_env = std::env::var("TESSERA_ENV").ok();
    let app_env = std::env::var("APP_ENV").ok();
    let rust_env = std::env::var("RUST_ENV").ok();
    let allow_dev = std::env::var("ALLOW_DEV_AUTH_KEYS").ok();
    resolve_production_env(
        !cfg!(debug_assertions),
        tessera_env.as_deref(),
        app_env.as_deref(),
        rust_env.as_deref(),
        allow_dev.as_deref(),
    )
}

/// Trims and lowercases an email address for canonical lookup / rate limiting.
pub fn canonicalize_email(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Validates email presence, format and length (≤ 254 bytes).
pub fn validate_email(email: &str) -> Result<(), AppError> {
    if email.is_empty() || email.len() > MAX_EMAIL_LENGTH || !email.contains('@') {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_EMAIL",
            message: format!("valid email address is required (max {MAX_EMAIL_LENGTH} characters)"),
        });
    }
    Ok(())
}

/// Rejects passwords larger than [`MAX_PASSWORD_BYTES`] bytes before Argon2id runs.
pub fn validate_password_max_length(password: &str) -> Result<(), AppError> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::BadRequest {
            code: "ERR_PASSWORD_TOO_LONG",
            message: format!("password must not exceed {MAX_PASSWORD_BYTES} bytes"),
        });
    }
    Ok(())
}

/// Enforces minimum and maximum password bounds before Argon2id hashing.
pub fn validate_password_policy(password: &str, min_length: usize) -> Result<(), AppError> {
    if password.len() < min_length {
        return Err(AppError::BadRequest {
            code: "ERR_WEAK_PASSWORD",
            message: format!("password must be at least {min_length} characters"),
        });
    }
    validate_password_max_length(password)
}

/// Loads persistent Ed25519 and AES-256-GCM auth keys.
///
/// Fails fast when missing/empty in production (`is_prod = true`), and derives
/// deterministic dev keys when omitted in local development.
pub fn load_auth_keys_from_values(
    is_prod: bool,
    jwt_key_raw: Option<&str>,
    totp_key_raw: Option<&str>,
) -> Result<(SigningKey, [u8; 32]), AppError> {
    let signing_key = match jwt_key_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_ed25519_private_key(raw)?,
        None if is_prod => {
            return Err(AppError::Internal(
                "JWT_ED25519_PRIVATE_KEY_PEM must be set in production".into(),
            ));
        }
        None => {
            tracing::warn!(
                "JWT_ED25519_PRIVATE_KEY_PEM not set; using deterministic dev Ed25519 key (set env var in production)"
            );
            let seed: [u8; 32] =
                Sha256::digest(b"tessera-v3.1-dev-ed25519-jwt-signing-key").into();
            SigningKey::from_bytes(&seed)
        }
    };

    let totp_aes_key: [u8; 32] = match totp_key_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let decoded = hex::decode(raw)
                .map_err(|e| AppError::Internal(format!("invalid TOTP_AES_256_KEY_HEX: {e}")))?;
            decoded.try_into().map_err(|_| {
                AppError::Internal(
                    "TOTP_AES_256_KEY_HEX must decode to exactly 32 bytes (64 hex chars)".into(),
                )
            })?
        }
        None if is_prod => {
            return Err(AppError::Internal(
                "TOTP_AES_256_KEY_HEX must be set in production".into(),
            ));
        }
        None => {
            tracing::warn!(
                "TOTP_AES_256_KEY_HEX not set; using deterministic dev AES-256-GCM key (set env var in production)"
            );
            Sha256::digest(b"tessera-v3.1-dev-aes256-totp-encryption-key").into()
        }
    };

    Ok((signing_key, totp_aes_key))
}

pub(super) fn parse_ed25519_private_key(raw: &str) -> Result<SigningKey, AppError> {
    let normalized = raw.trim().replace("\\n", "\n");
    if normalized.contains("BEGIN") {
        let b64: String = normalized
            .lines()
            .filter(|line| {
                let l = line.trim();
                !l.is_empty() && !l.starts_with("-----")
            })
            .map(str::trim)
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| AppError::Internal(format!("invalid Ed25519 PEM base64: {e}")))?;
        return SigningKey::from_pkcs8_der(&der)
            .map_err(|e| AppError::Internal(format!("invalid Ed25519 PKCS#8 DER: {e}")));
    }

    let seed = hex::decode(normalized)
        .map_err(|e| AppError::Internal(format!("invalid JWT_ED25519_PRIVATE_KEY_PEM: {e}")))?;
    let arr: [u8; 32] = seed.try_into().map_err(|_| {
        AppError::Internal(
            "JWT_ED25519_PRIVATE_KEY_PEM must be PKCS#8 PEM or 64-char hex seed".into(),
        )
    })?;
    Ok(SigningKey::from_bytes(&arr))
}

/// Constant-time byte slice comparison (no early exit on mismatch).
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Computes the matching TOTP time-step for `code` at `unix_secs` with ±1 step
/// clock-skew tolerance, using constant-time comparisons.
///
/// Returns `None` when `code` is malformed or does not match.
pub fn totp_step_for_code(secret: &[u8], code: &str, unix_secs: u64) -> Option<i64> {
    let trimmed = code.trim();
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let current_step = (unix_secs / 30) as i64;
    let mut matched = None;
    for delta in [-1i64, 0, 1] {
        let Some(step) = current_step.checked_add(delta) else {
            continue;
        };
        if step < 0 {
            continue;
        }
        let expected = AuthService::compute_totp_code(secret, (step as u64) * 30);
        if constant_time_eq(expected.as_bytes(), trimmed.as_bytes()) {
            matched = Some(step);
        }
    }
    matched
}

/// Result of verifying and consuming a TOTP code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TotpCheckResult {
    Valid { step: i64 },
    InvalidCode,
    Replayed,
}

/// Verified JWT claims extracted from EdDSA access tokens.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtClaims {
    pub sub: Uuid,
    pub org_id: Uuid,
    pub session_id: Uuid,
    pub org_role: OrgRole,
    pub can_approve_release: bool,
    pub mfa_verified: bool,
    pub mfa_verified_at: Option<DateTime<Utc>>,
    pub iat: usize,
    pub exp: usize,
}

/// Payload stored inside Redis for a one-time 30-second WS ticket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsTicketPayload {
    pub user_id: Uuid,
    pub org_id: Uuid,
    pub session_id: Uuid,
    pub branch_id: Uuid,
    pub display_name: String,
}

/// Redis record backing a rotating refresh token (family + absolute expiry).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefreshSessionRecord {
    family_id: String,
    user_id: Uuid,
    org_id: Uuid,
    abs_expires_at: i64,
    consumed: bool,
    claims: JwtClaims,
}

fn hash_refresh_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

// =============================================================================
// AuthService
// =============================================================================

/// Cryptographic material & Redis services powering Auth/MFA/Tickets/Rate-Limit.
#[derive(Clone)]
pub struct AuthService {
    pub(super) encoding_key: Arc<EncodingKey>,
    pub(super) decoding_key: Arc<DecodingKey>,
    pub(super) totp_aes_key: [u8; 32],
    pub(crate) redis: ConnectionManager,
}

impl AuthService {
    /// Constructs an `AuthService` with an Ed25519 signing keypair and a 32-byte
    /// AES-256-GCM key for encrypting TOTP secrets at rest.
    pub fn new(
        signing_key: &SigningKey,
        totp_aes_key: [u8; 32],
        redis: ConnectionManager,
    ) -> Result<Self, AppError> {
        let priv_der = signing_key
            .to_pkcs8_der()
            .map_err(|e| AppError::Internal(format!("ed25519 pkcs8 private encode: {e}")))?;
        let pub_raw = signing_key.verifying_key().to_bytes();

        Ok(Self {
            encoding_key: Arc::new(EncodingKey::from_ed_der(priv_der.as_bytes())),
            decoding_key: Arc::new(DecodingKey::from_ed_der(&pub_raw)),
            totp_aes_key,
            redis,
        })
    }

    /// Generates an ephemeral Ed25519 keypair + random AES-256 key (useful for isolated unit tests).
    pub fn new_ephemeral(redis: ConnectionManager) -> Result<Self, AppError> {
        let signing_key = SigningKey::generate(&mut OsRng);
        let mut aes_key = [0u8; 32];
        OsRng.fill_bytes(&mut aes_key);
        Self::new(&signing_key, aes_key, redis)
    }

    /// Loads persistent cryptographic keys from environment variables.
    pub fn from_env(redis: ConnectionManager) -> Result<Self, AppError> {
        let jwt_raw = std::env::var("JWT_ED25519_PRIVATE_KEY_PEM").ok();
        let totp_raw = std::env::var("TOTP_AES_256_KEY_HEX").ok();
        let (signing_key, totp_aes_key) = load_auth_keys_from_values(
            is_production_env(),
            jwt_raw.as_deref(),
            totp_raw.as_deref(),
        )?;
        Self::new(&signing_key, totp_aes_key, redis)
    }

    /// Argon2id password hash: 64 MiB memory, 3 iterations, 4 lanes parallelism.
    pub fn hash_password(password: &str) -> Result<String, AppError> {
        let params = Params::new(65_536, 3, 4, None)
            .map_err(|e| AppError::Internal(format!("argon2 params: {e}")))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt = SaltString::generate(&mut OsRng);
        let hash = argon2
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| AppError::Internal(format!("argon2 hash: {e}")))?;
        Ok(hash.to_string())
    }

    /// Verifies a plaintext password against a stored Argon2id PHC string.
    pub fn verify_password(password: &str, phc_hash: &str) -> Result<bool, AppError> {
        let parsed = PasswordHash::new(phc_hash)
            .map_err(|_| AppError::Unauthorized("invalid password hash".into()))?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    }

    /// Offloads Argon2id password hashing to the blocking thread pool behind a
    /// process-wide bounded semaphore so unauthenticated bursts cannot starve
    /// Tokio async workers or exhaust memory.
    pub async fn hash_password_async(password: &str) -> Result<String, AppError> {
        let password = password.to_owned();
        let permit = password_kdf_semaphore()
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("password hasher semaphore closed".into()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Self::hash_password(&password)
        })
        .await
        .map_err(|e| AppError::Internal(format!("argon2 hash task join: {e}")))?
    }

    /// Offloads Argon2id password verification to the blocking thread pool
    /// behind the same bounded semaphore as [`Self::hash_password_async`].
    pub async fn verify_password_async(password: &str, phc_hash: &str) -> Result<bool, AppError> {
        let password = password.to_owned();
        let phc_hash = phc_hash.to_owned();
        let permit = password_kdf_semaphore()
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("password verifier semaphore closed".into()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Self::verify_password(&password, &phc_hash)
        })
        .await
        .map_err(|e| AppError::Internal(format!("argon2 verify task join: {e}")))?
    }

    /// Signs a 15-minute EdDSA (Ed25519) access JWT.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_access_token(
        &self,
        user_id: Uuid,
        org_id: Uuid,
        session_id: Uuid,
        org_role: OrgRole,
        can_approve_release: bool,
        mfa_verified: bool,
        mfa_verified_at: Option<DateTime<Utc>>,
    ) -> Result<String, AppError> {
        let now = Utc::now().timestamp();
        let claims = JwtClaims {
            sub: user_id,
            org_id,
            session_id,
            org_role,
            can_approve_release,
            mfa_verified,
            mfa_verified_at,
            iat: now as usize,
            exp: (now + ACCESS_TOKEN_TTL_SECS) as usize,
        };
        let header = Header::new(JwtAlg::EdDSA);
        jsonwebtoken::encode(&header, &claims, &self.encoding_key)
            .map_err(|e| AppError::Internal(format!("jwt encode: {e}")))
    }

    /// Verifies an EdDSA (Ed25519) access JWT and returns trusted claims.
    pub fn verify_access_token(&self, token: &str) -> Result<JwtClaims, AppError> {
        let mut validation = Validation::new(JwtAlg::EdDSA);
        validation.validate_exp = true;
        let data = jsonwebtoken::decode::<JwtClaims>(token, &self.decoding_key, &validation)
            .map_err(|e| AppError::Unauthorized(format!("invalid JWT: {e}")))?;
        Ok(data.claims)
    }

    /// Enforces mandatory TOTP MFA policy for `ORG_OWNER`, `ORG_ADMIN`, or reviewers with `can_approve_release`.
    pub fn is_mfa_mandatory(org_role: OrgRole, can_approve_release: bool) -> bool {
        matches!(org_role, OrgRole::OrgOwner | OrgRole::OrgAdmin) || can_approve_release
    }

    /// Generates a new 160-bit TOTP secret, encrypts it with AES-256-GCM, and returns `(encrypted_blob, otpauth_uri)`.
    pub fn generate_totp_enrollment(
        &self,
        account_email: &str,
    ) -> Result<(Vec<u8>, String, Vec<u8>), AppError> {
        let mut raw_secret = vec![0u8; 20];
        OsRng.fill_bytes(&mut raw_secret);
        let encrypted = self.encrypt_totp_secret(&raw_secret)?;
        let b32 = BASE32_NOPAD.encode(&raw_secret);
        let uri = format!(
            "otpauth://totp/TESSERA:{}?secret={}&issuer=TESSERA&algorithm=SHA1&digits=6&period=30",
            account_email, b32
        );
        Ok((encrypted, uri, raw_secret))
    }

    /// Encrypts raw TOTP secret bytes with AES-256-GCM (`nonce || ct`).
    pub fn encrypt_totp_secret(&self, plaintext: &[u8]) -> Result<Vec<u8>, AppError> {
        let cipher = Aes256Gcm::new_from_slice(&self.totp_aes_key)
            .map_err(|e| AppError::Internal(format!("aes-gcm init: {e}")))?;
        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| AppError::Internal(format!("aes-gcm encrypt: {e}")))?;
        let mut out = Vec::with_capacity(12 + ct.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts AES-256-GCM encrypted TOTP secret bytes (`nonce || ciphertext`).
    pub fn decrypt_totp_secret(&self, blob: &[u8]) -> Result<Vec<u8>, AppError> {
        if blob.len() <= 12 {
            return Err(AppError::Internal("corrupt totp_secret_enc blob".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(&self.totp_aes_key)
            .map_err(|e| AppError::Internal(format!("aes-gcm init: {e}")))?;
        let nonce = Nonce::from_slice(&blob[..12]);
        cipher
            .decrypt(nonce, &blob[12..])
            .map_err(|_| AppError::Unauthorized("failed to decrypt TOTP secret".into()))
    }

    /// Computes an RFC 6238 6-digit TOTP code for a given Unix timestamp (30s step).
    pub fn compute_totp_code(secret: &[u8], unix_secs: u64) -> String {
        type HmacSha1 = Hmac<Sha1>;
        let counter = unix_secs / 30;
        let mut mac = match <HmacSha1 as Mac>::new_from_slice(secret) {
            Ok(mac) => mac,
            Err(err) => {
                tracing::error!(error = %err, "failed to initialize HMAC-SHA1 for TOTP");
                return String::new();
            }
        };
        mac.update(&counter.to_be_bytes());
        let digest = mac.finalize().into_bytes();
        let offset = (digest[19] & 0x0F) as usize;
        let bin_code = (((digest[offset] & 0x7F) as u32) << 24)
            | ((digest[offset + 1] as u32) << 16)
            | ((digest[offset + 2] as u32) << 8)
            | (digest[offset + 3] as u32);
        format!("{:06}", bin_code % 1_000_000)
    }

    /// Verifies a 6-digit TOTP code with ±1 time-step (30s) constant-time comparison.
    pub fn verify_totp_code(&self, encrypted_secret: &[u8], code: &str) -> Result<bool, AppError> {
        Ok(self.verify_totp_code_step(encrypted_secret, code)?.is_some())
    }

    /// Verifies a 6-digit TOTP code and returns the matched 30-second time-step.
    ///
    /// Uses constant-time byte comparison and accepts ±1 time-step clock skew.
    pub fn verify_totp_code_step(
        &self,
        encrypted_secret: &[u8],
        code: &str,
    ) -> Result<Option<i64>, AppError> {
        let trimmed = code.trim();
        if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let secret = self.decrypt_totp_secret(encrypted_secret)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Ok(totp_step_for_code(&secret, trimmed, now))
    }

    /// Verifies and atomically consumes a TOTP code inside the caller's tenant
    /// transaction. Replays of the same time-step return [`TotpCheckResult::Replayed`].
    pub async fn verify_and_consume_totp_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: Uuid,
        encrypted_secret: &[u8],
        code: &str,
    ) -> Result<TotpCheckResult, AppError> {
        let Some(step) = self.verify_totp_code_step(encrypted_secret, code)? else {
            return Ok(TotpCheckResult::InvalidCode);
        };

        let consumed: Option<bool> =
            sqlx::query_scalar("SELECT fn_auth_consume_totp_step($1, $2)")
                .bind(user_id)
                .bind(step)
                .fetch_one(&mut **tx)
                .await?;

        if consumed == Some(true) {
            Ok(TotpCheckResult::Valid { step })
        } else {
            Ok(TotpCheckResult::Replayed)
        }
    }

    /// Hashes a rate-limit bucket key with SHA-256 for bounded-length Redis keys.
    pub(crate) fn rate_limit_redis_key(bucket_key: &str) -> String {
        let digest = Sha256::digest(bucket_key.as_bytes());
        format!("tessera:rl:{}", hex::encode(digest))
    }

    /// Redis Token Bucket rate limiter using an atomic Lua script.
    pub async fn check_rate_limit(
        &self,
        bucket_key: &str,
        capacity: u32,
        refill_per_sec: f64,
    ) -> Result<(), AppError> {
        let script = redis::Script::new(
            r#"
            local key = KEYS[1]
            local capacity = tonumber(ARGV[1])
            local refill_rate = tonumber(ARGV[2])
            local now_ms = tonumber(ARGV[3])

            local data = redis.call('HMGET', key, 'tokens', 'ts')
            local tokens = tonumber(data[1])
            local last_ts = tonumber(data[2])

            if tokens == nil then
                tokens = capacity
                last_ts = now_ms
            else
                local elapsed = math.max(0, (now_ms - last_ts) / 1000.0)
                tokens = math.min(capacity, tokens + elapsed * refill_rate)
                last_ts = now_ms
            end

            if tokens < 1.0 then
                redis.call('HMSET', key, 'tokens', tokens, 'ts', last_ts)
                redis.call('EXPIRE', key, 120)
                return 0
            end

            tokens = tokens - 1.0
            redis.call('HMSET', key, 'tokens', tokens, 'ts', last_ts)
            redis.call('EXPIRE', key, 120)
            return 1
            "#,
        );

        let now_ms = Utc::now().timestamp_millis();
        let mut conn = self.redis.clone();
        let redis_key = Self::rate_limit_redis_key(bucket_key);
        let allowed: i32 = script
            .key(redis_key)
            .arg(capacity)
            .arg(refill_per_sec)
            .arg(now_ms)
            .invoke_async(&mut conn)
            .await?;

        if allowed == 0 {
            return Err(AppError::TooManyRequests(
                "rate limit exceeded; please retry later".into(),
            ));
        }
        Ok(())
    }

    /// Issues a 256-bit rotating refresh token stored hashed (`SHA-256`) in Redis,
    /// indexed under a new token family and the user's active session set.
    pub async fn issue_refresh_token(
        &self,
        claims_payload: &JwtClaims,
    ) -> Result<String, AppError> {
        let family_id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let abs_expires_at = now + REFRESH_TOKEN_TTL_SECS as i64;
        self.issue_refresh_record(claims_payload, &family_id, abs_expires_at)
            .await
    }

    async fn issue_refresh_record(
        &self,
        claims_payload: &JwtClaims,
        family_id: &str,
        abs_expires_at: i64,
    ) -> Result<String, AppError> {
        let now = Utc::now().timestamp();
        let ttl = abs_expires_at - now;
        if ttl <= 0 {
            return Err(AppError::Unauthorized(
                "refresh session has reached its absolute expiry".into(),
            ));
        }

        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let token = hex::encode(raw);
        let hash = hash_refresh_token(&token);

        let record = RefreshSessionRecord {
            family_id: family_id.to_string(),
            user_id: claims_payload.sub,
            org_id: claims_payload.org_id,
            abs_expires_at,
            consumed: false,
            claims: claims_payload.clone(),
        };
        let serialized = serde_json::to_string(&record)
            .map_err(|e| AppError::Internal(format!("serialize refresh session: {e}")))?;

        let token_key = format!("tessera:refresh:{hash}");
        let user_sessions_key = format!("tessera:sessions:{}", claims_payload.sub);
        let family_key = format!("tessera:family:{family_id}");

        let mut conn = self.redis.clone();
        let _: () = conn
            .set_ex(&token_key, serialized, ttl as u64)
            .await?;
        let _: i64 = conn.sadd(&user_sessions_key, &hash).await?;
        let _: i64 = conn
            .expire(&user_sessions_key, REFRESH_TOKEN_TTL_SECS as i64)
            .await?;
        let _: i64 = conn.sadd(&family_key, &hash).await?;
        let _: i64 = conn.expire(&family_key, ttl).await?;
        Ok(token)
    }

    /// Atomically rotates a refresh token, tracking family lineage for reuse
    /// detection and enforcing the family's absolute expiry.
    ///
    /// Reusing a previously consumed token revokes the entire token family.
    pub async fn rotate_refresh_token(
        &self,
        old_token: &str,
    ) -> Result<(String, JwtClaims), AppError> {
        let old_hash = hash_refresh_token(old_token);
        let old_key = format!("tessera:refresh:{old_hash}");
        let mut conn = self.redis.clone();

        // Atomically mark an unconsumed token as consumed while retaining a short
        // tombstone for reuse detection. Returns:
        //   1 = claimed now, 0 = already consumed (reuse!), -1 = missing/invalid.
        let script = redis::Script::new(
            r#"
            local cur = redis.call('GET', KEYS[1])
            if not cur then return {-1, ''} end
            local ok, obj = pcall(cjson.decode, cur)
            if not ok then return {-1, ''} end
            if obj.consumed then return {0, cur} end
            obj.consumed = true
            local ttl = redis.call('PTTL', KEYS[1])
            if ttl < 1 then ttl = 1 end
            local retention_ms = tonumber(ARGV[1])
            if ttl > retention_ms then ttl = retention_ms end
            redis.call('SET', KEYS[1], cjson.encode(obj), 'PX', ttl)
            return {1, cur}
            "#,
        );
        let retention_ms = (CONSUMED_REFRESH_RETENTION_SECS * 1000) as i64;
        let (status, raw_json): (i64, String) = script
            .key(&old_key)
            .arg(retention_ms)
            .invoke_async(&mut conn)
            .await?;

        let now = Utc::now().timestamp();
        match status {
            1 => {}
            0 => {
                if let Ok(record) = serde_json::from_str::<RefreshSessionRecord>(&raw_json) {
                    tracing::warn!(
                        user_id = %record.user_id,
                        "refresh token reuse detected; revoking token family"
                    );
                    let _ = self
                        .revoke_family(&mut conn, &record.family_id, record.user_id)
                        .await;
                    let user_key = format!("tessera:sessions:{}", record.user_id);
                    let _: i64 = conn.srem(&user_key, &old_hash).await.unwrap_or(0);
                }
                return Err(AppError::Unauthorized(
                    "refresh token reuse detected; session revoked".into(),
                ));
            }
            _ => {
                return Err(AppError::Unauthorized(
                    "refresh token invalid or expired".into(),
                ));
            }
        }

        let record: RefreshSessionRecord = serde_json::from_str(&raw_json)
            .map_err(|e| AppError::Internal(format!("deserialize refresh session: {e}")))?;

        if record.abs_expires_at <= now {
            let _: i64 = conn.del(&old_key).await.unwrap_or(0);
            let user_key = format!("tessera:sessions:{}", record.user_id);
            let _: i64 = conn.srem(&user_key, &old_hash).await.unwrap_or(0);
            return Err(AppError::Unauthorized("refresh session expired".into()));
        }

        // Remove the rotated token from the user's active session index.
        let user_key = format!("tessera:sessions:{}", record.user_id);
        let _: i64 = conn.srem(&user_key, &old_hash).await?;

        let new_token = self
            .issue_refresh_record(&record.claims, &record.family_id, record.abs_expires_at)
            .await?;
        Ok((new_token, record.claims))
    }

    /// Deletes every token in a refresh family and removes its hashes from the
    /// user's active session index.
    async fn revoke_family(
        &self,
        conn: &mut ConnectionManager,
        family_id: &str,
        user_id: Uuid,
    ) -> Result<(), AppError> {
        let family_key = format!("tessera:family:{family_id}");
        let user_key = format!("tessera:sessions:{user_id}");
        let hashes: Vec<String> = conn.smembers(&family_key).await?;
        for hash in &hashes {
            let token_key = format!("tessera:refresh:{hash}");
            let _: i64 = conn.del(&token_key).await?;
            let _: i64 = conn.srem(&user_key, hash).await?;
        }
        let _: i64 = conn.del(&family_key).await?;
        Ok(())
    }

    /// Revokes a single refresh token supplied in plaintext (e.g. logout cookie)
    /// along with its entire token family.
    pub async fn revoke_refresh_token(&self, raw_token: &str) -> Result<(), AppError> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let hash = hash_refresh_token(trimmed);
        let key = format!("tessera:refresh:{hash}");
        let mut conn = self.redis.clone();
        let raw: Option<String> = conn.get(&key).await?;
        if let Some(json) = raw {
            match serde_json::from_str::<RefreshSessionRecord>(&json) {
                Ok(record) => {
                    self.revoke_family(&mut conn, &record.family_id, record.user_id)
                        .await?;
                }
                Err(_) => {
                    let _: i64 = conn.del(&key).await?;
                }
            }
        }
        Ok(())
    }

    /// List all active sessions (refresh tokens) for a given user_id.
    /// Returns Vec of session info (sub, org_role, iat, exp) stored in Redis.
    pub async fn list_user_sessions(&self, user_id: Uuid) -> Result<Vec<SessionDto>, AppError> {
        let user_key = format!("tessera:sessions:{user_id}");
        let mut conn = self.redis.clone();

        let hashes: Vec<String> = conn.smembers(&user_key).await?;
        if hashes.is_empty() {
            return Ok(Vec::new());
        }

        let now = Utc::now().timestamp();
        let mut sessions = Vec::new();
        for hash in hashes {
            let token_key = format!("tessera:refresh:{hash}");
            let raw: Option<String> = conn.get(&token_key).await?;
            let Some(json_str) = raw else {
                let _: i64 = conn.srem(&user_key, &hash).await.unwrap_or(0);
                continue;
            };

            match serde_json::from_str::<RefreshSessionRecord>(&json_str) {
                Ok(record) => {
                    if record.consumed || record.abs_expires_at <= now {
                        let _: i64 = conn.srem(&user_key, &hash).await.unwrap_or(0);
                        continue;
                    }
                    sessions.push(SessionDto {
                        session_id: record.claims.session_id,
                        user_id: record.claims.sub,
                        org_id: record.claims.org_id,
                        org_role: record.claims.org_role,
                        issued_at: chrono::DateTime::from_timestamp(
                            record.claims.iat as i64,
                            0,
                        )
                        .unwrap_or_default(),
                        expires_at: chrono::DateTime::from_timestamp(record.abs_expires_at, 0)
                            .unwrap_or_default(),
                        mfa_verified: record.claims.mfa_verified,
                    });
                }
                Err(e) => tracing::warn!(%e, "failed to deserialize session record"),
            }
        }

        Ok(sessions)
    }

    /// Revoke all sessions (refresh tokens) for a user. Called on logout / password change.
    pub async fn revoke_all_sessions(&self, user_id: Uuid) -> Result<usize, AppError> {
        let user_key = format!("tessera:sessions:{user_id}");
        let mut conn = self.redis.clone();

        let hashes: Vec<String> = conn.smembers(&user_key).await?;
        let revoked = hashes.len();
        let mut family_ids: HashSet<String> = HashSet::new();

        for hash in &hashes {
            let key = format!("tessera:refresh:{hash}");
            let raw: Option<String> = conn.get(&key).await?;
            let _: i64 = conn.del(&key).await.unwrap_or(0);
            if let Some(json) = raw {
                if let Ok(record) = serde_json::from_str::<RefreshSessionRecord>(&json) {
                    family_ids.insert(record.family_id);
                }
            }
        }

        // Delete any consumed tombstones still tracked under each family.
        for family_id in family_ids {
            let family_key = format!("tessera:family:{family_id}");
            let members: Vec<String> = conn.smembers(&family_key).await?;
            for hash in members {
                let key = format!("tessera:refresh:{hash}");
                let _: i64 = conn.del(&key).await.unwrap_or(0);
            }
            let _: i64 = conn.del(&family_key).await.unwrap_or(0);
        }

        let _: i64 = conn.del(&user_key).await?;

        tracing::info!(%user_id, revoked_count = revoked, "revoked all sessions");
        Ok(revoked)
    }

    /// Revoke a single session by user_id and token hash (alias for revoke_session_by_hash).
    pub async fn revoke_session(&self, user_id: Uuid, token_hash: String) -> Result<(), AppError> {
        self.revoke_session_by_hash(user_id, token_hash).await
    }

    /// Revoke a specific refresh token by its SHA-256 hex hash.
    pub async fn revoke_session_by_hash(
        &self,
        user_id: Uuid,
        token_hash: String,
    ) -> Result<(), AppError> {
        let key = format!("tessera:refresh:{token_hash}");
        let mut conn = self.redis.clone();

        let _: i64 = conn.del(&key).await?;
        let user_key = format!("tessera:sessions:{user_id}");
        let _: i64 = conn.srem(&user_key, &token_hash).await?;

        Ok(())
    }

    /// Revokes the caller's own session identified by its session id by
    /// locating the refresh record in the user's session index and deleting
    /// its entire token family. Returns `false` when no matching session
    /// exists for `user_id` (prevents cross-user session revocation).
    pub async fn revoke_user_session_by_id(
        &self,
        user_id: Uuid,
        target_session_id: Uuid,
    ) -> Result<bool, AppError> {
        let user_key = format!("tessera:sessions:{user_id}");
        let mut conn = self.redis.clone();
        let hashes: Vec<String> = conn.smembers(&user_key).await?;
        let mut revoked = false;

        for hash in hashes {
            let token_key = format!("tessera:refresh:{hash}");
            let raw: Option<String> = conn.get(&token_key).await?;
            let Some(json) = raw else {
                let _: i64 = conn.srem(&user_key, &hash).await.unwrap_or(0);
                continue;
            };
            let Ok(record) = serde_json::from_str::<RefreshSessionRecord>(&json) else {
                continue;
            };
            if record.user_id == user_id && record.claims.session_id == target_session_id {
                self.revoke_family(&mut conn, &record.family_id, user_id)
                    .await?;
                let _: i64 = conn.srem(&user_key, &hash).await?;
                revoked = true;
            }
        }

        Ok(revoked)
    }

    /// Issues a single-use 30-second WebSocket upgrade ticket stored in Redis.
    pub async fn issue_ws_ticket(&self, payload: &WsTicketPayload) -> Result<String, AppError> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let ticket = hex::encode(raw);
        let key = format!("tessera:ws_ticket:{ticket}");
        let serialized = serde_json::to_string(payload)
            .map_err(|e| AppError::Internal(format!("serialize ws ticket: {e}")))?;

        let mut conn = self.redis.clone();
        let _: () = conn.set_ex(&key, serialized, WS_TICKET_TTL_SECS).await?;
        Ok(ticket)
    }

    /// Atomically consumes a single-use 30-second WebSocket ticket via `GETDEL`.
    pub async fn consume_ws_ticket(&self, ticket: &str) -> Result<WsTicketPayload, AppError> {
        let key = format!("tessera:ws_ticket:{ticket}");
        let mut conn = self.redis.clone();
        let raw: Option<String> = redis::cmd("GETDEL")
            .arg(&key)
            .query_async(&mut conn)
            .await?;

        let json = raw.ok_or_else(|| {
            AppError::Unauthorized(
                "WebSocket ticket expired, unknown, or already consumed".into(),
            )
        })?;
        serde_json::from_str(&json)
            .map_err(|e| AppError::Internal(format!("deserialize ws ticket: {e}")))
    }
}
