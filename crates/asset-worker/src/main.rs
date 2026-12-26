#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use asset_worker::error::WorkerError;
use asset_worker::reapers::{
    is_production_env, load_worm_signing_key_from_env, run_audit_checkpointer_once,
    run_lock_reaper_once, run_outbox_relay_once, AUDIT_CHECKPOINT_INTERVAL_SECONDS,
    LOCK_REAPER_INTERVAL_SECONDS, OUTBOX_RELAY_INTERVAL_MS,
};
use asset_worker::s3::WorkerS3Client;
use asset_worker::worker::{
    build_worker_pool, claim_next_job, execute_claimed_job, record_job_execution_failure,
    run_job_reaper_once, JOB_REAPER_INTERVAL_SECONDS, WORKER_LEASE_SECONDS,
};
use sqlx::PgPool;
use std::time::Duration;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

const UPLOAD_CLEANER_INTERVAL_SECONDS: u64 = 15 * 60;
const PENDING_MULTIPART_UPLOAD_ID: &str = "PENDING_INIT";

/// Bounded worker consumer lane count (`WORKER_CONCURRENCY`, clamped `1..=8`, default 2).
fn worker_concurrency_from_env() -> usize {
    std::env::var("WORKER_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 8))
        .unwrap_or(2)
}

/// Claims expired upload sessions and aborts their orphaned MinIO multipart uploads.
async fn clean_expired_upload_sessions_once(
    pool: &PgPool,
    s3: &WorkerS3Client,
) -> Result<usize, WorkerError> {
    let rows: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT session_id, org_id, s3_multipart_upload_id, raw_storage_key
         FROM fn_claim_expired_upload_sessions(50)",
    )
    .fetch_all(pool)
    .await?;

    let count = rows.len();
    for (session_id, org_id, upload_id, key) in rows {
        if upload_id == PENDING_MULTIPART_UPLOAD_ID || upload_id.trim().is_empty() {
            continue;
        }
        if let Err(err) = s3
            .abort_multipart_upload(&s3.buckets.raw, &key, &upload_id)
            .await
        {
            tracing::warn!(
                %session_id,
                %org_id,
                key = %key,
                error = %err,
                "failed to abort expired multipart upload in MinIO"
            );
        }
    }
    Ok(count)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(true)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,asset_worker=debug")),
        )
        .init();

    let worker_db_url = std::env::var("WORKER_DATABASE_URL").map_err(|_| {
        "WORKER_DATABASE_URL (non-superuser tessera_worker_role) must be set".to_string()
    })?;
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let worker_id = std::env::var("WORKER_ID").unwrap_or_else(|_| {
        let uuid = Uuid::new_v4().to_string();
        format!("tessera-worker-{}", uuid.get(..8).unwrap_or(uuid.as_str()))
    });

    let pool = build_worker_pool(&worker_db_url, 12).await?;
    let redis_client = redis::Client::open(redis_url)?;
    let redis = redis::aio::ConnectionManager::new(redis_client).await?;
    let s3 = WorkerS3Client::from_env()?;

    // Ensure buckets; in production a failure (including WORM Object Lock config) is fatal.
    let prod_env = is_production_env();
    for (bucket, object_lock) in [
        (&s3.buckets.raw, false),
        (&s3.buckets.artifacts, false),
        (&s3.buckets.worm, true),
    ] {
        match s3.ensure_bucket(bucket, object_lock).await {
            Ok(()) => {}
            Err(err) if prod_env => return Err(err.into()),
            Err(err) => {
                tracing::warn!(
                    bucket = %bucket,
                    error = %err,
                    "ensure_bucket failed in non-production; continuing"
                );
            }
        }
    }

    let signing_key = load_worm_signing_key_from_env()?;
    let kms_key_id = std::env::var("WORM_CHECKPOINT_KEY_ID")
        .unwrap_or_else(|_| "local-kms-ed25519".to_string());

    // Shared shutdown signal — spawned tasks check this to stop cleanly.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let concurrency = worker_concurrency_from_env();
    tracing::info!(
        worker_id = %worker_id,
        kms_key_id = %kms_key_id,
        consumer_lanes = concurrency,
        "tessera-asset-worker booted"
    );

    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    // 0. Bounded job consumer lanes (`AUDIT-P0-01`)
    for lane in 0..concurrency {
        let c_pool = pool.clone();
        let c_s3 = s3.clone();
        let c_worker_id = worker_id.clone();
        let mut rx = shutdown_rx.clone();
        handles.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => {
                        tracing::info!(lane, worker_id = %c_worker_id, "job consumer shutting down");
                        return;
                    }
                    claim_res = claim_next_job(&c_pool, &c_worker_id, WORKER_LEASE_SECONDS) => {
                        match claim_res {
                            Ok(Some(job)) => {
                                if let Err(err) = execute_claimed_job(&c_pool, &c_s3, &job).await {
                                    tracing::warn!(
                                        lane,
                                        org_id = %job.org_id,
                                        job_id = %job.job_id,
                                        job_type = %job.job_type,
                                        error = %err,
                                        "job execution failed"
                                    );
                                    if let Err(record_err) =
                                        record_job_execution_failure(&c_pool, &job, &err).await
                                    {
                                        tracing::error!(
                                            lane,
                                            org_id = %job.org_id,
                                            job_id = %job.job_id,
                                            error = %record_err,
                                            "failed to record job execution failure"
                                        );
                                    }
                                }
                            }
                            Ok(None) => {
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                                    _ = rx.changed() => {
                                        tracing::info!(lane, worker_id = %c_worker_id, "job consumer shutting down");
                                        return;
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::error!(
                                    lane,
                                    worker_id = %c_worker_id,
                                    error = %err,
                                    "claim_next_job failed"
                                );
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                                    _ = rx.changed() => {
                                        tracing::info!(lane, worker_id = %c_worker_id, "job consumer shutting down");
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }));
    }

    // 1. Job Reaper (10s interval)
    let jr_pool = pool.clone();
    handles.push(tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(JOB_REAPER_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match run_job_reaper_once(&jr_pool, 10.0).await {
                            Ok(reaped) => {
                                if !reaped.is_empty() {
                                    tracing::warn!(reaped_count = reaped.len(), "Job Reaper recovered expired leases");
                                }
                            }
                            Err(err) => {
                                tracing::error!(error = %err, "Job Reaper tick failed");
                            }
                        }
                    }
                    _ = rx.changed() => {
                        tracing::info!("Job Reaper shutting down");
                        return;
                    }
                }
            }
        }
    }));

    // 2. Lock Reaper (3s interval)
    let lr_pool = pool.clone();
    let lr_redis = redis.clone();
    handles.push(tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(LOCK_REAPER_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        if let Err(err) = run_lock_reaper_once(&lr_pool, &lr_redis).await {
                            tracing::error!(error = %err, "Lock Reaper tick failed");
                        }
                    }
                    _ = rx.changed() => {
                        tracing::info!("Lock Reaper shutting down");
                        return;
                    }
                }
            }
        }
    }));

    // 3. Outbox Relay (1s interval)
    let ob_pool = pool.clone();
    let ob_redis = redis.clone();
    handles.push(tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(OUTBOX_RELAY_INTERVAL_MS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        if let Err(err) = run_outbox_relay_once(&ob_pool, &ob_redis, 50).await {
                            tracing::error!(error = %err, "Outbox Relay tick failed");
                        }
                    }
                    _ = rx.changed() => {
                        tracing::info!("Outbox Relay shutting down");
                        return;
                    }
                }
            }
        }
    }));

    // 4. WORM Audit Checkpointer (15m interval)
    let ac_pool = pool.clone();
    let ac_s3 = s3.clone();
    let ac_key = signing_key.clone();
    let ac_key_id = kms_key_id.clone();
    handles.push(tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker =
                tokio::time::interval(Duration::from_secs(AUDIT_CHECKPOINT_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match run_audit_checkpointer_once(&ac_pool, &ac_s3, &ac_key, &ac_key_id).await {
                            Ok(checkpoints) if !checkpoints.is_empty() => {
                                tracing::info!(checkpoint_count = checkpoints.len(), "WORM audit checkpoints archived");
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::error!(error = %err, "Audit Checkpointer tick failed");
                            }
                        }
                    }
                    _ = rx.changed() => {
                        tracing::info!("Audit Checkpointer shutting down");
                        return;
                    }
                }
            }
        }
    }));

    // 5. Expired Upload Session Cleaner (15m interval)
    let uc_pool = pool.clone();
    let uc_s3 = s3.clone();
    handles.push(tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker =
                tokio::time::interval(Duration::from_secs(UPLOAD_CLEANER_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match clean_expired_upload_sessions_once(&uc_pool, &uc_s3).await {
                            Ok(n) if n > 0 => {
                                tracing::info!(cleaned_sessions = n, "aborted expired multipart uploads");
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::error!(error = %err, "Expired Upload Session Cleaner tick failed");
                            }
                        }
                    }
                    _ = rx.changed() => {
                        tracing::info!("Expired Upload Session Cleaner shutting down");
                        return;
                    }
                }
            }
        }
    }));

    // Wait for SIGTERM/SIGINT on Unix or Ctrl+C on Windows/other platforms.
    shutdown_signal().await?;
    if shutdown_tx.send(true).is_err() {
        tracing::debug!("all background tasks already stopped before shutdown broadcast");
    }

    tracing::info!("shutdown signal received, waiting for background tasks...");

    // Join all background tasks — they'll complete their current iteration and exit
    for handle in handles {
        if let Err(err) = handle.await {
            tracing::error!(error = %err, "background task join error during shutdown");
        }
    }

    tracing::info!("all background tasks drained, exiting cleanly");
    Ok(())
}

/// Cross-platform shutdown signal: SIGTERM or SIGINT on Unix, Ctrl+C elsewhere.
async fn shutdown_signal() -> Result<(), WorkerError> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm = signal(SignalKind::terminate()).map_err(|err| {
            WorkerError::Internal(format!("failed to listen for SIGTERM: {err}"))
        })?;
        let mut sigint = signal(SignalKind::interrupt()).map_err(|err| {
            WorkerError::Internal(format!("failed to listen for SIGINT: {err}"))
        })?;
        tokio::select! {
            _ = sigterm.recv() => tracing::info!("received SIGTERM"),
            _ = sigint.recv() => tracing::info!("received SIGINT"),
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.map_err(|err| {
            WorkerError::Internal(format!("failed to listen for Ctrl+C: {err}"))
        })?;
        tracing::info!("received Ctrl+C");
    }

    Ok(())
}
