use std::time::Duration;
use tokio::sync::watch;
use tracing::info;
use sync_server::auth::AuthService;
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use sync_server::s3::S3Client;
use sync_server::telemetry::init_json_tracing;
use sync_server::uploads::clean_expired_upload_sessions_once;
use sync_server::{build_router, AppState};

/// Graceful shutdown handler for the sync-server.
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_json_tracing();

    let app_db_url = std::env::var("APP_DATABASE_URL")
        .expect("APP_DATABASE_URL (non-superuser tessera_app_role) must be set");
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let bind_addr =
        std::env::var("SYNC_SERVER_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());

    let db = build_app_pool(&app_db_url, 20).await?;
    let redis_client = redis::Client::open(redis_url.as_str())?;
    let redis_conn = redis::aio::ConnectionManager::new(redis_client).await?;
    let s3 = S3Client::from_env()?;

    // Ensure MinIO buckets exist on startup (non-fatal if already present)
    let _ = s3.ensure_bucket(&s3.buckets.raw, false).await;
    let _ = s3.ensure_bucket(&s3.buckets.artifacts, false).await;
    let _ = s3.ensure_bucket(&s3.buckets.worm, true).await;

    let auth = AuthService::from_env(redis_conn.clone())?;
    let ws_hub = WsHub::new_with_pubsub(redis_conn, redis_url);

    let ws_hub_clone = ws_hub.clone();

    let app = build_router(AppState {
        db: db.clone(),
        auth: auth.clone(),
        ws_hub: ws_hub.clone(),
        s3: s3.clone(),
    });

    // Shared shutdown channel — when closed, spawned tasks know to stop.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // 15-minute background cleaner aborting expired multipart upload sessions in MinIO.
    let cleaner_handle = tokio::spawn({
        let mut rx = shutdown_rx.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15 * 60));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match clean_expired_upload_sessions_once(&db, &s3).await {
                            Ok(n) if n > 0 => info!(cleaned_sessions = n, "aborted expired multipart uploads"),
                            Ok(_) => {}
                            Err(err) => tracing::warn!(error = %err, "expired upload session cleaner tick failed"),
                        }
                    }
                    _ = rx.changed() => {
                        info!("upload cleaner shutting down");
                        return;
                    }
                }
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    let server = axum::serve(listener, app);

    info!(bind_addr = %bind_addr, "tessera-sync-server listening");

    // Wait for SIGTERM or SIGINT, then gracefully shut down
    let (signal_tx, mut signal_rx) = watch::channel(false);

    // Spawn signal handlers
    let tx1 = signal_tx.clone();
    let sig_term_handle = tokio::spawn(async move {
        let mut sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM");
        sig.recv().await;
        info!("received SIGTERM");
        let _ = tx1.send(true);
    });
    
    let tx2 = signal_tx.clone();
    let sig_int_handle = tokio::spawn(async move {
        let mut sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .expect("failed to listen for SIGINT");
        sig.recv().await;
        info!("received SIGINT");
        let _ = tx2.send(true);
    });

    // Signal handler finished, shutdown requested
    let _ = signal_rx.changed();
    info!("shutdown signal received");

    // Abort signal tasks since we've been notified
    sig_term_handle.abort();
    sig_int_handle.abort();

    // Signal the background cleaner to stop
    let _ = shutdown_tx.send(true);

    // Drain WebSocket connections from the hub
    info!("draining WebSocket connections...");
    ws_hub_clone.shutdown().await;

    // Gracefully shut down HTTP server
    info!("shutting down HTTP server...");
    server.await.expect("HTTP server error during graceful shutdown");
    info!("HTTP server shut down");

    // Wait for background tasks
    cleaner_handle.await.ok();

    info!("tessera-sync-server exited cleanly");
    Ok(())
}
