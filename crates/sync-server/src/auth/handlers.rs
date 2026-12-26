//! HTTP request handlers for all `/api/v1/auth/*` endpoints.

use crate::auth::{middleware::*, service::*};
use crate::db;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::Json;
use axum_extra::extract::cookie::CookieJar;
use chrono::{DateTime, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use redis::AsyncCommands;
use serde_json;
use sha2::{Digest, Sha256};
use shared_protocol::rest::*;
use uuid::Uuid;

/// Maximum accepted reset token length to bound Redis lookups.
const MAX_RESET_TOKEN_LEN: usize = 256;

/// Adds `Cache-Control: no-store` / `Pragma: no-cache` to token-bearing responses.
fn no_store_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers
}

fn totp_result_error(result: TotpCheckResult) -> AppError {
    match result {
        TotpCheckResult::InvalidCode => AppError::Forbidden {
            code: "ERR_TOTP_INVALID",
            message: "invalid TOTP code".into(),
        },
        TotpCheckResult::Replayed => AppError::Forbidden {
            code: "ERR_TOTP_REPLAYED",
            message: "TOTP code has already been used; wait for the next code".into(),
        },
        TotpCheckResult::Valid { .. } => AppError::Internal("unexpected TOTP state".into()),
    }
}

// =============================================================================
// Registration (`POST /api/v1/auth/register`)
// =============================================================================

type LoginUserRow = (
    Uuid,
    String,
    String,
    String,
    Option<Vec<u8>>,
    bool,
    String,
    DateTime<Utc>,
);
type RefreshContextRow = (
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<String>,
    Option<bool>,
);

