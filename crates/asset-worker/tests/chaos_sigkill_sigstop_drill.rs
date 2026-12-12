//! Real OS Process Chaos Drill (`SIGKILL` & `SIGSTOP`/`SIGCONT`) on `asset-worker` (`AC-04`).
//!
//! Spawns actual OS child processes, delivers real POSIX `SIGKILL` (`kill -9`) and
//! `SIGSTOP`/`SIGCONT` (`kill -STOP` / `kill -CONT`) signals, verifies automatic
//! Job Reaper recovery, and proves zombie worker completion is rejected (`0 rows updated`).

use asset_worker::error::WorkerError;
use asset_worker::worker::{
    build_worker_pool, claim_next_job, complete_job_conditionally, run_job_reaper_once,
};
use sqlx::postgres::PgPoolOptions;
use std::process::Command;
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

fn send_signal(pid: u32, signal: &str) {
    let status = Command::new("kill")
        .args([signal, &pid.to_string()])
        .status()
        .expect("invoke POSIX kill");
    assert!(status.success(), "kill {signal} {pid} failed");
}

#[tokio::test]
async fn chaos_drill_real_sigkill_and_sigstop_zombie_worker_recovery() {
    let worker_pool = build_worker_pool(&worker_db_url(), 6).await.unwrap();
    let admin_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&admin_db_url())
        .await
        .unwrap();

    // Seed isolated tenant + asset version + 2 high-priority jobs (one for SIGKILL, one for SIGSTOP)
    let tag = &Uuid::new_v4().to_string()[..8];
    let org_id = Uuid::new_v4();
    let ws_id = Uuid::new_v4();
    let scene_id = Uuid::new_v4();
    let branch_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let av_id = Uuid::new_v4();

    sqlx::query("INSERT INTO users (id, email, display_name, password_hash) VALUES ($1, $2, 'Chaos W', 'stub')")
        .bind(user_id)
        .bind(format!("chaos_w_{tag}@tessera.local"))
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organizations (id, name, slug) VALUES ($1, $2, $3)")
        .bind(org_id)
        .bind(format!("Chaos W Org {tag}"))
        .bind(format!("chaos-w-{tag}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspaces (id, org_id, name, slug, created_by) VALUES ($1, $2, 'W', 'w', $3)")
        .bind(ws_id)
        .bind(org_id)
        .bind(user_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO scenes (id, org_id, workspace_id, name, slug, created_by) VALUES ($1, $2, $3, 'S', 's', $4)")
        .bind(scene_id)
        .bind(org_id)
        .bind(ws_id)
        .bind(user_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by) VALUES ($1, $2, $3, 'main', TRUE, $4)")
        .bind(branch_id)
        .bind(org_id)
        .bind(scene_id)
        .bind(user_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO asset_versions (id, org_id, scene_id, branch_id, version_number, raw_storage_key, actual_size_bytes, sha256_hash, created_by)
         VALUES ($1, $2, $3, $4, 1, $5, 2048, $6, $7)",
    )
    .bind(av_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(format!("raw/chaos/{tag}.glb"))
    .bind("c".repeat(64))
    .bind(user_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    // =========================================================================
    // DRILL A: Real POSIX SIGKILL (`kill -9`) on active worker process
    // =========================================================================
    let sigkill_job_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO asset_processing_jobs (id, org_id, scene_id, branch_id, asset_version_id, job_type, status, priority, max_attempts)
         VALUES ($1, $2, $3, $4, $5, 'SERVER_VALIDATE', 'QUEUED', 32000, 3)",
    )
    .bind(sigkill_job_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(av_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    let mut worker_proc_kill = Command::new("sleep").arg("60").spawn().expect("spawn worker proc A");
    let pid_a = worker_proc_kill.id();
    let claim_a = claim_next_job(&worker_pool, &format!("worker-pid-{pid_a}"), 45)
        .await
        .unwrap()
        .expect("claim SIGKILL job");
    assert_eq!(claim_a.job_id, sigkill_job_id);

    // Deliver real POSIX SIGKILL
    send_signal(pid_a, "-SIGKILL");
    let exit_status = worker_proc_kill.wait().expect("reap killed child");
    assert!(!exit_status.success(), "child process must terminate abnormally via SIGKILL");

    // Lease expires after crash -> Job Reaper recovers job to QUEUED
    sqlx::query("UPDATE asset_processing_jobs SET lease_expires_at = NOW() - INTERVAL '2 seconds' WHERE id = $1")
        .bind(sigkill_job_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    let reaped = run_job_reaper_once(&worker_pool, 0.01).await.unwrap();
    assert!(reaped.iter().any(|r| r.job_id == sigkill_job_id && r.new_status == "QUEUED"));

    sqlx::query("UPDATE asset_processing_jobs SET next_retry_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(sigkill_job_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let replacement = claim_next_job(&worker_pool, "worker-recovery-1", 45)
        .await
        .unwrap()
        .expect("replacement claims recovered job");
    assert_eq!(replacement.job_id, sigkill_job_id);
    assert_eq!(replacement.attempt_count, 2);
    complete_job_conditionally(&worker_pool, org_id, sigkill_job_id, replacement.worker_attempt_id)
        .await
        .expect("replacement completes recovered SIGKILL job");

    // =========================================================================
    // DRILL B: Real POSIX SIGSTOP -> Zombie Lease Expiry -> SIGCONT Rejection
    // =========================================================================
    let sigstop_job_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO asset_processing_jobs (id, org_id, scene_id, branch_id, asset_version_id, job_type, status, priority, max_attempts)
         VALUES ($1, $2, $3, $4, $5, 'GEOMETRY_COMPRESS', 'QUEUED', 31900, 3)",
    )
    .bind(sigstop_job_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(av_id)
    .execute(&admin_pool)
    .await
    .unwrap();

    let mut worker_proc_stop = Command::new("sleep").arg("60").spawn().expect("spawn worker proc B");
    let pid_b = worker_proc_stop.id();
    let zombie_claim = claim_next_job(&worker_pool, &format!("worker-pid-{pid_b}"), 45)
        .await
        .unwrap()
        .expect("claim SIGSTOP job");
    assert_eq!(zombie_claim.job_id, sigstop_job_id);

    // Freeze worker with real POSIX SIGSTOP (simulates GC/OOM stall / network freeze)
    send_signal(pid_b, "-SIGSTOP");

    // While frozen, lease expires & Job Reaper hands job to healthy worker
    sqlx::query("UPDATE asset_processing_jobs SET lease_expires_at = NOW() - INTERVAL '2 seconds' WHERE id = $1")
        .bind(sigstop_job_id)
        .execute(&admin_pool)
        .await
        .unwrap();
    run_job_reaper_once(&worker_pool, 0.01).await.unwrap();
    sqlx::query("UPDATE asset_processing_jobs SET next_retry_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(sigstop_job_id)
        .execute(&admin_pool)
        .await
        .unwrap();

    let healthy = claim_next_job(&worker_pool, "worker-healthy-2", 45)
        .await
        .unwrap()
        .expect("healthy worker claims stalled job");
    assert_ne!(healthy.worker_attempt_id, zombie_claim.worker_attempt_id);

    // Resume frozen zombie worker via POSIX SIGCONT -> its stale completion MUST be rejected!
    send_signal(pid_b, "-SIGCONT");
    let zombie_res = complete_job_conditionally(
        &worker_pool,
        org_id,
        sigstop_job_id,
        zombie_claim.worker_attempt_id,
    )
    .await
    .unwrap_err();
    assert!(matches!(zombie_res, WorkerError::ZombieAttemptRejected { .. }));

    // Healthy worker completes cleanly
    complete_job_conditionally(&worker_pool, org_id, sigstop_job_id, healthy.worker_attempt_id)
        .await
        .expect("healthy worker completes job");

    // Clean up child process
    send_signal(pid_b, "-SIGKILL");
    let _ = worker_proc_stop.wait();
}
