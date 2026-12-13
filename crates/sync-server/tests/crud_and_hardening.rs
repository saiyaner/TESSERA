//! Integration tests for persistent `AuthService::from_env` keys, CORS allowlist
//! hardening, `POST /api/v1/auth/register`, login primary-org resolution, and
//! tenant-isolated CRUD endpoints under PostgreSQL `FORCE ROW LEVEL SECURITY`.

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use chrono::Utc;
use shared_protocol::rest::{
    BranchDto, CreateBranchRequest, CreateSceneRequest, LoginRequest, LoginResponse,
    OrgRole, OrganizationDto, RegisterRequest, SceneDto, SpatialAnnotationDto, TechnicalBudgetSpec,
    WorkspaceDto,
};
use sync_server::auth::AuthService;
use sync_server::collab::ws_hub::WsHub;
use sync_server::db::build_app_pool;
use sync_server::s3::S3Client;
use sync_server::{build_router, AppState};
use tower::ServiceExt;
use uuid::Uuid;

fn app_db_url() -> String {
    std::env::var("APP_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://tessera_app_role:change_me_app_password@127.0.0.1:5432/tessera_db".into()
    })
}

fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into())
}

async fn setup_app_state() -> AppState {
    let app_pool = build_app_pool(&app_db_url(), 10)
        .await
        .expect("connect APP_DATABASE_URL as non-superuser tessera_app_role");
    let redis_client = redis::Client::open(redis_url()).expect("open redis client");
    let redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect redis");
    let auth = AuthService::from_env(redis.clone()).expect("AuthService::from_env");
    let ws_hub = WsHub::new(redis);
    let s3 = S3Client::from_env().expect("S3Client::from_env");
    AppState {
        db: app_pool,
        auth,
        ws_hub,
        s3,
    }
}

#[tokio::test]
async fn from_env_preserves_totp_and_jwt_keys_across_restarts() {
    let redis_client = redis::Client::open(redis_url()).expect("open redis");
    let redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect redis");

    // Instance #1 (before simulated restart)
    let auth_before = AuthService::from_env(redis.clone()).expect("auth_before");
    let (encrypted_totp, _uri, raw_secret) = auth_before
        .generate_totp_enrollment("restart-verify@tessera.studio")
        .expect("enroll TOTP");

    let user_id = Uuid::new_v4();
    let org_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let jwt = auth_before
        .issue_access_token(
            user_id,
            org_id,
            session_id,
            OrgRole::OrgOwner,
            true,
            true,
            Some(Utc::now()),
        )
        .expect("issue JWT");

    // Instance #2 (after simulated restart)
    let auth_after = AuthService::from_env(redis).expect("auth_after");
    let decrypted_secret = auth_after
        .decrypt_totp_secret(&encrypted_totp)
        .expect("AuthService::from_env after restart must decrypt existing TOTP secret");
    assert_eq!(decrypted_secret, raw_secret);

    let verified_claims = auth_after
        .verify_access_token(&jwt)
        .expect("AuthService::from_env after restart must verify existing Ed25519 JWT");
    assert_eq!(verified_claims.sub, user_id);
    assert_eq!(verified_claims.org_id, org_id);
    assert_eq!(verified_claims.session_id, session_id);
}

#[tokio::test]
async fn cors_allowlist_permits_configured_origin_and_blocks_evil_origin() {
    let state = setup_app_state().await;
    let app = build_router(state);

    // 1. Allowed origin (`http://localhost:5173`)
    let allowed_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/api/v1/scenes")
                .header(header::ORIGIN, "http://localhost:5173")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        allowed_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:5173")
    );
    assert_eq!(
        allowed_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );

    // 2. Unlisted untrusted origin (`https://evil.example.com`)
    let blocked_resp = app
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/api/v1/scenes")
                .header(header::ORIGIN, "https://evil.example.com")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_ne!(
        blocked_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("https://evil.example.com")
    );
    assert_ne!(
        blocked_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
}

