//! Identity, Argon2id (64 MiB, 3 iter, 4 par), EdDSA (Ed25519) JWT (15m),
//! Rotating HttpOnly Refresh Cookies, AES-256-GCM Encrypted TOTP MFA,
//! Redis Token Bucket Rate Limiting, and One-Time 30s WebSocket Tickets.

use crate::error::AppError;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::extract::{FromRef, FromRequestParts, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::Json;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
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
use shared_protocol::rest::{
    IssueWsTicketRequest, IssueWsTicketResponse, LoginRequest, LoginResponse, MfaEnrollResponse,
    MfaVerifyRequest, OrgRole, RefreshTokenResponse, RegisterRequest, UserProfileDto, UserStatus,
};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Access token TTL = 15 minutes (900 seconds).
pub const ACCESS_TOKEN_TTL_SECS: i64 = 900;
/// Refresh token TTL = 14 days.
pub const REFRESH_TOKEN_TTL_SECS: u64 = 14 * 24 * 3600;
/// One-time WebSocket ticket TTL = 30 seconds.
pub const WS_TICKET_TTL_SECS: u64 = 30;
/// Refresh cookie name.
pub const REFRESH_COOKIE_NAME: &str = "tessera_refresh_token";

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

/// Cryptographic material & Redis services powering Auth/MFA/Tickets/Rate-Limit.
#[derive(Clone)]
pub struct AuthService {
    encoding_key: Arc<EncodingKey>,
    decoding_key: Arc<DecodingKey>,
    totp_aes_key: [u8; 32],
    redis: ConnectionManager,
}

/// Returns `true` when running in a production environment (`TESSERA_ENV`, `APP_ENV`, or `RUST_ENV`).
pub fn is_production_env() -> bool {
    for var in ["TESSERA_ENV", "APP_ENV", "RUST_ENV"] {
        if let Ok(val) = std::env::var(var) {
            let norm = val.trim().to_ascii_lowercase();
            if norm == "production" || norm == "prod" {
                return true;
            }
        }
    }
    false
}

/// Resolves persistent Ed25519 JWT and AES-256-GCM TOTP keys.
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

    /// Loads persistent cryptographic keys from environment variables:
    /// - `JWT_ED25519_PRIVATE_KEY_PEM`: PKCS#8 PEM (supports literal `\n` escapes) or 64-char hex seed.
    /// - `TOTP_AES_256_KEY_HEX`: 64-char hex-encoded 32-byte AES-256-GCM key.
    ///
    /// Fails fast in production when either key is missing; in local development,
    /// derives deterministic fallback keys so encrypted `totp_secret_enc` blobs stay decryptable.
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

    /// Signs a 15-minute EdDSA (Ed25519) access JWT.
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

    /// Enforces mandatory TOTP MFA policy for `ORG_OWNER`, `ORG_ADMIN`, or
    /// reviewers with `can_approve_release = TRUE`.
    pub fn is_mfa_mandatory(org_role: OrgRole, can_approve_release: bool) -> bool {
        matches!(org_role, OrgRole::OrgOwner | OrgRole::OrgAdmin) || can_approve_release
    }

    /// Generates a new 160-bit TOTP secret, encrypts it with AES-256-GCM (`nonce || ct`),
    /// and returns `(encrypted_blob, otpauth_uri, raw_secret_bytes)`.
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

    /// Encrypts raw TOTP secret bytes with AES-256-GCM (`12-byte random nonce || ciphertext`).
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
        let mut mac = <HmacSha1 as Mac>::new_from_slice(secret).expect("HMAC accepts any key size");
        mac.update(&counter.to_be_bytes());
        let digest = mac.finalize().into_bytes();
        let offset = (digest[19] & 0x0F) as usize;
        let bin_code = (((digest[offset] & 0x7F) as u32) << 24)
            | ((digest[offset + 1] as u32) << 16)
            | ((digest[offset + 2] as u32) << 8)
            | (digest[offset + 3] as u32);
        format!("{:06}", bin_code % 1_000_000)
    }

    /// Verifies a 6-digit TOTP code with ±1 time-step (30s) clock-skew tolerance.
    pub fn verify_totp_code(&self, encrypted_secret: &[u8], code: &str) -> Result<bool, AppError> {
        let trimmed = code.trim();
        if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(false);
        }
        let secret = self.decrypt_totp_secret(encrypted_secret)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        for delta in [-30i64, 0, 30] {
            let ts = (now as i64 + delta).max(0) as u64;
            if Self::compute_totp_code(&secret, ts) == trimmed {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Redis Token Bucket rate limiter using an atomic Lua script.
    /// Returns `Ok(())` if a token was consumed, or `Err(AppError::TooManyRequests)` if exhausted.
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
        let allowed: i32 = script
            .key(format!("tessera:rl:{bucket_key}"))
            .arg(capacity)
            .arg(refill_per_sec)
            .arg(now_ms)
            .invoke_async(&mut conn)
            .await?;

        if allowed == 0 {
            return Err(AppError::TooManyRequests(format!(
                "rate limit exceeded for bucket '{bucket_key}'"
            )));
        }
        Ok(())
    }

    /// Issues a 256-bit rotating refresh token stored hashed (`SHA-256`) in Redis.
    pub async fn issue_refresh_token(
        &self,
        claims_payload: &JwtClaims,
    ) -> Result<String, AppError> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let token = hex::encode(raw);
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        let key = format!("tessera:refresh:{hash}");
        let serialized = serde_json::to_string(claims_payload)
            .map_err(|e| AppError::Internal(format!("serialize refresh session: {e}")))?;

        let mut conn = self.redis.clone();
        let _: () = conn
            .set_ex(&key, serialized, REFRESH_TOKEN_TTL_SECS)
            .await?;
        Ok(token)
    }

    /// Atomically rotates a refresh token via `GETDEL` (replay detection: a reused
    /// token immediately fails with 401 Unauthorized).
    pub async fn rotate_refresh_token(
        &self,
        old_token: &str,
    ) -> Result<(String, JwtClaims), AppError> {
        let hash = hex::encode(Sha256::digest(old_token.as_bytes()));
        let key = format!("tessera:refresh:{hash}");
        let mut conn = self.redis.clone();

        let existing: Option<String> = redis::cmd("GETDEL")
            .arg(&key)
            .query_async(&mut conn)
            .await?;

        let raw_json = existing
            .ok_or_else(|| AppError::Unauthorized("refresh token invalid or already rotated".into()))?;
        let claims: JwtClaims = serde_json::from_str(&raw_json)
            .map_err(|e| AppError::Internal(format!("deserialize refresh session: {e}")))?;

        let new_token = self.issue_refresh_token(&claims).await?;
        Ok((new_token, claims))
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

        let json = raw
            .ok_or_else(|| AppError::Unauthorized("WebSocket ticket expired, unknown, or already consumed".into()))?;
        serde_json::from_str(&json)
            .map_err(|e| AppError::Internal(format!("deserialize ws ticket: {e}")))
    }
}

