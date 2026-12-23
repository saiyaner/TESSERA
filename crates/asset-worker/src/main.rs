use asset_worker::reapers::{
    load_worm_signing_key_from_env, run_audit_checkpointer_once, run_lock_reaper_once,
    run_outbox_relay_once, AUDIT_CHECKPOINT_INTERVAL_SECONDS, LOCK_REAPER_INTERVAL_SECONDS,
    OUTBOX_RELAY_INTERVAL_MS,
};
use asset_worker::s3::WorkerS3Client;
use asset_worker::worker::{
    build_worker_pool, claim_next_job, execute_claimed_job, run_job_reaper_once,
    JOB_REAPER_INTERVAL_SECONDS, WORKER_LEASE_SECONDS,
};
use std::time::Duration;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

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

    let worker_db_url = std::env::var("WORKER_DATABASE_URL")
        .expect("WORKER_DATABASE_URL (non-superuser tessera_worker_role) must be set");
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let worker_id = std::env::var("WORKER_ID")
        .unwrap_or_else(|_| format!("tessera-worker-{}", &Uuid::new_v4().to_string()[..8]));

    let pool = build_worker_pool(&worker_db_url, 12).await?;
    let redis_client = redis::Client::open(redis_url)?;
    let redis = redis::aio::ConnectionManager::new(redis_client).await?;
    let s3 = WorkerS3Client::from_env()?;

    let _ = s3.ensure_bucket(&s3.buckets.raw, false).await;
    let _ = s3.ensure_bucket(&s3.buckets.artifacts, false).await;
    let _ = s3.ensure_bucket(&s3.buckets.worm, true).await;

    let signing_key = load_worm_signing_key_from_env()?;
    let kms_key_id = std::env::var("WORM_CHECKPOINT_KEY_ID")
        .unwrap_or_else(|_| "local-kms-ed25519".to_string());

    tracing::info!(worker_id = %worker_id, kms_key_id = %kms_key_id, "tessera-asset-worker booted");

    // 1. Job Reaper (10s interval)
    let jr_pool = pool.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(JOB_REAPER_INTERVAL_SECONDS));
        loop {
            ticker.tick().await;
            if let Ok(reaped) = run_job_reaper_once(&jr_pool, 10.0).await {
                if !reaped.is_empty() {
                    tracing::warn!(reaped_count = reaped.len(), "Job Reaper recovered expired leases");
                }
            }
        }
    });

    // 2. Lock Reaper (3s interval)
    let lr_pool = pool.clone();
    let lr_redis = redis.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(LOCK_REAPER_INTERVAL_SECONDS));
        loop {
            ticker.tick().await;
            let _ = run_lock_reaper_once(&lr_pool, &lr_redis).await;
        }
    });

    // 3. Outbox Relay (1s interval)
    let ob_pool = pool.clone();
    let ob_redis = redis.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(OUTBOX_RELAY_INTERVAL_MS));
        loop {
            ticker.tick().await;
            let _ = run_outbox_relay_once(&ob_pool, &ob_redis, 50).await;
        }
    });

    // 4. WORM Audit Checkpointer (15m interval)
    let ac_pool = pool.clone();
    let ac_s3 = s3.clone();
    let ac_key = signing_key.clone();
    let ac_key_id = kms_key_id.clone();
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(Duration::from_secs(AUDIT_CHECKPOINT_INTERVAL_SECONDS));
        loop {
            ticker.tick().await;
            let _ = run_audit_checkpointer_once(&ac_pool, &ac_s3, &ac_key, &ac_key_id).await;
        }
    });

    // 5. Primary SKIP LOCKED Worker Loop
    loop {
        match claim_next_job(&pool, &worker_id, WORKER_LEASE_SECONDS).await {
            Ok(Some(job)) => {
                if let Err(err) = execute_claimed_job(&pool, &s3, &job).await {
                    tracing::error!(job_id = %job.job_id, error = %err, "worker job failed");
                }
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(250)).await,
            Err(err) => {
                tracing::error!(error = %err, "worker claim loop error");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
