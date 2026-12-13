//! Tenant-isolated CRUD endpoints for Organizations, Workspaces, Scenes, Branches,
//! and Spatial Annotations (`/api/v1/*`).
//!
//! Every handler opens a transaction via [`crate::db::begin_tenant_tx`] using
//! verified JWT claims so PostgreSQL `FORCE ROW LEVEL SECURITY` is enforced on
//! every single SELECT and INSERT.

use crate::auth::AuthenticatedUser;
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use shared_protocol::rest::{
    AnnotationSeverity, AnnotationStatus, BranchDto, BranchStatus, CreateAnnotationRequest,
    CreateBranchRequest, CreateOrganizationRequest, CreateSceneRequest, CreateWorkspaceRequest,
    OrgStatus, OrgTier, OrganizationDto, ReviewStatus, SceneDto, SpatialAnnotationDto,
    TechnicalBudgetSpec, Vec3, WorkspaceDto,
};
use uuid::Uuid;

// =============================================================================
// Helpers
// =============================================================================

fn parse_org_tier(s: &str) -> OrgTier {
    match s {
        "FREE" => OrgTier::Free,
        "ENTERPRISE" => OrgTier::Enterprise,
        _ => OrgTier::Pro,
    }
}

fn org_tier_sql(t: OrgTier) -> &'static str {
    match t {
        OrgTier::Free => "FREE",
        OrgTier::Pro => "PRO",
        OrgTier::Enterprise => "ENTERPRISE",
    }
}

fn parse_org_status(s: &str) -> OrgStatus {
    match s {
        "SUSPENDED" => OrgStatus::Suspended,
        "ARCHIVED" => OrgStatus::Archived,
        _ => OrgStatus::Active,
    }
}

fn parse_branch_status(s: &str) -> BranchStatus {
    match s {
        "MERGED" => BranchStatus::Merged,
        "ARCHIVED" => BranchStatus::Archived,
        _ => BranchStatus::Open,
    }
}

fn parse_review_status(s: &str) -> ReviewStatus {
    match s {
        "QA_GATE" => ReviewStatus::QaGate,
        "CLIENT_REVIEW" => ReviewStatus::ClientReview,
        "APPROVED" => ReviewStatus::Approved,
        "REJECTED" => ReviewStatus::Rejected,
        _ => ReviewStatus::Wip,
    }
}

fn parse_annotation_severity(s: &str) -> AnnotationSeverity {
    match s {
        "INFO" => AnnotationSeverity::Info,
        "BLOCKER" => AnnotationSeverity::Blocker,
        _ => AnnotationSeverity::Minor,
    }
}

fn annotation_severity_sql(sev: AnnotationSeverity) -> &'static str {
    match sev {
        AnnotationSeverity::Info => "INFO",
        AnnotationSeverity::Minor => "MINOR",
        AnnotationSeverity::Blocker => "BLOCKER",
    }
}

fn parse_annotation_status(s: &str) -> AnnotationStatus {
    match s {
        "IN_PROGRESS" => AnnotationStatus::InProgress,
        "RESOLVED" => AnnotationStatus::Resolved,
        "WONT_FIX" => AnnotationStatus::WontFix,
        _ => AnnotationStatus::Open,
    }
}

// =============================================================================
// 1. Organizations (`GET/POST /api/v1/organizations`)
// =============================================================================

pub async fn list_organizations_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<Vec<OrganizationDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<(Uuid, String, String, String, String, i64, i64, DateTime<Utc>)> =
        sqlx::query_as(
            "SELECT id, name, slug, tier::text, status::text, storage_quota_bytes, storage_used_bytes, created_at
             FROM organizations
             ORDER BY created_at DESC",
        )
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(
            |(id, name, slug, tier, status, quota, used, created_at)| OrganizationDto {
                id,
                name,
                slug,
                tier: parse_org_tier(&tier),
                status: parse_org_status(&status),
                storage_quota_bytes: quota as u64,
                storage_used_bytes: used as u64,
                created_at,
            },
        )
        .collect();
    Ok(Json(items))
}

