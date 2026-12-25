//! Wave 14 — Security Headers, Cache-Control, HSTS & CORS Allowlist Integration Tests.
//!
//! 100% non-database: no PostgreSQL, no live Redis, no S3 and no external network
//! services are contacted. The only socket is an in-process loopback TCP listener
//! that answers redis-rs's initial `CLIENT SETINFO` handshake so `build_router` can
//! be constructed with the real `AuthService` / `WsHub` without a live Redis
//! server; no Redis command is ever issued against it. Every HTTP request is sent
//! in-memory through `sync_server::build_router` via `tower::ServiceExt::oneshot`,
//! exercising the actual `security_headers_middleware`, `build_cors_layer()`
//! allowlist, and `traceparent` middleware.

use std::ffi::OsString;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use redis::aio::ConnectionManager;
use sqlx::postgres::PgPoolOptions;
use sync_server::auth::AuthService;
use sync_server::collab::ws_hub::WsHub;
use sync_server::s3::{S3Buckets, S3Client};
use sync_server::{build_router, AppState};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

// =============================================================================
// Serialized Environment Management
// =============================================================================

const KNOWN_ENV_KEYS: [&str; 6] = [
    "TESSERA_ENV",
    "APP_ENV",
    "RUST_ENV",
    "ALLOW_DEV_AUTH_KEYS",
    "ENABLE_HSTS",
    "CORS_ALLOWED_ORIGINS",
];

const DEV_ENV_KEYS_TO_CLEAR: [&str; 5] = [
    "TESSERA_ENV",
    "APP_ENV",
    "RUST_ENV",
    "ALLOW_DEV_AUTH_KEYS",
    "ENABLE_HSTS",
];

/// Serializes tests because `build_router` / middleware read process-global env vars.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvSnapshot {
    saved: Vec<(String, Option<OsString>)>,
}

impl EnvSnapshot {
    fn capture() -> Self {
        let saved: Vec<(String, Option<OsString>)> = KNOWN_ENV_KEYS
            .iter()
            .map(|key| (key.to_string(), std::env::var_os(*key)))
            .collect();
        Self { saved }
    }
}

impl Drop for EnvSnapshot {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(val) => std::env::set_var(key.as_str(), val.as_os_str()),
                None => std::env::remove_var(key.as_str()),
            }
        }
    }
}

fn clear_env(keys: &[&str]) {
    for &key in keys {
        std::env::remove_var(key);
    }
}

fn configure_dev_env(cors_origins: &str) {
    clear_env(&DEV_ENV_KEYS_TO_CLEAR);
    std::env::set_var("TESSERA_ENV", "development");
    std::env::set_var("CORS_ALLOWED_ORIGINS", cors_origins);
}

fn configure_prod_env(cors_origins: &str) {
    clear_env(&DEV_ENV_KEYS_TO_CLEAR);
    std::env::set_var("TESSERA_ENV", "production");
    std::env::set_var("CORS_ALLOWED_ORIGINS", cors_origins);
}

// =============================================================================
// Offline Router Construction (in-process loopback stub for redis-rs handshake)
// =============================================================================

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2)
        .position(|pair| pair[0] == b'\r' && pair[1] == b'\n')
}

/// Returns byte length of one complete RESP array command at the start of
/// `buf`, or `None` when more bytes are required.
fn resp_command_len(buf: &[u8]) -> Option<usize> {
    if buf.first() != Some(&b'*') {
        return None;
    }
    let header_end = find_crlf(buf)?;
    let count: usize = std::str::from_utf8(&buf[1..header_end])
        .ok()?
        .parse()
        .ok()?;
    let mut pos = header_end + 2;
    for _ in 0..count {
        if buf.get(pos) != Some(&b'$') {
            return None;
        }
        let len_end = find_crlf(&buf[pos..])? + pos;
        if len_end <= pos {
            return None;
        }
        let len: usize = std::str::from_utf8(&buf[pos + 1..len_end])
            .ok()?
            .parse()
            .ok()?;
        pos = len_end + 2 + len + 2;
        if pos > buf.len() {
            return None;
        }
    }
    Some(pos)
}

