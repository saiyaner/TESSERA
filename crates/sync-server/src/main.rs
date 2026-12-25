#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::time::Duration;
use sync_server::auth::{is_production_env, AuthService};
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use sync_server::s3::S3Client;
use sync_server::telemetry::init_json_tracing;
use sync_server::uploads::clean_expired_upload_sessions_once;
use sync_server::{build_cors_layer, build_router, AppState};
use tokio::sync::watch;
use tracing::{info, warn};

/// Cross-platform shutdown signal: SIGTERM or SIGINT on Unix, Ctrl+C elsewhere.
async fn shutdown_signal() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        tokio::select! {
            _ = sigterm.recv() => info!("received SIGTERM"),
            _ = sigint.recv() => info!("received SIGINT"),
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
        info!("received Ctrl+C");
    }

    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_json_tracing();

    let _ = build_cors_layer()
        .map_err(|message| format!("invalid CORS configuration: {message}"))?;
    let app_db_url = std::env::var("APP_DATABASE_URL")
        .map_err(|_| "APP_DATABASE_URL (non-superuser tessera_app_role) must be set".to_string())?;
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let bind_addr =
        std::env::var("SYNC_SERVER_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());

    let db = build_app_pool(&app_db_url, 20).await?;
    let redis_client = redis::Client::open(redis_url.as_str())?;
    let redis_conn = redis::aio::ConnectionManager::new(redis_client).await?;
    let s3 = S3Client::from_env()?;

    // Ensure MinIO buckets exist on startup. In production a failure is fatal;
    // in local development we warn and continue so a missing MinIO does not block boot.
    let bucket_specs = [
        (&s3.buckets.raw, false),
        (&s3.buckets.artifacts, false),
        (&s3.buckets.worm, true),
    ];
    for (bucket, object_lock) in bucket_specs {
        match s3.ensure_bucket(bucket, object_lock).await {
            Ok(()) => {}
            Err(err) if is_production_env() => return Err(err.into()),
            Err(err) => {
                warn!(bucket = %bucket, error = %err, "ensure_bucket failed (non-production); continuing");
            }
        }
    }

    let auth = AuthService::from_env(redis_conn.clone())?;
    let ws_hub = WsHub::new_with_pubsub(redis_conn, redis_url);

    let ws_hub_clone = ws_hub.clone();

    let app = build_router(AppState {
        db: db.clone(),
        auth: auth.clone(),
        ws_hub: ws_hub.clone(),
        s3: s3.clone(),
    });

    // Shared shutdown channel — when signalled, spawned tasks know to stop.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // 15-minute background cleaner aborting expired multipart upload sessions in MinIO.
    // `fn_claim_expired_upload_sessions` is cross-tenant and only granted to
    // `tessera_worker_role`; only spawn the cleaner when `WORKER_DATABASE_URL` is
    // configured, otherwise delegate to `asset-worker` to avoid permission-denied noise.
    let cleaner_handle = if let Some(worker_db_url) = std::env::var("WORKER_DATABASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        let worker_db = build_app_pool(&worker_db_url, 2).await?;
        let cleaner_s3 = s3.clone();
        Some(tokio::spawn({
            let mut rx = shutdown_rx.clone();
            async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(15 * 60));
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {
                            match clean_expired_upload_sessions_once(&worker_db, &cleaner_s3).await {
                                Ok(n) if n > 0 => info!(cleaned_sessions = n, "aborted expired multipart uploads"),
                                Ok(_) => {}
                                Err(err) => warn!(error = %err, "expired upload session cleaner tick failed"),
                            }
                        }
                        _ = rx.changed() => {
                            info!("upload cleaner shutting down");
                            return;
                        }
                    }
                }
            }
        }))
    } else {
        info!("expired upload cleaner delegated to asset-worker");
        None
    };

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        if let Err(err) = shutdown_signal().await {
            tracing::error!(error = %err, "failed to listen for shutdown signal");
        }
        let _ = shutdown_tx.send(true);
        info!("draining WebSocket connections...");
        ws_hub_clone.shutdown().await;
    });

    info!(bind_addr = %bind_addr, "tessera-sync-server listening");

    server.await?;
    info!("HTTP server shut down");

    // Wait for the background cleaner (if spawned) with a bounded timeout.
    if let Some(handle) = cleaner_handle {
        match tokio::time::timeout(Duration::from_secs(10), handle).await {
            Ok(Ok(())) => info!("upload cleaner stopped cleanly"),
            Ok(Err(err)) => warn!(error = %err, "upload cleaner task join error"),
            Err(_) => warn!("upload cleaner did not stop within 10s; detaching"),
        }
    }

    info!("tessera-sync-server exited cleanly");
    Ok(())
}
