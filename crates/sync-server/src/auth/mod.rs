//! Identity, Argon2id (64 MiB, 3 iter, 4 par), EdDSA (Ed25519) JWT (15m),
//! Rotating HttpOnly Refresh Cookies, AES-256-GCM Encrypted TOTP MFA,
//! Redis Token Bucket Rate Limiting, and One-Time 30s WebSocket Tickets.

// Domain-separated sub-modules
pub mod service;
pub mod middleware;
pub mod handlers;
pub mod rbac;

// =============================================================================
// Public API Re-exports (backwards-compatible)
// =============================================================================

pub use service::{
    ACCESS_TOKEN_TTL_SECS, REFRESH_TOKEN_TTL_SECS, WS_TICKET_TTL_SECS, REFRESH_COOKIE_NAME,
    PASSWORD_RESET_TOKEN_TTL_SECS, MAX_EMAIL_LENGTH, MAX_PASSWORD_BYTES, AuthService,
    JwtClaims, TotpCheckResult, WsTicketPayload, is_production_env, resolve_production_env,
    load_auth_keys_from_values, canonicalize_email, validate_email,
    validate_password_max_length, validate_password_policy, totp_step_for_code,
};
pub use middleware::{
    AuthenticatedUser, ClientIp, resolve_client_ip, resolve_cookie_secure, cookie_secure_flag,
    build_refresh_cookie_with_secure, build_refresh_cookie, clear_refresh_cookie,
    parse_ed25519_private_key,
};
pub use rbac::{
    is_org_admin, require_org_role, require_workspace_role, require_scene_workspace_role,
    require_branch_workspace_role, require_release_approver,
};

