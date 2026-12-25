//! Real Integration Tests for `sync-server` against local Docker PostgreSQL (`postgres-server`,
//! non-superuser `tessera_app_role`) and local Docker Redis (`tessera-redis`).
//!
//! Covers:
//! - `AC-01`: Exact-Match Distributed Node Locking (fencing token, idempotent acquire, renew,
//!   reject missing/expired/wrong-user/wrong-session/stale-token/spoofed-higher-token,
//!   lexicographical multi-node batch, WS raw GLB rejection, ephemeral zero-DB cursor path).
//! - `AC-05`: 6 Pre-Release Gates + 10-Step Atomic Release Finalization + Bounded Admin Budget
//!   Override (max +25%, reason >= 20 chars) + post-lock mutation blocking.
//! - `AC-06`: Pool `RESET ALL` hygiene, non-superuser role check, Argon2id (64 MiB, 3, 4),
//!   EdDSA 15m JWT, AES-256-GCM TOTP MFA, rotating refresh token replay rejection,
//!   Redis Token Bucket rate limit, single-use 30s WS tickets, and SHA-256 Guest Share Links
//!   with atomic `view_count`.
//! - `AC-07`: Off-transaction 3-Way Semantic Merge Engine (Transform, Material, Lighting,
//!   Delete-Modify, Hierarchy DAG Cycle, Asset Version Drift), conflict resolution, and
//!   `409 ERR_MERGE_HEAD_DRIFT` optimistic lock protection.
//! - `AC-08`: Offline CRDT idempotency (`client_op_id` + `payload_hash`), `409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH`,
//!   and `ReplayFromSequence` reconnect catch-up.

use chrono::Utc;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ApprovalDecision, ApproveReleaseRequest, BoundedBudgetOverrideRequest,
    ConflictResolutionEntry, ConflictResolutionStrategy, CreateGuestShareLinkRequest, OrgRole,
};
use shared_protocol::ws::{NodeLockProof, ReplayFromSequence, WsFrame, WsMessageType};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use std::collections::BTreeMap;
use sync_server::auth::{AuthService, JwtClaims, WsTicketPayload};
use sync_server::collab::locks::{acquire_node_lock, release_node_lock, renew_node_lock};
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::{begin_tenant_tx, build_app_pool};
use sync_server::error::AppError;
use sync_server::governance::{
    apply_bounded_budget_override, approve_release_atomic, create_guest_share_link,
    get_release_gate_evaluation, redeem_guest_share_link, verify_audit_chain,
};
use sync_server::merge::engine::{
    compute_three_way_diff, decode_scene_snapshot_yrs, encode_scene_snapshot_yrs, execute_merge,
    SemanticNode, SemanticScene,
};
use uuid::Uuid;
use yrs::{Doc, ReadTxn, StateVector, Text, Transact};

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

fn worker_db_url() -> String {
    std::env::var("WORKER_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://tessera_worker_role:change_me_worker_password@127.0.0.1:5432/tessera_db".into()
    })
}

async fn connect_worker_pool() -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect(&worker_db_url())
        .await
        .expect("connect WORKER_DATABASE_URL as tessera_worker_role")
}

async fn connect_test_stack() -> (PgPool, PgPool, AuthService, WsHub) {
    let app_pool = build_app_pool(&app_db_url(), 10)
        .await
        .expect("connect APP_DATABASE_URL as tessera_app_role");
    let admin_pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&admin_db_url())
        .await
        .expect("connect DATABASE_URL for fixture seeding");
    let redis_client = redis::Client::open(redis_url()).expect("redis url");
    let redis_conn = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect redis");
    let auth = AuthService::new_ephemeral(redis_conn.clone()).expect("init AuthService");
    let ws_hub = WsHub::new(redis_conn);
    (app_pool, admin_pool, auth, ws_hub)
}

struct TestFixture {
    org_id: Uuid,
    _workspace_id: Uuid,
    scene_id: Uuid,
    main_branch_id: Uuid,
    feat_branch_id: Uuid,
    user_admin: Uuid,
    user_artist: Uuid,
    base_snapshot_id: Uuid,
    asset_version_id: Uuid,
    admin_totp_secret: Vec<u8>,
}