pub async fn create_organization_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateOrganizationRequest>,
) -> Result<(StatusCode, Json<OrganizationDto>), AppError> {
    if req.name.trim().len() < 2 || req.slug.trim().len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ORGANIZATION",
            message: "organization name and slug must be at least 2 characters".into(),
        });
    }

    let org_id = Uuid::new_v4();
    let mut tx = begin_tenant_tx(&state.db, org_id, claims.sub).await?;
    let row: (Uuid, String, String, String, String, i64, i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO organizations (id, name, slug, tier)
         VALUES ($1, $2, $3, $4::org_tier_enum)
         RETURNING id, name, slug, tier::text, status::text, storage_quota_bytes, storage_used_bytes, created_at",
    )
    .bind(org_id)
    .bind(req.name.trim())
    .bind(req.slug.trim().to_lowercase())
    .bind(org_tier_sql(req.tier))
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO organization_members (org_id, user_id, role, status)
         VALUES ($1, $2, 'ORG_OWNER', 'ACTIVE')",
    )
    .bind(org_id)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(OrganizationDto {
            id: row.0,
            name: row.1,
            slug: row.2,
            tier: parse_org_tier(&row.3),
            status: parse_org_status(&row.4),
            storage_quota_bytes: row.5 as u64,
            storage_used_bytes: row.6 as u64,
            created_at: row.7,
        }),
    ))
}

// =============================================================================
// 2. Workspaces (`GET/POST /api/v1/workspaces`)
// =============================================================================

pub async fn list_workspaces_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<Vec<WorkspaceDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<(Uuid, Uuid, String, String, i32, i32, i32, i32, DateTime<Utc>)> =
        sqlx::query_as(
            "SELECT id, org_id, name, slug,
                    default_max_poly_budget, default_max_vram_mb,
                    default_max_draw_calls, default_max_texture_res, created_at
             FROM workspaces
             WHERE org_id = $1
             ORDER BY created_at DESC",
        )
        .bind(claims.org_id)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(
            |(id, org_id, name, slug, poly, vram, draws, tex, created_at)| WorkspaceDto {
                id,
                org_id,
                name,
                slug,
                default_budget: TechnicalBudgetSpec {
                    max_poly_budget: poly as u32,
                    max_vram_mb: vram as u32,
                    max_draw_calls: draws as u32,
                    max_texture_res: tex as u32,
                },
                created_at,
            },
        )
        .collect();
    Ok(Json(items))
}

pub async fn create_workspace_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<WorkspaceDto>), AppError> {
    if req.name.trim().len() < 2 || req.slug.trim().len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_WORKSPACE",
            message: "workspace name and slug must be at least 2 characters".into(),
        });
    }

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let row: (Uuid, Uuid, String, String, i32, i32, i32, i32, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO workspaces (
            org_id, name, slug,
            default_max_poly_budget, default_max_vram_mb,
            default_max_draw_calls, default_max_texture_res, created_by
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING id, org_id, name, slug,
                   default_max_poly_budget, default_max_vram_mb,
                   default_max_draw_calls, default_max_texture_res, created_at",
    )
    .bind(claims.org_id)
    .bind(req.name.trim())
    .bind(req.slug.trim().to_lowercase())
    .bind(req.default_budget.max_poly_budget as i32)
    .bind(req.default_budget.max_vram_mb as i32)
    .bind(req.default_budget.max_draw_calls as i32)
    .bind(req.default_budget.max_texture_res as i32)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, user_id, role, can_approve_release, status)
         VALUES ($1, $2, $3, 'ADMIN', TRUE, 'ACTIVE')
         ON CONFLICT (org_id, workspace_id, user_id) DO NOTHING",
    )
    .bind(claims.org_id)
    .bind(row.0)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(WorkspaceDto {
            id: row.0,
            org_id: row.1,
            name: row.2,
            slug: row.3,
            default_budget: TechnicalBudgetSpec {
                max_poly_budget: row.4 as u32,
                max_vram_mb: row.5 as u32,
                max_draw_calls: row.6 as u32,
                max_texture_res: row.7 as u32,
            },
            created_at: row.8,
        }),
    ))
}

// =============================================================================
// 3. Scenes (`GET/POST /api/v1/scenes`)
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct ListScenesQuery {
    pub workspace_id: Option<Uuid>,
}