/// Axum request extractor validating `Authorization: Bearer <EdDSA JWT>`.
#[derive(Debug, Clone)]
pub struct AuthenticatedUser(pub JwtClaims);

impl<S> FromRequestParts<S> for AuthenticatedUser
where
    S: Send + Sync,
    AuthService: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let auth_header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AppError::Unauthorized("missing Authorization header".into()))?;

        let token = auth_header
            .strip_prefix("Bearer ")
            .ok_or_else(|| AppError::Unauthorized("expected Bearer token".into()))?;

        let auth = AuthService::from_ref(state);
        let claims = auth.verify_access_token(token)?;
        Ok(AuthenticatedUser(claims))
    }
}

/// Resolves the `Secure` attribute for refresh cookies.
/// Explicit `true`/`1` or `false`/`0` wins; otherwise defaults to `is_prod`.
pub fn resolve_cookie_secure(is_prod: bool, cookie_secure_env: Option<&str>) -> bool {
    match cookie_secure_env.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("true") | Some("1") => true,
        Some("false") | Some("0") => false,
        _ => is_prod,
    }
}

/// Returns the effective `Secure` cookie flag from the current process environment.
pub fn cookie_secure_flag() -> bool {
    let raw = std::env::var("COOKIE_SECURE").ok();
    resolve_cookie_secure(is_production_env(), raw.as_deref())
}

