//! Chaos & Game-Day Recovery Drills (`AC-01` & `AC-07`):
//! 1. 20-Second Network Partition Drill on `wheel_fl` (`AC-01`): Editor A partitioned past 15s TTL,
//!    Editor B acquires lock, Editor A's stale token (`#41`-style) and spoofed higher token (`#999`-style)
//!    are BOTH rejected while Editor B succeeds.
//! 2. `sync-server` Full Restart Drill (`AC-07`): Server #1 commits & ACKs CRDT deltas then shuts down;
//!    Server #2 boots fresh and reconstructs exact `Yrs::Doc` state from `crdt_snapshots` + `crdt_update_log`.

use sha2::{Digest, Sha256};
use shared_protocol::ws::NodeLockProof;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use sync_server::collab::locks::acquire_node_lock;
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use uuid::Uuid;
use yrs::{Doc, GetString, ReadTxn, StateVector, Text, Transact};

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

async fn seed_chaos_branch(admin_pool: &PgPool) -> (Uuid, Uuid, Uuid, Uuid, Uuid) {
    let tag = &Uuid::new_v4().to_string()[..8];
    let org_id = Uuid::new_v4();
    let ws_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let branch_id = Uuid::new_v4();
    let editor_a = Uuid::new_v4();
    let editor_b = Uuid::new_v4();

    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash)
         VALUES ($1, $2, 'Editor A', 'stub'), ($3, $4, 'Editor B', 'stub')",
    )
    .bind(editor_a)
    .bind(format!("ed_a_{tag}@tessera.local"))
    .bind(editor_b)
    .bind(format!("ed_b_{tag}@tessera.local"))
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query("INSERT INTO organizations (id, name, slug) VALUES ($1, $2, $3)")
        .bind(org_id)
        .bind(format!("Chaos Org {tag}"))
        .bind(format!("chaos-{tag}"))
        .execute(admin_pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO organization_members (org_id, user_id, role)
         VALUES ($1, $2, 'ORG_OWNER'), ($1, $3, 'MEMBER')",
    )
    .bind(org_id)
    .bind(editor_a)
    .bind(editor_b)
    .execute(admin_pool)
    .await
    .unwrap();

    sqlx::query("INSERT INTO workspaces (id, org_id, name, slug, created_by) VALUES ($1, $2, 'WS', 'ws', $3)")
        .bind(ws_id)
        .bind(org_id)
        .bind(editor_a)
        .execute(admin_pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO scenes (id, org_id, workspace_id, name, slug, created_by) VALUES ($1, $2, $3, 'EV', 'ev', $4)")
        .bind(scene_id)
        .bind(org_id)
        .bind(ws_id)
        .bind(editor_a)
        .execute(admin_pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by) VALUES ($1, $2, $3, 'main', TRUE, $4)")
        .bind(branch_id)
        .bind(org_id)
        .bind(scene_id)
        .bind(editor_a)
        .execute(admin_pool)
        .await
        .unwrap();

    (org_id, scene_id, branch_id, editor_a, editor_b)
}

