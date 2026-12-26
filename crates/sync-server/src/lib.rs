#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! TESSERA v3.1 Modular Monolith Backend (`sync-server`).

use axum::body::Body;
use axum::extract::FromRef;
use axum::http::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, PRAGMA};
use axum::http::{HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::middleware;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use shared_protocol::rest::ApiErrorResponse;
use sqlx::PgPool;
use std::time::Duration;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::auth::is_production_env;

// =============================================================================
// Security Headers Middleware (SEC-06 fix)
// =============================================================================

/// OWASP-recommended security headers applied to every API response.
const SECURITY_HEADERS: [(HeaderName, HeaderValue); 5] = [
    // Prevent clickjacking — never allow iframe embedding
    (
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    ),
    // Prevent MIME-type sniffing
    (
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    ),
    // Legacy XSS filter disabled (redundant with CSP)
    (
        HeaderName::from_static("x-xss-protection"),
        HeaderValue::from_static("0"),
    ),
    // Strict HTTP referrer policy — never leak tokens/paths to third parties
    (
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    ),
    // Content-Security-Policy: minimal — only frame-ancestors restriction
    (
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    ),
];

/// Returns `true` when a response path must never be cached (tokens, reset
/// material, guest share links, and guest review payloads).
fn is_no_store_path(path: &str) -> bool {
    path == "/api/v1/auth"
        || path.starts_with("/api/v1/auth/")
        || path == "/api/v1/guest-reviews"
        || path.starts_with("/api/v1/guest-reviews/")
        || path == "/api/v1/ws-tickets"
        || path.starts_with("/api/v1/ws-tickets/")
        || path == "/api/v1/guest-links"
        || path.starts_with("/api/v1/guest-links/")
        || path.ends_with("/guest-links")
}

/// HSTS is emitted only in production (or when explicitly forced via
/// `ENABLE_HSTS=true`/`1`) so plain-HTTP local development is never pinned.
fn should_emit_hsts(is_prod: bool, enable_hsts_env: Option<&str>) -> bool {
    let forced = matches!(
        enable_hsts_env
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("true") | Some("1")
    );
    is_prod || forced
}

/// Axum middleware that injects security headers into every response.
///
/// `Strict-Transport-Security` is only emitted in production (or with explicit
/// `ENABLE_HSTS=true`) (`SA2-22`) so local HTTP development is not pinned to
/// HTTPS by the browser. Token/secret-bearing auth, guest-review, ticket, and
/// guest-link responses carry `Cache-Control: no-store` + `Pragma: no-cache`.
async fn security_headers_middleware(
    req: Request<Body>,
    next: Next,
) -> Result<AxumResponse, AxumResponse> {
    let no_store = is_no_store_path(req.uri().path());
    let enable_hsts = std::env::var("ENABLE_HSTS").ok();
    let emit_hsts = should_emit_hsts(is_production_env(), enable_hsts.as_deref());

    let mut response = next.run(req).await;
    for (name, value) in &SECURITY_HEADERS {
        response.headers_mut().insert(name.clone(), value.clone());
    }
    if emit_hsts {
        response.headers_mut().insert(
            HeaderName::from_static("strict-transport-security"),
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if no_store {
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
            .headers_mut()
            .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    }
    Ok(response)
}

/// Sane upper bound for a single HTTP request (excluding long-lived WebSocket
/// streams, whose upgrade response completes immediately).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Axum middleware enforcing a request timeout (`AUDIT-P2-10`).
async fn request_timeout_middleware(req: Request<Body>, next: Next) -> AxumResponse {
    match tokio::time::timeout(REQUEST_TIMEOUT, next.run(req)).await {
        Ok(response) => response,
        Err(_) => {
            let request_id =
                telemetry::current_request_id().unwrap_or_else(Uuid::new_v4);
            tracing::warn!(%request_id, "request timed out");
            let body = ApiErrorResponse {
                code: "ERR_REQUEST_TIMEOUT".to_string(),
                message: "request timed out".to_string(),
                request_id: Some(request_id),
            };
            (StatusCode::REQUEST_TIMEOUT, Json(body)).into_response()
        }
    }
}

pub mod auth;
pub mod collab;
pub mod crud;
pub mod db;
pub mod error;
pub mod governance;
pub mod merge;
pub mod resilience;
pub mod s3;
pub mod telemetry;
pub mod uploads;

use crate::auth::AuthService;
use crate::collab::ws_hub::WsHub;
use crate::s3::S3Client;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub auth: AuthService,
    pub ws_hub: WsHub,
    pub s3: S3Client,
}

impl FromRef<AppState> for AuthService {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "service": "tessera-sync-server",
        "status": "ok",
        "protocol_version": shared_protocol::PROTOCOL_VERSION
    }))
}