/// Seeds an isolated organization, workspace, scene, 2 branches, initial Yrs snapshot,
/// and 1 asset version using the migrator connection (so tests run cleanly against FORCE RLS).
async fn seed_fixture(admin_pool: &PgPool, auth: &AuthService) -> TestFixture {
    let tag = &Uuid::new_v4().to_string()[..8];
    let org_id = Uuid::new_v4();
    let workspace_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let main_branch_id = Uuid::new_v4();
    let feat_branch_id = Uuid::new_v4();
    let user_admin = Uuid::new_v4();
    let user_artist = Uuid::new_v4();
    let base_snapshot_id = Uuid::new_v4();
    let asset_version_id = Uuid::new_v4();

    let (totp_enc, _uri, raw_totp_secret) = auth
        .generate_totp_enrollment(&format!("admin_{tag}@tessera.local"))
        .expect("totp gen");

    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash, totp_secret_enc, totp_enabled, totp_verified_at)
         VALUES ($1, $2, 'Lead Reviewer', 'stub', $3, TRUE, NOW()),
                ($4, $5, 'Tech Artist',   'stub', NULL, FALSE, NULL)",
    )
    .bind(user_admin)
    .bind(format!("admin_{tag}@tessera.local"))
    .bind(&totp_enc)
    .bind(user_artist)
    .bind(format!("artist_{tag}@tessera.local"))
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query("INSERT INTO organizations (id, name, slug, tier) VALUES ($1, $2, $3, 'ENTERPRISE')")
        .bind(org_id)
        .bind(format!("Org {tag}"))
        .bind(format!("org-{tag}"))
        .execute(admin_pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO organization_members (org_id, user_id, role)
         VALUES ($1, $2, 'ORG_OWNER'), ($1, $3, 'MEMBER')",
    )
    .bind(org_id)
    .bind(user_admin)
    .bind(user_artist)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO workspaces (id, org_id, name, slug, created_by)
         VALUES ($1, $2, 'Main Studio', 'main-studio', $3)",
    )
    .bind(workspace_id)
    .bind(org_id)
    .bind(user_admin)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, user_id, role, can_approve_release)
         VALUES ($1, $2, $3, 'ADMIN', TRUE), ($1, $2, $4, 'TECH_ARTIST', FALSE)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(user_admin)
    .bind(user_artist)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO scenes (id, org_id, workspace_id, name, slug, max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_by)
         VALUES ($1, $2, $3, 'Chassis EV', 'chassis-ev', 100000, 100, 120, 2048, $4)",
    )
    .bind(scene_id)
    .bind(org_id)
    .bind(workspace_id)
    .bind(user_admin)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by)
         VALUES ($1, $2, $3, 'main', TRUE, $4)",
    )
    .bind(main_branch_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(user_admin)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, parent_branch_id, created_by)
         VALUES ($1, $2, $3, 'feat-aero', FALSE, $4, $5)",
    )
    .bind(feat_branch_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(main_branch_id)
    .bind(user_artist)
    .execute(admin_pool)
    .await
    .unwrap();

    let (sv, payload, sha) = encode_scene_snapshot_yrs(&SemanticScene::default()).unwrap();
    sqlx::query(
        "INSERT INTO crdt_snapshots (id, org_id, scene_id, branch_id, branch_sequence, state_vector, snapshot_payload, payload_sha256, reason, created_by)
         VALUES ($1, $2, $3, $4, 0, $5, $6, $7, 'INITIAL', $8)",
    )
    .bind(base_snapshot_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(main_branch_id)
    .bind(&sv)
    .bind(&payload)
    .bind(&sha)
    .bind(user_admin)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_versions (
            id, org_id, scene_id, branch_id, version_number, raw_storage_key,
            actual_size_bytes, sha256_hash, triangle_count, vertex_count, draw_calls,
            max_texture_dimension, estimated_vram_mb, validation_status, budget_status,
            processing_status, created_by
        ) VALUES (
            $1, $2, $3, $4, 1, $5, 10485760, $6, 115000, 130000, 64, 2048, 95.0,
            'PENDING', 'EXCEEDED', 'PENDING', $7
        )",
    )
    .bind(asset_version_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(main_branch_id)
    .bind(format!("raw/{tag}/chassis.glb"))
    .bind("a".repeat(64))
    .bind(user_artist)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE scene_branches
         SET base_snapshot_id = $1, head_snapshot_id = $1, active_asset_version_id = $2
         WHERE id = $3",
    )
    .bind(base_snapshot_id)
    .bind(asset_version_id)
    .bind(main_branch_id)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE scene_branches
         SET base_snapshot_id = $1, head_snapshot_id = $1
         WHERE id = $2",
    )
    .bind(base_snapshot_id)
    .bind(feat_branch_id)
    .execute(admin_pool)
    .await
    .unwrap();

    TestFixture {
        org_id,
        _workspace_id: workspace_id,
        scene_id,
        main_branch_id,
        feat_branch_id,
        user_admin,
        user_artist,
        base_snapshot_id,
        asset_version_id,
        admin_totp_secret: raw_totp_secret,
    }
}

fn make_yrs_delta(label: &str) -> (Vec<u8>, String) {
    let doc = Doc::new();
    {
        let txt = doc.get_or_insert_text("ops");
        let mut txn = doc.transact_mut();
        txt.insert(&mut txn, 0, label);
    }
    let bytes = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let hash = hex::encode(Sha256::digest(&bytes));
    (bytes, hash)
}

// =============================================================================
// AC-01: Exact-Match Distributed Node Locking + Ephemeral/GLB Guard
// =============================================================================
#[tokio::test]
async fn ac01_exact_fencing_token_node_locking_and_ws_guards() {
    let (app_pool, admin_pool, auth, ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;

    let session_a = Uuid::new_v4();
    let session_b = Uuid::new_v4();
    let req_id = Uuid::new_v4();

    // 1. Acquire lock + verify idempotent re-acquire returns identical fencing_token
    let lock1 = acquire_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/wheel_fl",
        fx.user_artist,
        session_a,
        req_id,
    )
    .await
    .expect("first acquire");

    let lock1_idem = acquire_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/wheel_fl",
        fx.user_artist,
        session_a,
        req_id,
    )
    .await
    .expect("idempotent acquire");
    assert_eq!(lock1.fencing_token, lock1_idem.fencing_token);

    // 2. Another session cannot steal an active lock
    let steal_err = acquire_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/wheel_fl",
        fx.user_admin,
        session_b,
        Uuid::new_v4(),
    )
    .await
    .unwrap_err();
    assert_eq!(steal_err.code(), "ERR_NODE_LOCK_HELD");

    // 3. Renew heartbeat extends expiry
    let renewed_exp = renew_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/wheel_fl",
        fx.user_artist,
        session_a,
        lock1.fencing_token,
    )
    .await
    .expect("renew active lock");
    assert!(renewed_exp >= lock1.expires_at);

    // Acquire a second node to verify lexicographically ordered multi-node batch locking
    let lock2 = acquire_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/axle_front",
        fx.user_artist,
        session_a,
        Uuid::new_v4(),
    )
    .await
    .expect("acquire second node");
    assert!(lock2.fencing_token > lock1.fencing_token);

    let (delta, hash) = make_yrs_delta("move-wheel");

    // 4a. Reject missing lock
    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_a,
            1,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/nonexistent".into(),
                fencing_token: lock1.fencing_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 4b. Reject wrong user
    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_admin,
            session_a,
            2,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: lock1.fencing_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 4c. Reject wrong session
    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_b,
            3,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: lock1.fencing_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 4d. Reject stale lower token (< active)
    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_a,
            4,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: lock1.fencing_token - 1,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 4e. Reject spoofed HIGHER token (> active)
    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_a,
            5,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: lock1.fencing_token + 999,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 5. Valid exact-match multi-node batch (unsorted input -> sorted lexicographically internally)
    let ok = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_a,
            6,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[
                NodeLockProof {
                    node_uuid_path: "root/chassis/wheel_fl".into(),
                    fencing_token: lock1.fencing_token,
                },
                NodeLockProof {
                    node_uuid_path: "root/chassis/axle_front".into(),
                    fencing_token: lock2.fencing_token,
                },
            ],
        )
        .await
        .expect("exact match multi-node batch must succeed");
    assert_eq!(ok.branch_sequence, 1);

    // 6. Release lock -> subsequent mutation MUST fail
    release_node_lock(
        &app_pool,
        fx.org_id,
        fx.scene_id,
        fx.main_branch_id,
        "root/chassis/wheel_fl",
        fx.user_artist,
        session_a,
        lock1.fencing_token,
    )
    .await
    .expect("release lock");

    let err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_a,
            7,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: lock1.fencing_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "ERR_STALE_FENCING_TOKEN");

    // 7. Raw binary GLB payload rejected on WS + ephemeral cursor broadcasts with 0 DB writes
    let glb_err = WsHub::reject_raw_glb_payload(b"glTF\x02\x00\x00\x00").unwrap_err();
    assert_eq!(glb_err.code(), "ERR_BINARY_GLB_FORBIDDEN_ON_WS");

    let cursor_frame =
        WsFrame::new_ephemeral(WsMessageType::CursorMovement, 99, 0, b"{\"x\":1}".to_vec())
            .unwrap();
    ws_hub
        .handle_ephemeral_frame(fx.main_branch_id, &cursor_frame)
        .await
        .expect("ephemeral cursor broadcast");
}

