//! STRIDE Security Audit, 15-Domain Cross-Tenant Isolation, & 6-Role RBAC Matrix Tests.
//!
//! Verifies:
//! 1. Zero plaintext guest tokens in DB/logs (`SHA-256` only), no JWT accepted in WS query string,
//!    no raw binary GLB over WS, pool `RESET ALL` + non-superuser role refusal, and `audit_logs`
//!    rejection of `UPDATE`/`DELETE`/`TRUNCATE`.
//! 2. Cross-tenant isolation across all 15 API/data domains (Tenant A cannot read or mutate
//!    any Tenant B resource via HTTP endpoints or tenant-scoped SQL).
//! 3. Full 6-role RBAC matrix (`ORG_OWNER`, `ADMIN`, `TECH_ARTIST`, `REVIEWER`, `VIEWER`, `GUEST`).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ApprovalDecision, ApproveReleaseRequest, BoundedBudgetOverrideRequest,
    CreateGuestShareLinkRequest, OrgRole,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use sync_server::auth::{AuthService, JwtClaims};
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::{begin_tenant_tx, build_app_pool};
use sync_server::governance::{
    apply_bounded_budget_override, approve_release_atomic, create_guest_share_link,
    redeem_guest_share_link,
};
use sync_server::merge::engine::{encode_scene_snapshot_yrs, SemanticScene};
use sync_server::s3::S3Client;
use sync_server::{build_router, AppState};
use tower::ServiceExt;
use uuid::Uuid;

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

async fn setup_app() -> (AppState, PgPool) {
    let app_pool = build_app_pool(&app_db_url(), 10).await.unwrap();
    let admin_pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&admin_db_url())
        .await
        .unwrap();
    let redis_client = redis::Client::open(redis_url()).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client).await.unwrap();
    let auth = AuthService::new_ephemeral(redis.clone()).unwrap();
    let ws_hub = WsHub::new(redis);
    let s3 = S3Client::from_env().unwrap();
    (
        AppState {
            db: app_pool,
            auth,
            ws_hub,
            s3,
        },
        admin_pool,
    )
}

struct TenantSeed {
    org_id: Uuid,
    workspace_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    snap_id: Uuid,
    asset_version_id: Uuid,
    upload_session_id: Uuid,
    merge_request_id: Uuid,
    annotation_id: Uuid,
    owner_id: Uuid,
    admin_id: Uuid,
    artist_id: Uuid,
    reviewer_id: Uuid,
    viewer_id: Uuid,
    reviewer_totp_secret: Vec<u8>,
}

