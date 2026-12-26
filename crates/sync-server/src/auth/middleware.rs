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

/// Default trusted reverse-proxy hop count when `TRUSTED_PROXY_HOPS` is unset
/// or invalid. `0` ignores all forwarding headers (fail closed).
const DEFAULT_TRUSTED_PROXY_HOPS: usize = 0;

fn parse_trusted_proxy_hops(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_TRUSTED_PROXY_HOPS)
}

fn trusted_proxy_hops() -> usize {
    let raw = std::env::var("TRUSTED_PROXY_HOPS").ok();
    parse_trusted_proxy_hops(raw.as_deref())
}

/// Resolves the client IP from trusted proxy headers using a right-to-left
/// hop-count model. Returns `None` when `trusted_hops == 0`, when the chain is
/// shorter than `trusted_hops`, or when the selected hop is malformed, so
/// attacker-controlled leftmost `X-Forwarded-For` entries are never trusted.
fn forwarded_client_ip(headers: &HeaderMap, trusted_hops: usize) -> Option<IpAddr> {
    if trusted_hops == 0 {
        return None;
    }
    if let Some(value) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        return value
            .rsplit(',')
            .nth(trusted_hops - 1)
            .and_then(parse_ip_candidate);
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

fn resolve_client_ip_with_hops(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted_hops: usize,
) -> String {
    if let Some(peer_ip) = peer {
        if trusted_hops > 0 && is_trusted_proxy_ip(peer_ip) {
            if let Some(forwarded) = forwarded_client_ip(headers, trusted_hops) {
                return forwarded.to_string();
            }
        }
        return peer_ip.to_string();
    }
    "unknown".to_string()
}

/// Resolves a bounded, validated client IP string for rate-limit bucket keys.
///
/// Uses the TCP peer address from `ConnectInfo<SocketAddr>` as the default
/// identity. Forwarding headers (`X-Forwarded-For` / `X-Real-IP`) are honored
/// ONLY when `TRUSTED_PROXY_HOPS >= 1`, the TCP peer is a loopback/private
/// trusted proxy, and the selected right-to-left hop parses as a valid IP.
/// Falls back to the peer address, and finally to `"unknown"`.
pub fn resolve_client_ip(peer: Option<IpAddr>, headers: &HeaderMap) -> String {
    resolve_client_ip_with_hops(peer, headers, trusted_proxy_hops())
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with(name: &'static str, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, HeaderValue::from_str(value).expect("valid header value"));
        headers
    }

    fn ip(raw: &str) -> IpAddr {
        raw.parse::<IpAddr>().expect("valid test IP")
    }

    #[test]
    fn trusted_proxy_hops_defaults_to_zero_and_rejects_invalid_values() {
        assert_eq!(parse_trusted_proxy_hops(None), 0);
        assert_eq!(parse_trusted_proxy_hops(Some("")), 0);
        assert_eq!(parse_trusted_proxy_hops(Some("0")), 0);
        assert_eq!(parse_trusted_proxy_hops(Some("-1")), 0);
        assert_eq!(parse_trusted_proxy_hops(Some("garbage")), 0);
        assert_eq!(parse_trusted_proxy_hops(Some(" 2 ")), 2);
        assert_eq!(parse_trusted_proxy_hops(Some("999")), 999);
    }

    #[test]
    fn zero_trusted_hops_ignores_forwarded_headers() {
        let headers = headers_with("x-forwarded-for", "203.0.113.7");
        let peer = Some(ip("127.0.0.1"));
        assert_eq!(resolve_client_ip_with_hops(peer, &headers, 0), "127.0.0.1");
        assert_eq!(forwarded_client_ip(&headers, 0), None);
    }

    #[test]
    fn one_trusted_hop_selects_rightmost_xff_entry_not_leftmost_spoof() {
        let headers = headers_with("x-forwarded-for", "1.2.3.4, 203.0.113.50");
        let loopback = Some(ip("127.0.0.1"));
        assert_eq!(
            resolve_client_ip_with_hops(loopback, &headers, 1),
            "203.0.113.50"
        );
    }

    #[test]
    fn two_trusted_hops_select_second_entry_from_right() {
        let headers = headers_with("x-forwarded-for", "198.51.100.9, 203.0.113.50, 10.0.0.7");
        let private_peer = Some(ip("10.1.0.5"));
        assert_eq!(
            resolve_client_ip_with_hops(private_peer, &headers, 2),
            "203.0.113.50"
        );
    }

    #[test]
    fn untrusted_peer_or_missing_peer_never_uses_forwarded_headers() {
        let headers = headers_with("x-forwarded-for", "203.0.113.50");
        let public_peer = Some(ip("8.8.8.8"));
        assert_eq!(
            resolve_client_ip_with_hops(public_peer, &headers, 2),
            "8.8.8.8"
        );
        assert_eq!(resolve_client_ip_with_hops(None, &headers, 2), "unknown");
    }

    #[test]
    fn short_or_malformed_xff_chain_falls_back_to_peer() {
        let short = headers_with("x-forwarded-for", "203.0.113.50");
        let loopback = Some(ip("127.0.0.1"));
        assert_eq!(resolve_client_ip_with_hops(loopback, &short, 2), "127.0.0.1");

        let malformed = headers_with("x-forwarded-for", "attacker-junk, not-an-ip");
        assert_eq!(
            resolve_client_ip_with_hops(loopback, &malformed, 1),
            "127.0.0.1"
        );
    }

    #[test]
    fn x_real_ip_is_used_only_behind_trusted_proxy() {
        let headers = headers_with("x-real-ip", "203.0.113.77");
        let loopback = Some(ip("127.0.0.1"));
        assert_eq!(
            resolve_client_ip_with_hops(loopback, &headers, 1),
            "203.0.113.77"
        );
        assert_eq!(resolve_client_ip_with_hops(loopback, &headers, 0), "127.0.0.1");
    }
}