fn is_localhost_origin(lowercase_origin: &str) -> bool {
    lowercase_origin.starts_with("http://localhost")
        || lowercase_origin.starts_with("https://localhost")
        || lowercase_origin.starts_with("http://127.0.0.1")
        || lowercase_origin.starts_with("https://127.0.0.1")
        || lowercase_origin.starts_with("http://[::1]")
        || lowercase_origin.starts_with("https://[::1]")
}

/// Parses `CORS_ALLOWED_ORIGINS` into a strict allowlist.
///
/// In production the variable MUST be explicitly set, non-empty, contain only
/// valid `HeaderValue` origins, and must not be `*` or localhost defaults.
/// Invalid origins are rejected explicitly (never silently dropped).
fn parse_cors_origins(is_prod: bool, raw: Option<&str>) -> Result<Vec<HeaderValue>, String> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty());
    let raw = match raw {
        Some(value) => value.to_string(),
        None if is_prod => {
            return Err(
                "CORS_ALLOWED_ORIGINS must be explicitly set to a non-empty comma-separated allowlist in production"
                    .to_string(),
            );
        }
        None => "http://localhost:5173,http://127.0.0.1:5173".to_string(),
    };

    let mut origins = Vec::new();
    for part in raw.split(',').map(str::trim) {
        if part.is_empty() {
            continue;
        }
        if part == "*" {
            if is_prod {
                return Err(
                    "CORS_ALLOWED_ORIGINS must not contain wildcard '*' in production".into(),
                );
            }
            origins.push(HeaderValue::from_static("*"));
            continue;
        }
        if is_prod && is_localhost_origin(&part.to_ascii_lowercase()) {
            return Err(format!(
                "CORS_ALLOWED_ORIGINS must not use localhost origin '{part}' in production"
            ));
        }
        let remainder = part
            .strip_prefix("http://")
            .or_else(|| part.strip_prefix("https://"))
            .ok_or_else(|| {
                format!("invalid origin '{part}' in CORS_ALLOWED_ORIGINS: must start with http:// or https://")
            })?;
        if remainder.is_empty()
            || remainder
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
        {
            return Err(format!(
                "invalid origin '{part}' in CORS_ALLOWED_ORIGINS: origin must be scheme://host[:port]"
            ));
        }
        let origin = part.parse::<HeaderValue>().map_err(|e| {
            format!("invalid origin '{part}' in CORS_ALLOWED_ORIGINS: {e}")
        })?;
        origins.push(origin);
    }
    if origins.is_empty() {
        return Err("CORS_ALLOWED_ORIGINS contains no valid origins".into());
    }
    Ok(origins)
}

/// Builds a strict allowlist CORS layer from `CORS_ALLOWED_ORIGINS`
/// (comma-separated, defaulting to `http://localhost:5173,http://127.0.0.1:5173`
/// in non-production) with `allow_credentials(true)` for rotating HttpOnly
/// refresh cookies. Fails fast on misconfiguration (`AUDIT-P2-11`).
pub fn build_cors_layer() -> Result<CorsLayer, String> {
    let raw = std::env::var("CORS_ALLOWED_ORIGINS").ok();
    let origins = parse_cors_origins(is_production_env(), raw.as_deref())?;
    Ok(cors_layer_from_origins(origins))
}

fn cors_layer_from_origins(origins: Vec<HeaderValue>) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            AUTHORIZATION,
            CONTENT_TYPE,
            ACCEPT,
            HeaderName::from_static("x-request-id"),
            HeaderName::from_static("traceparent"),
        ])
        .allow_credentials(true)
}