#[tokio::test]
async fn register_login_and_crud_endpoints_work_under_force_rls() {
    let state = setup_app_state().await;
    let app = build_router(state.clone());

    let suffix = &Uuid::new_v4().to_string()[..8];
    let email = format!("crud-{suffix}@tessera.studio");
    let password = format!("Tessera!{suffix}");
    let org_name = format!("Studio {suffix}");

    // 1. POST /api/v1/auth/register
    let reg_req = RegisterRequest {
        display_name: format!("Architect {suffix}"),
        email: email.clone(),
        password: password.clone(),
        org_name: org_name.clone(),
        enable_mfa: false,
    };
    let reg_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&reg_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(reg_resp.status(), StatusCode::OK);
    let set_cookie = reg_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        set_cookie.contains("tessera_refresh_token="),
        "register must set rotating refresh cookie, got: {set_cookie}"
    );

    let reg_body = to_bytes(reg_resp.into_body(), 1024 * 1024).await.unwrap();
    let reg_json: LoginResponse = serde_json::from_slice(&reg_body).unwrap();
    assert!(!reg_json.access_token.is_empty());
    assert_eq!(reg_json.user.email, email);

    // 2. POST /api/v1/auth/login with same credentials -> org-scoped JWT
    let login_req = LoginRequest {
        email: email.clone(),
        password,
        totp_code: None,
    };
    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&login_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_body = to_bytes(login_resp.into_body(), 1024 * 1024).await.unwrap();
    let login_json: LoginResponse = serde_json::from_slice(&login_body).unwrap();
    let bearer = format!("Bearer {}", login_json.access_token);
    let claims = state
        .auth
        .verify_access_token(&login_json.access_token)
        .expect("verify login JWT");
    assert_ne!(
        claims.org_id,
        Uuid::nil(),
        "login JWT must resolve caller's primary organization ID"
    );

    // 3. GET /api/v1/organizations under FORCE RLS
    let orgs_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/organizations")
                .header(header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(orgs_resp.status(), StatusCode::OK);
    let orgs: Vec<OrganizationDto> = serde_json::from_slice(
        &to_bytes(orgs_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(orgs.len(), 1);
    assert_eq!(orgs[0].name, org_name);

    // 4. GET /api/v1/workspaces under FORCE RLS
    let ws_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/workspaces")
                .header(header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ws_resp.status(), StatusCode::OK);
    let workspaces: Vec<WorkspaceDto> = serde_json::from_slice(
        &to_bytes(ws_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(workspaces.len(), 1);
    let workspace_id = workspaces[0].id;

    // 5. GET /api/v1/scenes & POST /api/v1/scenes
    let scenes_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/scenes")
                .header(header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scenes_resp.status(), StatusCode::OK);
    let initial_scenes: Vec<SceneDto> = serde_json::from_slice(
        &to_bytes(scenes_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert!(!initial_scenes.is_empty());

    let new_scene_req = CreateSceneRequest {
        workspace_id,
        name: format!("Aero Intake {suffix}"),
        slug: format!("aero-intake-{suffix}"),
        description: Some("Integration CRUD scene".to_string()),
        budget: TechnicalBudgetSpec {
            max_poly_budget: 140_000,
            max_vram_mb: 128,
            max_draw_calls: 100,
            max_texture_res: 2048,
        },
    };
    let create_scene_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/scenes")
                .header(header::AUTHORIZATION, &bearer)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&new_scene_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_scene_resp.status(), StatusCode::CREATED);
    let created_scene: SceneDto = serde_json::from_slice(
        &to_bytes(create_scene_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(created_scene.slug, format!("aero-intake-{suffix}"));

    // 6. GET /api/v1/branches & POST /api/v1/branches
    let branches_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/branches?scene_id={}", created_scene.id))
                .header(header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(branches_resp.status(), StatusCode::OK);
    let branches: Vec<BranchDto> = serde_json::from_slice(
        &to_bytes(branches_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(branches.len(), 1);
    assert!(branches[0].is_main);
    let main_branch_id = branches[0].id;

    let fork_req = CreateBranchRequest {
        name: "feat/telemetry-v2".to_string(),
        parent_branch_id: main_branch_id,
    };
    let create_branch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/branches")
                .header(header::AUTHORIZATION, &bearer)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&fork_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_branch_resp.status(), StatusCode::CREATED);
    let forked_branch: BranchDto = serde_json::from_slice(
        &to_bytes(create_branch_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(forked_branch.name, "feat/telemetry-v2");
    assert_eq!(forked_branch.parent_branch_id, Some(main_branch_id));

    // 7. GET /api/v1/spatial-annotations under FORCE RLS
    let ann_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/spatial-annotations?branch_id={main_branch_id}"
                ))
                .header(header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ann_resp.status(), StatusCode::OK);
    let annotations: Vec<SpatialAnnotationDto> = serde_json::from_slice(
        &to_bytes(ann_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert!(annotations.is_empty());
}