async fn stub_redis_connection_manager() -> ConnectionManager {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind in-process loopback stub Redis listener");
    let addr = listener.local_addr().expect("read stub Redis local address");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut pending = Vec::new();
                let mut chunk = [0u8; 512];
                loop {
                    let read = match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    pending.extend_from_slice(&chunk[..read]);
                    while let Some(command_len) = resp_command_len(&pending) {
                        pending.drain(..command_len);
                        if socket.write_all(b"+OK\r\n").await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    let client = redis::Client::open(format!("redis://{addr}/"))
        .expect("open loopback stub redis client");
    ConnectionManager::new(client)
        .await
        .expect("complete redis-rs handshake against in-process stub")
}

async fn test_router() -> Router {
    let redis = stub_redis_connection_manager().await;
    let auth = AuthService::new_ephemeral(redis.clone())
        .expect("construct AuthService with ephemeral test keys");
    let ws_hub = WsHub::new(redis);
    // Lazy pool: never connects because tests only hit `/healthz` or framework
    // error paths that short-circuit before any handler touches PostgreSQL.
    let db = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy("postgres://tessera_test:tessera_test@127.0.0.1:1/tessera_test")
        .expect("construct lazy non-connecting test PgPool");
    // `S3Client::new` only builds an HTTP client config; no network request is sent.
    let s3 = S3Client::new(
        "http://127.0.0.1:9000",
        "test-access-key",
        "test-secret-key",
        S3Buckets {
            raw: "tessera-raw-assets".to_string(),
            artifacts: "tessera-derived-artifacts".to_string(),
            worm: "tessera-audit-worm".to_string(),
        },
    )
    .expect("construct offline test S3Client");
    build_router(AppState {
        db,
        auth,
        ws_hub,
        s3,
    })
}

// =============================================================================
// Request / Assertion Helpers
// =============================================================================

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .body(Body::empty())
        .expect("construct in-memory request");
    app.clone()
        .oneshot(request)
        .await
        .expect("router oneshot response")
}

fn header_str<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

fn assert_common_security_headers(response: &Response) {
    assert_eq!(header_str(response, "x-frame-options"), Some("DENY"));
    assert_eq!(
        header_str(response, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        header_str(response, "referrer-policy"),
        Some("no-referrer")
    );
    assert_eq!(header_str(response, "x-xss-protection"), Some("0"));
    assert_eq!(
        header_str(response, "content-security-policy"),
        Some(
            "default-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
        )
    );
}

// =============================================================================
// Tests
// =============================================================================

#[tokio::test]
async fn security_headers_present_and_hsts_omitted_in_dev_mode() {
    let _lock = ENV_LOCK.lock().await;
    let _snapshot = EnvSnapshot::capture();
    configure_dev_env("http://localhost:5173,http://127.0.0.1:5173");

    let app = test_router().await;

    let health = send(&app, Method::GET, "/healthz", &[]).await;
    assert_eq!(health.status(), StatusCode::OK);
    assert_common_security_headers(&health);
    assert_eq!(header_str(&health, "strict-transport-security"), None);
    assert_eq!(header_str(&health, "cache-control"), None);
    assert_eq!(header_str(&health, "pragma"), None);

    // Security headers also wrap framework-generated error responses (405).
    let not_allowed = send(&app, Method::GET, "/api/v1/auth/login", &[]).await;
    assert_eq!(not_allowed.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_common_security_headers(&not_allowed);
    assert_eq!(
        header_str(&not_allowed, "strict-transport-security"),
        None
    );
}

#[tokio::test]
async fn no_store_cache_headers_apply_to_auth_guest_review_ticket_and_guest_link_paths() {
    let _lock = ENV_LOCK.lock().await;
    let _snapshot = EnvSnapshot::capture();
    configure_dev_env("http://localhost:5173,http://127.0.0.1:5173");

    let app = test_router().await;

    let protected_paths = [
        (Method::GET, "/api/v1/auth", StatusCode::NOT_FOUND),
        (Method::GET, "/api/v1/auth/login", StatusCode::METHOD_NOT_ALLOWED),
        (Method::GET, "/api/v1/auth/register", StatusCode::METHOD_NOT_ALLOWED),
        (Method::GET, "/api/v1/auth/refresh", StatusCode::METHOD_NOT_ALLOWED),
        (
            Method::GET,
            "/api/v1/auth/mfa/enroll",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/auth/mfa/verify",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/auth/password-reset/request",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/auth/password-reset/verify",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/auth/password-reset/complete",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::POST,
            "/api/v1/auth/sessions",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/auth/sessions/11111111-1111-4111-8111-111111111111",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::POST,
            "/api/v1/guest-reviews/some-token",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::POST,
            "/api/v1/guest-reviews/branches/123/asset",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (Method::GET, "/api/v1/guest-reviews", StatusCode::NOT_FOUND),
        (Method::GET, "/api/v1/ws-tickets", StatusCode::METHOD_NOT_ALLOWED),
        (
            Method::PUT,
            "/api/v1/branches/123/guest-links",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/guest-links/link-1",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
    ];

    for (method, path, expected_status) in protected_paths {
        let response = send(&app, method, path, &[]).await;
        assert_eq!(
            response.status(),
            expected_status,
            "unexpected status for {path}"
        );
        assert_eq!(
            header_str(&response, "cache-control"),
            Some("no-store"),
            "missing Cache-Control: no-store for {path}"
        );
        assert_eq!(
            header_str(&response, "pragma"),
            Some("no-cache"),
            "missing Pragma: no-cache for {path}"
        );
    }

    // Non-sensitive paths must not receive blanket no-store headers.
    for (method, path) in [
        (Method::PUT, "/api/v1/scenes"),
        (Method::GET, "/healthz"),
    ] {
        let response = send(&app, method, path, &[]).await;
        assert_eq!(
            header_str(&response, "cache-control"),
            None,
            "unexpected Cache-Control for {path}"
        );
        assert_eq!(
            header_str(&response, "pragma"),
            None,
            "unexpected Pragma for {path}"
        );
    }
}

#[tokio::test]
async fn hsts_is_emitted_in_production_and_when_enable_hsts_is_forced() {
    let _lock = ENV_LOCK.lock().await;
    let _snapshot = EnvSnapshot::capture();

    configure_dev_env("https://app.tessera.studio");
    let dev_app = test_router().await;
    let dev_response = send(&dev_app, Method::GET, "/healthz", &[]).await;
    assert_eq!(dev_response.status(), StatusCode::OK);
    assert_eq!(header_str(&dev_response, "strict-transport-security"), None);

    configure_prod_env("https://app.tessera.studio");
    let prod_app = test_router().await;
    let prod_response = send(&prod_app, Method::GET, "/healthz", &[]).await;
    assert_eq!(prod_response.status(), StatusCode::OK);
    assert_eq!(
        header_str(&prod_response, "strict-transport-security"),
        Some("max-age=31536000; includeSubDomains")
    );
    assert_common_security_headers(&prod_response);

    configure_dev_env("http://localhost:5173");
    std::env::set_var("ENABLE_HSTS", "true");
    let forced_app = test_router().await;
    let forced_response = send(&forced_app, Method::GET, "/healthz", &[]).await;
    assert_eq!(forced_response.status(), StatusCode::OK);
    assert_eq!(
        header_str(&forced_response, "strict-transport-security"),
        Some("max-age=31536000; includeSubDomains")
    );
}

#[tokio::test]
async fn cors_allowlist_allows_configured_origins_and_rejects_foreign_origins() {
    let _lock = ENV_LOCK.lock().await;
    let _snapshot = EnvSnapshot::capture();
    configure_dev_env("https://app.tessera.studio,http://localhost:5173");

    let app = test_router().await;

    // Configured origin receives matching CORS + security headers on simple requests.
    let allowed = send(
        &app,
        Method::GET,
        "/healthz",
        &[("origin", "https://app.tessera.studio")],
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(
        header_str(&allowed, "access-control-allow-origin"),
        Some("https://app.tessera.studio")
    );
    assert_eq!(
        header_str(&allowed, "access-control-allow-credentials"),
        Some("true")
    );
    assert_common_security_headers(&allowed);

    let allowed_localhost = send(
        &app,
        Method::GET,
        "/healthz",
        &[("origin", "http://localhost:5173")],
    )
    .await;
    assert_eq!(allowed_localhost.status(), StatusCode::OK);
    assert_eq!(
        header_str(&allowed_localhost, "access-control-allow-origin"),
        Some("http://localhost:5173")
    );

    // Foreign origin must never receive Access-Control-Allow-Origin (no wildcard/reflection).
    let evil = send(
        &app,
        Method::GET,
        "/healthz",
        &[("origin", "https://evil.example")],
    )
    .await;
    assert_eq!(evil.status(), StatusCode::OK);
    assert_eq!(header_str(&evil, "access-control-allow-origin"), None);

    // Preflight from an allowed origin succeeds with configured methods and headers.
    let preflight = send(
        &app,
        Method::OPTIONS,
        "/api/v1/auth/login",
        &[
            ("origin", "https://app.tessera.studio"),
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", "authorization,content-type"),
        ],
    )
    .await;
    assert_eq!(preflight.status(), StatusCode::OK);
    assert_eq!(
        header_str(&preflight, "access-control-allow-origin"),
        Some("https://app.tessera.studio")
    );
    let allow_methods = header_str(&preflight, "access-control-allow-methods").unwrap_or_default();
    assert!(
        allow_methods.contains("POST"),
        "expected POST in allow-methods: {allow_methods:?}"
    );
    let allow_headers = header_str(&preflight, "access-control-allow-headers").unwrap_or_default();
    assert!(
        allow_headers.contains("authorization"),
        "expected authorization in allow-headers: {allow_headers:?}"
    );
    assert!(
        allow_headers.contains("content-type"),
        "expected content-type in allow-headers: {allow_headers:?}"
    );

    // Preflight from a foreign origin must not be granted CORS access.
    let evil_preflight = send(
        &app,
        Method::OPTIONS,
        "/api/v1/auth/login",
        &[
            ("origin", "https://evil.example"),
            ("access-control-request-method", "POST"),
        ],
    )
    .await;
    assert_eq!(evil_preflight.status(), StatusCode::OK);
    assert_eq!(
        header_str(&evil_preflight, "access-control-allow-origin"),
        None
    );
}
