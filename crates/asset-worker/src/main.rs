use asset_worker::reapers::{
    load_worm_signing_key_from_env, run_audit_checkpointer_once, run_lock_reaper_once,
    run_outbox_relay_once, AUDIT_CHECKPOINT_INTERVAL_SECONDS, LOCK_REAPER_INTERVAL_SECONDS,
    OUTBOX_RELAY_INTERVAL_MS,
};
use asset_worker::s3::WorkerS3Client;
use asset_worker::worker::{
    build_worker_pool, run_job_reaper_once, JOB_REAPER_INTERVAL_SECONDS,
};
// Wave 2 W2-D: job consumer loop will consume these primitives.
#[allow(unused_imports)]
use asset_worker::worker::{claim_next_job, execute_claimed_job, WORKER_LEASE_SECONDS};
use std::time::Duration;
use tokio::sync::watch;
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

    // Shared shutdown signal — spawned tasks check this to stop cleanly.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    tracing::info!(worker_id = %worker_id, kms_key_id = %kms_key_id, "tessera-asset-worker booted");

    // 1. Job Reaper (10s interval)
    let jr_pool = pool.clone();
    let jr_handle = tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(JOB_REAPER_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        if let Ok(reaped) = run_job_reaper_once(&jr_pool, 10.0).await {
                            if !reaped.is_empty() {
                                tracing::warn!(reaped_count = reaped.len(), "Job Reaper recovered expired leases");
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
    });

    // 2. Lock Reaper (3s interval)
    let lr_pool = pool.clone();
    let lr_redis = redis.clone();
    let lr_handle = tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(LOCK_REAPER_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let _ = run_lock_reaper_once(&lr_pool, &lr_redis).await;
                    }
                    _ = rx.changed() => {
                        tracing::info!("Lock Reaper shutting down");
                        return;
                    }
                }
            }
        }
    });

    // 3. Outbox Relay (1s interval)
    let ob_pool = pool.clone();
    let ob_redis = redis.clone();
    let ob_handle = tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(OUTBOX_RELAY_INTERVAL_MS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let _ = run_outbox_relay_once(&ob_pool, &ob_redis, 50).await;
                    }
                    _ = rx.changed() => {
                        tracing::info!("Outbox Relay shutting down");
                        return;
                    }
                }
            }
        }
    });

    // 4. WORM Audit Checkpointer (15m interval)
    let ac_pool = pool.clone();
    let ac_s3 = s3.clone();
    let ac_key = signing_key.clone();
    let ac_key_id = kms_key_id.clone();
    let ac_handle = tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker =
                tokio::time::interval(Duration::from_secs(AUDIT_CHECKPOINT_INTERVAL_SECONDS));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let _ = run_audit_checkpointer_once(&ac_pool, &ac_s3, &ac_key, &ac_key_id).await;
                    }
                    _ = rx.changed() => {
                        tracing::info!("Audit Checkpointer shutting down");
                        return;
                    }
                }
            }
        }
    });

    // Wait for SIGTERM/SIGINT on Unix or Ctrl+C on Windows/other platforms.
    shutdown_signal().await;
    let _ = shutdown_tx.send(true);

    tracing::info!("shutdown signal received, waiting for background tasks...");

    // Join all background tasks — they'll complete their current iteration and exit
    jr_handle.await.ok();
    lr_handle.await.ok();
    ob_handle.await.ok();
    ac_handle.await.ok();

    tracing::info!("all background tasks drained, exiting cleanly");
    Ok(())
}

/// Cross-platform shutdown signal: SIGTERM or SIGINT on Unix, Ctrl+C elsewhere.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to listen for SIGTERM");
        let mut sigint =
            signal(SignalKind::interrupt()).expect("failed to listen for SIGINT");
        tokio::select! {
            _ = sigterm.recv() => tracing::info!("received SIGTERM"),
            _ = sigint.recv() => tracing::info!("received SIGINT"),
        }
    }

    #[cfg(not(unix))]
    {
        match tokio::signal::ctrl_c().await {
            Ok(()) => tracing::info!("received Ctrl+C"),
            Err(err) => tracing::error!(error = %err, "failed to listen for Ctrl+C"),
        }
    }
}