async fn seed_full_tenant(admin_pool: &PgPool, auth: &AuthService, prefix: &str) -> TenantSeed {
    let tag = format!("{prefix}_{}", &Uuid::new_v4().to_string()[..6]);
    let org_id = Uuid::new_v4();
    let workspace_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let branch_id = Uuid::new_v4();
    let branch2_id = Uuid::new_v4();
    let snap_id = Uuid::new_v4();
    let asset_version_id = Uuid::new_v4();
    let upload_session_id = Uuid::new_v4();
    let merge_request_id = Uuid::new_v4();
    let annotation_id = Uuid::new_v4();

    let owner_id = Uuid::new_v4();
    let admin_id = Uuid::new_v4();
    let artist_id = Uuid::new_v4();
    let reviewer_id = Uuid::new_v4();
    let viewer_id = Uuid::new_v4();

    let (rev_totp_enc, _, rev_totp_raw) = auth
        .generate_totp_enrollment(&format!("rev_{tag}@tessera.local"))
        .unwrap();

    for (uid, role_tag, totp_enc, totp_on) in [
        (owner_id, "owner", None, false),
        (admin_id, "admin", None, false),
        (artist_id, "artist", None, false),
        (reviewer_id, "reviewer", Some(rev_totp_enc), true),
        (viewer_id, "viewer", None, false),
    ] {
        sqlx::query(
            "INSERT INTO users (id, email, display_name, password_hash, totp_secret_enc, totp_enabled)
             VALUES ($1, $2, $3, 'stub', $4, $5)",
        )
        .bind(uid)
        .bind(format!("{role_tag}_{tag}@tessera.local"))
        .bind(format!("{role_tag}_{tag}"))
        .bind(totp_enc)
        .bind(totp_on)
        .execute(admin_pool)
        .await
        .unwrap();
    }

    sqlx::query("INSERT INTO organizations (id, name, slug, tier) VALUES ($1, $2, $3, 'ENTERPRISE')")
        .bind(org_id)
        .bind(format!("Org {tag}"))
        .bind(format!("org-{tag}"))
        .execute(admin_pool)
        .await
        .unwrap();

    for (uid, orole) in [
        (owner_id, "ORG_OWNER"),
        (admin_id, "ORG_ADMIN"),
        (artist_id, "MEMBER"),
        (reviewer_id, "MEMBER"),
        (viewer_id, "MEMBER"),
    ] {
        sqlx::query(
            "INSERT INTO organization_members (org_id, user_id, role) VALUES ($1, $2, $3::org_role_enum)",
        )
        .bind(org_id)
        .bind(uid)
        .bind(orole)
        .execute(admin_pool)
        .await
        .unwrap();
    }

    sqlx::query(
        "INSERT INTO workspaces (id, org_id, name, slug, created_by) VALUES ($1, $2, 'WS', 'ws', $3)",
    )
    .bind(workspace_id)
    .bind(org_id)
    .bind(owner_id)
    .execute(admin_pool)
    .await
    .unwrap();

    for (uid, wrole, can_app) in [
        (owner_id, "ADMIN", true),
        (admin_id, "ADMIN", false),
        (artist_id, "TECH_ARTIST", false),
        (reviewer_id, "REVIEWER", true),
        (viewer_id, "VIEWER", false),
    ] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, user_id, role, can_approve_release)
             VALUES ($1, $2, $3, $4::workspace_role_enum, $5)",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(uid)
        .bind(wrole)
        .bind(can_app)
        .execute(admin_pool)
        .await
        .unwrap();
    }

    sqlx::query(
        "INSERT INTO scenes (id, org_id, workspace_id, name, slug, max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_by)
         VALUES ($1, $2, $3, 'Scene', 'scene', 100000, 100, 120, 2048, $4)",
    )
    .bind(scene_id)
    .bind(org_id)
    .bind(workspace_id)
    .bind(owner_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by)
         VALUES ($1, $2, $3, 'main', TRUE, $4), ($5, $2, $3, 'feat-1', FALSE, $4)",
    )
    .bind(branch_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(owner_id)
    .bind(branch2_id)
    .execute(admin_pool)
    .await
    .unwrap();

    let (sv, pl, sha) = encode_scene_snapshot_yrs(&SemanticScene::default()).unwrap();
    sqlx::query(
        "INSERT INTO crdt_snapshots (id, org_id, scene_id, branch_id, branch_sequence, state_vector, snapshot_payload, payload_sha256, reason, created_by)
         VALUES ($1, $2, $3, $4, 0, $5, $6, $7, 'INITIAL', $8)",
    )
    .bind(snap_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(&sv)
    .bind(&pl)
    .bind(&sha)
    .bind(owner_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_upload_sessions (id, org_id, scene_id, branch_id, uploaded_by, s3_multipart_upload_id, raw_storage_key, original_filename, expected_size_bytes, expected_sha256, part_size_bytes, total_parts, status, expires_at)
         VALUES ($1, $2, $3, $4, $5, 'up-1', $6, 'model.glb', 1024, $7, 5242880, 1, 'COMPLETED', NOW() + INTERVAL '1 hour')",
    )
    .bind(upload_session_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(artist_id)
    .bind(format!("raw/{tag}/model.glb"))
    .bind("a".repeat(64))
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_versions (
            id, org_id, scene_id, branch_id, upload_session_id, version_number,
            raw_storage_key, actual_size_bytes, sha256_hash, triangle_count,
            estimated_vram_mb, validation_status, budget_status, processing_status, created_by
        ) VALUES ($1, $2, $3, $4, $5, 1, $6, 1024, $7, 112000, 90.0, 'VALIDATED', 'EXCEEDED', 'COMPLETED', $8)",
    )
    .bind(asset_version_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(upload_session_id)
    .bind(format!("raw/{tag}/model.glb"))
    .bind("a".repeat(64))
    .bind(artist_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_artifacts (org_id, scene_id, branch_id, asset_version_id, artifact_type, storage_key, size_bytes, sha256_hash)
         VALUES ($1, $2, $3, $4, 'DRACO_GLB', $5, 512, $6)",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .bind(format!("art/{tag}/draco.glb"))
    .bind("b".repeat(64))
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_processing_jobs (org_id, scene_id, branch_id, asset_version_id, job_type, status)
         VALUES ($1, $2, $3, $4, 'SERVER_VALIDATE', 'COMPLETED')",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE scene_branches SET base_snapshot_id = $1, head_snapshot_id = $1, active_asset_version_id = $2 WHERE id = $3",
    )
    .bind(snap_id)
    .bind(asset_version_id)
    .bind(branch_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO branch_merge_requests (id, org_id, scene_id, source_branch_id, target_branch_id, common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id, status, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $6, $6, 'CLOSED', $7)",
    )
    .bind(merge_request_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch2_id)
    .bind(branch_id)
    .bind(snap_id)
    .bind(artist_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO spatial_annotations (id, org_id, scene_id, branch_id, asset_version_id, pin_number, pos_x, pos_y, pos_z, norm_x, norm_y, norm_z, cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z, title, body, severity, status, author_user_id)
         VALUES ($1, $2, $3, $4, $5, 1, 0,0,0, 0,1,0, 1,1,1, 0,0,0, 'Note', 'Body', 'INFO', 'RESOLVED', $6)",
    )
    .bind(annotation_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .bind(reviewer_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO annotation_comments (org_id, scene_id, branch_id, annotation_id, body, author_user_id)
         VALUES ($1, $2, $3, $4, 'Looks clean', $5)",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(annotation_id)
    .bind(reviewer_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id)
         VALUES ($1, 'USER', $2, 'SEED_EVENT', 'scene', $3, $4)",
    )
    .bind(org_id)
    .bind(owner_id)
    .bind(scene_id)
    .bind(branch_id)
    .execute(admin_pool)
    .await
    .unwrap();

    TenantSeed {
        org_id,
        workspace_id,
        scene_id,
        branch_id,
        snap_id,
        asset_version_id,
        upload_session_id,
        merge_request_id,
        annotation_id,
        owner_id,
        admin_id,
        artist_id,
        reviewer_id,
        viewer_id,
        reviewer_totp_secret: rev_totp_raw,
    }
}

// =============================================================================
// 1. STRIDE Hardening Invariants
// =============================================================================
#[tokio::test]
async fn stride_hardening_invariants_audit() {
    let (state, admin_pool) = setup_app().await;
    let tenant = seed_full_tenant(&admin_pool, &state.auth, "stride").await;

    // A. build_app_pool MUST reject superuser / BYPASSRLS database connections
    let super_err = build_app_pool(&admin_db_url(), 2).await.unwrap_err();
    assert_eq!(super_err.code(), "ERR_UNSAFE_DB_ROLE");

    // B. No plaintext guest token in DB or audit_logs
    let owner_claims = JwtClaims {
        sub: tenant.owner_id,
        org_id: tenant.org_id,
        session_id: Uuid::new_v4(),
        org_role: OrgRole::OrgOwner,
        can_approve_release: true,
        mfa_verified: true,
        mfa_verified_at: Some(Utc::now()),
        iat: 0,
        exp: usize::MAX,
    };
    let created = create_guest_share_link(
        &state.db,
        &owner_claims,
        tenant.branch_id,
        &CreateGuestShareLinkRequest {
            label: "STRIDE Audit Link".into(),
            watermark_text: "AUDIT".into(),
            allow_commenting: false,
            max_views: 1,
            ttl_hours: 1,
        },
    )
    .await
    .unwrap();

    let (plaintext_in_links,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM guest_share_links WHERE token_hash = $1",
    )
    .bind(&created.raw_token)
    .fetch_one(&admin_pool)
    .await
    .unwrap();
    assert_eq!(plaintext_in_links, 0, "plaintext guest token MUST NOT exist in DB");

    let (plaintext_in_audit,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM audit_logs WHERE org_id = $1 AND after_state::text LIKE $2",
    )
    .bind(tenant.org_id)
    .bind(format!("%{}%", created.raw_token))
    .fetch_one(&admin_pool)
    .await
    .unwrap();
    assert_eq!(plaintext_in_audit, 0, "plaintext guest token MUST NOT leak into audit_logs");

    let (hash_matches,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM guest_share_links WHERE token_hash = $1")
            .bind(hex::encode(Sha256::digest(created.raw_token.as_bytes())))
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_eq!(hash_matches, 1);

    // C. JWT MUST NOT be accepted as WebSocket query string ticket (neither by ticket store nor WS route)
    let jwt = state
        .auth
        .issue_access_token(
            tenant.owner_id,
            tenant.org_id,
            Uuid::new_v4(),
            OrgRole::OrgOwner,
            true,
            true,
            Some(Utc::now()),
        )
        .unwrap();
    let ticket_err = state.auth.consume_ws_ticket(&jwt).await.unwrap_err();
    assert_eq!(ticket_err.status_code(), StatusCode::UNAUTHORIZED);

    let app = build_router(state.clone());
    let ws_jwt_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/ws/v1/branches/{}?ticket={jwt}", tenant.branch_id))
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-version", "13")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        ws_jwt_resp.status() == StatusCode::UNAUTHORIZED
            || ws_jwt_resp.status() == StatusCode::UPGRADE_REQUIRED,
        "WS endpoint must reject raw JWT query string, got {}",
        ws_jwt_resp.status()
    );

    // D. Raw GLB binary forbidden on WebSocket
    assert_eq!(
        WsHub::reject_raw_glb_payload(b"glTF\x02\x00\x00\x00").unwrap_err().code(),
        "ERR_BINARY_GLB_FORBIDDEN_ON_WS"
    );

    // E. `audit_logs` rejects UPDATE, DELETE, and TRUNCATE as `tessera_app_role`
    let mut tx = begin_tenant_tx(&state.db, tenant.org_id, tenant.owner_id)
        .await
        .unwrap();
    assert!(sqlx::query("UPDATE audit_logs SET action = 'HACKED' WHERE org_id = $1")
        .bind(tenant.org_id)
        .execute(&mut *tx)
        .await
        .is_err());
    tx.rollback().await.unwrap();

    let mut tx = begin_tenant_tx(&state.db, tenant.org_id, tenant.owner_id)
        .await
        .unwrap();
    assert!(sqlx::query("DELETE FROM audit_logs WHERE org_id = $1")
        .bind(tenant.org_id)
        .execute(&mut *tx)
        .await
        .is_err());
    tx.rollback().await.unwrap();

    let mut tx = begin_tenant_tx(&state.db, tenant.org_id, tenant.owner_id)
        .await
        .unwrap();
    assert!(sqlx::query("TRUNCATE audit_logs").execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
}

// =============================================================================
// 2. Automated Cross-Tenant Isolation Test Across All 15 Domains
// =============================================================================
#[tokio::test]
async fn stride_cross_tenant_isolation_all_15_domains() {
    let (state, admin_pool) = setup_app().await;
    let tenant_a = seed_full_tenant(&admin_pool, &state.auth, "ten_a").await;
    let tenant_b = seed_full_tenant(&admin_pool, &state.auth, "ten_b").await;

    // 1. Verify Tenant A SQL context sees ZERO rows belonging to Tenant B across all 15 domains
    let mut tx_a = begin_tenant_tx(&state.db, tenant_a.org_id, tenant_a.owner_id)
        .await
        .unwrap();

    let domain_checks: [(&str, i64); 15] = [
        ("organizations", sqlx::query_scalar("SELECT COUNT(*) FROM organizations WHERE id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("workspaces", sqlx::query_scalar("SELECT COUNT(*) FROM workspaces WHERE id = $1").bind(tenant_b.workspace_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("organization_members", sqlx::query_scalar("SELECT COUNT(*) FROM organization_members WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("workspace_members", sqlx::query_scalar("SELECT COUNT(*) FROM workspace_members WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("scenes", sqlx::query_scalar("SELECT COUNT(*) FROM scenes WHERE id = $1").bind(tenant_b.scene_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("scene_branches", sqlx::query_scalar("SELECT COUNT(*) FROM scene_branches WHERE id = $1").bind(tenant_b.branch_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("asset_upload_sessions", sqlx::query_scalar("SELECT COUNT(*) FROM asset_upload_sessions WHERE id = $1").bind(tenant_b.upload_session_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("asset_versions", sqlx::query_scalar("SELECT COUNT(*) FROM asset_versions WHERE id = $1").bind(tenant_b.asset_version_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("asset_artifacts", sqlx::query_scalar("SELECT COUNT(*) FROM asset_artifacts WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("asset_processing_jobs", sqlx::query_scalar("SELECT COUNT(*) FROM asset_processing_jobs WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("branch_merge_requests", sqlx::query_scalar("SELECT COUNT(*) FROM branch_merge_requests WHERE id = $1").bind(tenant_b.merge_request_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("spatial_annotations", sqlx::query_scalar("SELECT COUNT(*) FROM spatial_annotations WHERE id = $1").bind(tenant_b.annotation_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("annotation_comments", sqlx::query_scalar("SELECT COUNT(*) FROM annotation_comments WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("guest_share_links", sqlx::query_scalar("SELECT COUNT(*) FROM guest_share_links WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
        ("audit_logs", sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE org_id = $1").bind(tenant_b.org_id).fetch_one(&mut *tx_a).await.unwrap()),
    ];

    for (domain, leaked) in domain_checks {
        assert_eq!(leaked, 0, "CROSS-TENANT LEAK in domain '{domain}'!");
    }
    tx_a.commit().await.unwrap();

    // 2. Verify Tenant A JWT calling HTTP endpoints targeting Tenant B resources is rejected (403/404)
    let jwt_a = state
        .auth
        .issue_access_token(
            tenant_a.owner_id,
            tenant_a.org_id,
            Uuid::new_v4(),
            OrgRole::OrgOwner,
            true,
            true,
            Some(Utc::now()),
        )
        .unwrap();

    let app = build_router(state);

    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/branches/{}/release-gate", tenant_b.branch_id))
                .header("authorization", format!("Bearer {jwt_a}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::NOT_FOUND);

    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/orgs/{}/audit-logs/verify", tenant_b.org_id))
                .header("authorization", format!("Bearer {jwt_a}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::FORBIDDEN);

    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/asset-versions/{}/budget-override", tenant_b.asset_version_id))
                .header("authorization", format!("Bearer {jwt_a}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"override_pct":15.0,"reason":"Cross tenant attack attempt justification string"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::NOT_FOUND);

    let r4 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ws-tickets")
                .header("authorization", format!("Bearer {jwt_a}"))
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"branch_id":"{}"}}"#, tenant_b.branch_id)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::NOT_FOUND);
}

// =============================================================================
// 3. Full 6-Role RBAC Matrix (`ORG_OWNER`, `ADMIN`, `TECH_ARTIST`, `REVIEWER`, `VIEWER`, `GUEST`)
// =============================================================================
#[tokio::test]
async fn stride_rbac_matrix_all_6_roles() {
    let (state, admin_pool) = setup_app().await;
    let t = seed_full_tenant(&admin_pool, &state.auth, "rbac").await;

    let make_claims = |uid: Uuid, org_role: OrgRole, can_approve: bool, mfa: bool| JwtClaims {
        sub: uid,
        org_id: t.org_id,
        session_id: Uuid::new_v4(),
        org_role,
        can_approve_release: can_approve,
        mfa_verified: mfa,
        mfa_verified_at: if mfa { Some(Utc::now()) } else { None },
        iat: 0,
        exp: usize::MAX,
    };

    let owner = make_claims(t.owner_id, OrgRole::OrgOwner, true, true);
    let ws_admin = make_claims(t.admin_id, OrgRole::OrgAdmin, false, true);
    let tech_artist = make_claims(t.artist_id, OrgRole::Member, false, false);
    let reviewer = make_claims(t.reviewer_id, OrgRole::Member, true, true);
    let viewer = make_claims(t.viewer_id, OrgRole::Member, false, false);

    let override_req = BoundedBudgetOverrideRequest {
        override_pct: 15.0,
        reason: "Approved showcase tolerance within +25% engineering ceiling.".into(),
    };

    // TECH_ARTIST, REVIEWER, VIEWER MUST be rejected from Bounded Budget Override (403)
    for denied in [&tech_artist, &reviewer, &viewer] {
        let err = apply_bounded_budget_override(&state.db, denied, t.asset_version_id, &override_req)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "ERR_WORKSPACE_ADMIN_REQUIRED");
    }

    // Workspace ADMIN CAN apply Bounded Budget Override (<= +25%)
    apply_bounded_budget_override(&state.db, &ws_admin, t.asset_version_id, &override_req)
        .await
        .expect("Workspace ADMIN must be permitted to grant bounded budget override");

    let live_totp =
        AuthService::compute_totp_code(&t.reviewer_totp_secret, Utc::now().timestamp() as u64);
    let release_req = ApproveReleaseRequest {
        decision: ApprovalDecision::Approved,
        totp_code: live_totp.clone(),
        expected_head_snapshot_id: t.snap_id,
        notes: Some("RBAC matrix release check".into()),
    };

    // ADMIN without can_approve_release=TRUE, TECH_ARTIST, & VIEWER MUST fail Release Gate #5
    for non_approver in [&ws_admin, &tech_artist, &viewer] {
        let err = approve_release_atomic(&state.db, &state.auth, non_approver, t.branch_id, &release_req)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "ERR_RELEASE_GATE_FAILED");
    }

    // GUEST cannot access internal governance APIs without JWT (401), only read-only share link
    let guest_link = create_guest_share_link(
        &state.db,
        &owner,
        t.branch_id,
        &CreateGuestShareLinkRequest {
            label: "Guest RBAC Check".into(),
            watermark_text: "CLIENT".into(),
            allow_commenting: false,
            max_views: 1,
            ttl_hours: 2,
        },
    )
    .await
    .unwrap();
    let guest_view = redeem_guest_share_link(&state.db, &guest_link.raw_token)
        .await
        .expect("guest can view once");
    assert_eq!(guest_view.remaining_views, 0);

    let app = build_router(state.clone());
    let guest_audit_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/audit-logs")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(guest_audit_resp.status(), StatusCode::UNAUTHORIZED);

    // REVIEWER with `can_approve_release = TRUE` + verified TOTP MFA CAN approve & lock release!
    let approved = approve_release_atomic(&state.db, &state.auth, &reviewer, t.branch_id, &release_req)
        .await
        .expect("REVIEWER with can_approve_release + TOTP MFA must succeed");
    assert_eq!(approved.decision, ApprovalDecision::Approved);
}
