//! Real Integration Tests for `asset-worker` (`AC-04`, GLB Sanitizer Decompression Bomb,
//! Adaptive Derived Artifacts, Outbox Relay, Lock Reaper, & WORM Merkle Archival)
//! executed against live Docker PostgreSQL (`tessera_worker_role`), Redis, and MinIO S3.

use asset_worker::error::WorkerError;
use asset_worker::pipeline::sanitizer::sanitize_glb_bytes;
use asset_worker::reapers::{
    run_audit_checkpointer_once, run_lock_reaper_once, run_outbox_relay_once,
};
use asset_worker::s3::WorkerS3Client;
use asset_worker::worker::{
    begin_worker_org_tx, build_worker_pool, claim_next_job, complete_job_conditionally,
    execute_claimed_job, renew_job_lease, run_job_reaper_once,
};
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

fn worker_db_url() -> String {
    std::env::var("WORKER_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://tessera_worker_role:change_me_worker_password@127.0.0.1:5432/tessera_db".into()
    })
}

fn admin_db_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@127.0.0.1:5432/tessera_db".into())
}

fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into())
}

fn make_png_header(w: u32, h: u32, pad_bytes: usize) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&w.to_be_bytes());
    png.extend_from_slice(&h.to_be_bytes());
    png.push(8);
    png.push(6); // RGBA (4 bpp)
    png.push(0);
    png.push(0);
    png.push(0);
    png.extend_from_slice(&0u32.to_be_bytes());
    png.extend(std::iter::repeat_n(0u8, pad_bytes));
    png
}

fn pack_glb(json_str: &str, bin_data: &[u8]) -> Vec<u8> {
    let mut json_bytes = json_str.as_bytes().to_vec();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(0x20);
    }
    let mut bin_bytes = bin_data.to_vec();
    while !bin_bytes.len().is_multiple_of(4) {
        bin_bytes.push(0x00);
    }
    let total_len = 12 + 8 + json_bytes.len() + if bin_bytes.is_empty() { 0 } else { 8 + bin_bytes.len() };
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x46546C67u32.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    if !bin_bytes.is_empty() {
        out.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E4942u32.to_le_bytes());
        out.extend_from_slice(&bin_bytes);
    }
    out
}

fn build_test_glb(tex_w: u32, tex_h: u32, img_pad: usize, skinned: bool) -> Vec<u8> {
    let vertex_bytes: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let index_bytes: Vec<u8> = [0u16, 1, 2, 0]
        .iter()
        .flat_map(|i| i.to_le_bytes())
        .collect();
    let img_bytes = make_png_header(tex_w, tex_h, img_pad);
    let idx_off = vertex_bytes.len();
    let img_off = idx_off + index_bytes.len();
    let mut bin = Vec::new();
    bin.extend_from_slice(&vertex_bytes);
    bin.extend_from_slice(&index_bytes);
    bin.extend_from_slice(&img_bytes);

    let skins_json = if skinned { r#","skins":[{"joints":[0]}]"# } else { "" };
    let json = format!(
        r#"{{
  "asset": {{"version": "2.0"}},
  "scene": 0,
  "scenes": [{{"nodes": [0]}}],
  "nodes": [{{"mesh": 0}}],
  "buffers": [{{"byteLength": {buf_len}}}],
  "bufferViews": [
    {{"buffer": 0, "byteOffset": 0, "byteLength": {vlen}}},
    {{"buffer": 0, "byteOffset": {idx_off}, "byteLength": {ilen}}},
    {{"buffer": 0, "byteOffset": {img_off}, "byteLength": {imglen}}}
  ],
  "accessors": [
    {{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]}},
    {{"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}}
  ],
  "images": [{{"bufferView": 2, "mimeType": "image/png"}}],
  "textures": [{{"source": 0}}],
  "meshes": [{{"primitives": [{{"attributes": {{"POSITION": 0}}, "indices": 1}}]}}]{skins_json}
}}"#,
        buf_len = bin.len(),
        vlen = vertex_bytes.len(),
        idx_off = idx_off,
        ilen = index_bytes.len(),
        img_off = img_off,
        imglen = img_bytes.len(),
        skins_json = skins_json
    );
    pack_glb(&json, &bin)
}

struct WorkerFixture {
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    user_id: Uuid,
    asset_version_id: Uuid,
    raw_storage_key: String,
}