/// Builds an `HttpOnly`, `SameSite=Strict`, `Path=/api/v1/auth` refresh cookie with explicit `Secure`.
pub fn build_refresh_cookie_with_secure(token: String, secure: bool) -> Cookie<'static> {
    Cookie::build((REFRESH_COOKIE_NAME, token))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/api/v1/auth")
        .secure(secure)
        .build()
}

/// Builds an `HttpOnly`, `SameSite=Strict`, `Path=/api/v1/auth` refresh cookie.
pub fn build_refresh_cookie(token: String) -> Cookie<'static> {
    build_refresh_cookie_with_secure(token, cookie_secure_flag())
}

/// Parses an Ed25519 private key from either PKCS#8 PEM text or a 64-char hex seed.
fn parse_ed25519_private_key(raw: &str) -> Result<SigningKey, AppError> {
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

fn parse_org_role(s: &str) -> OrgRole {
    match s {
        "ORG_OWNER" => OrgRole::OrgOwner,
        "ORG_ADMIN" => OrgRole::OrgAdmin,
        _ => OrgRole::Member,
    }
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "studio".to_string()
    } else {
        trimmed.to_string()
    }
}

// =============================================================================
// HTTP Handlers (`/api/v1/auth/*` & `/api/v1/ws-tickets`)
// =============================================================================

use crate::AppState;

/// `POST /api/v1/auth/register` — registers a new user, provisions an isolated
/// Organization + Default Workspace + Starter Scene + `main` Branch under FORCE RLS,
/// and issues Ed25519 JWT + rotating HttpOnly Refresh Cookie.
pub async fn register_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<RegisterRequest>,
) -> Result<(CookieJar, Json<LoginResponse>), AppError> {
    let display_name = req.display_name.trim();
    let email = req.email.trim().to_lowercase();
    let org_name = req.org_name.trim();

    if display_name.len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_NAME",
            message: "display_name must be at least 2 characters".into(),
        });
    }
    if !email.contains('@') || email.len() < 5 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_EMAIL",
            message: "valid email address is required".into(),
        });
    }
    if req.password.len() < 6 {
        return Err(AppError::BadRequest {
            code: "ERR_WEAK_PASSWORD",
            message: "password must be at least 6 characters".into(),
        });
    }
    if org_name.len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ORG_NAME",
            message: "org_name must be at least 2 characters".into(),
        });
    }

    state
        .auth
        .check_rate_limit(&format!("register:{email}"), 5, 0.2)
        .await?;

    let password_hash = AuthService::hash_password(&req.password)?;
    let user_id = Uuid::new_v4();
    let org_id = Uuid::new_v4();
    let workspace_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let base_slug = slugify(org_name);
    let org_slug = format!("{}-{}", base_slug, &org_id.to_string()[..6]);

    let mut tx = crate::db::begin_tenant_tx(&state.db, org_id, user_id).await?;

    let (created_at,): (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO users (id, email, display_name, password_hash, totp_enabled, status)
         VALUES ($1, $2, $3, $4, FALSE, 'ACTIVE')
         RETURNING created_at",
    )
    .bind(user_id)
    .bind(&email)
    .bind(display_name)
    .bind(&password_hash)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO organizations (id, name, slug, tier, status)
         VALUES ($1, $2, $3, 'PRO', 'ACTIVE')",
    )
    .bind(org_id)
    .bind(org_name)
    .bind(&org_slug)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO organization_members (org_id, user_id, role, status)
         VALUES ($1, $2, 'ORG_OWNER', 'ACTIVE')",
    )
    .bind(org_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO workspaces (id, org_id, name, slug, created_by)
         VALUES ($1, $2, 'Default Studio', 'default-studio', $3)",
    )
    .bind(workspace_id)
    .bind(org_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, user_id, role, can_approve_release, status)
         VALUES ($1, $2, $3, 'ADMIN', TRUE, 'ACTIVE')",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO scenes (id, org_id, workspace_id, name, slug, description, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(scene_id)
    .bind(org_id)
    .bind(workspace_id)
    .bind(format!("{org_name} — Hero Prototype v1"))
    .bind(format!("{base_slug}-hero-v1"))
    .bind("Starter 3D production scene provisioned automatically on studio registration.")
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    let (main_branch_id,): (Uuid,) = sqlx::query_as(
        "INSERT INTO scene_branches (org_id, scene_id, name, is_main, status, review_status, created_by)
         VALUES ($1, $2, 'main', TRUE, 'OPEN', 'WIP', $3)
         RETURNING id",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;

    crate::crud::create_initial_branch_snapshot(&mut tx, org_id, scene_id, main_branch_id, user_id)
        .await?;

    tx.commit().await?;

    let session_id = Uuid::new_v4();
    let access_token = state.auth.issue_access_token(
        user_id,
        org_id,
        session_id,
        OrgRole::OrgOwner,
        true,
        false,
        None,
    )?;
    let claims = state.auth.verify_access_token(&access_token)?;
    let refresh_token = state.auth.issue_refresh_token(&claims).await?;
    let jar = jar.add(build_refresh_cookie(refresh_token));

    Ok((
        jar,
        Json(LoginResponse {
            access_token,
            expires_in_seconds: ACCESS_TOKEN_TTL_SECS as u64,
            mfa_required: req.enable_mfa,
            mfa_verified: false,
            user: UserProfileDto {
                id: user_id,
                email,
                display_name: display_name.to_string(),
                totp_enabled: false,
                status: UserStatus::Active,
                created_at,
            },
        }),
    ))
}