pub async fn list_scenes_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Query(q): Query<ListScenesQuery>,
) -> Result<Json<Vec<SceneDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<(
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
        Option<String>,
        i32,
        i32,
        i32,
        i32,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, org_id, workspace_id, name, slug, description,
                max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_at
         FROM scenes
         WHERE org_id = $1 AND ($2::uuid IS NULL OR workspace_id = $2)
         ORDER BY created_at DESC",
    )
    .bind(claims.org_id)
    .bind(q.workspace_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(
            |(id, org_id, workspace_id, name, slug, description, poly, vram, draws, tex, created_at)| {
                SceneDto {
                    id,
                    org_id,
                    workspace_id,
                    name,
                    slug,
                    description,
                    budget: TechnicalBudgetSpec {
                        max_poly_budget: poly as u32,
                        max_vram_mb: vram as u32,
                        max_draw_calls: draws as u32,
                        max_texture_res: tex as u32,
                    },
                    created_at,
                }
            },
        )
        .collect();
    Ok(Json(items))
}

pub async fn create_scene_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateSceneRequest>,
) -> Result<(StatusCode, Json<SceneDto>), AppError> {
    if req.name.trim().len() < 2 || req.slug.trim().len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_SCENE",
            message: "scene name and slug must be at least 2 characters".into(),
        });
    }

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let row: (
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
        Option<String>,
        i32,
        i32,
        i32,
        i32,
        DateTime<Utc>,
    ) = sqlx::query_as(
        "INSERT INTO scenes (
            org_id, workspace_id, name, slug, description,
            max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_by
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING id, org_id, workspace_id, name, slug, description,
                   max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_at",
    )
    .bind(claims.org_id)
    .bind(req.workspace_id)
    .bind(req.name.trim())
    .bind(req.slug.trim().to_lowercase())
    .bind(req.description.as_deref())
    .bind(req.budget.max_poly_budget as i32)
    .bind(req.budget.max_vram_mb as i32)
    .bind(req.budget.max_draw_calls as i32)
    .bind(req.budget.max_texture_res as i32)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    // Automatically provision the scene's single `main` branch
    sqlx::query(
        "INSERT INTO scene_branches (org_id, scene_id, name, is_main, status, review_status, created_by)
         VALUES ($1, $2, 'main', TRUE, 'OPEN', 'WIP', $3)",
    )
    .bind(claims.org_id)
    .bind(row.0)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(SceneDto {
            id: row.0,
            org_id: row.1,
            workspace_id: row.2,
            name: row.3,
            slug: row.4,
            description: row.5,
            budget: TechnicalBudgetSpec {
                max_poly_budget: row.6 as u32,
                max_vram_mb: row.7 as u32,
                max_draw_calls: row.8 as u32,
                max_texture_res: row.9 as u32,
            },
            created_at: row.10,
        }),
    ))
}

// =============================================================================
// 4. Branches (`GET/POST /api/v1/branches` & `/api/v1/scenes/{sid}/branches`)
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct ListBranchesQuery {
    pub scene_id: Option<Uuid>,
}

pub async fn list_branches_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Query(q): Query<ListBranchesQuery>,
) -> Result<Json<Vec<BranchDto>>, AppError> {
    list_branches_inner(&state, &claims, q.scene_id).await
}

pub async fn list_scene_branches_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(scene_id): Path<Uuid>,
) -> Result<Json<Vec<BranchDto>>, AppError> {
    list_branches_inner(&state, &claims, Some(scene_id)).await
}

async fn list_branches_inner(
    state: &AppState,
    claims: &crate::auth::JwtClaims,
    scene_id: Option<Uuid>,
) -> Result<Json<Vec<BranchDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<(
        Uuid,
        Uuid,
        Uuid,
        String,
        bool,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        bool,
        Option<DateTime<Utc>>,
    )> = sqlx::query_as(
        "SELECT id, org_id, scene_id, name, is_main, parent_branch_id,
                base_snapshot_id, head_snapshot_id, active_asset_version_id,
                status::text, review_status::text, is_release_locked, release_locked_at
         FROM scene_branches
         WHERE org_id = $1 AND ($2::uuid IS NULL OR scene_id = $2)
         ORDER BY is_main DESC, created_at ASC",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(
            |(
                id,
                org_id,
                scene_id,
                name,
                is_main,
                parent_branch_id,
                base_snapshot_id,
                head_snapshot_id,
                active_asset_version_id,
                status,
                review_status,
                is_release_locked,
                release_locked_at,
            )| BranchDto {
                id,
                org_id,
                scene_id,
                name,
                is_main,
                parent_branch_id,
                base_snapshot_id,
                head_snapshot_id,
                active_asset_version_id,
                status: parse_branch_status(&status),
                review_status: parse_review_status(&review_status),
                is_release_locked,
                release_locked_at,
            },
        )
        .collect();
    Ok(Json(items))
}