async fn seed_worker_fixture(admin_pool: &PgPool, raw_key: &str, size: i64, sha: &str) -> WorkerFixture {
    let tag = &Uuid::new_v4().to_string()[..8];
    let org_id = Uuid::new_v4();
    let ws_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let branch_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let asset_version_id = Uuid::new_v4();

    sqlx::query("INSERT INTO users (id, email, display_name, password_hash) VALUES ($1, $2, 'Worker Test User', 'stub')")
        .bind(user_id)
        .bind(format!("worker_u_{tag}@tessera.local"))
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organizations (id, name, slug) VALUES ($1, $2, $3)")
        .bind(org_id)
        .bind(format!("Worker Org {tag}"))
        .bind(format!("worker-org-{tag}"))
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organization_members (org_id, user_id, role) VALUES ($1, $2, 'ORG_OWNER')")
        .bind(org_id)
        .bind(user_id)
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspaces (id, org_id, name, slug, created_by) VALUES ($1, $2, 'WS', 'ws', $3)")
        .bind(ws_id)
        .bind(org_id)
        .bind(user_id)
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO scenes (id, org_id, workspace_id, name, slug, max_texture_res, created_by) VALUES ($1, $2, $3, 'Scene', 'scene', 2048, $4)")
        .bind(scene_id)
        .bind(org_id)
        .bind(ws_id)
        .bind(user_id)
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by) VALUES ($1, $2, $3, 'main', TRUE, $4)")
        .bind(branch_id)
        .bind(org_id)
        .bind(scene_id)
        .bind(user_id)
        .execute(admin_pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO asset_versions (id, org_id, scene_id, branch_id, version_number, raw_storage_key, actual_size_bytes, sha256_hash, created_by)
         VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $8)",
    )
    .bind(asset_version_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(raw_key)
    .bind(size)
    .bind(sha)
    .bind(user_id)
    .execute(admin_pool)
    .await
    .unwrap();

    WorkerFixture {
        org_id,
        scene_id,
        branch_id,
        user_id,
        asset_version_id,
        raw_storage_key: raw_key.to_string(),
    }
}