/// `POST /api/v1/auth/login`
pub async fn login_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<LoginRequest>,
) -> Result<(CookieJar, Json<LoginResponse>), AppError> {
    state
        .auth
        .check_rate_limit(&format!("login:{}", req.email.to_lowercase()), 10, 0.5)
        .await?;

    let row: Option<(
        Uuid,
        String,
        String,
        String,
        Option<Vec<u8>>,
        bool,
        String,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, email, display_name, password_hash, totp_secret_enc, totp_enabled, status::text, created_at
         FROM fn_auth_lookup_user_by_email($1)",
    )
    .bind(&req.email)
    .fetch_optional(&state.db)
    .await?;

    let (user_id, email, display_name, password_hash, totp_secret_enc, totp_enabled, status_str, created_at) =
        row.ok_or_else(|| AppError::Unauthorized("invalid email or password".into()))?;

    if status_str != "ACTIVE" {
        return Err(AppError::Forbidden {
            code: "ERR_USER_NOT_ACTIVE",
            message: "user account is not active".into(),
        });
    }

    if !AuthService::verify_password(&req.password, &password_hash)? {
        return Err(AppError::Unauthorized("invalid email or password".into()));
    }

    // Resolve primary org membership via controlled SECURITY DEFINER helper under FORCE RLS
    let membership: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT org_id, org_role::text, can_approve_release
         FROM fn_auth_lookup_primary_org($1)",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;

    let (org_id, org_role, can_approve) = match membership {
        Some((oid, role_str, approve)) => (oid, parse_org_role(&role_str), approve),
        None => (Uuid::nil(), OrgRole::Member, false),
    };

    let mfa_required = totp_enabled || AuthService::is_mfa_mandatory(org_role, can_approve);
    let mut mfa_verified = false;
    let mut mfa_verified_at = None;

    if totp_enabled {
        let code = req
            .totp_code
            .as_deref()
            .ok_or_else(|| AppError::Forbidden {
                code: "ERR_MFA_REQUIRED",
                message: "TOTP MFA code is required".into(),
            })?;
        let enc = totp_secret_enc
            .as_deref()
            .ok_or_else(|| AppError::Internal("totp_enabled=true but secret missing".into()))?;
        if !state.auth.verify_totp_code(enc, code)? {
            return Err(AppError::Unauthorized("invalid TOTP MFA code".into()));
        }
        mfa_verified = true;
        mfa_verified_at = Some(Utc::now());
    }

    let session_id = Uuid::new_v4();
    let access_token = state.auth.issue_access_token(
        user_id,
        org_id,
        session_id,
        org_role,
        can_approve,
        mfa_verified,
        mfa_verified_at,
    )?;

    let claims = state.auth.verify_access_token(&access_token)?;
    let refresh_token = state.auth.issue_refresh_token(&claims).await?;
    let jar = jar.add(build_refresh_cookie(refresh_token));

    Ok((
        jar,
        Json(LoginResponse {
            access_token,
            expires_in_seconds: ACCESS_TOKEN_TTL_SECS as u64,
            mfa_required,
            mfa_verified,
            user: UserProfileDto {
                id: user_id,
                email,
                display_name,
                totp_enabled,
                status: UserStatus::Active,
                created_at,
            },
        }),
    ))
}

