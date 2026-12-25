//! Integration & contract tests for authentication, MFA, sessions, password
//! reset and RBAC.
//!
//! The top section contains real executable tests that need no external
//! services. The `#[ignore]` tests below require live PostgreSQL + Redis
//! (`docker compose up -d`) and exercise the full HTTP handlers end-to-end.

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use data_encoding::BASE32_NOPAD;
use redis::AsyncCommands;
use serde_json::json;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    LoginRequest, LoginResponse, MfaEnrollResponse, OrgRole, PasswordResetCompleteRequest,
    PasswordResetRequest, PasswordResetTokenValidatedResponse, RegisterRequest,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use sync_server::auth::{
    canonicalize_email, clear_refresh_cookie, is_org_admin, require_org_role,
    resolve_production_env, totp_step_for_code, validate_email, validate_password_max_length,
    validate_password_policy, AuthService, JwtClaims, MAX_EMAIL_LENGTH, MAX_PASSWORD_BYTES,
    REFRESH_COOKIE_NAME,
};
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use sync_server::error::AppError;
use sync_server::s3::S3Client;
use sync_server::{build_router, AppState};
use tower::ServiceExt;
use uuid::Uuid;

// =============================================================================
// Executable (no external services) contract tests
// =============================================================================

fn claims_with_role(org_role: OrgRole) -> JwtClaims {
    JwtClaims {
        sub: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        org_role,
        can_approve_release: false,
        mfa_verified: false,
        mfa_verified_at: None,
        iat: 0,
        exp: usize::MAX,
    }
}

#[test]
fn rbac_org_role_helpers_enforce_allowlists() {
    let owner = claims_with_role(OrgRole::OrgOwner);
    let admin = claims_with_role(OrgRole::OrgAdmin);
    let member = claims_with_role(OrgRole::Member);

    assert!(is_org_admin(&owner));
    assert!(is_org_admin(&admin));
    assert!(!is_org_admin(&member));

    assert!(require_org_role(&owner, &[OrgRole::OrgOwner, OrgRole::OrgAdmin]).is_ok());
    assert!(require_org_role(&admin, &[OrgRole::OrgOwner, OrgRole::OrgAdmin]).is_ok());

    let err = require_org_role(&member, &[OrgRole::OrgOwner, OrgRole::OrgAdmin]).unwrap_err();
    assert_eq!(err.code(), "ERR_FORBIDDEN_ORG_ROLE");
    assert_eq!(err.status_code(), StatusCode::FORBIDDEN);
}

#[test]
fn email_canonicalization_and_password_caps_are_enforced() {
    assert_eq!(
        canonicalize_email("  Admin@Studio.COM \t"),
        "admin@studio.com"
    );
    assert_eq!(
        canonicalize_email("  Admin@Studio.COM "),
        canonicalize_email("admin@studio.com")
    );

    assert!(validate_email("ops@tessera.studio").is_ok());
    assert!(validate_email("missing-at-sign").is_err());
    let overlong_email = format!("{}@x.com", "a".repeat(MAX_EMAIL_LENGTH));
    assert!(validate_email(&overlong_email).is_err());

    assert!(validate_password_max_length(&"a".repeat(MAX_PASSWORD_BYTES)).is_ok());
    let too_long = "a".repeat(MAX_PASSWORD_BYTES + 1);
    assert_eq!(
        validate_password_max_length(&too_long).unwrap_err().code(),
        "ERR_PASSWORD_TOO_LONG"
    );
    assert_eq!(
        validate_password_policy(&too_long, 8).unwrap_err().code(),
        "ERR_PASSWORD_TOO_LONG"
    );
    assert_eq!(
        validate_password_policy("short", 8).unwrap_err().code(),
        "ERR_WEAK_PASSWORD"
    );
}

#[test]
fn production_env_defaults_to_fail_closed_in_release_build() {
    assert!(!resolve_production_env(false, None, None, None, None));
    assert!(resolve_production_env(true, None, None, None, None));
    assert!(resolve_production_env(
        true,
        Some("production"),
        None,
        None,
        Some("true")
    ));
    assert!(!resolve_production_env(
        true,
        None,
        None,
        None,
        Some("true")
    ));
    assert!(!resolve_production_env(
        true,
        Some("development"),
        None,
        None,
        None
    ));
}