/// Builds the full Axum HTTP + WebSocket router for `sync-server` with W3C `traceparent`
/// OpenTelemetry propagation middleware and allowlist CORS.
pub fn build_router(state: AppState) -> Router {
    let cors_layer = match build_cors_layer() {
        Ok(layer) => layer,
        Err(message) => {
            tracing::error!(
                error = %message,
                "invalid CORS configuration; denying all cross-origin requests"
            );
            CorsLayer::new()
        }
    };
    Router::new()
        .route("/healthz", get(healthz))
        // Auth, Registration, MFA, Refresh Rotation, & One-Time WS Tickets
        .route("/api/v1/auth/register", post(auth::register_handler))
        .route("/api/v1/auth/login", post(auth::login_handler))
        .route("/api/v1/auth/refresh", post(auth::refresh_handler))
        .route("/api/v1/auth/mfa/enroll", post(auth::enroll_mfa_handler))
        .route("/api/v1/auth/mfa/verify", post(auth::verify_mfa_handler))
        // Password Reset Flow
        .route(
            "/api/v1/auth/password-reset/request",
            post(auth::request_password_reset_handler),
        )
        .route(
            "/api/v1/auth/password-reset/verify",
            post(auth::verify_password_reset_token_handler),
        )
        .route(
            "/api/v1/auth/password-reset/complete",
            post(auth::complete_password_reset_handler),
        )
        // Session Management
        .route(
            "/api/v1/auth/sessions",
            get(auth::list_sessions_handler).delete(auth::revoke_current_session_handler),
        )
        .route(
            "/api/v1/auth/sessions/{session_id}",
            delete(auth::revoke_session_by_id_handler),
        )
        .route("/api/v1/ws-tickets", post(auth::issue_ws_ticket_handler))
        // Core Multi-Tenant CRUD Domains (Organizations, Workspaces, Scenes, Branches, Spatial Annotations)
        .route(
            "/api/v1/organizations",
            get(crud::list_organizations_handler).post(crud::create_organization_handler),
        )
        .route(
            "/api/v1/workspaces",
            get(crud::list_workspaces_handler).post(crud::create_workspace_handler),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/members",
            get(crud::list_workspace_members_handler),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/members/{member_id}",
            patch(crud::update_workspace_member_handler),
        )
        .route(
            "/api/v1/scenes",
            get(crud::list_scenes_handler).post(crud::create_scene_handler),
        )
        .route(
            "/api/v1/scenes/{sid}",
            patch(crud::update_scene_handler).delete(crud::delete_scene_handler),
        )
        .route(
            "/api/v1/branches",
            get(crud::list_branches_handler).post(crud::create_branch_handler),
        )
        .route(
            "/api/v1/branches/{bid}/snapshot",
            get(crud::get_branch_snapshot_handler),
        )
        .route(
            "/api/v1/branches/{bid}/active-asset",
            patch(crud::set_branch_active_asset_handler),
        )
        .route(
            "/api/v1/scenes/{sid}/branches",
            get(crud::list_scene_branches_handler).post(crud::create_scene_branch_handler),
        )
        .route(
            "/api/v1/spatial-annotations",
            get(crud::list_annotations_handler).post(crud::create_annotation_handler),
        )
        .route(
            "/api/v1/annotations/{aid}",
            patch(crud::update_annotation_handler),
        )
        .route(
            "/api/v1/branches/{bid}/annotations",
            get(crud::list_branch_annotations_handler).post(crud::create_branch_annotation_handler),
        )
        // Multipart S3 Asset Upload Sessions (`AC-09`)
        .route(
            "/api/v1/branches/{bid}/uploads/initiate",
            post(uploads::initiate_upload_handler),
        )
        .route(
            "/api/v1/uploads/{sid}/complete",
            post(uploads::complete_upload_handler),
        )
        // Real-Time Spatial WebSocket Hub
        .route("/ws/v1/branches/{branch_id}", get(collab::ws_hub::ws_branch_handler))
        // 3-Way Semantic Branch Merge Engine
        .route(
            "/api/v1/merge-requests",
            get(merge::engine::list_merge_requests_handler)
                .post(merge::engine::create_merge_request_handler),
        )
        .route(
            "/api/v1/merge-requests/{id}/merge",
            post(merge::engine::merge_branch_handler),
        )
        // Production Governance: 6-Gate Release, Bounded Override, Guest Links, Audit
        .route(
            "/api/v1/branches/{bid}/release-gate",
            get(governance::release_gate_handler),
        )
        .route(
            "/api/v1/branches/{bid}/release-approvals",
            post(governance::approve_release_handler),
        )
        .route(
            "/api/v1/asset-versions/{vid}/budget-override",
            post(governance::budget_override_handler),
        )
        .route(
            "/api/v1/branches/{bid}/guest-links",
            get(governance::list_guest_links_handler).post(governance::create_guest_link_handler),
        )
        .route(
            "/api/v1/guest-links/{lid}",
            delete(governance::revoke_guest_link_handler),
        )
        .route(
            "/api/v1/guest-reviews/branches/{bid}/asset",
            get(governance::guest_branch_asset_handler),
        )
        .route(
            "/api/v1/guest-reviews/{token}",
            get(governance::redeem_guest_link_handler),
        )
        .route(
            "/api/v1/guest-reviews/{token}/annotations",
            post(governance::create_guest_annotation_handler),
        )
        .route("/api/v1/audit-logs", get(governance::list_audit_logs_handler))
        .route(
            "/api/v1/audit-logs/verify",
            get(governance::verify_audit_chain_handler),
        )
        .route(
            "/api/v1/orgs/{org_id}/audit-logs/verify",
            post(governance::verify_org_audit_chain_handler),
        )
        .layer(TraceLayer::new_for_http().make_span_with(|req: &Request<Body>| {
            let route = telemetry::route_template_for_request(req);
            let request_id = req
                .headers()
                .get(telemetry::REQUEST_ID_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-");
            tracing::info_span!(
                "http_trace",
                request_id = %request_id,
                http.method = %req.method(),
                http.route = %route
            )
        }))
        .layer(middleware::from_fn(request_timeout_middleware))
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(middleware::from_fn(telemetry::traceparent_middleware))
        .layer(cors_layer)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cors_origins_prod_requires_explicit_valid_non_local_origins() {
        assert!(parse_cors_origins(true, None).is_err());
        assert!(parse_cors_origins(true, Some("   ")).is_err());
        assert!(parse_cors_origins(true, Some("*")).is_err());
        assert!(parse_cors_origins(true, Some("http://localhost:5173")).is_err());
        assert!(parse_cors_origins(true, Some("https://127.0.0.1:8443")).is_err());
        assert!(parse_cors_origins(true, Some("https://app.tessera.studio, bad\norigin")).is_err());
        assert!(parse_cors_origins(true, Some("not-a-url")).is_err());
        assert!(parse_cors_origins(true, Some("https://app.tessera.studio/path")).is_err());
        assert!(parse_cors_origins(true, Some(", ,")).is_err());

        let origins = parse_cors_origins(true, Some("https://app.tessera.studio")).unwrap();
        assert_eq!(origins.len(), 1);
        assert_eq!(origins[0].to_str().unwrap(), "https://app.tessera.studio");
    }

    #[test]
    fn parse_cors_origins_dev_defaults_and_rejects_invalid_entries() {
        let origins = parse_cors_origins(false, None).unwrap();
        assert_eq!(origins.len(), 2);
        assert_eq!(origins[0].to_str().unwrap(), "http://localhost:5173");
        assert_eq!(origins[1].to_str().unwrap(), "http://127.0.0.1:5173");
        assert!(parse_cors_origins(false, Some("http://localhost:5173\nbad")).is_err());
    }

    #[test]
    fn hsts_is_only_emitted_in_production_or_when_explicitly_enabled() {
        assert!(!should_emit_hsts(false, None));
        assert!(!should_emit_hsts(false, Some("false")));
        assert!(!should_emit_hsts(false, Some("0")));
        assert!(should_emit_hsts(true, None));
        assert!(should_emit_hsts(true, Some("false")));
        assert!(should_emit_hsts(false, Some("true")));
        assert!(should_emit_hsts(false, Some(" TRUE ")));
        assert!(should_emit_hsts(false, Some("1")));
    }

    #[test]
    fn no_store_covers_auth_guest_review_ticket_and_guest_link_paths() {
        for path in [
            "/api/v1/auth/login",
            "/api/v1/auth",
            "/api/v1/guest-reviews/abc",
            "/api/v1/guest-reviews/branches/123/asset",
            "/api/v1/ws-tickets",
            "/api/v1/branches/123/guest-links",
            "/api/v1/guest-links/123",
        ] {
            assert!(is_no_store_path(path), "expected no-store for {path}");
        }
        for path in ["/healthz", "/api/v1/scenes", "/api/v1/audit-logs"] {
            assert!(!is_no_store_path(path), "unexpected no-store for {path}");
        }
    }
}