// Re-export handlers as top-level names for existing import paths in lib.rs
pub use handlers::{
    register_handler, login_handler, refresh_handler, enroll_mfa_handler, verify_mfa_handler,
    issue_ws_ticket_handler, request_password_reset_handler,
    verify_password_reset_token_handler, complete_password_reset_handler,
    list_sessions_handler, revoke_current_session_handler, revoke_session_by_id_handler,
};

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use ed25519_dalek::pkcs8::EncodePrivateKey;
    use ed25519_dalek::SigningKey;
    use shared_protocol::rest::OrgRole;
    use uuid::Uuid;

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

    #[test]
    fn clear_refresh_cookie_expires_immediately() {
        let cookie = clear_refresh_cookie();
        assert_eq!(cookie.name(), REFRESH_COOKIE_NAME);
        assert_eq!(cookie.value(), "");
        assert_eq!(cookie.max_age().map(|d| d.whole_seconds()), Some(0));
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(cookie.path(), Some("/api/v1/auth"));
        let serialized = cookie.to_string().to_ascii_lowercase();
        assert!(serialized.contains("max-age=0"), "serialized: {serialized}");
        assert!(serialized.contains("httponly"));
    }

    #[test]
    fn release_build_defaults_to_production_when_env_unset() {
        // Debug builds remain local-dev friendly when env is unset.
        assert!(!resolve_production_env(false, None, None, None, None));
        // Release builds fail closed when all env vars are unset.
        assert!(resolve_production_env(true, None, None, None, None));
        // Explicit production always wins, even with dev-key override.
        assert!(resolve_production_env(
            true,
            Some("production"),
            None,
            None,
            Some("true")
        ));
        assert!(resolve_production_env(
            false,
            None,
            Some(" PROD "),
            None,
            None
        ));
        // Explicit development/local env opts out of production mode.
        assert!(!resolve_production_env(
            true,
            Some("development"),
            None,
            None,
            None
        ));
        assert!(!resolve_production_env(
            true,
            None,
            Some("test"),
            None,
            None
        ));
        // Explicit ALLOW_DEV_AUTH_KEYS=true opts release builds out of fail-closed.
        assert!(!resolve_production_env(
            true,
            None,
            None,
            None,
            Some("true")
        ));
        assert!(resolve_production_env(
            true,
            None,
            None,
            None,
            Some("false")
        ));
        // Unknown values fail closed in release builds.
        assert!(resolve_production_env(
            true,
            Some("staging"),
            None,
            None,
            None
        ));
    }

    #[test]
    fn login_email_canonicalization_and_rate_limit_keys_are_stable() {
        let a = canonicalize_email("  Admin@Studio.COM \t");
        let b = canonicalize_email("admin@studio.com");
        assert_eq!(a, "admin@studio.com");
        assert_eq!(a, b);
        assert_eq!(
            AuthService::rate_limit_redis_key(&format!("login:{a}")),
            AuthService::rate_limit_redis_key(&format!("login:{b}"))
        );

        // Bounded hashed key, no raw email leakage.
        let key = AuthService::rate_limit_redis_key(&format!("login:{a}"));
        assert!(key.starts_with("tessera:rl:"));
        assert_eq!(key.len(), "tessera:rl:".len() + 64);
        assert!(!key.contains("admin@studio.com"));

        // email validation bounds.
        assert!(validate_email("a@b.co").is_ok());
        assert!(validate_email("not-an-email").is_err());
        assert!(validate_email("").is_err());
        let too_long = format!("{}@x.com", "a".repeat(MAX_EMAIL_LENGTH));
        assert!(validate_email(&too_long).is_err());
        let max_ok = format!("{}@x.com", "a".repeat(MAX_EMAIL_LENGTH - "@x.com".len()));
        assert_eq!(max_ok.len(), MAX_EMAIL_LENGTH);
        assert!(validate_email(&max_ok).is_ok());
    }

    #[test]
    fn password_length_cap_rejects_overlong_before_hashing() {
        let ok = "a".repeat(MAX_PASSWORD_BYTES);
        assert!(validate_password_max_length(&ok).is_ok());
        assert!(validate_password_policy(&ok, 8).is_ok());

        let too_long = "a".repeat(MAX_PASSWORD_BYTES + 1);
        let err = validate_password_max_length(&too_long).unwrap_err();
        assert_eq!(err.code(), "ERR_PASSWORD_TOO_LONG");
        assert_eq!(err.status_code(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            validate_password_policy(&too_long, 8).unwrap_err().code(),
            "ERR_PASSWORD_TOO_LONG"
        );

        // Multi-byte UTF-8 counts bytes, not characters.
        let multibyte = "é".repeat(MAX_PASSWORD_BYTES / 2 + 1);
        assert!(multibyte.len() > MAX_PASSWORD_BYTES);
        assert_eq!(
            validate_password_policy(&multibyte, 8).unwrap_err().code(),
            "ERR_PASSWORD_TOO_LONG"
        );

        assert_eq!(
            validate_password_policy("short", 8).unwrap_err().code(),
            "ERR_WEAK_PASSWORD"
        );
    }

    #[test]
    fn constant_time_eq_matches_only_identical_bytes() {
        assert!(service::constant_time_eq(b"123456", b"123456"));
        assert!(!service::constant_time_eq(b"123456", b"123457"));
        assert!(!service::constant_time_eq(b"123456", b"12345"));
        assert!(!service::constant_time_eq(b"", b"a"));
        assert!(service::constant_time_eq(b"", b""));
    }

    #[test]
    fn totp_step_verification_handles_skew_and_invalid_codes() {
        let secret = b"JBSWY3DPEHPK3PXP";
        let now = 1_700_000_000u64;
        let current_step = (now / 30) as i64;
        let code = AuthService::compute_totp_code(secret, now);
        assert_eq!(code.len(), 6);
        assert_eq!(service::totp_step_for_code(secret, &code, now), Some(current_step));

        // Trimming is accepted; malformed input is rejected before Argon2/TOTP.
        assert_eq!(
            service::totp_step_for_code(secret, &format!(" {code} "), now),
            Some(current_step)
        );
        assert_eq!(service::totp_step_for_code(secret, "12345", now), None);
        assert_eq!(service::totp_step_for_code(secret, "abcdef", now), None);
        assert_eq!(service::totp_step_for_code(secret, &format!("{}x", &code[..5]), now), None);

        // ±30s clock skew is accepted and resolves to the matching step.
        let prev_code = AuthService::compute_totp_code(secret, now - 30);
        assert_eq!(
            service::totp_step_for_code(secret, &prev_code, now),
            Some(current_step - 1)
        );
        let next_code = AuthService::compute_totp_code(secret, now + 30);
        assert_eq!(
            service::totp_step_for_code(secret, &next_code, now),
            Some(current_step + 1)
        );
        // Far-future code is rejected.
        let far_code = AuthService::compute_totp_code(secret, now + 120);
        assert_eq!(service::totp_step_for_code(secret, &far_code, now), None);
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
        assert!(require_org_role(&member, &[OrgRole::OrgOwner, OrgRole::OrgAdmin]).is_err());

        let err = require_org_role(&member, &[OrgRole::OrgOwner]).unwrap_err();
        assert_eq!(err.code(), "ERR_FORBIDDEN_ORG_ROLE");
        assert_eq!(err.status_code(), axum::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn totp_check_result_models_replay_and_invalid_states() {
        assert_eq!(
            TotpCheckResult::Valid { step: 42 },
            TotpCheckResult::Valid { step: 42 }
        );
        assert_ne!(
            TotpCheckResult::Valid { step: 42 },
            TotpCheckResult::Valid { step: 43 }
        );
        assert_ne!(TotpCheckResult::InvalidCode, TotpCheckResult::Replayed);
    }

    // Password Reset Unit Tests
    #[test]
    fn password_reset_token_ttl_is_set_correctly() {
        assert_eq!(PASSWORD_RESET_TOKEN_TTL_SECS, 900); // 15 minutes
    }

    #[test]
    fn password_hasher_produces_valid_argon2id_phc_string() {
        let hash = AuthService::hash_password("TestPass123!").expect("should hash");
        assert!(hash.starts_with("$argon2id$v=19$m="), "must be Argon2id PHC string");
    }

    #[test]
    fn verify_password_accepts_correct_password_and_rejects_wrong() {
        let hash = AuthService::hash_password("MySecureP4ss!").expect("hash should work");
        assert!(AuthService::verify_password("MySecureP4ss!", &hash).expect("verify ok"));
        assert!(!AuthService::verify_password("WrongPassword1!", &hash).expect("verify ok"));
    }

    #[test]
    fn compute_totp_code_produces_6_digit_string() {
        let secret = b"JBSWY3DPEHPK3PXP";
        let code = AuthService::compute_totp_code(secret, 1234567890);
        assert_eq!(code.len(), 6, "TOTP code must be 6 digits");
        assert!(code.chars().all(|c| c.is_ascii_digit()), "must be all digits");
    }

    #[test]
    fn password_reset_min_length_constants_are_correct() {
        assert_eq!(service::MIN_PASSWORD_LENGTH_REGISTRATION, 8);
        assert_eq!(service::MIN_PASSWORD_LENGTH_RESET, 8);
    }

    #[test]
    fn dummy_argon2_hash_is_valid_phc() {
        assert!(AuthService::verify_password(
            "tessera-timing-dummy-password",
            service::DUMMY_ARGON2ID_PHC_HASH
        )
        .expect("dummy hash parses"));
        assert!(!AuthService::verify_password(
            "wrong-password",
            service::DUMMY_ARGON2ID_PHC_HASH
        )
        .expect("dummy hash parses"));
    }
}