#[test]
fn refresh_cookie_removal_sets_max_age_zero() {
    let cookie = clear_refresh_cookie();
    assert_eq!(cookie.name(), REFRESH_COOKIE_NAME);
    assert_eq!(cookie.value(), "");
    assert_eq!(cookie.max_age().map(|d| d.whole_seconds()), Some(0));
    assert_eq!(cookie.http_only(), Some(true));
    assert_eq!(cookie.path(), Some("/api/v1/auth"));
    let serialized = cookie.to_string().to_ascii_lowercase();
    assert!(serialized.contains("max-age=0"));
}

#[test]
fn totp_step_helper_handles_skew_and_rejects_invalid_codes() {
    let secret = b"JBSWY3DPEHPK3PXP";
    let now = 1_700_000_000u64;
    let step = (now / 30) as i64;
    let code = AuthService::compute_totp_code(secret, now);
    assert_eq!(totp_step_for_code(secret, &code, now), Some(step));
    assert_eq!(totp_step_for_code(secret, &format!(" {code} "), now), Some(step));
    assert_eq!(totp_step_for_code(secret, "12ab56", now), None);
    assert_eq!(totp_step_for_code(secret, "12345", now), None);

    let previous = AuthService::compute_totp_code(secret, now - 30);
    assert_eq!(totp_step_for_code(secret, &previous, now), Some(step - 1));
    let far = AuthService::compute_totp_code(secret, now + 120);
    assert_eq!(totp_step_for_code(secret, &far, now), None);
}

async fn forbidden_router_handler() -> Result<Json<serde_json::Value>, AppError> {
    Err(AppError::Forbidden {
        code: "ERR_MFA_ENROLLMENT_REQUIRED",
        message: "enrollment required".into(),
    })
}

#[tokio::test]
async fn auth_errors_render_stable_json_codes_through_router() {
    let app = Router::new().route("/test", get(forbidden_router_handler));
    let resp = app
        .oneshot(Request::builder().uri("/test").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["code"], "ERR_MFA_ENROLLMENT_REQUIRED");
}

// =============================================================================
// Helpers for live PostgreSQL + Redis tests
// =============================================================================

fn app_db_url() -> String {
    std::env::var("APP_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://tessera_app_role:change_me_app_password@127.0.0.1:5432/tessera_db".into()
    })
}

fn admin_db_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@127.0.0.1:5432/tessera_db".into())
}

fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into())
}

async fn setup_app_state() -> AppState {
    let app_pool = build_app_pool(&app_db_url(), 10)
        .await
        .expect("connect APP_DATABASE_URL as tessera_app_role");
    let redis_client = redis::Client::open(redis_url()).expect("redis url");
    let redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect redis");
    let auth = AuthService::new_ephemeral(redis.clone()).expect("init AuthService");
    let ws_hub = WsHub::new(redis);
    let s3 = S3Client::from_env().expect("S3Client::from_env");
    AppState {
        db: app_pool,
        auth,
        ws_hub,
        s3,
    }
}

async fn setup_admin_pool() -> PgPool {
    PgPoolOptions::new()
        .max_connections(5)
        .connect(&admin_db_url())
        .await
        .expect("connect DATABASE_URL for fixture seeding")
}

async fn seed_member_user(admin_pool: &PgPool, email: &str, password: &str) -> (Uuid, Uuid) {
    let org_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let password_hash = AuthService::hash_password(password).expect("hash password");
    let tag = &user_id.to_string()[..8];

    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash, totp_enabled, status)
         VALUES ($1, $2, 'Test Member', $3, FALSE, 'ACTIVE')",
    )
    .bind(user_id)
    .bind(email)
    .bind(&password_hash)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO organizations (id, name, slug, tier, status)
         VALUES ($1, $2, $3, 'PRO', 'ACTIVE')",
    )
    .bind(org_id)
    .bind(format!("Test Org {tag}"))
    .bind(format!("test-org-{tag}"))
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO organization_members (org_id, user_id, role, status)
         VALUES ($1, $2, 'MEMBER', 'ACTIVE')",
    )
    .bind(org_id)
    .bind(user_id)
    .execute(admin_pool)
    .await
    .unwrap();

    (org_id, user_id)
}

async fn request_with(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(cookie_value) = cookie {
        builder = builder.header(
            header::COOKIE,
            format!("{REFRESH_COOKIE_NAME}={cookie_value}"),
        );
    }
    let request_body = match body {
        Some(value) => Body::from(serde_json::to_vec(&value).unwrap()),
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(request_body).unwrap())
        .await
        .unwrap()
}