// =============================================================================
// Chaos Drill 2: 20s Network Partition on Editor A -> Editor B Lock Takeover (`AC-01`)
// =============================================================================
#[tokio::test]
async fn chaos_drill_20s_network_partition_and_stale_spoofed_token_rejection() {
    let app_pool = build_app_pool(&app_db_url(), 8).await.unwrap();
    let admin_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&admin_db_url())
        .await
        .unwrap();
    let redis_client = redis::Client::open(redis_url()).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client).await.unwrap();
    let ws_hub = WsHub::new(redis);

    let (org_id, scene_id, branch_id, editor_a, editor_b) = seed_chaos_branch(&admin_pool).await;
    let sess_a = Uuid::new_v4();
    let sess_b = Uuid::new_v4();

    // 1. Editor A acquires `wheel_fl` lock (TTL = 15s)
    let lock_a = acquire_node_lock(
        &app_pool,
        org_id,
        scene_id,
        branch_id,
        "wheel_fl",
        editor_a,
        sess_a,
        Uuid::new_v4(),
    )
    .await
    .expect("Editor A acquires wheel_fl");

    // 2. Simulate 20-second network partition for Editor A (20s > 15s TTL => lease expired 5s ago)
    sqlx::query(
        "UPDATE scene_node_locks
         SET acquired_at = acquired_at - INTERVAL '20 seconds',
             renewed_at  = renewed_at  - INTERVAL '20 seconds',
             expires_at  = expires_at  - INTERVAL '20 seconds'
         WHERE org_id = $1 AND branch_id = $2 AND node_id = 'wheel_fl'",
    )
    .bind(org_id)
    .bind(branch_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    // 3. Editor B takes over `wheel_fl` lock cleanly -> monotonic higher fencing_token
    let lock_b = acquire_node_lock(
        &app_pool,
        org_id,
        scene_id,
        branch_id,
        "wheel_fl",
        editor_b,
        sess_b,
        Uuid::new_v4(),
    )
    .await
    .expect("Editor B takes over expired wheel_fl lock");
    assert!(lock_b.fencing_token > lock_a.fencing_token);

    // Prepare valid Yrs delta
    let doc = Doc::new();
    {
        let t = doc.get_or_insert_text("scene");
        let mut txn = doc.transact_mut();
        t.insert(&mut txn, 0, "wheel_fl:offset=+0.25");
    }
    let delta = doc.transact().encode_state_as_update_v1(&StateVector::default());
    let hash = hex::encode(Sha256::digest(&delta));

    // 4. Editor A reconnects with stale pre-partition token (e.g. #41) -> REJECTED!
    let stale_err = ws_hub
        .process_crdt_update(
            &app_pool,
            org_id,
            scene_id,
            branch_id,
            editor_a,
            sess_a,
            1,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "wheel_fl".into(),
                fencing_token: lock_a.fencing_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(stale_err.code(), "ERR_STALE_FENCING_TOKEN");

    // 5. Editor A (or Editor B!) submits spoofed higher token (#999 / active + 999) -> REJECTED!
    let spoofed_token = lock_b.fencing_token.max(999) + 999;
    let spoof_err = ws_hub
        .process_crdt_update(
            &app_pool,
            org_id,
            scene_id,
            branch_id,
            editor_b,
            sess_b,
            2,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "wheel_fl".into(),
                fencing_token: spoofed_token,
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(spoof_err.code(), "ERR_STALE_FENCING_TOKEN");

    // 6. Editor B submits exact active fencing_token -> ACCEPTED!
    let ok = ws_hub
        .process_crdt_update(
            &app_pool,
            org_id,
            scene_id,
            branch_id,
            editor_b,
            sess_b,
            3,
            Uuid::new_v4(),
            &hash,
            &delta,
            &[NodeLockProof {
                node_uuid_path: "wheel_fl".into(),
                fencing_token: lock_b.fencing_token,
            }],
        )
        .await
        .expect("Editor B exact fencing token must commit");
    assert_eq!(ok.branch_sequence, 1);
}

// =============================================================================
// Chaos Drill 3: `sync-server` Restart & Full `Yrs::Doc` State Reconstruction (`AC-07`)
// =============================================================================
#[tokio::test]
async fn chaos_drill_sync_server_restart_reconstructs_yrs_state_from_snapshot_and_log() {
    let app_pool = build_app_pool(&app_db_url(), 8).await.unwrap();
    let admin_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&admin_db_url())
        .await
        .unwrap();
    let redis_client = redis::Client::open(redis_url()).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client).await.unwrap();

    let (org_id, scene_id, branch_id, editor_a, _) = seed_chaos_branch(&admin_pool).await;
    let sess = Uuid::new_v4();

    // 1. Seed base snapshot at branch_sequence = 0 with initial Yrs state
    let client_doc = Doc::new();
    let txt = client_doc.get_or_insert_text("scene_log");
    {
        let mut txn = client_doc.transact_mut();
        txt.insert(&mut txn, 0, "INIT;");
    }
    let base_sv = client_doc.transact().state_vector();
    let base_payload = client_doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let base_sha = hex::encode(Sha256::digest(&base_payload));

    sqlx::query(
        "INSERT INTO crdt_snapshots (org_id, scene_id, branch_id, branch_sequence, state_vector, snapshot_payload, payload_sha256, reason, created_by)
         VALUES ($1, $2, $3, 0, $4, $5, $6, 'INITIAL', $7)",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(yrs::updates::encoder::Encode::encode_v1(&base_sv))
    .bind(&base_payload)
    .bind(&base_sha)
    .bind(editor_a)
    .execute(&admin_pool)
    .await
    .unwrap();

    // 2. Server Instance #1 commits & ACKs 3 incremental CRDT mutations
    let expected_final_text: String;
    {
        let server_1 = WsHub::new(redis.clone());
        let (seq0, _) = server_1
            .rehydrate_branch_doc(&app_pool, org_id, scene_id, branch_id, editor_a)
            .await
            .unwrap();
        assert_eq!(seq0, 0);

        let mut prev_sv = base_sv;
        for (i, fragment) in ["OP1_MOVE;", "OP2_MAT;", "OP3_LIGHT;"].iter().enumerate() {
            {
                let mut txn = client_doc.transact_mut();
                let len = txt.len(&txn);
                txt.insert(&mut txn, len, fragment);
            }
            let delta = client_doc.transact().encode_state_as_update_v1(&prev_sv);
            prev_sv = client_doc.transact().state_vector();
            let hash = hex::encode(Sha256::digest(&delta));

            let ack = server_1
                .process_crdt_update(
                    &app_pool,
                    org_id,
                    scene_id,
                    branch_id,
                    editor_a,
                    sess,
                    (i + 1) as u64,
                    Uuid::new_v4(),
                    &hash,
                    &delta,
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(ack.branch_sequence, (i + 1) as u64);
        }

        let room1 = server_1.get_or_create_room(branch_id);
        let doc1 = room1.doc.read().unwrap();
        let t1 = doc1.get_or_insert_text("scene_log");
        expected_final_text = t1.get_string(&doc1.transact());
        assert_eq!(expected_final_text, "INIT;OP1_MOVE;OP2_MAT;OP3_LIGHT;");
        // Server Instance #1 dropped here — simulates full process crash/restart!
    }

    // 3. Server Instance #2 boots completely cold (empty in-memory rooms) and reconstructs state
    let server_2 = WsHub::new(redis);
    let (reconstructed_seq, replayed_deltas) = server_2
        .rehydrate_branch_doc(&app_pool, org_id, scene_id, branch_id, editor_a)
        .await
        .expect("cold restart rehydration must succeed");

    assert_eq!(reconstructed_seq, 3);
    assert_eq!(replayed_deltas, 3);

    let room2 = server_2.get_or_create_room(branch_id);
    let doc2 = room2.doc.read().unwrap();
    let t2 = doc2.get_or_insert_text("scene_log");
    let reconstructed_text = t2.get_string(&doc2.transact());

    assert_eq!(
        reconstructed_text, expected_final_text,
        "restarted sync-server MUST reconstruct bit-exact Yrs state from crdt_snapshots + crdt_update_log"
    );
}