/// `POST /api/v1/auth/refresh` — rotates HttpOnly refresh cookie.
pub async fn refresh_handler(
    State(state): State<AppState>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<RefreshTokenResponse>), AppError> {
    let cookie = jar
        .get(REFRESH_COOKIE_NAME)
        .ok_or_else(|| AppError::Unauthorized("missing refresh cookie".into()))?;

    let (new_refresh, old_claims) = state.auth.rotate_refresh_token(cookie.value()).await?;
    let access_token = state.auth.issue_access_token(
        old_claims.sub,
        old_claims.org_id,
        old_claims.session_id,
        old_claims.org_role,
        old_claims.can_approve_release,
        old_claims.mfa_verified,
        old_claims.mfa_verified_at,
    )?;
    let jar = jar.add(build_refresh_cookie(new_refresh));
    Ok((
        jar,
        Json(RefreshTokenResponse {
            access_token,
            expires_in_seconds: ACCESS_TOKEN_TTL_SECS as u64,
        }),
    ))
}

/// `POST /api/v1/auth/mfa/enroll` — stores AES-256-GCM encrypted TOTP secret for current user.
pub async fn enroll_mfa_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<MfaEnrollResponse>, AppError> {
    let mut tx = crate::db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let (email,): (String,) = sqlx::query_as("SELECT email FROM users WHERE id = $1")
        .bind(claims.sub)
        .fetch_one(&mut *tx)
        .await?;

    let (encrypted, otpauth_uri, _raw) = state.auth.generate_totp_enrollment(&email)?;
    sqlx::query("UPDATE users SET totp_secret_enc = $1, updated_at = NOW() WHERE id = $2")
        .bind(&encrypted)
        .bind(claims.sub)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    Ok(Json(MfaEnrollResponse {
        otpauth_uri,
        recovery_codes: vec![],
    }))
}

/// `POST /api/v1/auth/mfa/verify` — verifies TOTP code and activates `totp_enabled = TRUE`.
pub async fn verify_mfa_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<MfaVerifyRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let mut tx = crate::db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let (enc,): (Option<Vec<u8>>,) =
        sqlx::query_as("SELECT totp_secret_enc FROM users WHERE id = $1")
            .bind(claims.sub)
            .fetch_one(&mut *tx)
            .await?;

    let enc = enc.ok_or_else(|| AppError::BadRequest {
        code: "ERR_MFA_NOT_ENROLLED",
        message: "user has not enrolled TOTP MFA".into(),
    })?;

    if !state.auth.verify_totp_code(&enc, &req.totp_code)? {
        return Err(AppError::Unauthorized("invalid TOTP code".into()));
    }

    sqlx::query(
        "UPDATE users SET totp_enabled = TRUE, totp_verified_at = NOW(), updated_at = NOW() WHERE id = $1",
    )
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(serde_json::json!({ "mfa_enabled": true })))
}