pub async fn create_branch_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateBranchRequest>,
) -> Result<(StatusCode, Json<BranchDto>), AppError> {
    create_branch_inner(&state, &claims, None, req).await
}

pub async fn create_scene_branch_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(scene_id): Path<Uuid>,
    Json(req): Json<CreateBranchRequest>,
) -> Result<(StatusCode, Json<BranchDto>), AppError> {
    create_branch_inner(&state, &claims, Some(scene_id), req).await
}

async fn create_branch_inner(
    state: &AppState,
    claims: &crate::auth::JwtClaims,
    expected_scene_id: Option<Uuid>,
    req: CreateBranchRequest,
) -> Result<(StatusCode, Json<BranchDto>), AppError> {
    if req.name.trim().is_empty() {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_BRANCH_NAME",
            message: "branch name cannot be empty".into(),
        });
    }

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let parent: Option<(Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT scene_id, head_snapshot_id, active_asset_version_id
         FROM scene_branches
         WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(req.parent_branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    let (scene_id, head_snap, active_av) =
        parent.ok_or_else(|| AppError::NotFound("parent branch not found".into()))?;

    if let Some(exp) = expected_scene_id {
        if exp != scene_id {
            return Err(AppError::BadRequest {
                code: "ERR_SCENE_MISMATCH",
                message: "parent branch does not belong to target scene".into(),
            });
        }
    }

    let row: (
        Uuid,
        Uuid,
        Uuid,
        String,
        bool,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        bool,
        Option<DateTime<Utc>>,
    ) = sqlx::query_as(
        "INSERT INTO scene_branches (
            org_id, scene_id, name, is_main, parent_branch_id,
            base_snapshot_id, head_snapshot_id, active_asset_version_id,
            status, review_status, created_by
         )
         VALUES ($1, $2, $3, FALSE, $4, $5, $5, $6, 'OPEN', 'WIP', $7)
         RETURNING id, org_id, scene_id, name, is_main, parent_branch_id,
                   base_snapshot_id, head_snapshot_id, active_asset_version_id,
                   status::text, review_status::text, is_release_locked, release_locked_at",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(req.name.trim())
    .bind(req.parent_branch_id)
    .bind(head_snap)
    .bind(active_av)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(BranchDto {
            id: row.0,
            org_id: row.1,
            scene_id: row.2,
            name: row.3,
            is_main: row.4,
            parent_branch_id: row.5,
            base_snapshot_id: row.6,
            head_snapshot_id: row.7,
            active_asset_version_id: row.8,
            status: parse_branch_status(&row.9),
            review_status: parse_review_status(&row.10),
            is_release_locked: row.11,
            release_locked_at: row.12,
        }),
    ))
}

// =============================================================================
// 5. Spatial Annotations (`GET/POST /api/v1/spatial-annotations` & `/api/v1/branches/{bid}/annotations`)
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct ListAnnotationsQuery {
    pub branch_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSpatialAnnotationBody {
    pub branch_id: Option<Uuid>,
    #[serde(flatten)]
    pub inner: CreateAnnotationRequest,
}

pub async fn list_annotations_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Query(q): Query<ListAnnotationsQuery>,
) -> Result<Json<Vec<SpatialAnnotationDto>>, AppError> {
    list_annotations_inner(&state, &claims, q.branch_id).await
}

pub async fn list_branch_annotations_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<Vec<SpatialAnnotationDto>>, AppError> {
    list_annotations_inner(&state, &claims, Some(branch_id)).await
}

#[derive(Debug, sqlx::FromRow)]
struct AnnotationRow {
    id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    pin_number: i32,
    pos_x: f64,
    pos_y: f64,
    pos_z: f64,
    norm_x: f64,
    norm_y: f64,
    norm_z: f64,
    cam_pos_x: f64,
    cam_pos_y: f64,
    cam_pos_z: f64,
    cam_target_x: f64,
    cam_target_y: f64,
    cam_target_z: f64,
    title: String,
    body: String,
    severity: String,
    status: String,
    author_user_id: Option<Uuid>,
    author_guest_link_id: Option<Uuid>,
    guest_display_name: Option<String>,
    created_at: DateTime<Utc>,
}