// =============================================================================
// AC-05: 6 Pre-Release Gates + Bounded Override + 10-Step Atomic Finalization
// =============================================================================
#[tokio::test]
async fn ac05_six_release_gates_bounded_override_and_atomic_lock() {
    let (app_pool, admin_pool, auth, ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;

    let admin_claims = JwtClaims {
        sub: fx.user_admin,
        org_id: fx.org_id,
        session_id: Uuid::new_v4(),
        org_role: OrgRole::OrgOwner,
        can_approve_release: true,
        mfa_verified: true,
        mfa_verified_at: Some(Utc::now()),
        iat: 0,
        exp: usize::MAX,
    };

    // Add 1 OPEN BLOCKER annotation (fails Gate 4) & 1 OPEN MR targeting main (fails Gate 6)
    let blocker_id = Uuid::new_v4();
    let mr_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO spatial_annotations (
            id, org_id, scene_id, branch_id, asset_version_id, pin_number,
            pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
            cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
            title, body, severity, status, author_user_id
        ) VALUES ($1, $2, $3, $4, $5, 1, 0,0,0, 0,1,0, 3,2,3, 0,0,0, 'Intake Clip', 'Fix clipping', 'BLOCKER', 'OPEN', $6)",
    )
    .bind(blocker_id)
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.main_branch_id)
    .bind(fx.asset_version_id)
    .bind(fx.user_admin)
    .execute(&admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO branch_merge_requests (
            id, org_id, scene_id, source_branch_id, target_branch_id,
            common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id,
            status, created_by
        ) VALUES ($1, $2, $3, $4, $5, $6, $6, $6, 'OPEN', $7)",
    )
    .bind(mr_id)
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.feat_branch_id)
    .bind(fx.main_branch_id)
    .bind(fx.base_snapshot_id)
    .bind(fx.user_artist)
    .execute(&admin_pool)
    .await
    .unwrap();

    // Gate check: should fail 5 gates (only Gate 5 passes)
    let eval0 = get_release_gate_evaluation(&app_pool, &admin_claims, fx.main_branch_id)
        .await
        .expect("eval0");
    assert!(!eval0.all_passed);
    assert_eq!(eval0.passed_count, 1);

    // Bounded Admin Budget Override checks:
    // 1. > +25% MUST be rejected
    let over_err = apply_bounded_budget_override(
        &app_pool,
        &admin_claims,
        fx.asset_version_id,
        &BoundedBudgetOverrideRequest {
            override_pct: 30.0,
            reason: "This justification is definitely longer than twenty characters.".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(over_err.code(), "ERR_BUDGET_OVERRIDE_EXCEEDED");

    // 2. Reason < 20 chars MUST be rejected
    let short_err = apply_bounded_budget_override(
        &app_pool,
        &admin_claims,
        fx.asset_version_id,
        &BoundedBudgetOverrideRequest {
            override_pct: 20.0,
            reason: "Too short".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(short_err.code(), "ERR_OVERRIDE_REASON_TOO_SHORT");

    // 3. Valid +20% override (115k tris <= 120k allowed) succeeds & writes audit_logs
    apply_bounded_budget_override(
        &app_pool,
        &admin_claims,
        fx.asset_version_id,
        &BoundedBudgetOverrideRequest {
            override_pct: 20.0,
            reason: "Approved hero showcase vehicle tolerance for Q4 marketing launch.".into(),
        },
    )
    .await
    .expect("valid +20% bounded override");

    // Satisfy Gate 1 (VALIDATED) + Gate 2 (COMPLETED + verified artifact)
    sqlx::query(
        "UPDATE asset_versions
         SET validation_status = 'VALIDATED', processing_status = 'COMPLETED'
         WHERE id = $1",
    )
    .bind(fx.asset_version_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO asset_artifacts (org_id, scene_id, branch_id, asset_version_id, artifact_type, storage_key, size_bytes, sha256_hash, compression_codec)
         VALUES ($1, $2, $3, $4, 'DRACO_GLB', 'artifacts/chassis_draco.glb', 2048000, $5, 'draco')",
    )
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.main_branch_id)
    .bind(fx.asset_version_id)
    .bind("d".repeat(64))
    .execute(&admin_pool)
    .await
    .unwrap();

    // Resolve Gate 4 blocker, leaving ONLY Gate 6 open MR -> approval MUST still fail!
    sqlx::query("UPDATE spatial_annotations SET status = 'RESOLVED' WHERE id = $1")
        .bind(blocker_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let now_secs = Utc::now().timestamp() as u64;
    let live_totp = AuthService::compute_totp_code(&fx.admin_totp_secret, now_secs);

    let fail_gate6 = approve_release_atomic(
        &app_pool,
        &auth,
        &admin_claims,
        fx.main_branch_id,
        &ApproveReleaseRequest {
            decision: ApprovalDecision::Approved,
            totp_code: live_totp.clone(),
            expected_head_snapshot_id: fx.base_snapshot_id,
            notes: Some("Attempt with open MR".into()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(fail_gate6.code(), "ERR_RELEASE_GATE_FAILED");

    // Close Gate 6 MR -> all 6/6 gates now pass!
    sqlx::query("UPDATE branch_merge_requests SET status = 'CLOSED' WHERE id = $1")
        .bind(mr_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let eval6 = get_release_gate_evaluation(&app_pool, &admin_claims, fx.main_branch_id)
        .await
        .expect("eval6");
    assert!(eval6.all_passed);
    assert_eq!(eval6.passed_count, 6);

    // Execute 10-Step Atomic Release Finalization using a DISTINCT TOTP step so
    // multi-attempt tests never rely on same-step reuse.
    let next_step_totp =
        AuthService::compute_totp_code(&fx.admin_totp_secret, now_secs + 30);
    let approval = approve_release_atomic(
        &app_pool,
        &auth,
        &admin_claims,
        fx.main_branch_id,
        &ApproveReleaseRequest {
            decision: ApprovalDecision::Approved,
            totp_code: next_step_totp.clone(),
            expected_head_snapshot_id: fx.base_snapshot_id,
            notes: Some("Final Q4 sign-off".into()),
        },
    )
    .await
    .expect("all 6 gates passed -> atomic release lock succeeds");

    assert_eq!(approval.decision, ApprovalDecision::Approved);

    // Replaying the already-consumed TOTP step MUST be rejected (`AUDIT-P1-14`).
    // Uses the unlocked feature branch so TOTP replay is exercised before gate checks.
    let replay_err = approve_release_atomic(
        &app_pool,
        &auth,
        &admin_claims,
        fx.feat_branch_id,
        &ApproveReleaseRequest {
            decision: ApprovalDecision::Approved,
            totp_code: next_step_totp,
            expected_head_snapshot_id: fx.base_snapshot_id,
            notes: Some("Replay attempt".into()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(replay_err.code(), "ERR_TOTP_REPLAYED");

    // Verify branch is locked and subsequent CRDT mutation is rejected
    let (delta, hash) = make_yrs_delta("post-release-illegal-edit");
    let locked_err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            Uuid::new_v4(),
            10,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(locked_err.code(), "ERR_BRANCH_RELEASE_LOCKED");

    // Verify audit chain continuity across override + release approval events
    let audit_summary = verify_audit_chain(&app_pool, &admin_claims)
        .await
        .expect("verify audit chain");
    assert!(audit_summary.contiguous);
    assert!(audit_summary.hash_chain_valid);
    assert!(audit_summary.verified_events >= 2);
}

// =============================================================================
// AC-06: Pool RESET ALL Hygiene, Auth/MFA, Rate Limit, WS Ticket, & Guest Links
// =============================================================================
#[tokio::test]
async fn ac06_pool_hygiene_auth_mfa_ws_tickets_and_guest_links() {
    let (app_pool, admin_pool, auth, _ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;

    // 1. Pool hygiene: after a tenant tx commits and connection returns to pool,
    //    `after_release` RESET ALL ensures a fresh query sees 0 rows (no context bleed!)
    {
        let mut tx = begin_tenant_tx(&app_pool, fx.org_id, fx.user_admin)
            .await
            .unwrap();
        let (cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM scenes")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(cnt, 1);
        tx.commit().await.unwrap();
    }
    let (leaked_cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM scenes")
        .fetch_one(&app_pool)
        .await
        .unwrap();
    assert_eq!(leaked_cnt, 0, "after_release RESET ALL must prevent org_id bleed");

    // 2. Argon2id (64 MiB, 3 iter, 4 par) + EdDSA JWT + AES-256-GCM TOTP MFA
    let phc = AuthService::hash_password("TesseraStudio!2026").expect("argon2id hash");
    assert!(phc.contains("m=65536,t=3,p=4"));
    assert!(AuthService::verify_password("TesseraStudio!2026", &phc).unwrap());
    assert!(!AuthService::verify_password("wrong-password", &phc).unwrap());

    let session_id = Uuid::new_v4();
    let jwt = auth
        .issue_access_token(
            fx.user_admin,
            fx.org_id,
            session_id,
            OrgRole::OrgOwner,
            true,
            true,
            Some(Utc::now()),
        )
        .unwrap();
    let verified = auth.verify_access_token(&jwt).unwrap();
    assert_eq!(verified.sub, fx.user_admin);
    assert_eq!(verified.org_id, fx.org_id);
    assert!(AuthService::is_mfa_mandatory(OrgRole::OrgOwner, false));
    assert!(AuthService::is_mfa_mandatory(OrgRole::OrgAdmin, false));
    assert!(AuthService::is_mfa_mandatory(OrgRole::Member, true));
    assert!(!AuthService::is_mfa_mandatory(OrgRole::Member, false));

    // 3. Rotating Refresh Token: works once, replay rejected
    let rt1 = auth.issue_refresh_token(&verified).await.unwrap();
    let (rt2, _claims) = auth.rotate_refresh_token(&rt1).await.unwrap();
    assert_ne!(rt1, rt2);
    assert!(auth.rotate_refresh_token(&rt1).await.is_err());

    // 4. Redis Token Bucket Rate Limiter
    let bucket = format!("test_bucket_{}", Uuid::new_v4());
    auth.check_rate_limit(&bucket, 2, 0.0).await.expect("token 1");
    auth.check_rate_limit(&bucket, 2, 0.0).await.expect("token 2");
    let rl_err = auth.check_rate_limit(&bucket, 2, 0.0).await.unwrap_err();
    assert!(matches!(rl_err, AppError::TooManyRequests(_)));

    // 5. One-time 30s WebSocket ticket (GETDEL atomic consumption)
    let ticket = auth
        .issue_ws_ticket(&WsTicketPayload {
            user_id: fx.user_admin,
            org_id: fx.org_id,
            session_id,
            branch_id: fx.main_branch_id,
            display_name: "Lead Reviewer".into(),
        })
        .await
        .unwrap();
    let consumed = auth.consume_ws_ticket(&ticket).await.expect("first use succeeds");
    assert_eq!(consumed.branch_id, fx.main_branch_id);
    assert!(auth.consume_ws_ticket(&ticket).await.is_err(), "ticket replay must fail");

    // 6. Guest Share Links: 256-bit token, SHA-256 only in DB, atomic view_count <= max_views
    let created = create_guest_share_link(
        &app_pool,
        &verified,
        fx.main_branch_id,
        &CreateGuestShareLinkRequest {
            label: "External Client Review".into(),
            watermark_text: "CONFIDENTIAL - CLIENT A".into(),
            allow_commenting: true,
            max_views: 2,
            ttl_hours: 24,
        },
    )
    .await
    .expect("create guest link");
    assert_eq!(created.raw_token.len(), 64); // 256-bit hex

    // Confirm DB stores SHA-256 hash, NOT raw token
    let (stored_hash,): (String,) =
        sqlx::query_as("SELECT token_hash FROM guest_share_links WHERE id = $1")
            .bind(created.link.id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_ne!(stored_hash.trim(), created.raw_token);
    assert_eq!(
        stored_hash.trim(),
        hex::encode(Sha256::digest(created.raw_token.as_bytes()))
    );

    let view1 = redeem_guest_share_link(&app_pool, &created.raw_token)
        .await
        .expect("view 1/2");
    assert_eq!(view1.remaining_views, 1);

    let view2 = redeem_guest_share_link(&app_pool, &created.raw_token)
        .await
        .expect("view 2/2");
    assert_eq!(view2.remaining_views, 0);

    let view3_err = redeem_guest_share_link(&app_pool, &created.raw_token)
        .await
        .unwrap_err();
    assert_eq!(view3_err.code(), "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED");
}

// =============================================================================
// AC-07: 3-Way Semantic Branch Merge Engine & `409 ERR_MERGE_HEAD_DRIFT`
// =============================================================================
#[tokio::test]
async fn ac07_three_way_semantic_merge_conflicts_and_head_drift() {
    let (app_pool, admin_pool, auth, _ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;

    let base_av = Uuid::new_v4();
    let src_av = Uuid::new_v4();
    let tgt_av = Uuid::new_v4();

    let mut base_nodes = BTreeMap::new();
    base_nodes.insert(
        "node_a".into(),
        SemanticNode {
            parent_id: None,
            transform: [0.0; 9],
            material: serde_json::json!({"roughness": 0.5}),
            lighting: serde_json::json!({"intensity": 1.0}),
            deleted: false,
            ..Default::default()
        },
    );
    base_nodes.insert(
        "node_b".into(),
        SemanticNode {
            parent_id: None,
            transform: [0.0; 9],
            material: serde_json::json!({"roughness": 0.5}),
            lighting: serde_json::json!({"intensity": 1.0}),
            deleted: false,
            ..Default::default()
        },
    );
    base_nodes.insert(
        "node_del".into(),
        SemanticNode {
            parent_id: None,
            transform: [1.0; 9],
            material: serde_json::json!({"color": "#111"}),
            lighting: serde_json::json!({}),
            deleted: false,
            ..Default::default()
        },
    );

    let base = SemanticScene {
        active_asset_version_id: Some(base_av),
        environment: Some(serde_json::json!({
            "preset": "studio_softbox",
            "exposure": 1,
            "gridVisible": true,
            "snapSize": 0.25,
            "angleSnapDeg": 15
        })),
        nodes: base_nodes.clone(),
    };

    // Source branch: modifies node_a transform/material/lighting, sets node_a.parent=node_b,
    // deletes node_del, advances asset_version to src_av
    let mut source = base.clone();
    source.active_asset_version_id = Some(src_av);
    source.nodes.get_mut("node_a").unwrap().transform[0] = 5.0;
    source.nodes.get_mut("node_a").unwrap().material = serde_json::json!({"roughness": 0.2});
    source.nodes.get_mut("node_a").unwrap().lighting = serde_json::json!({"intensity": 2.5});
    source.nodes.get_mut("node_a").unwrap().parent_id = Some("node_b".into());
    source.nodes.get_mut("node_del").unwrap().deleted = true;

    // Target branch: modifies node_a transform/material/lighting differently, sets node_b.parent=node_a (CYCLE!),
    // modifies node_del (DELETE_MODIFY!), advances asset_version to tgt_av (ASSET_VERSION_DRIFT!)
    let mut target = base.clone();
    target.active_asset_version_id = Some(tgt_av);
    target.nodes.get_mut("node_a").unwrap().transform[0] = -3.0;
    target.nodes.get_mut("node_a").unwrap().material = serde_json::json!({"roughness": 0.9});
    target.nodes.get_mut("node_a").unwrap().lighting = serde_json::json!({"intensity": 0.4});
    target.nodes.get_mut("node_b").unwrap().parent_id = Some("node_a".into());
    target.nodes.get_mut("node_del").unwrap().transform[1] = 9.0;

    // 1. Off-transaction diff MUST detect all 6 conflict kinds
    let eval = compute_three_way_diff(&base, &source, &target, &[])
        .expect("three-way diff with conflicts must still return evaluation");
    let kinds: Vec<&str> = eval.conflicts.iter().map(|c| c.property_kind.as_str()).collect();
    assert!(kinds.contains(&"TRANSFORM"), "missing TRANSFORM in {kinds:?}");
    assert!(kinds.contains(&"MATERIAL"), "missing MATERIAL in {kinds:?}");
    assert!(kinds.contains(&"LIGHTING"), "missing LIGHTING in {kinds:?}");
    assert!(kinds.contains(&"DELETE_MODIFY"), "missing DELETE_MODIFY in {kinds:?}");
    assert!(
        kinds.contains(&"HIERARCHY_DAG_CYCLE"),
        "missing HIERARCHY_DAG_CYCLE in {kinds:?}"
    );
    assert!(
        kinds.contains(&"ASSET_VERSION_DRIFT"),
        "missing ASSET_VERSION_DRIFT in {kinds:?}"
    );

    // 2. Persist valid target-branch asset versions for asset-drift validation (`SA4-06`)
    for (av_id, version_number) in [(base_av, 2_i32), (src_av, 3_i32), (tgt_av, 4_i32)] {
        sqlx::query(
            "INSERT INTO asset_versions (
                id, org_id, scene_id, branch_id, version_number, raw_storage_key,
                actual_size_bytes, sha256_hash, triangle_count, vertex_count, draw_calls,
                max_texture_dimension, estimated_vram_mb, validation_status, budget_status,
                processing_status, created_by
             ) VALUES ($1, $2, $3, $4, $5, $6, 10485760, $7, 100000, 120000, 64, 2048, 90.0,
                       'VALIDATED', 'PASSED', 'COMPLETED', $8)",
        )
        .bind(av_id)
        .bind(fx.org_id)
        .bind(fx.scene_id)
        .bind(fx.main_branch_id)
        .bind(version_number)
        .bind(format!("raw/{}/asset_{version_number}.glb", fx.org_id))
        .bind("b".repeat(64))
        .bind(fx.user_admin)
        .execute(&admin_pool)
        .await
        .unwrap();
    }

    // 2b. Persist snapshots & MR in PostgreSQL, then verify `409 ERR_MERGE_HEAD_DRIFT`
    let base_snap = Uuid::new_v4();
    let src_snap = Uuid::new_v4();
    let tgt_snap = Uuid::new_v4();
    let drift_snap = Uuid::new_v4();

    for (sid, branch, scene) in [
        (base_snap, fx.main_branch_id, &base),
        (src_snap, fx.feat_branch_id, &source),
        (tgt_snap, fx.main_branch_id, &target),
        (drift_snap, fx.main_branch_id, &target),
    ] {
        let (sv, pl, sha) = encode_scene_snapshot_yrs(scene).unwrap();
        sqlx::query(
            "INSERT INTO crdt_snapshots (id, org_id, scene_id, branch_id, branch_sequence, state_vector, snapshot_payload, payload_sha256, reason, created_by)
             VALUES ($1, $2, $3, $4, 1, $5, $6, $7, 'PRE_MERGE', $8)",
        )
        .bind(sid)
        .bind(fx.org_id)
        .bind(fx.scene_id)
        .bind(branch)
        .bind(&sv)
        .bind(&pl)
        .bind(&sha)
        .bind(fx.user_artist)
        .execute(&admin_pool)
        .await
        .unwrap();
    }

    sqlx::query("UPDATE scene_branches SET head_snapshot_id = $1 WHERE id = $2")
        .bind(src_snap)
        .bind(fx.feat_branch_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query("UPDATE scene_branches SET head_snapshot_id = $1 WHERE id = $2")
        .bind(tgt_snap)
        .bind(fx.main_branch_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let mr_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO branch_merge_requests (
            id, org_id, scene_id, source_branch_id, target_branch_id,
            common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id,
            status, created_by
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'OPEN', $9)",
    )
    .bind(mr_id)
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.feat_branch_id)
    .bind(fx.main_branch_id)
    .bind(base_snap)
    .bind(src_snap)
    .bind(tgt_snap)
    .bind(fx.user_artist)
    .execute(&admin_pool)
    .await
    .unwrap();

    // Resolve all conflicts cleanly
    let resolutions: Vec<ConflictResolutionEntry> = eval
        .conflicts
        .iter()
        .map(|c| {
            if c.property_kind == "HIERARCHY_DAG_CYCLE" {
                ConflictResolutionEntry {
                    conflict_id: c.conflict_id.clone(),
                    strategy: ConflictResolutionStrategy::Custom,
                    custom_value: Some(serde_json::Value::Null), // break cycle cleanly
                }
            } else {
                ConflictResolutionEntry {
                    conflict_id: c.conflict_id.clone(),
                    strategy: ConflictResolutionStrategy::Theirs,
                    custom_value: None,
                }
            }
        })
        .collect();

    // Simulate concurrent commit advancing target head BEFORE merge commits
    sqlx::query("UPDATE scene_branches SET head_snapshot_id = $1 WHERE id = $2")
        .bind(drift_snap)
        .bind(fx.main_branch_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let drift_err = execute_merge(&app_pool, fx.org_id, fx.user_artist, mr_id, &resolutions)
        .await
        .unwrap_err();
    assert_eq!(drift_err.code(), "ERR_MERGE_HEAD_DRIFT");

    // Restore expected head_snapshot_id -> merge now commits cleanly!
    sqlx::query("UPDATE scene_branches SET head_snapshot_id = $1 WHERE id = $2")
        .bind(tgt_snap)
        .bind(fx.main_branch_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let merged_dto = execute_merge(&app_pool, fx.org_id, fx.user_artist, mr_id, &resolutions)
        .await
        .expect("resolved merge without drift must commit");
    let merged_snap_id = merged_dto.result_snapshot_id.expect("merged_snapshot_id");

    // Verify stored POST_MERGE Yrs snapshot decodes cleanly with resolved values
    let (stored_payload,): (Vec<u8>,) =
        sqlx::query_as("SELECT snapshot_payload FROM crdt_snapshots WHERE id = $1")
            .bind(merged_snap_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    let decoded = decode_scene_snapshot_yrs(&stored_payload).unwrap();
    assert_eq!(decoded.active_asset_version_id, Some(src_av));
    assert_eq!(decoded.nodes["node_a"].transform[0], 5.0);
    assert_eq!(decoded.environment, base.environment);
}

// =============================================================================
// AC-08: Offline Idempotency, Payload Mismatch (`409`), & ReplayFromSequence
// =============================================================================
#[tokio::test]
async fn ac08_offline_idempotency_payload_mismatch_and_replay_catchup() {
    let (app_pool, admin_pool, auth, ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;

    let session_id = Uuid::new_v4();
    let op1 = Uuid::new_v4();
    let (delta1, hash1) = make_yrs_delta("offline-op-1");

    // 1. First commit -> branch_sequence = 1
    let r1 = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_id,
            101,
            op1,
            &hash1,
            &delta1,
            &[],
        )
        .await
        .expect("op1 commit");
    assert_eq!(r1.branch_sequence, 1);
    assert!(!r1.idempotent_replay);

    // 2. Duplicate retry with IDENTICAL (op1, hash1) -> idempotent ACK, same branch_sequence = 1
    let r1_dup = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_id,
            102,
            op1,
            &hash1,
            &delta1,
            &[],
        )
        .await
        .expect("idempotent duplicate retry");
    assert_eq!(r1_dup.branch_sequence, 1);
    assert!(r1_dup.idempotent_replay);

    // 3. Reusing op1 with DIFFERENT payload/hash -> 409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH
    let (delta_mutated, hash_mutated) = make_yrs_delta("offline-op-1-tampered");
    let mismatch_err = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_id,
            103,
            op1,
            &hash_mutated,
            &delta_mutated,
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch_err.code(), "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH");

    // 4. Second distinct op -> branch_sequence = 2
    let op2 = Uuid::new_v4();
    let (delta2, hash2) = make_yrs_delta("offline-op-2");
    let r2 = ws_hub
        .process_crdt_update(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.main_branch_id,
            fx.user_artist,
            session_id,
            104,
            op2,
            &hash2,
            &delta2,
            &[],
        )
        .await
        .expect("op2 commit");
    assert_eq!(r2.branch_sequence, 2);

    // 5. Reconnect catch-up (`ReplayFromSequence`)
    let all_deltas = ws_hub
        .replay_from_sequence(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.user_artist,
            &ReplayFromSequence {
                branch_id: fx.main_branch_id,
                local_state_vector: vec![],
                last_acked_branch_sequence: 0,
            },
        )
        .await
        .expect("replay from 0");
    assert_eq!(all_deltas.len(), 2);
    assert_eq!(all_deltas[0].branch_sequence, 1);
    assert_eq!(all_deltas[0].client_op_id, op1);
    assert_eq!(all_deltas[1].branch_sequence, 2);
    assert_eq!(all_deltas[1].client_op_id, op2);

    let delta_after_1 = ws_hub
        .replay_from_sequence(
            &app_pool,
            fx.org_id,
            fx.scene_id,
            fx.user_artist,
            &ReplayFromSequence {
                branch_id: fx.main_branch_id,
                local_state_vector: vec![],
                last_acked_branch_sequence: 1,
            },
        )
        .await
        .expect("replay from 1");
    assert_eq!(delta_after_1.len(), 1);
    assert_eq!(delta_after_1[0].branch_sequence, 2);
}

// =============================================================================
// AC-09: Multipart Upload Finalization, Streaming Full-Object SHA-256,
//        Corrupted Checksum S3 Deletion, Expired Session Cleaner & Traceparent
// =============================================================================
#[tokio::test]
async fn ac09_multipart_upload_streaming_sha256_and_corrupt_checksum_deletion() {
    use shared_protocol::rest::{
        CompleteUploadRequest, CompletedPartEtag, InitiateUploadRequest,
    };
    use sync_server::s3::S3Client;
    use sync_server::telemetry::extract_or_generate_trace_context;
    use sync_server::uploads::{
        clean_expired_upload_sessions_once, complete_multipart_upload, initiate_multipart_upload,
    };

    let (app_pool, admin_pool, auth, _ws_hub) = connect_test_stack().await;
    let worker_pool = connect_worker_pool().await;
    let fx = seed_fixture(&admin_pool, &auth).await;
    let s3 = S3Client::from_env().expect("s3 client from env");
    s3.ensure_bucket(&s3.buckets.raw, false).await.unwrap();

    let claims = JwtClaims {
        sub: fx.user_artist,
        org_id: fx.org_id,
        session_id: Uuid::new_v4(),
        org_role: OrgRole::Member,
        can_approve_release: false,
        mfa_verified: false,
        mfa_verified_at: None,
        iat: 0,
        exp: usize::MAX,
    };

    // 1. Corrupt checksum test: client declares expected_sha256 of valid bytes,
    //    but uploads corrupted bytes to MinIO -> server streaming GET MUST detect mismatch,
    //    delete the corrupted S3 object, mark session FAILED, and reject asset_versions commit!
    let expected_payload = b"glTF-original-authentic-payload-bytes-for-ac09".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&expected_payload));
    let corrupted_payload = b"glTF-CORRUPTED-TAMPERED-payload-bytes-for-ac09".to_vec();

    let init_bad = initiate_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        fx.main_branch_id,
        &InitiateUploadRequest {
            original_filename: "corrupt_model.glb".into(),
            expected_size_bytes: expected_payload.len() as u64,
            expected_sha256: expected_sha.clone(),
            part_size_bytes: 5 * 1024 * 1024,
        },
    )
    .await
    .expect("initiate bad upload");

    let bad_etag = s3
        .upload_part(
            &s3.buckets.raw,
            &init_bad.raw_storage_key,
            &init_bad.s3_multipart_upload_id,
            1,
            corrupted_payload,
        )
        .await
        .expect("upload corrupted part");

    let err = complete_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        init_bad.session_id,
        &CompleteUploadRequest {
            parts: vec![CompletedPartEtag {
                part_number: 1,
                etag: bad_etag,
            }],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), "ERR_UPLOAD_CHECKSUM_MISMATCH");

    // Corrupted S3 object MUST have been deleted from MinIO!
    assert!(
        !s3.head_object_exists(&s3.buckets.raw, &init_bad.raw_storage_key)
            .await
            .unwrap(),
        "corrupted S3 object must be deleted on streaming SHA-256 mismatch"
    );

    // Session MUST be marked FAILED and no new asset_versions created
    let (bad_status,): (String,) =
        sqlx::query_as("SELECT status::text FROM asset_upload_sessions WHERE id = $1")
            .bind(init_bad.session_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_eq!(bad_status, "FAILED");

    // 2. Valid multipart upload -> streaming SHA-256 passes -> atomic asset_versions + 5 jobs!
    let init_ok = initiate_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        fx.main_branch_id,
        &InitiateUploadRequest {
            original_filename: "verified_model.glb".into(),
            expected_size_bytes: expected_payload.len() as u64,
            expected_sha256: expected_sha.clone(),
            part_size_bytes: 5 * 1024 * 1024,
        },
    )
    .await
    .expect("initiate valid upload");

    let ok_etag = s3
        .upload_part(
            &s3.buckets.raw,
            &init_ok.raw_storage_key,
            &init_ok.s3_multipart_upload_id,
            1,
            expected_payload.clone(),
        )
        .await
        .expect("upload authentic part");

    let created_av = complete_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        init_ok.session_id,
        &CompleteUploadRequest {
            parts: vec![CompletedPartEtag {
                part_number: 1,
                etag: ok_etag,
            }],
        },
    )
    .await
    .expect("valid streaming SHA-256 upload must commit");
    assert_eq!(created_av.sha256_hash, expected_sha);
    assert_eq!(created_av.actual_size_bytes, expected_payload.len() as u64);

    let (job_count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM asset_processing_jobs WHERE asset_version_id = $1")
            .bind(created_av.id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_eq!(job_count, 5);

    // 3. Expired upload session cleaner aborts orphan multipart upload in MinIO
    let init_exp = initiate_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        fx.main_branch_id,
        &InitiateUploadRequest {
            original_filename: "orphan_model.glb".into(),
            expected_size_bytes: 1024,
            expected_sha256: "f".repeat(64),
            part_size_bytes: 5 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE asset_upload_sessions SET expires_at = NOW() - INTERVAL '5 minutes' WHERE id = $1")
        .bind(init_exp.session_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let _cleaned = clean_expired_upload_sessions_once(&worker_pool, &s3)
        .await
        .unwrap();
    let (exp_status,): (String,) =
        sqlx::query_as("SELECT status::text FROM asset_upload_sessions WHERE id = $1")
            .bind(init_exp.session_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    // A concurrent test's worker cleaner may have already claimed this row.
    assert_eq!(exp_status, "EXPIRED");

    // 4. W3C traceparent preservation
    let incoming_tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let (tid, _sid, out_tp) = extract_or_generate_trace_context(Some(incoming_tp));
    assert_eq!(tid, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert!(out_tp.starts_with("00-4bf92f3577b34da6a3ce929d0e0e4736-"));
}

#[tokio::test]
async fn ac09_parallel_quota_reservation_allows_only_one_winner_and_releases_on_complete() {
    use shared_protocol::rest::{
        CompleteUploadRequest, CompletedPartEtag, InitiateUploadRequest,
    };
    use sync_server::s3::S3Client;
    use sync_server::uploads::{complete_multipart_upload, initiate_multipart_upload};

    let (app_pool, admin_pool, auth, _ws_hub) = connect_test_stack().await;
    let fx = seed_fixture(&admin_pool, &auth).await;
    let s3 = S3Client::from_env().expect("s3 client from env");
    s3.ensure_bucket(&s3.buckets.raw, false).await.unwrap();

    // Tighten organization quota to 1000 bytes so two 600-byte parallel uploads cannot both fit
    sqlx::query("UPDATE organizations SET storage_quota_bytes = 1000, storage_used_bytes = 0, reserved_storage_bytes = 0 WHERE id = $1")
        .bind(fx.org_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let claims = JwtClaims {
        sub: fx.user_artist,
        org_id: fx.org_id,
        session_id: Uuid::new_v4(),
        org_role: OrgRole::Member,
        can_approve_release: false,
        mfa_verified: false,
        mfa_verified_at: None,
        iat: 0,
        exp: usize::MAX,
    };

    let payload = vec![b'T'; 600];
    let sha = hex::encode(Sha256::digest(&payload));

    let req1 = InitiateUploadRequest {
        original_filename: "parallel_a.glb".into(),
        expected_size_bytes: 600,
        expected_sha256: sha.clone(),
        part_size_bytes: 5 * 1024 * 1024,
    };
    let req2 = InitiateUploadRequest {
        original_filename: "parallel_b.glb".into(),
        expected_size_bytes: 600,
        expected_sha256: sha.clone(),
        part_size_bytes: 5 * 1024 * 1024,
    };

    let (res1, res2) = tokio::join!(
        initiate_multipart_upload(&app_pool, &s3, &claims, fx.main_branch_id, &req1),
        initiate_multipart_upload(&app_pool, &s3, &claims, fx.main_branch_id, &req2),
    );

    let (winner, loser_err) = match (res1, res2) {
        (Ok(w), Err(e)) | (Err(e), Ok(w)) => (w, e),
        (Ok(_), Ok(_)) => panic!("both parallel uploads succeeded past quota!"),
        (Err(e1), Err(e2)) => panic!("both failed unexpectedly: {e1} / {e2}"),
    };

    assert_eq!(loser_err.code(), "ERR_STORAGE_QUOTA_EXCEEDED");
    assert_eq!(
        loser_err.status_code(),
        axum::http::StatusCode::PAYLOAD_TOO_LARGE
    );

    let (used_after_init, reserved_after_init): (i64, i64) = sqlx::query_as(
        "SELECT storage_used_bytes, reserved_storage_bytes FROM organizations WHERE id = $1",
    )
    .bind(fx.org_id)
    .fetch_one(&admin_pool)
    .await
    .unwrap();
    assert_eq!(used_after_init, 0);
    assert_eq!(reserved_after_init, 600);

    // Complete the winning upload -> moves 600 bytes from reserved_storage_bytes to storage_used_bytes
    let etag = s3
        .upload_part(
            &s3.buckets.raw,
            &winner.raw_storage_key,
            &winner.s3_multipart_upload_id,
            1,
            payload,
        )
        .await
        .unwrap();

    complete_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        winner.session_id,
        &CompleteUploadRequest {
            parts: vec![CompletedPartEtag {
                part_number: 1,
                etag,
            }],
        },
    )
    .await
    .expect("winning upload completes cleanly");

    let (used_after_complete, reserved_after_complete): (i64, i64) = sqlx::query_as(
        "SELECT storage_used_bytes, reserved_storage_bytes FROM organizations WHERE id = $1",
    )
    .bind(fx.org_id)
    .fetch_one(&admin_pool)
    .await
    .unwrap();
    assert_eq!(used_after_complete, 600);
    assert_eq!(reserved_after_complete, 0);
}

#[tokio::test]
async fn ac09_expired_upload_completion_is_rejected_410_and_releases_reservation_idempotently() {
    use shared_protocol::rest::{
        CompleteUploadRequest, CompletedPartEtag, InitiateUploadRequest,
    };
    use sync_server::s3::S3Client;
    use sync_server::uploads::{
        clean_expired_upload_sessions_once, complete_multipart_upload, initiate_multipart_upload,
    };

    let (app_pool, admin_pool, auth, _ws_hub) = connect_test_stack().await;
    let worker_pool = connect_worker_pool().await;
    let fx = seed_fixture(&admin_pool, &auth).await;
    let s3 = S3Client::from_env().expect("s3 client from env");
    s3.ensure_bucket(&s3.buckets.raw, false).await.unwrap();

    sqlx::query("UPDATE organizations SET storage_quota_bytes = 2000, storage_used_bytes = 0, reserved_storage_bytes = 0 WHERE id = $1")
        .bind(fx.org_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let claims = JwtClaims {
        sub: fx.user_artist,
        org_id: fx.org_id,
        session_id: Uuid::new_v4(),
        org_role: OrgRole::Member,
        can_approve_release: false,
        mfa_verified: false,
        mfa_verified_at: None,
        iat: 0,
        exp: usize::MAX,
    };

    let payload = vec![b'X'; 800];
    let sha = hex::encode(Sha256::digest(&payload));

    let init = initiate_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        fx.main_branch_id,
        &InitiateUploadRequest {
            original_filename: "expired_session.glb".into(),
            expected_size_bytes: 800,
            expected_sha256: sha.clone(),
            part_size_bytes: 5 * 1024 * 1024,
        },
    )
    .await
    .unwrap();

    let (reserved_before,): (i64,) =
        sqlx::query_as("SELECT reserved_storage_bytes FROM organizations WHERE id = $1")
            .bind(fx.org_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_eq!(reserved_before, 800);

    // Expire the session directly in DB
    sqlx::query("UPDATE asset_upload_sessions SET expires_at = NOW() - INTERVAL '10 seconds' WHERE id = $1")
        .bind(init.session_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    // Completion must fail with 410 GONE / ERR_UPLOAD_SESSION_EXPIRED and release reservation
    let err = complete_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        init.session_id,
        &CompleteUploadRequest {
            parts: vec![CompletedPartEtag {
                part_number: 1,
                etag: "deadbeef".into(),
            }],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), "ERR_UPLOAD_SESSION_EXPIRED");
    assert_eq!(err.status_code(), axum::http::StatusCode::GONE);

    let (status_after, released_at): (String, Option<chrono::DateTime<Utc>>) = sqlx::query_as(
        "SELECT status::text, reservation_released_at FROM asset_upload_sessions WHERE id = $1",
    )
    .bind(init.session_id)
    .fetch_one(&admin_pool)
    .await
    .unwrap();
    assert_eq!(status_after, "EXPIRED");
    assert!(released_at.is_some());

    // Repeated cleaner calls + second completion retry must remain idempotent with 0 reserved bytes
    let _ = clean_expired_upload_sessions_once(&worker_pool, &s3).await.unwrap();
    let retry_err = complete_multipart_upload(
        &app_pool,
        &s3,
        &claims,
        init.session_id,
        &CompleteUploadRequest { parts: vec![] },
    )
    .await
    .unwrap_err();
    assert_eq!(retry_err.code(), "ERR_UPLOAD_SESSION_EXPIRED");

    let (reserved_after,): (i64,) =
        sqlx::query_as("SELECT reserved_storage_bytes FROM organizations WHERE id = $1")
            .bind(fx.org_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    assert_eq!(reserved_after, 0);
}
