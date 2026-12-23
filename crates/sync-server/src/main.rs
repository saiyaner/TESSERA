use std::time::Duration;
use sync_server::auth::AuthService;
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use sync_server::s3::S3Client;
use sync_server::telemetry::init_json_tracing;
use sync_server::uploads::clean_expired_upload_sessions_once;
use sync_server::{build_router, AppState};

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

    // 15-minute background cleaner aborting expired multipart upload sessions in MinIO
    let cleaner_db = db.clone();
    let cleaner_s3 = s3.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15 * 60));
        loop {
            ticker.tick().await;
            match clean_expired_upload_sessions_once(&cleaner_db, &cleaner_s3).await {
                Ok(n) if n > 0 => tracing::info!(cleaned_sessions = n, "aborted expired multipart uploads"),
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "expired upload session cleaner tick failed"),
            }
        }
    });

    let auth = AuthService::from_env(redis_conn.clone())?;
    let ws_hub = WsHub::new_with_pubsub(redis_conn, redis_url);

    let app = build_router(AppState {
        db,
        auth,
        ws_hub,
        s3,
    });

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!(bind_addr = %bind_addr, "tessera-sync-server listening");
    axum::serve(listener, app).await?;
    Ok(())
}
