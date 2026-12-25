//! TESSERA v3.1 Modular Monolith Backend (`sync-server`).

use axum::body::Body;
use axum::extract::FromRef;
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, Method, Request};
use axum::middleware;
use axum::middleware::Next;
use axum::response::Response as AxumResponse;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use sqlx::PgPool;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

// =============================================================================
// Security Headers Middleware (SEC-06 fix)
// =============================================================================

/// OWASP-recommended security headers applied to every API response.
const SECURITY_HEADERS: [(&str, &str); 6] = [
    // Prevent clickjacking — never allow iframe embedding
    ("X-Frame-Options", "DENY"),
    // Prevent MIME-type sniffing
    ("X-Content-Type-Options", "nosniff"),
    // Legacy XSS filter disabled (redundant with CSP)
    ("X-XSS-Protection", "0"),
    // Strict HTTP referrer policy — no referrer leakage to third parties
    ("Referrer-Policy", "strict-origin-when-cross-origin"),
    // Content-Security-Policy: minimal — only frame-ancestors restriction
    (
        "Content-Security-Policy",
        "default-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
    ),
    // HTTPS upgrade for mixed-content safety
    (
        "Strict-Transport-Security",
        "max-age=31536000; includeSubDomains",
    ),
];

/// Axum middleware that injects security headers into every response.
async fn security_headers_middleware(
    req: Request<Body>,
    next: Next,
) -> Result<AxumResponse, AxumResponse> {
    let mut response = next.run(req).await;
    for (name, value) in &SECURITY_HEADERS {
        response
            .headers_mut()
            .insert(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
    }
    Ok(response)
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

/// Builds a strict allowlist CORS layer from `CORS_ALLOWED_ORIGINS`
/// (comma-separated, defaulting to `http://localhost:5173,http://127.0.0.1:5173`)
/// with `allow_credentials(true)` for rotating HttpOnly refresh cookies.
pub fn build_cors_layer() -> CorsLayer {
    let raw = std::env::var("CORS_ALLOWED_ORIGINS")
        .unwrap_or_else(|_| "http://localhost:5173,http://127.0.0.1:5173".to_string());
    let origins: Vec<HeaderValue> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|origin| origin.parse::<HeaderValue>().ok())
        .collect();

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
            post(governance::create_guest_link_handler),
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
        .route("/api/v1/audit-logs", get(governance::list_audit_logs_handler))
        .route(
            "/api/v1/audit-logs/verify",
            get(governance::verify_audit_chain_handler),
        )
        .route(
            "/api/v1/orgs/{org_id}/audit-logs/verify",
            post(governance::verify_org_audit_chain_handler),
        )
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(middleware::from_fn(telemetry::traceparent_middleware))
        .layer(build_cors_layer())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