async fn list_annotations_inner(
    state: &AppState,
    claims: &crate::auth::JwtClaims,
    branch_id: Option<Uuid>,
) -> Result<Json<Vec<SpatialAnnotationDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<AnnotationRow> = sqlx::query_as(
        "SELECT id, branch_id, asset_version_id, pin_number,
                pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
                cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
                title, body, severity::text AS severity, status::text AS status,
                author_user_id, author_guest_link_id, guest_display_name, created_at
         FROM spatial_annotations
         WHERE org_id = $1 AND ($2::uuid IS NULL OR branch_id = $2)
         ORDER BY pin_number ASC",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(|r| SpatialAnnotationDto {
            id: r.id,
            branch_id: r.branch_id,
            asset_version_id: r.asset_version_id,
            pin_number: r.pin_number as u32,
            position: Vec3 { x: r.pos_x, y: r.pos_y, z: r.pos_z },
            normal: Vec3 { x: r.norm_x, y: r.norm_y, z: r.norm_z },
            camera_position: Vec3 { x: r.cam_pos_x, y: r.cam_pos_y, z: r.cam_pos_z },
            camera_target: Vec3 { x: r.cam_target_x, y: r.cam_target_y, z: r.cam_target_z },
            title: r.title,
            body: r.body,
            severity: parse_annotation_severity(&r.severity),
            status: parse_annotation_status(&r.status),
            author_user_id: r.author_user_id,
            author_guest_link_id: r.author_guest_link_id,
            guest_display_name: r.guest_display_name,
            created_at: r.created_at,
        })
        .collect();
    Ok(Json(items))
}

pub async fn create_annotation_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateSpatialAnnotationBody>,
) -> Result<(StatusCode, Json<SpatialAnnotationDto>), AppError> {
    let branch_id = req.branch_id.ok_or_else(|| AppError::BadRequest {
        code: "ERR_MISSING_BRANCH_ID",
        message: "branch_id is required".into(),
    })?;
    create_annotation_inner(&state, &claims, branch_id, req.inner).await
}

pub async fn create_branch_annotation_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<CreateAnnotationRequest>,
) -> Result<(StatusCode, Json<SpatialAnnotationDto>), AppError> {
    create_annotation_inner(&state, &claims, branch_id, req).await
}

async fn create_annotation_inner(
    state: &AppState,
    claims: &crate::auth::JwtClaims,
    branch_id: Uuid,
    req: CreateAnnotationRequest,
) -> Result<(StatusCode, Json<SpatialAnnotationDto>), AppError> {
    if req.title.trim().is_empty() {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: "annotation title cannot be empty".into(),
        });
    }

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let branch: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT scene_id, is_release_locked
         FROM scene_branches
         WHERE org_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    let (scene_id, is_locked) =
        branch.ok_or_else(|| AppError::NotFound("branch not found".into()))?;
    if is_locked {
        return Err(AppError::Forbidden {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "cannot add annotations to a release-locked branch".into(),
        });
    }

    let (next_pin,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(pin_number), 0) + 1
         FROM spatial_annotations
         WHERE org_id = $1 AND branch_id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    let (id, created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO spatial_annotations (
            org_id, scene_id, branch_id, asset_version_id, pin_number,
            pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
            cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
            title, body, severity, status, author_user_id
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20::annotation_severity_enum, 'OPEN', $21)
         RETURNING id, created_at",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(req.asset_version_id)
    .bind(next_pin)
    .bind(req.position.x)
    .bind(req.position.y)
    .bind(req.position.z)
    .bind(req.normal.x)
    .bind(req.normal.y)
    .bind(req.normal.z)
    .bind(req.camera_position.x)
    .bind(req.camera_position.y)
    .bind(req.camera_position.z)
    .bind(req.camera_target.x)
    .bind(req.camera_target.y)
    .bind(req.camera_target.z)
    .bind(req.title.trim())
    .bind(req.body.trim())
    .bind(annotation_severity_sql(req.severity))
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(SpatialAnnotationDto {
            id,
            branch_id,
            asset_version_id: req.asset_version_id,
            pin_number: next_pin as u32,
            position: req.position,
            normal: req.normal,
            camera_position: req.camera_position,
            camera_target: req.camera_target,
            title: req.title.trim().to_string(),
            body: req.body.trim().to_string(),
            severity: req.severity,
            status: AnnotationStatus::Open,
            author_user_id: Some(claims.sub),
            author_guest_link_id: None,
            guest_display_name: None,
            created_at,
        }),
    ))
}