/// `POST /api/v1/ws-tickets` — issues a single-use 30-second WebSocket upgrade ticket in Redis.
pub async fn issue_ws_ticket_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<IssueWsTicketRequest>,
) -> Result<Json<IssueWsTicketResponse>, AppError> {
    state
        .auth
        .check_rate_limit(&format!("ws_ticket:{}", claims.sub), 30, 1.0)
        .await?;

    let mut tx = crate::db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    // Verify caller has access to target branch inside current tenant (RLS-enforced)
    let branch_exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM scene_branches WHERE org_id = $1 AND id = $2")
            .bind(claims.org_id)
            .bind(req.branch_id)
            .fetch_optional(&mut *tx)
            .await?;
    if branch_exists.is_none() {
        return Err(AppError::NotFound(format!("branch {} not found", req.branch_id)));
    }

    let (display_name,): (String,) =
        sqlx::query_as("SELECT display_name FROM users WHERE id = $1")
            .bind(claims.sub)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;

    let ticket = state
        .auth
        .issue_ws_ticket(&WsTicketPayload {
            user_id: claims.sub,
            org_id: claims.org_id,
            session_id: claims.session_id,
            branch_id: req.branch_id,
            display_name,
        })
        .await?;

    Ok(Json(IssueWsTicketResponse {
        ticket,
        expires_in_seconds: WS_TICKET_TTL_SECS,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_env_rejects_missing_jwt_or_totp_keys() {
        let valid_hex = "01".repeat(32);
        assert!(load_auth_keys_from_values(true, None, Some(&valid_hex)).is_err());
        assert!(load_auth_keys_from_values(true, Some("   "), Some(&valid_hex)).is_err());
        assert!(load_auth_keys_from_values(true, Some(&valid_hex), None).is_err());
        assert!(load_auth_keys_from_values(true, Some(&valid_hex), Some("")).is_err());
        assert!(load_auth_keys_from_values(true, Some(&valid_hex), Some(&valid_hex)).is_ok());
    }

    #[test]
    fn dev_env_allows_deterministic_fallback_keys() {
        let (sk1, aes1) = load_auth_keys_from_values(false, None, None).expect("dev fallback 1");
        let (sk2, aes2) = load_auth_keys_from_values(false, None, None).expect("dev fallback 2");
        assert_eq!(sk1.to_bytes(), sk2.to_bytes());
        assert_eq!(aes1, aes2);
    }

    #[test]
    fn parse_ed25519_key_accepts_pem_and_hex_and_rejects_invalid() {
        let seed = [0x42u8; 32];
        let expected = SigningKey::from_bytes(&seed);
        let hex_seed = hex::encode(seed);
        assert_eq!(
            parse_ed25519_private_key(&hex_seed).unwrap().to_bytes(),
            expected.to_bytes()
        );

        let der = expected.to_pkcs8_der().expect("encode pkcs8 der");
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_bytes());
        let escaped_pem = format!(
            "-----BEGIN PRIVATE KEY-----\\n{b64}\\n-----END PRIVATE KEY-----"
        );
        assert_eq!(
            parse_ed25519_private_key(&escaped_pem).unwrap().to_bytes(),
            expected.to_bytes()
        );

        assert!(parse_ed25519_private_key("not-valid").is_err());
        assert!(parse_ed25519_private_key("abcd").is_err());
    }

    #[test]
    fn resolve_cookie_secure_defaults_true_in_prod_and_respects_override() {
        assert!(resolve_cookie_secure(true, None));
        assert!(!resolve_cookie_secure(false, None));
        assert!(!resolve_cookie_secure(true, Some("false")));
        assert!(!resolve_cookie_secure(true, Some("0")));
        assert!(resolve_cookie_secure(false, Some("true")));
        assert!(resolve_cookie_secure(false, Some("1")));
        assert!(resolve_cookie_secure(true, Some("invalid")));

        let c_prod = build_refresh_cookie_with_secure("tok".into(), true);
        assert_eq!(c_prod.secure(), Some(true));
        assert_eq!(c_prod.http_only(), Some(true));
        let c_dev = build_refresh_cookie_with_secure("tok".into(), false);
        assert_eq!(c_dev.secure(), Some(false));
    }
}