fn extract_cookie_value(resp: &axum::response::Response, name: &str) -> Option<String> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|raw| {
            let first = raw.split(';').next()?;
            let (key, value) = first.split_once('=')?;
            if key.trim() == name {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
}

// =============================================================================
// Register / MFA enrollment / Login replay tests
// =============================================================================

#[tokio::test]
#[ignore = "requires live PostgreSQL + Redis"]
async fn register_mfa_enrollment_login_replay_and_reenroll_protection() {
    let state = setup_app_state().await;
    let app = build_router(state.clone());
    let suffix = &Uuid::new_v4().to_string()[..8];
    let email = format!("owner-{suffix}@tessera.test");
    let password = format!("Tessera!{suffix}");

    let register = request_with(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        Some(serde_json::to_value(RegisterRequest {
            display_name: format!("Owner {suffix}"),
            email: email.clone(),
            password: password.clone(),
            org_name: format!("Studio {suffix}"),
            enable_mfa: false,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(register.status(), StatusCode::OK);
    let register_json: LoginResponse =
        serde_json::from_slice(&to_bytes(register.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(register_json.mfa_required, "org owner requires mandatory MFA");
    let bearer = register_json.access_token;

    // Login without TOTP enrollment must be refused for mandatory roles.
    let login_blocked = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: password.clone(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login_blocked.status(), StatusCode::FORBIDDEN);
    let blocked_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(login_blocked.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(blocked_json["code"], "ERR_MFA_ENROLLMENT_REQUIRED");

    // Enroll using the registration access token.
    let enroll = request_with(
        &app,
        "POST",
        "/api/v1/auth/mfa/enroll",
        Some(&bearer),
        None,
        None,
    )
    .await;
    assert_eq!(enroll.status(), StatusCode::OK);
    let enroll_json: MfaEnrollResponse =
        serde_json::from_slice(&to_bytes(enroll.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let secret_b32 = enroll_json
        .otpauth_uri
        .split("secret=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .expect("otpauth secret");
    let raw_secret = BASE32_NOPAD
        .decode(secret_b32.as_bytes())
        .expect("decode totp secret");

    // Verify current step (consumes the current step).
    let now = Utc::now().timestamp() as u64;
    let current_code = AuthService::compute_totp_code(&raw_secret, now);
    let verify = request_with(
        &app,
        "POST",
        "/api/v1/auth/mfa/verify",
        Some(&bearer),
        None,
        Some(json!({ "totp_code": current_code })),
    )
    .await;
    assert_eq!(verify.status(), StatusCode::OK);

    // Re-enrolling an already-enabled account is rejected.
    let re_enroll = request_with(
        &app,
        "POST",
        "/api/v1/auth/mfa/enroll",
        Some(&bearer),
        None,
        None,
    )
    .await;
    assert_eq!(re_enroll.status(), StatusCode::FORBIDDEN);
    let re_enroll_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(re_enroll.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(re_enroll_json["code"], "ERR_MFA_ALREADY_ENABLED");

    // Login with next-step code succeeds; replaying the same code is rejected.
    let next_code = AuthService::compute_totp_code(&raw_secret, now + 30);
    let login_ok = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: password.clone(),
            totp_code: Some(next_code.clone()),
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login_ok.status(), StatusCode::OK);

    let login_replay = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email,
            password,
            totp_code: Some(next_code),
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login_replay.status(), StatusCode::FORBIDDEN);
    let replay_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(login_replay.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(replay_json["code"], "ERR_TOTP_REPLAYED");
}

// =============================================================================
// Password reset flow tests
// =============================================================================

#[tokio::test]
#[ignore = "requires live PostgreSQL + Redis"]
async fn password_reset_verify_is_non_consuming_and_completion_revokes_sessions() {
    let state = setup_app_state().await;
    let admin_pool = setup_admin_pool().await;
    let app = build_router(state.clone());
    let suffix = &Uuid::new_v4().to_string()[..8];
    let email = format!("reset-{suffix}@tessera.test");
    let old_password = "OldPass123!";
    let new_password = "NewPass456!";
    let (_org_id, user_id) = seed_member_user(&admin_pool, &email, old_password).await;

    // Establish an active refresh session before the reset.
    let login_before = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: old_password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login_before.status(), StatusCode::OK);
    let old_cookie =
        extract_cookie_value(&login_before, REFRESH_COOKIE_NAME).expect("login refresh cookie");

    // Seed a known reset token directly in Redis (handlers persist only the hash).
    let raw_token = "a".repeat(64);
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));
    let key = format!("tessera:pwd_reset:{token_hash}");
    let redis_client = redis::Client::open(redis_url()).expect("redis url");
    let mut redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect redis");
    let payload = json!({ "user_id": user_id.to_string() }).to_string();
    let _: () = redis
        .set_ex(&key, payload, 900u64)
        .await
        .expect("seed reset token");

    // Request handler works for an existing active user (lookup via security-definer fn).
    let request = request_with(
        &app,
        "POST",
        "/api/v1/auth/password-reset/request",
        None,
        None,
        Some(serde_json::to_value(PasswordResetRequest {
            email: email.clone(),
        })
        .unwrap()),
    )
    .await;
    assert_eq!(request.status(), StatusCode::OK);

    // /verify is non-consuming: two calls both succeed.
    let verify_body = json!({ "token": raw_token });
    for _ in 0..2 {
        let verify = request_with(
            &app,
            "POST",
            "/api/v1/auth/password-reset/verify",
            None,
            None,
            Some(verify_body.clone()),
        )
        .await;
        assert_eq!(verify.status(), StatusCode::OK);
        let verify_json: PasswordResetTokenValidatedResponse = serde_json::from_slice(
            &to_bytes(verify.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert!(verify_json.valid_for_seconds > 0);
    }

    // Complete resets the password, revokes sessions and clears the refresh cookie.
    let complete = request_with(
        &app,
        "POST",
        "/api/v1/auth/password-reset/complete",
        None,
        None,
        Some(serde_json::to_value(PasswordResetCompleteRequest {
            token: raw_token.clone(),
            new_password: new_password.into(),
        })
        .unwrap()),
    )
    .await;
    assert_eq!(complete.status(), StatusCode::OK);
    let cleared = extract_cookie_value(&complete, REFRESH_COOKIE_NAME)
        .expect("clearing Set-Cookie header");
    assert!(cleared.is_empty());
    let complete_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(complete.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(complete_json["success"], true);

    // Previous refresh session is revoked.
    let refresh_old = request_with(
        &app,
        "POST",
        "/api/v1/auth/refresh",
        None,
        Some(&old_cookie),
        None,
    )
    .await;
    assert_eq!(refresh_old.status(), StatusCode::UNAUTHORIZED);

    // Consumed reset token cannot be replayed.
    let complete_again = request_with(
        &app,
        "POST",
        "/api/v1/auth/password-reset/complete",
        None,
        None,
        Some(serde_json::to_value(PasswordResetCompleteRequest {
            token: raw_token,
            new_password: new_password.into(),
        })
        .unwrap()),
    )
    .await;
    assert_eq!(complete_again.status(), StatusCode::UNAUTHORIZED);

    // Old password fails, new password succeeds.
    let old_login = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: old_password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(old_login.status(), StatusCode::UNAUTHORIZED);

    let new_login = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email,
            password: new_password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(new_login.status(), StatusCode::OK);
}

// =============================================================================
// Refresh rotation reuse detection & logout revocation
// =============================================================================

#[tokio::test]
#[ignore = "requires live PostgreSQL + Redis"]
async fn refresh_rotation_reuse_detection_and_logout_revocation() {
    let state = setup_app_state().await;
    let admin_pool = setup_admin_pool().await;
    let app = build_router(state.clone());
    let suffix = &Uuid::new_v4().to_string()[..8];
    let email = format!("session-{suffix}@tessera.test");
    let password = "SessionPass123!";
    let (_org_id, _user_id) = seed_member_user(&admin_pool, &email, password).await;

    let login = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let rt1 = extract_cookie_value(&login, REFRESH_COOKIE_NAME).expect("rt1");

    let refresh1 = request_with(
        &app,
        "POST",
        "/api/v1/auth/refresh",
        None,
        Some(&rt1),
        None,
    )
    .await;
    assert_eq!(refresh1.status(), StatusCode::OK);
    let rt2 = extract_cookie_value(&refresh1, REFRESH_COOKIE_NAME).expect("rt2");
    assert_ne!(rt1, rt2);

    // Reusing rt1 revokes the whole family, including rt2.
    let reuse = request_with(
        &app,
        "POST",
        "/api/v1/auth/refresh",
        None,
        Some(&rt1),
        None,
    )
    .await;
    assert_eq!(reuse.status(), StatusCode::UNAUTHORIZED);
    let refresh2 = request_with(
        &app,
        "POST",
        "/api/v1/auth/refresh",
        None,
        Some(&rt2),
        None,
    )
    .await;
    assert_eq!(refresh2.status(), StatusCode::UNAUTHORIZED);

    // Fresh login, verify session listing, then logout revokes token + clears cookie.
    let login2 = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email,
            password: password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(login2.status(), StatusCode::OK);
    let rt3 = extract_cookie_value(&login2, REFRESH_COOKIE_NAME).expect("rt3");
    let login2_json: LoginResponse =
        serde_json::from_slice(&to_bytes(login2.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let bearer = login2_json.access_token;

    let sessions = request_with(
        &app,
        "GET",
        "/api/v1/auth/sessions",
        Some(&bearer),
        None,
        None,
    )
    .await;
    assert_eq!(sessions.status(), StatusCode::OK);
    let sessions_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(sessions.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert!(sessions_json["count"].as_u64().unwrap_or(0) >= 1);

    let logout = request_with(
        &app,
        "DELETE",
        "/api/v1/auth/sessions",
        Some(&bearer),
        Some(&rt3),
        None,
    )
    .await;
    assert_eq!(logout.status(), StatusCode::OK);
    let cleared =
        extract_cookie_value(&logout, REFRESH_COOKIE_NAME).expect("logout clears cookie");
    assert!(cleared.is_empty());
    let logout_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(logout.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(logout_json["revoked"], true);

    let refresh3 = request_with(
        &app,
        "POST",
        "/api/v1/auth/refresh",
        None,
        Some(&rt3),
        None,
    )
    .await;
    assert_eq!(refresh3.status(), StatusCode::UNAUTHORIZED);
}

// =============================================================================
// Login rate-limit canonicalization & input caps
// =============================================================================

#[tokio::test]
#[ignore = "requires live PostgreSQL + Redis"]
async fn login_rate_limit_canonicalizes_email_and_caps_password_before_argon2() {
    let state = setup_app_state().await;
    let admin_pool = setup_admin_pool().await;
    let app = build_router(state.clone());
    let suffix = &Uuid::new_v4().to_string()[..8];
    let email = format!("limit-{suffix}@tessera.test");
    let password = "LimitPass123!";
    let (_org_id, _user_id) = seed_member_user(&admin_pool, &email, password).await;

    // >256-byte password rejected before Argon2id and before rate-limit consumption.
    let long_password = "a".repeat(MAX_PASSWORD_BYTES + 1);
    let long_pw_resp = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: email.clone(),
            password: long_password,
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(long_pw_resp.status(), StatusCode::BAD_REQUEST);
    let long_pw_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(long_pw_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(long_pw_json["code"], "ERR_PASSWORD_TOO_LONG");

    // >254-byte email rejected.
    let long_email = format!("{}@x.com", "a".repeat(MAX_EMAIL_LENGTH));
    let long_email_resp = request_with(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(serde_json::to_value(LoginRequest {
            email: long_email,
            password: password.into(),
            totp_code: None,
        })
        .unwrap()),
    )
    .await;
    assert_eq!(long_email_resp.status(), StatusCode::BAD_REQUEST);

    // Rotate whitespace/case variants: canonicalization must map all to one bucket.
    let variants = [
        format!(" {email}"),
        format!("{email} "),
        format!("  {}  ", email.to_uppercase()),
        format!("{}\t", email.to_lowercase()),
    ];
    let mut saw_rate_limit = false;
    let mut last_body = serde_json::Value::Null;
    for attempt in 0..11 {
        let variant = &variants[attempt % variants.len()];
        let resp = request_with(
            &app,
            "POST",
            "/api/v1/auth/login",
            None,
            None,
            Some(serde_json::to_value(LoginRequest {
                email: variant.clone(),
                password: "WrongPassword1!".into(),
                totp_code: None,
            })
            .unwrap()),
        )
        .await;
        let status = resp.status();
        last_body = serde_json::from_slice(
            &to_bytes(resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        if status == StatusCode::TOO_MANY_REQUESTS {
            saw_rate_limit = true;
            break;
        }
        assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {attempt} status");
    }
    assert!(saw_rate_limit, "11th canonicalized attempt must be rate limited");
    let message = last_body["message"].as_str().unwrap_or("");
    assert!(!message.contains(&email), "429 must not echo email: {message}");
    assert!(
        !message.contains("tessera:rl:"),
        "429 must not leak Redis key: {message}"
    );
}
