//! TESSERA v3.1 Modular Monolith Backend (`sync-server`).

pub mod auth;
pub mod collab;
pub mod db;
pub mod error;
pub mod governance;
pub mod merge;
pub mod s3;
pub mod telemetry;
pub mod uploads;

use crate::auth::AuthService;
use crate::collab::ws_hub::WsHub;
use crate::s3::S3Client;
use axum::extract::FromRef;
use axum::middleware;
use axum::routing::{get, post};
use axum::{Json, Router};
use sqlx::PgPool;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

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

/// Builds the full Axum HTTP + WebSocket router for `sync-server` with W3C `traceparent`
/// OpenTelemetry propagation middleware.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        // Auth, MFA, Refresh Rotation, & One-Time WS Tickets
        .route("/api/v1/auth/login", post(auth::login_handler))
        .route("/api/v1/auth/refresh", post(auth::refresh_handler))
        .route("/api/v1/auth/mfa/enroll", post(auth::enroll_mfa_handler))
        .route("/api/v1/auth/mfa/verify", post(auth::verify_mfa_handler))
        .route("/api/v1/ws-tickets", post(auth::issue_ws_ticket_handler))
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
        .layer(middleware::from_fn(telemetry::traceparent_middleware))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
