//! Identity, Argon2id (64 MiB, 3 iter, 4 par), EdDSA (Ed25519) JWT (15m),
//! Rotating HttpOnly Refresh Cookies, AES-256-GCM Encrypted TOTP MFA,
//! Redis Token Bucket Rate Limiting, and One-Time 30s WebSocket Tickets.

// Domain-separated sub-modules
pub mod service;
pub mod middleware;
pub mod handlers;

// =============================================================================
// Public API Re-exports (backwards-compatible)
// =============================================================================

pub use service::{
    ACCESS_TOKEN_TTL_SECS, REFRESH_TOKEN_TTL_SECS, WS_TICKET_TTL_SECS, REFRESH_COOKIE_NAME,
    PASSWORD_RESET_TOKEN_TTL_SECS, AuthService, JwtClaims, WsTicketPayload,
    is_production_env, load_auth_keys_from_values,
};
pub use middleware::{
    AuthenticatedUser, resolve_cookie_secure, cookie_secure_flag,
    build_refresh_cookie_with_secure, build_refresh_cookie, parse_ed25519_private_key,
};

// Re-export handlers as top-level names for existing import paths in lib.rs
pub use handlers::{
    register_handler, login_handler, refresh_handler, enroll_mfa_handler, verify_mfa_handler,
    issue_ws_ticket_handler, request_password_reset_handler,
    verify_password_reset_token_handler, complete_password_reset_handler,
    list_sessions_handler, revoke_current_session_handler,
};

// Parse org role utility used by login handler (needs to be accessible)
// This is now in middleware::helpers module, but we keep it private within auth/

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::PasswordHasher;
    use base64::Engine as _;
    use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey};
    use ed25519_dalek::SigningKey;
    use rand::rngs::OsRng;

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
}