// =============================================================================
// AC-04: Worker Crash Recovery, Job Reaper Backoff, Anti-Zombie Guard & DEAD_LETTER
// =============================================================================
#[tokio::test]
async fn ac04_worker_crash_recovery_reaper_anti_zombie_and_dead_letter() {
    let worker_pool = build_worker_pool(&worker_db_url(), 8)
        .await
        .expect("connect WORKER_DATABASE_URL as tessera_worker_role");
    let admin_pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&admin_db_url())
        .await
        .unwrap();

    let fx = seed_worker_fixture(&admin_pool, "raw/crash_test/model.glb", 4096, &"e".repeat(64)).await;

    // Insert 1 high-priority job (max_attempts = 3)
    let job_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO asset_processing_jobs (
            id, org_id, scene_id, branch_id, asset_version_id,
            job_type, status, priority, max_attempts
        ) VALUES ($1, $2, $3, $4, $5, 'GEOMETRY_COMPRESS', 'QUEUED', 30000, 3)",
    )
    .bind(job_id)
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.branch_id)
    .bind(fx.asset_version_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    // 1. Worker A claims job via FOR UPDATE SKIP LOCKED -> attempt 1
    let claim_a = claim_next_job(&worker_pool, "worker-a", 45)
        .await
        .unwrap()
        .expect("worker-a claims job");
    assert_eq!(claim_a.job_id, job_id);
    assert_eq!(claim_a.attempt_count, 1);

    // Heartbeat extends lease while attempt_id matches
    assert!(
        renew_job_lease(&worker_pool, fx.org_id, job_id, claim_a.worker_attempt_id, 45)
            .await
            .unwrap()
    );

    // 2. Simulate SIGKILL crash of Worker A: expire lease_expires_at in DB
    sqlx::query("UPDATE asset_processing_jobs SET lease_expires_at = NOW() - INTERVAL '5 seconds' WHERE id = $1")
        .bind(job_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    // 3. Job Reaper scans idx_partial_jobs_expired_leases and requeues job with backoff + jitter
    let reaped1 = run_job_reaper_once(&worker_pool, 0.01).await.unwrap();
    let rec = reaped1.iter().find(|r| r.job_id == job_id).expect("reaped job");
    assert_eq!(rec.new_status, "QUEUED");
    assert_eq!(rec.attempt_count, 1);

    // Make retry immediately eligible so test doesn't sleep 20s
    sqlx::query("UPDATE asset_processing_jobs SET next_retry_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(job_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    // 4. Worker B claims recovered job -> attempt 2 with brand-new worker_attempt_id
    let claim_b = claim_next_job(&worker_pool, "worker-b", 45)
        .await
        .unwrap()
        .expect("worker-b claims recovered job");
    assert_eq!(claim_b.job_id, job_id);
    assert_eq!(claim_b.attempt_count, 2);
    assert_ne!(claim_b.worker_attempt_id, claim_a.worker_attempt_id);

    // 5. ZOMBIE Worker A returns late and attempts completion -> MUST BE REJECTED (0 rows updated)!
    let zombie_err = complete_job_conditionally(
        &worker_pool,
        fx.org_id,
        job_id,
        claim_a.worker_attempt_id,
    )
    .await
    .unwrap_err();
    assert!(matches!(zombie_err, WorkerError::ZombieAttemptRejected { .. }));

    // 6. Crash attempt 2 & attempt 3 -> Job Reaper moves job to DEAD_LETTER without touching raw_storage_key
    sqlx::query("UPDATE asset_processing_jobs SET lease_expires_at = NOW() - INTERVAL '5 seconds' WHERE id = $1")
        .bind(job_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    run_job_reaper_once(&worker_pool, 0.01).await.unwrap();
    sqlx::query("UPDATE asset_processing_jobs SET next_retry_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(job_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let claim_c = claim_next_job(&worker_pool, "worker-c", 45)
        .await
        .unwrap()
        .expect("attempt 3");
    assert_eq!(claim_c.attempt_count, 3);

    sqlx::query("UPDATE asset_processing_jobs SET lease_expires_at = NOW() - INTERVAL '5 seconds' WHERE id = $1")
        .bind(job_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    let reaped_dl = run_job_reaper_once(&worker_pool, 0.01).await.unwrap();
    let dl = reaped_dl.iter().find(|r| r.job_id == job_id).expect("dead letter job");
    assert_eq!(dl.new_status, "DEAD_LETTER");

    // Verify raw_storage_key on asset_versions is completely preserved
    let mut tx = begin_worker_org_tx(&worker_pool, fx.org_id).await.unwrap();
    let (preserved_key,): (String,) =
        sqlx::query_as("SELECT raw_storage_key FROM asset_versions WHERE id = $1")
            .bind(fx.asset_version_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(preserved_key, fx.raw_storage_key);
}

// =============================================================================
// Server-Side Sanitizer (Decompression Bomb) + Full Pipeline + Reapers + WORM
// =============================================================================
#[tokio::test]
async fn sanitizer_decompression_bomb_full_pipeline_outbox_lock_reaper_and_worm() {
    // 1. Decompression bomb test BEFORE RAM allocation:
    //    2048x2048 RGBA = 16 MiB uncompressed packed into 33 bytes -> ratio > 500,000:1 > 50:1!
    let bomb_glb = build_test_glb(2048, 2048, 0, false);
    let bomb_err = sanitize_glb_bytes(&bomb_glb, 2048).unwrap_err();
    assert!(
        matches!(
            bomb_err,
            WorkerError::SanitizerRejected {
                code: "ERR_DECOMPRESSION_BOMB",
                ..
            }
        ),
        "expected ERR_DECOMPRESSION_BOMB, got: {bomb_err:?}"
    );

    // Texture exceeding max_texture_res rejected
    let huge_dim_glb = build_test_glb(4096, 4096, 1024, false);
    let dim_err = sanitize_glb_bytes(&huge_dim_glb, 2048).unwrap_err();
    assert!(matches!(
        dim_err,
        WorkerError::SanitizerRejected {
            code: "ERR_TEXTURE_DIM_EXCEEDS_MAX",
            ..
        }
    ));

    // 2. End-to-end live pipeline against MinIO + Postgres + Redis
    let worker_pool = build_worker_pool(&worker_db_url(), 8).await.unwrap();
    let admin_pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&admin_db_url())
        .await
        .unwrap();
    let redis_client = redis::Client::open(redis_url()).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client).await.unwrap();
    let s3 = WorkerS3Client::from_env().unwrap();

    s3.ensure_bucket(&s3.buckets.raw, false).await.unwrap();
    s3.ensure_bucket(&s3.buckets.artifacts, false).await.unwrap();
    s3.ensure_bucket(&s3.buckets.worm, true).await.unwrap();

    // Valid skinned GLB with 16x16 RGBA texture (1024 B uncompressed / 100 B compressed = 10.2:1 <= 50:1)
    let valid_glb = build_test_glb(16, 16, 100, true);
    let sha = hex::encode(Sha256::digest(&valid_glb));
    let raw_key = format!("test_pipeline/{}/hero_rigged.glb", Uuid::new_v4());
    s3.put_object(&s3.buckets.raw, &raw_key, valid_glb.clone(), "model/gltf-binary")
        .await
        .unwrap();

    let fx = seed_worker_fixture(&admin_pool, &raw_key, valid_glb.len() as i64, &sha).await;

    // Enqueue all 5 pipeline jobs with highest priority
    let job_types = [
        ("SERVER_VALIDATE", 29000i16),
        ("GEOMETRY_COMPRESS", 28900),
        ("KTX2_TRANSCODE", 28800),
        ("LOD_GENERATE", 28700),
        ("THUMBNAIL_RENDER", 28600),
    ];
    for (jt, prio) in job_types {
        sqlx::query(
            "INSERT INTO asset_processing_jobs (org_id, scene_id, branch_id, asset_version_id, job_type, status, priority)
             VALUES ($1, $2, $3, $4, $5::job_type_enum, 'QUEUED', $6)",
        )
        .bind(fx.org_id)
        .bind(fx.scene_id)
        .bind(fx.branch_id)
        .bind(fx.asset_version_id)
        .bind(jt)
        .bind(prio)
        .execute(&admin_pool)
        .await
        .unwrap();
    }

    // Drain all 5 jobs for this fixture
    let mut executed = 0usize;
    while executed < 5 {
        if let Some(job) = claim_next_job(&worker_pool, "worker-e2e", 45).await.unwrap() {
            if job.org_id == fx.org_id {
                execute_claimed_job(&worker_pool, &s3, &job).await.unwrap();
                executed += 1;
            }
        } else {
            break;
        }
    }
    assert_eq!(executed, 5);

    // Verify all 6 derived artifacts exist in DB (MESHOPT_GLB for skinned, KTX2_TEXTURES, LOD0..2, THUMBNAIL)
    let mut tx = begin_worker_org_tx(&worker_pool, fx.org_id).await.unwrap();
    let artifact_types: Vec<String> = sqlx::query_scalar(
        "SELECT artifact_type::text FROM asset_artifacts WHERE org_id = $1 AND asset_version_id = $2 ORDER BY artifact_type::text",
    )
    .bind(fx.org_id)
    .bind(fx.asset_version_id)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    let (val_status, proc_status): (String, String) = sqlx::query_as(
        "SELECT validation_status::text, processing_status::text FROM asset_versions WHERE id = $1",
    )
    .bind(fx.asset_version_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(val_status, "VALIDATED");
    assert_eq!(proc_status, "COMPLETED");
    assert!(artifact_types.contains(&"MESHOPT_GLB".to_string()));
    assert!(artifact_types.contains(&"KTX2_TEXTURES".to_string()));
    assert!(artifact_types.contains(&"LOD0".to_string()));
    assert!(artifact_types.contains(&"LOD1".to_string()));
    assert!(artifact_types.contains(&"LOD2".to_string()));
    assert!(artifact_types.contains(&"THUMBNAIL".to_string()));

    // 3. Outbox Relay publishes ASSET_PROCESSING_COMPLETED events to Redis
    let published = run_outbox_relay_once(&worker_pool, &redis, 50).await.unwrap();
    assert!(published >= 6);

    // 4. Lock Reaper expires stale node lock & broadcasts NodeLockExpired
    sqlx::query(
        "INSERT INTO scene_node_locks (org_id, scene_id, branch_id, node_id, holder_user_id, holder_session_id, acquire_request_id, acquired_at, renewed_at, expires_at)
         VALUES ($1, $2, $3, 'root/expired_node', $4, $5, $6, NOW() - INTERVAL '30 seconds', NOW() - INTERVAL '30 seconds', NOW() - INTERVAL '5 seconds')",
    )
    .bind(fx.org_id)
    .bind(fx.scene_id)
    .bind(fx.branch_id)
    .bind(fx.user_id)
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .execute(&admin_pool)
    .await
    .unwrap();

    let reaped_locks = run_lock_reaper_once(&worker_pool, &redis).await.unwrap();
    assert!(reaped_locks >= 1);

    // 5. WORM Audit Checkpointer archives signed Merkle Root to MinIO WORM bucket
    sqlx::query(
        "INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id)
         VALUES ($1, 'WORKER', $2, 'ASSET_PROCESSED', 'asset_version', $3, $4)",
    )
    .bind(fx.org_id)
    .bind(fx.user_id)
    .bind(fx.asset_version_id)
    .bind(fx.branch_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    let signing_key = SigningKey::generate(&mut OsRng);
    let cps = run_audit_checkpointer_once(&worker_pool, &s3, &signing_key, "kms-test-key")
        .await
        .unwrap();
    let cp = cps
        .iter()
        .find(|c| c.org_id == fx.org_id)
        .expect("checkpoint created for fixture org");
    assert!(s3.head_object_exists(&s3.buckets.worm, &cp.worm_object_key).await.unwrap());
}
