//! Axum middleware extractors and HTTP utility functions for authentication.
//!
//! Provides `AuthenticatedUser` (Bearer token extractor), refresh cookie builders,
//! cookie clearing helpers, Ed25519 key parsing, and org slug generation.

use crate::error::AppError;
use axum::extract::{ConnectInfo, FromRef, FromRequestParts};
use axum::http::header::{HeaderMap, AUTHORIZATION};
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Cookie, SameSite};
use ed25519_dalek::SigningKey;
use shared_protocol::rest::OrgRole;
use std::net::{IpAddr, SocketAddr};

use super::service::{parse_ed25519_private_key as _parse_ed25519_private_key, AuthService, JwtClaims};

// =============================================================================
// AuthenticatedUser Extractor
// =============================================================================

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

// =============================================================================
// Client IP Extraction (per-IP rate-limit bucket hardening)
// =============================================================================

/// Parses a single forwarded-IP candidate. Rejects oversized/garbage input and
/// only accepts syntactically valid IPv4/IPv6 addresses (optionally with port).
fn parse_ip_candidate(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip);
    }
    trimmed.parse::<SocketAddr>().ok().map(|sa| sa.ip())
}

/// Reads the first valid client IP from trusted proxy headers if present.
fn forwarded_client_ip(headers: &HeaderMap) -> Option<IpAddr> {
    if let Some(value) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for candidate in value.split(',') {
            if let Some(ip) = parse_ip_candidate(candidate) {
                return Some(ip);
            }
        }
    }
    headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_ip_candidate)
}

/// Returns `true` when `ip` belongs to a local/private network that commonly
/// fronts the service (loopback, RFC1918, ULA, link-local, unspecified).
fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_unspecified()
        }
    }
}

/// Resolves a bounded, validated client IP string for rate-limit bucket keys.
///
/// Uses the TCP peer address from `ConnectInfo<SocketAddr>` when available;
/// trusted local proxy peers may supply the first valid `X-Forwarded-For` /
/// `X-Real-IP` address. Falls back to the forwarding header only when peer
/// metadata is absent, and finally to `"unknown"`.
pub fn resolve_client_ip(peer: Option<IpAddr>, headers: &HeaderMap) -> String {
    if let Some(peer_ip) = peer {
        if is_trusted_proxy_ip(peer_ip) {
            if let Some(forwarded) = forwarded_client_ip(headers) {
                return forwarded.to_string();
            }
        }
        return peer_ip.to_string();
    }
    if let Some(forwarded) = forwarded_client_ip(headers) {
        return forwarded.to_string();
    }
    "unknown".to_string()
}

/// Axum extractor yielding a validated, bounded client IP key.
#[derive(Debug, Clone)]
pub struct ClientIp(pub String);

impl<S> FromRequestParts<S> for ClientIp
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        Ok(ClientIp(resolve_client_ip(peer, &parts.headers)))
    }
}

// =============================================================================
// Cookie Helpers
// =============================================================================

/// Resolves the `Secure` attribute for refresh cookies.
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
    resolve_cookie_secure(super::service::is_production_env(), raw.as_deref())
}

/// Builds an `HttpOnly`, `SameSite=Strict`, `Path=/api/v1/auth` refresh cookie with explicit `Secure`.
pub fn build_refresh_cookie_with_secure(token: String, secure: bool) -> Cookie<'static> {
    Cookie::build((super::service::REFRESH_COOKIE_NAME, token))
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

/// Builds a `Max-Age=0` removal cookie for the refresh token cookie.
pub fn clear_refresh_cookie() -> Cookie<'static> {
    let mut cookie = Cookie::build((super::service::REFRESH_COOKIE_NAME, ""))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/api/v1/auth")
        .secure(cookie_secure_flag())
        .build();
    cookie.make_removal();
    cookie
}

// =============================================================================
// Public utilities used by handlers
// =============================================================================

/// Parses an Ed25519 private key from either PKCS#8 PEM text or a 64-char hex seed.
pub fn parse_ed25519_private_key(raw: &str) -> Result<SigningKey, AppError> {
    _parse_ed25519_private_key(raw)
}

/// Convert organization name to URL-safe slug.
pub(super) fn slugify(input: &str) -> String {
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

pub(super) fn parse_org_role(s: &str) -> OrgRole {
    match s {
        "ORG_OWNER" => OrgRole::OrgOwner,
        "ORG_ADMIN" => OrgRole::OrgAdmin,
        _ => OrgRole::Member,
    }
}