/// Registers a new user, provisions an isolated Organization, Default Workspace,
/// Starter Scene, and `main` Branch under FORCE RLS, and issues an Ed25519 JWT
/// with a rotating HttpOnly Refresh Cookie.
pub async fn register_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    ClientIp(client_ip): ClientIp,
    Json(req): Json<RegisterRequest>,
) -> Result<(HeaderMap, CookieJar, Json<LoginResponse>), AppError> {
    let display_name = req.display_name.trim();
    let email = canonicalize_email(&req.email);
    let org_name = req.org_name.trim();

    if display_name.len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_NAME",
            message: "display_name must be at least 2 characters".into(),
        });
    }
    validate_email(&email)?;
    if email.len() < 5 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_EMAIL",
            message: "valid email address is required".into(),
        });
    }
    validate_password_policy(&req.password, MIN_PASSWORD_LENGTH_REGISTRATION)?;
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
    // Independent per-IP bucket so random emails cannot bypass registration lockout.
    state
        .auth
        .check_rate_limit(&format!("register_ip:{client_ip}"), 10, 0.2)
        .await?;

    let password_hash = AuthService::hash_password_async(&req.password).await?;
    let user_id = Uuid::new_v4();
    let org_id = Uuid::new_v4();
    let workspace_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let base_slug = slugify(org_name);
    let org_id_str = org_id.to_string();
    let org_id_suffix = org_id_str.get(..6).unwrap_or(org_id_str.as_str());
    let org_slug = format!("{base_slug}-{org_id_suffix}");

    let mut tx = db::begin_tenant_tx(&state.db, org_id, user_id).await?;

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
    let mfa_required = req.enable_mfa || AuthService::is_mfa_mandatory(OrgRole::OrgOwner, true);

    Ok((
        no_store_headers(),
        jar,
        Json(LoginResponse {
            access_token,
            expires_in_seconds: ACCESS_TOKEN_TTL_SECS as u64,
            mfa_required,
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

// =============================================================================
// Login (`POST /api/v1/auth/login`)
// =============================================================================

pub async fn login_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    ClientIp(client_ip): ClientIp,
    Json(req): Json<LoginRequest>,
) -> Result<(HeaderMap, CookieJar, Json<LoginResponse>), AppError> {
    // Canonicalize before rate limiting and SQL lookup so whitespace variants
    // cannot mint fresh brute-force buckets for the same account.
    let login_email = canonicalize_email(&req.email);
    validate_email(&login_email)?;
    validate_password_max_length(&req.password)?;

    state
        .auth
        .check_rate_limit(&format!("login:{login_email}"), 10, 0.5)
        .await?;
    // Independent per-IP bucket so random emails cannot bypass lockout.
    state
        .auth
        .check_rate_limit(&format!("login_ip:{client_ip}"), 30, 0.5)
        .await?;

    let row: Option<LoginUserRow> = sqlx::query_as(
        "SELECT id, email, display_name, password_hash, totp_secret_enc, totp_enabled, status::text, created_at
         FROM fn_auth_lookup_user_by_email($1)",
    )
    .bind(&login_email)
    .fetch_optional(&state.db)
    .await?;

    let Some((
        user_id,
        email,
        display_name,
        password_hash,
        totp_secret_enc,
        totp_enabled,
        status_str,
        created_at,
    )) = row
    else {
        // Equalize Argon2id timing for nonexistent accounts.
        let _ = AuthService::verify_password_async(&req.password, DUMMY_ARGON2ID_PHC_HASH).await;
        return Err(AppError::Unauthorized("invalid email or password".into()));
    };

    // Always verify the password before checking account status so inactive
    // accounts cannot be distinguished from wrong passwords.
    let password_ok = AuthService::verify_password_async(&req.password, &password_hash)
        .await
        .unwrap_or(false);
    if !password_ok || status_str != "ACTIVE" {
        return Err(AppError::Unauthorized("invalid email or password".into()));
    }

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

    let mfa_mandatory = AuthService::is_mfa_mandatory(org_role, can_approve);
    if mfa_mandatory && !totp_enabled {
        return Err(AppError::Forbidden {
            code: "ERR_MFA_ENROLLMENT_REQUIRED",
            message: "TOTP MFA enrollment is required before signing in to this account".into(),
        });
    }

    let mfa_required = totp_enabled || mfa_mandatory;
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

        let mut tx = db::begin_tenant_tx(&state.db, org_id, user_id).await?;
        let totp_result = state
            .auth
            .verify_and_consume_totp_in_tx(&mut tx, user_id, enc, code)
            .await?;
        match totp_result {
            TotpCheckResult::Valid { .. } => {
                tx.commit().await?;
                mfa_verified = true;
                mfa_verified_at = Some(Utc::now());
            }
            other => return Err(totp_result_error(other)),
        }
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
        no_store_headers(),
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

// =============================================================================
// Refresh (`POST /api/v1/auth/refresh`)
// =============================================================================

pub async fn refresh_handler(
    State(state): State<AppState>,
    jar: CookieJar,
) -> Result<(HeaderMap, CookieJar, Json<RefreshTokenResponse>), AppError> {
    let cookie = jar
        .get(REFRESH_COOKIE_NAME)
        .ok_or_else(|| AppError::Unauthorized("missing refresh cookie".into()))?;

    let token_hash = hex::encode(Sha256::digest(cookie.value().as_bytes()));
    state
        .auth
        .check_rate_limit(&format!("refresh:{token_hash}"), 20, 0.5)
        .await?;

    let (new_refresh, old_claims) = state.auth.rotate_refresh_token(cookie.value()).await?;

    // Revalidate current account/membership state from the database and issue
    // the new access token with fresh role / approval claims.
    let ctx: Option<RefreshContextRow> = sqlx::query_as(
        "SELECT user_status::text,
                org_role::text,
                can_approve_release,
                member_status::text,
                totp_enabled
         FROM fn_auth_lookup_refresh_context($1, $2)",
    )
    .bind(old_claims.sub)
    .bind(old_claims.org_id)
    .fetch_optional(&state.db)
    .await?;

    let Some((
        Some(user_status),
        Some(org_role_str),
        Some(can_approve),
        Some(member_status),
        Some(totp_enabled),
    )) = ctx
    else {
        let _ = state.auth.revoke_refresh_token(&new_refresh).await;
        return Err(AppError::Unauthorized(
            "session is no longer valid".into(),
        ));
    };

    if user_status != "ACTIVE" || member_status != "ACTIVE" {
        let _ = state.auth.revoke_refresh_token(&new_refresh).await;
        return Err(AppError::Unauthorized(
            "session is no longer valid".into(),
        ));
    }

    let fresh_org_role = parse_org_role(&org_role_str);
    // Enforce mandatory MFA against fresh DB state; never carry stale JWT
    // `mfa_verified` through a refresh when MFA is required but disabled.
    if AuthService::is_mfa_mandatory(fresh_org_role, can_approve) && !totp_enabled {
        let _ = state.auth.revoke_refresh_token(&new_refresh).await;
        return Err(AppError::Forbidden {
            code: "ERR_MFA_REQUIRED",
            message: "mandatory TOTP MFA is required for this account; session revoked".into(),
        });
    }

    let mfa_verified = old_claims.mfa_verified && totp_enabled;
    let mfa_verified_at = if mfa_verified {
        old_claims.mfa_verified_at
    } else {
        None
    };

    let access_token = state.auth.issue_access_token(
        old_claims.sub,
        old_claims.org_id,
        old_claims.session_id,
        fresh_org_role,
        can_approve,
        mfa_verified,
        mfa_verified_at,
    )?;
    let jar = jar.add(build_refresh_cookie(new_refresh));
    Ok((
        no_store_headers(),
        jar,
        Json(RefreshTokenResponse {
            access_token,
            expires_in_seconds: ACCESS_TOKEN_TTL_SECS as u64,
        }),
    ))
}

// =============================================================================
// MFA Enroll & Verify
// =============================================================================

pub async fn enroll_mfa_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<MfaEnrollResponse>, AppError> {
    state
        .auth
        .check_rate_limit(&format!("mfa_enroll:{}", claims.sub), 5, 0.1)
        .await?;

    let mut tx = db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let (email, totp_enabled): (String, bool) =
        sqlx::query_as("SELECT email, totp_enabled FROM users WHERE id = $1")
            .bind(claims.sub)
            .fetch_one(&mut *tx)
            .await?;

    if totp_enabled {
        return Err(AppError::Forbidden {
            code: "ERR_MFA_ALREADY_ENABLED",
            message: "TOTP MFA is already enabled for this account".into(),
        });
    }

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

pub async fn verify_mfa_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<MfaVerifyRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    state
        .auth
        .check_rate_limit(&format!("mfa_verify:{}", claims.sub), 5, 0.1)
        .await?;

    let mut tx = db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let (enc,): (Option<Vec<u8>>,) =
        sqlx::query_as("SELECT totp_secret_enc FROM users WHERE id = $1")
            .bind(claims.sub)
            .fetch_one(&mut *tx)
            .await?;

    let enc = enc.ok_or_else(|| AppError::BadRequest {
        code: "ERR_MFA_NOT_ENROLLED",
        message: "user has not enrolled TOTP MFA".into(),
    })?;

    let result = state
        .auth
        .verify_and_consume_totp_in_tx(&mut tx, claims.sub, &enc, &req.totp_code)
        .await?;
    match result {
        TotpCheckResult::Valid { .. } => {}
        other => return Err(totp_result_error(other)),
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

// =============================================================================
// WebSocket Tickets
// =============================================================================

pub async fn issue_ws_ticket_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<IssueWsTicketRequest>,
) -> Result<Json<IssueWsTicketResponse>, AppError> {
    state
        .auth
        .check_rate_limit(&format!("ws_ticket:{}", claims.sub), 30, 1.0)
        .await?;

    let mut tx = db::begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let branch_exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM scene_branches WHERE org_id = $1 AND id = $2")
            .bind(claims.org_id)
            .bind(req.branch_id)
            .fetch_optional(&mut *tx)
            .await?;
    if branch_exists.is_none() {
        return Err(AppError::NotFound(format!(
            "branch {} not found",
            req.branch_id
        )));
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

// =============================================================================
// Password Reset Flow
// =============================================================================

pub async fn request_password_reset_handler(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    Json(req): Json<PasswordResetRequest>,
) -> Result<Json<PasswordResetResponse>, AppError> {
    let email = canonicalize_email(&req.email);
    validate_email(&email)?;

    state
        .auth
        .check_rate_limit(&format!("password_reset:{email}"), 3, 0.1)
        .await?;
    state
        .auth
        .check_rate_limit(&format!("password_reset_ip:{client_ip}"), 20, 0.2)
        .await?;

    let result: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT id, status::text FROM fn_auth_lookup_for_password_reset($1)",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;

    // Always return success to prevent email enumeration attacks.
    if let Some((Some(uid), Some(status))) = result {
        if status == "ACTIVE" {
            let mut raw = [0u8; 32];
            OsRng.fill_bytes(&mut raw);
            let token = hex::encode(raw);

            let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
            let key = format!("tessera:pwd_reset:{token_hash}");
            let serialized = serde_json::json!({ "user_id": uid.to_string() });
            let mut conn = state.auth.redis.clone();
            let _: () = conn
                .set_ex(&key, serialized.to_string(), PASSWORD_RESET_TOKEN_TTL_SECS)
                .await?;

            // Never log the plaintext email address.
            tracing::info!(%uid, "password reset token issued");
        }
    }

    Ok(Json(PasswordResetResponse {
        message: "If the email exists, a reset token has been sent.".into(),
    }))
}

pub async fn verify_password_reset_token_handler(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    Json(req): Json<PasswordResetVerifyRequest>,
) -> Result<Json<PasswordResetTokenValidatedResponse>, AppError> {
    let trimmed = req.token.trim();
    if trimmed.len() < 8 || trimmed.len() > MAX_RESET_TOKEN_LEN {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_TOKEN",
            message: "reset token is invalid".into(),
        });
    }

    let hash = hex::encode(Sha256::digest(trimmed.as_bytes()));
    state
        .auth
        .check_rate_limit(&format!("password_reset_verify:{hash}"), 10, 0.2)
        .await?;
    state
        .auth
        .check_rate_limit(&format!("password_reset_verify_ip:{client_ip}"), 20, 0.2)
        .await?;

    let key = format!("tessera:pwd_reset:{hash}");
    let mut conn = state.auth.redis.clone();

    // Non-consuming check: /verify must not burn the single-use token.
    let raw: Option<String> = redis::cmd("GET")
        .arg(&key)
        .query_async(&mut conn)
        .await?;
    let pttl_ms: i64 = redis::cmd("PTTL")
        .arg(&key)
        .query_async(&mut conn)
        .await?;

    let Some(json_str) = raw else {
        return Err(AppError::Unauthorized(
            "reset token expired, invalid, or already used".into(),
        ));
    };
    if pttl_ms <= 0 {
        return Err(AppError::Unauthorized(
            "reset token expired, invalid, or already used".into(),
        ));
    }

    let payload: serde_json::Value = serde_json::from_str(&json_str)
        .map_err(|e| AppError::Internal(format!("deserialize pwd_reset: {e}")))?;
    let user_id: Uuid = payload["user_id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::Internal("corrupt pwd_reset redis entry".into()))?;

    let status_row: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT id, status::text FROM fn_auth_lookup_user_status_by_id($1)",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;

    match status_row {
        Some((Some(_), Some(status))) if status == "ACTIVE" => {}
        Some(_) => {
            return Err(AppError::Forbidden {
                code: "ERR_USER_NOT_ACTIVE",
                message: "account is not active".into(),
            });
        }
        None => {
            return Err(AppError::Unauthorized(
                "reset token expired, invalid, or already used".into(),
            ));
        }
    }

    let valid_for_seconds = (pttl_ms.max(1) as u64).div_ceil(1000);
    Ok(Json(PasswordResetTokenValidatedResponse {
        valid_for_seconds,
    }))
}

pub async fn complete_password_reset_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    ClientIp(client_ip): ClientIp,
    Json(req): Json<PasswordResetCompleteRequest>,
) -> Result<(CookieJar, Json<PasswordResetCompleteResponse>), AppError> {
    let trimmed = req.token.trim();
    if trimmed.len() < 8 || trimmed.len() > MAX_RESET_TOKEN_LEN {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_TOKEN",
            message: "reset token is invalid".into(),
        });
    }
    validate_password_policy(&req.new_password, MIN_PASSWORD_LENGTH_RESET)?;

    let hash = hex::encode(Sha256::digest(trimmed.as_bytes()));
    state
        .auth
        .check_rate_limit(&format!("password_reset_complete:{hash}"), 5, 0.1)
        .await?;
    state
        .auth
        .check_rate_limit(&format!("password_reset_complete_ip:{client_ip}"), 10, 0.1)
        .await?;

    let key = format!("tessera:pwd_reset:{hash}");
    let mut conn = state.auth.redis.clone();

    // Atomically consume the single-use reset token only at completion.
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(&key)
        .query_async(&mut conn)
        .await?;

    let json_str = raw.ok_or_else(|| {
        AppError::Unauthorized("reset token expired, invalid, or already used".into())
    })?;

    let payload: serde_json::Value = serde_json::from_str(&json_str)
        .map_err(|e| AppError::Internal(format!("deserialize pwd_reset: {e}")))?;
    let user_id: Uuid = payload["user_id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::Internal("corrupt pwd_reset redis entry".into()))?;

    let password_hash = AuthService::hash_password_async(&req.new_password).await?;

    let updated: Option<bool> =
        sqlx::query_scalar("SELECT fn_auth_complete_password_reset($1, $2)")
            .bind(user_id)
            .bind(&password_hash)
            .fetch_one(&state.db)
            .await?;
    if updated != Some(true) {
        return Err(AppError::Unauthorized(
            "password reset could not be completed".into(),
        ));
    }

    // Revoke every active refresh session and clear the browser refresh cookie.
    state.auth.revoke_all_sessions(user_id).await?;
    let jar = jar.add(clear_refresh_cookie());

    tracing::info!(%user_id, "password reset completed");
    Ok((jar, Json(PasswordResetCompleteResponse { success: true })))
}

// =============================================================================
// Session Management (`/api/v1/auth/sessions`)
// =============================================================================

/// `GET /api/v1/auth/sessions` — list all active sessions for current user.
pub async fn list_sessions_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<SessionListResponse>, AppError> {
    let sessions = state.auth.list_user_sessions(claims.sub).await?;
    let count = sessions.len();
    Ok(Json(SessionListResponse { sessions, count }))
}

/// `DELETE /api/v1/auth/sessions` — revoke current session (logout).
pub async fn revoke_current_session_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    AuthenticatedUser(_claims): AuthenticatedUser,
) -> Result<(CookieJar, Json<SessionRevokeResponse>), AppError> {
    if let Some(cookie) = jar.get(REFRESH_COOKIE_NAME) {
        state.auth.revoke_refresh_token(cookie.value()).await?;
    }
    let jar = jar.add(clear_refresh_cookie());
    Ok((
        jar,
        Json(SessionRevokeResponse {
            revoked: true,
            message: "session revoked".into(),
        }),
    ))
}

/// `DELETE /api/v1/auth/sessions/{session_id}` — revoke one of the caller's own
/// refresh sessions by its session id (clears cookie if it is the current session).
pub async fn revoke_session_by_id_handler(
    State(state): State<AppState>,
    jar: CookieJar,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(session_id): Path<Uuid>,
) -> Result<(CookieJar, Json<SessionRevokeResponse>), AppError> {
    let revoked = state
        .auth
        .revoke_user_session_by_id(claims.sub, session_id)
        .await?;
    if !revoked {
        return Err(AppError::NotFound(format!(
            "session {session_id} not found"
        )));
    }

    let jar = if claims.session_id == session_id {
        if let Some(cookie) = jar.get(REFRESH_COOKIE_NAME) {
            let _ = state.auth.revoke_refresh_token(cookie.value()).await;
        }
        jar.add(clear_refresh_cookie())
    } else {
        jar
    };

    Ok((
        jar,
        Json(SessionRevokeResponse {
            revoked: true,
            message: "session revoked".into(),
        }),
    ))
}
