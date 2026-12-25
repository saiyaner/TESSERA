//! Tenant-isolated CRUD endpoints for Organizations, Workspaces, Scenes, Branches,
//! and Spatial Annotations (`/api/v1/*`).
//!
//! Every handler opens a transaction via [`crate::db::begin_tenant_tx`] using
//! verified JWT claims so PostgreSQL `FORCE ROW LEVEL SECURITY` is enforced on
//! every single SELECT and INSERT.

use crate::auth::rbac::*;
use crate::auth::AuthenticatedUser;
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shared_protocol::rest::{
    AnnotationSeverity, AnnotationStatus, BranchDto, BranchSnapshotResponse, BranchStatus,
    CreateAnnotationRequest, CreateBranchRequest, CreateOrganizationRequest, CreateSceneRequest,
    CreateWorkspaceRequest, MemberStatus, OrgRole, OrgStatus, OrgTier, OrganizationDto,
    ReviewStatus, SceneDto, SetActiveAssetVersionRequest, SpatialAnnotationDto,
    TechnicalBudgetSpec, UpdateAnnotationRequest, UpdateSceneRequest, UpdateWorkspaceRoleRequest,
    Vec3, WorkspaceDto, WorkspaceRole,
};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

// Projection row aliases (avoid clippy::type_complexity on sqlx tuples).
type OrgRow = (Uuid, String, String, String, String, i64, i64, DateTime<Utc>);
type WorkspaceRow = (Uuid, Uuid, String, String, i32, i32, i32, i32, DateTime<Utc>);
type SceneRow = (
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
);
type BranchRow = (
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
);

/// Encodes an empty granular `SemanticScene`, inserts an `INITIAL` snapshot row into
/// `crdt_snapshots`, and sets both `base_snapshot_id` and `head_snapshot_id` on the branch.
pub async fn create_initial_branch_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    user_id: Uuid,
) -> Result<Uuid, AppError> {
    let scene = crate::merge::engine::SemanticScene::default();
    let (sv, payload, sha256) = crate::merge::engine::encode_scene_snapshot_yrs(&scene)?;
    let snapshot_id = Uuid::new_v4();

    sqlx::query(
        "INSERT INTO crdt_snapshots (
            id, org_id, scene_id, branch_id, parent_snapshot_id,
            branch_sequence, state_vector, snapshot_payload, payload_sha256,
            reason, created_by
         ) VALUES ($1, $2, $3, $4, NULL, 0, $5, $6, $7, 'INITIAL', $8)",
    )
    .bind(snapshot_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(&sv)
    .bind(&payload)
    .bind(&sha256)
    .bind(user_id)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE scene_branches
         SET base_snapshot_id = $1,
             head_snapshot_id = $1,
             updated_at = NOW()
         WHERE org_id = $2 AND scene_id = $3 AND id = $4",
    )
    .bind(snapshot_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .execute(&mut **tx)
    .await?;

    Ok(snapshot_id)
}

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

fn annotation_status_sql(status: AnnotationStatus) -> &'static str {
    match status {
        AnnotationStatus::Open => "OPEN",
        AnnotationStatus::InProgress => "IN_PROGRESS",
        AnnotationStatus::Resolved => "RESOLVED",
        AnnotationStatus::WontFix => "WONT_FIX",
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

/// Validates an organization slug: 1..=64 lowercase ASCII alphanumeric or hyphen.
fn validate_org_slug(slug: &str) -> Result<(), AppError> {
    if slug.is_empty()
        || slug.len() > 64
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ORGANIZATION",
            message: "slug must be 1-64 lowercase alphanumeric or hyphen characters".into(),
        });
    }
    Ok(())
}

/// Rejects technical budgets outside the positive PostgreSQL `INTEGER` range.
fn validate_budget_bounds(budget: &TechnicalBudgetSpec) -> Result<(), AppError> {
    let max_allowed = i32::MAX as u32;
    let fields = [
        ("max_poly_budget", budget.max_poly_budget),
        ("max_vram_mb", budget.max_vram_mb),
        ("max_draw_calls", budget.max_draw_calls),
        ("max_texture_res", budget.max_texture_res),
    ];
    for (field, value) in fields {
        if value == 0 || value > max_allowed {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_BUDGET",
                message: format!("{field} must be between 1 and {max_allowed}"),
            });
        }
    }
    Ok(())
}

// =============================================================================
// 1. Organizations (`GET/POST /api/v1/organizations`)
// =============================================================================

pub async fn list_organizations_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<Vec<OrganizationDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<OrgRow> =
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
    let name = req.name.trim();
    let slug = req.slug.trim();
    if name.len() < 2 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ORGANIZATION",
            message: "organization name must be at least 2 characters".into(),
        });
    }
    validate_org_slug(slug)?;

    let org_id = Uuid::new_v4();
    let mut tx = begin_tenant_tx(&state.db, org_id, claims.sub).await?;
    // Tier is server-controlled: newly self-created organizations always start on FREE.
    let row: OrgRow = sqlx::query_as(
        "INSERT INTO organizations (id, name, slug, tier)
         VALUES ($1, $2, $3, $4::org_tier_enum)
         RETURNING id, name, slug, tier::text, status::text, storage_quota_bytes, storage_used_bytes, created_at",
    )
    .bind(org_id)
    .bind(name)
    .bind(slug)
    .bind(org_tier_sql(OrgTier::Free))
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
    let rows: Vec<WorkspaceRow> =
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
    validate_budget_bounds(&req.default_budget)?;

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    // Verify the active organization_members role from the DB (never trust the
    // JWT org_role claim alone) and derive workspace ADMIN/can_approve_release
    // strictly from that verified row.
    let verified_org_role: Option<(String,)> = sqlx::query_as(
        "SELECT role::text
         FROM organization_members
         WHERE org_id = $1 AND user_id = $2 AND status = 'ACTIVE'
         FOR SHARE",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((verified_org_role,)) = verified_org_role else {
        return Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_ORG_ROLE",
            message: "active organization membership with admin role is required".into(),
        });
    };
    let verified_workspace_role = match verified_org_role.as_str() {
        "ORG_OWNER" | "ORG_ADMIN" => WorkspaceRole::Admin,
        _ => {
            return Err(AppError::Forbidden {
                code: "ERR_FORBIDDEN_ORG_ROLE",
                message: "organization role is not permitted for this action".into(),
            })
        }
    };
    let can_approve_release = verified_workspace_role == WorkspaceRole::Admin;

    let row: WorkspaceRow = sqlx::query_as(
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
         VALUES ($1, $2, $3, $4::workspace_role_enum, $5, 'ACTIVE')
         ON CONFLICT (org_id, workspace_id, user_id) DO NOTHING",
    )
    .bind(claims.org_id)
    .bind(row.0)
    .bind(claims.sub)
    .bind(workspace_role_sql(verified_workspace_role))
    .bind(can_approve_release)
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
// 2b. Workspace Members (`/api/v1/workspaces/{workspace_id}/members`)
// =============================================================================

#[derive(Debug, sqlx::FromRow)]
struct WorkspaceMemberRow {
    id: Uuid,
    org_id: Uuid,
    workspace_id: Uuid,
    user_id: Uuid,
    role: String,
    can_approve_release: bool,
    status: String,
    email: String,
    display_name: String,
    org_role: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceMemberRecordDto {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub user_id: Uuid,
    pub role: WorkspaceRole,
    pub can_approve_release: bool,
    pub status: MemberStatus,
    pub email: String,
    pub display_name: String,
    pub org_role: OrgRole,
}

fn parse_workspace_role_api(raw: &str) -> WorkspaceRole {
    match raw {
        "ADMIN" => WorkspaceRole::Admin,
        "TECH_ARTIST" => WorkspaceRole::TechArtist,
        "REVIEWER" => WorkspaceRole::Reviewer,
        _ => WorkspaceRole::Viewer,
    }
}

fn workspace_role_sql(role: WorkspaceRole) -> &'static str {
    match role {
        WorkspaceRole::Admin => "ADMIN",
        WorkspaceRole::TechArtist => "TECH_ARTIST",
        WorkspaceRole::Reviewer => "REVIEWER",
        WorkspaceRole::Viewer => "VIEWER",
    }
}

fn parse_member_status_api(raw: &str) -> MemberStatus {
    match raw {
        "INVITED" => MemberStatus::Invited,
        "SUSPENDED" => MemberStatus::Suspended,
        "REMOVED" => MemberStatus::Removed,
        _ => MemberStatus::Active,
    }
}

fn parse_org_role_api(raw: &str) -> OrgRole {
    match raw {
        "ORG_OWNER" => OrgRole::OrgOwner,
        "ORG_ADMIN" => OrgRole::OrgAdmin,
        _ => OrgRole::Member,
    }
}

fn map_workspace_member_row(row: WorkspaceMemberRow) -> WorkspaceMemberRecordDto {
    WorkspaceMemberRecordDto {
        id: row.id,
        org_id: row.org_id,
        workspace_id: row.workspace_id,
        user_id: row.user_id,
        role: parse_workspace_role_api(&row.role),
        can_approve_release: row.can_approve_release,
        status: parse_member_status_api(&row.status),
        email: row.email,
        display_name: row.display_name,
        org_role: parse_org_role_api(&row.org_role),
    }
}

/// `GET /api/v1/workspaces/{workspace_id}/members` — tenant-scoped member listing.
pub async fn list_workspace_members_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(workspace_id): Path<Uuid>,
) -> Result<Json<Vec<WorkspaceMemberRecordDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    let workspace_exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM workspaces WHERE org_id = $1 AND id = $2")
            .bind(claims.org_id)
            .bind(workspace_id)
            .fetch_optional(&mut *tx)
            .await?;
    if workspace_exists.is_none() {
        return Err(AppError::NotFound(format!(
            "workspace {workspace_id} not found"
        )));
    }

    require_workspace_role(
        &mut tx,
        &claims,
        workspace_id,
        &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
    )
    .await?;

    let rows: Vec<WorkspaceMemberRow> = sqlx::query_as(
        "SELECT wm.id, wm.org_id, wm.workspace_id, wm.user_id,
                wm.role::text AS role, wm.can_approve_release,
                wm.status::text AS status, u.email, u.display_name,
                COALESCE(om.role::text, 'MEMBER') AS org_role
         FROM workspace_members wm
         JOIN users u ON u.id = wm.user_id
         LEFT JOIN organization_members om
           ON om.org_id = wm.org_id AND om.user_id = wm.user_id
         WHERE wm.org_id = $1 AND wm.workspace_id = $2
         ORDER BY wm.created_at ASC, wm.id ASC",
    )
    .bind(claims.org_id)
    .bind(workspace_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(
        rows.into_iter().map(map_workspace_member_row).collect(),
    ))
}

/// `PATCH /api/v1/workspaces/{workspace_id}/members/{member_id}` — Workspace
/// ADMIN-gated update of a member's role and `can_approve_release` grant.
pub async fn update_workspace_member_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path((workspace_id, member_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateWorkspaceRoleRequest>,
) -> Result<Json<WorkspaceMemberRecordDto>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    let workspace_exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM workspaces WHERE org_id = $1 AND id = $2")
            .bind(claims.org_id)
            .bind(workspace_id)
            .fetch_optional(&mut *tx)
            .await?;
    if workspace_exists.is_none() {
        return Err(AppError::NotFound(format!(
            "workspace {workspace_id} not found"
        )));
    }

    require_workspace_role(&mut tx, &claims, workspace_id, &[WorkspaceRole::Admin]).await?;

    let role_sql = workspace_role_sql(req.role);
    let row: Option<WorkspaceMemberRow> = sqlx::query_as(
        "WITH updated AS (
            UPDATE workspace_members
            SET role = $4::workspace_role_enum,
                can_approve_release = $5,
                updated_at = NOW()
            WHERE org_id = $1 AND workspace_id = $2 AND id = $3
            RETURNING id, org_id, workspace_id, user_id, role, can_approve_release, status
         )
         SELECT wm.id, wm.org_id, wm.workspace_id, wm.user_id,
                wm.role::text AS role, wm.can_approve_release,
                wm.status::text AS status, u.email, u.display_name,
                COALESCE(om.role::text, 'MEMBER') AS org_role
         FROM updated wm
         JOIN users u ON u.id = wm.user_id
         LEFT JOIN organization_members om
           ON om.org_id = wm.org_id AND om.user_id = wm.user_id",
    )
    .bind(claims.org_id)
    .bind(workspace_id)
    .bind(member_id)
    .bind(role_sql)
    .bind(req.can_approve_release)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = row else {
        return Err(AppError::NotFound(format!(
            "workspace member {member_id} not found"
        )));
    };
    tx.commit().await?;

    Ok(Json(map_workspace_member_row(row)))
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
    let rows: Vec<SceneRow> = sqlx::query_as(
        "SELECT id, org_id, workspace_id, name, slug, description,
                max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_at
         FROM scenes
         WHERE org_id = $1
           AND archived_at IS NULL
           AND ($2::uuid IS NULL OR workspace_id = $2)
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
    validate_budget_bounds(&req.budget)?;

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    require_workspace_role(
        &mut tx,
        &claims,
        req.workspace_id,
        &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
    )
    .await?;
    let row: SceneRow = sqlx::query_as(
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

    // Automatically provision the scene's single `main` branch + INITIAL CRDT snapshot
    let (main_branch_id,): (Uuid,) = sqlx::query_as(
        "INSERT INTO scene_branches (org_id, scene_id, name, is_main, status, review_status, created_by)
         VALUES ($1, $2, 'main', TRUE, 'OPEN', 'WIP', $3)
         RETURNING id",
    )
    .bind(claims.org_id)
    .bind(row.0)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    create_initial_branch_snapshot(&mut tx, claims.org_id, row.0, main_branch_id, claims.sub)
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

/// `PATCH /api/v1/scenes/{sid}` — updates name, description, and/or technical budget.
pub async fn update_scene_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(scene_id): Path<Uuid>,
    Json(req): Json<UpdateSceneRequest>,
) -> Result<Json<SceneDto>, AppError> {
    if let Some(ref n) = req.name {
        if n.trim().len() < 2 {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_SCENE",
                message: "scene name must be at least 2 characters".into(),
            });
        }
    }
    if let Some(ref budget) = req.budget {
        validate_budget_bounds(budget)?;
    }

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    require_scene_workspace_role(&mut tx, &claims, scene_id, &[WorkspaceRole::Admin]).await?;
    let row: Option<SceneRow> = sqlx::query_as(
        "UPDATE scenes
         SET name            = COALESCE($3, name),
             description     = COALESCE($4, description),
             max_poly_budget = COALESCE($5, max_poly_budget),
             max_vram_mb     = COALESCE($6, max_vram_mb),
             max_draw_calls  = COALESCE($7, max_draw_calls),
             max_texture_res = COALESCE($8, max_texture_res),
             updated_at      = NOW()
         WHERE org_id = $1 AND id = $2 AND archived_at IS NULL
         RETURNING id, org_id, workspace_id, name, slug, description,
                   max_poly_budget, max_vram_mb, max_draw_calls, max_texture_res, created_at",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(req.name.as_deref().map(str::trim))
    .bind(req.description.as_deref())
    .bind(req.budget.as_ref().map(|b| b.max_poly_budget as i32))
    .bind(req.budget.as_ref().map(|b| b.max_vram_mb as i32))
    .bind(req.budget.as_ref().map(|b| b.max_draw_calls as i32))
    .bind(req.budget.as_ref().map(|b| b.max_texture_res as i32))
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;

    let row = row.ok_or_else(|| AppError::NotFound(format!("scene {scene_id} not found")))?;
    Ok(Json(SceneDto {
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
    }))
}

/// `DELETE /api/v1/scenes/{sid}` — soft-archives a scene while preserving audit/asset FKs.
pub async fn delete_scene_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(scene_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    require_scene_workspace_role(&mut tx, &claims, scene_id, &[WorkspaceRole::Admin]).await?;

    let (locked_count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM scene_branches
         WHERE org_id = $1 AND scene_id = $2 AND is_release_locked = TRUE",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .fetch_one(&mut *tx)
    .await?;

    if locked_count > 0 {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "cannot archive scene with a release-locked branch".into(),
        });
    }

    let res = sqlx::query(
        "UPDATE scenes
         SET archived_at = NOW(), updated_at = NOW()
         WHERE org_id = $1 AND id = $2 AND archived_at IS NULL",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .execute(&mut *tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("scene {scene_id} not found")));
    }

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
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
    let rows: Vec<BranchRow> = sqlx::query_as(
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

    require_scene_workspace_role(
        &mut tx,
        claims,
        scene_id,
        &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
    )
    .await?;

    let mut row: BranchRow = sqlx::query_as(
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

    if head_snap.is_none() {
        let initial_id =
            create_initial_branch_snapshot(&mut tx, claims.org_id, scene_id, row.0, claims.sub)
                .await?;
        row.6 = Some(initial_id);
        row.7 = Some(initial_id);
    }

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

/// `GET /api/v1/branches/{bid}/snapshot` — returns rehydrated Yrs full state (Base64) + active locks.
pub async fn get_branch_snapshot_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<BranchSnapshotResponse>, AppError> {
    let snapshot = state
        .ws_hub
        .build_snapshot_response(&state.db, claims.org_id, branch_id, claims.sub)
        .await?;
    Ok(Json(snapshot))
}

/// `PATCH /api/v1/branches/{bid}/active-asset` — selects the active asset version for a branch.
pub async fn set_branch_active_asset_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<SetActiveAssetVersionRequest>,
) -> Result<Json<BranchDto>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    require_branch_workspace_role(
        &mut tx,
        &claims,
        branch_id,
        &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
        ],
    )
    .await?;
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
    let Some((scene_id, is_locked)) = branch else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };
    if is_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "cannot change active asset on a release-locked branch".into(),
        });
    }

    let asset_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM asset_versions
         WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND id = $4",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(req.asset_version_id)
    .fetch_optional(&mut *tx)
    .await?;
    if asset_exists.is_none() {
        return Err(AppError::NotFound(format!(
            "asset version {} not found on branch {branch_id}",
            req.asset_version_id
        )));
    }

    let row: BranchRow = sqlx::query_as(
        "UPDATE scene_branches
         SET active_asset_version_id = $1,
             updated_at = NOW()
         WHERE org_id = $2 AND scene_id = $3 AND id = $4
         RETURNING id, org_id, scene_id, name, is_main, parent_branch_id,
                   base_snapshot_id, head_snapshot_id, active_asset_version_id,
                   status::text, review_status::text, is_release_locked, release_locked_at",
    )
    .bind(req.asset_version_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(BranchDto {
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
    }))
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
    require_branch_workspace_role(
        &mut tx,
        claims,
        branch_id,
        &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
        ],
    )
    .await?;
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

/// `PATCH /api/v1/annotations/{aid}` — updates title, body, severity, or workflow status.
pub async fn update_annotation_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(annotation_id): Path<Uuid>,
    Json(req): Json<UpdateAnnotationRequest>,
) -> Result<Json<SpatialAnnotationDto>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    let target: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT b.id, b.is_release_locked
         FROM spatial_annotations a
         JOIN scene_branches b
           ON b.org_id = a.org_id AND b.scene_id = a.scene_id AND b.id = a.branch_id
         WHERE a.org_id = $1 AND a.id = $2
         FOR UPDATE OF b",
    )
    .bind(claims.org_id)
    .bind(annotation_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((branch_id, is_locked)) = target else {
        return Err(AppError::NotFound(format!(
            "annotation {annotation_id} not found"
        )));
    };
    // Severity/status changes can resolve BLOCKER annotations to bypass Gate 4,
    // so only Workspace ADMIN or REVIEWER may mutate annotations.
    require_branch_workspace_role(
        &mut tx,
        &claims,
        branch_id,
        &[WorkspaceRole::Admin, WorkspaceRole::Reviewer],
    )
    .await?;
    if is_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "cannot modify annotations on a release-locked branch".into(),
        });
    }

    let is_resolving = req.status == Some(AnnotationStatus::Resolved);
    let r: AnnotationRow = sqlx::query_as(
        "UPDATE spatial_annotations
         SET title       = COALESCE($3, title),
             body        = COALESCE($4, body),
             severity    = COALESCE($5::annotation_severity_enum, severity),
             status      = COALESCE($6::annotation_status_enum, status),
             resolved_by = CASE WHEN $7 THEN $8 ELSE resolved_by END,
             resolved_at = CASE WHEN $7 THEN NOW() ELSE resolved_at END,
             updated_at  = NOW()
         WHERE org_id = $1 AND id = $2
         RETURNING id, branch_id, asset_version_id, pin_number,
                   pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
                   cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
                   title, body, severity::text AS severity, status::text AS status,
                   author_user_id, author_guest_link_id, guest_display_name, created_at",
    )
    .bind(claims.org_id)
    .bind(annotation_id)
    .bind(req.title.as_deref().map(str::trim))
    .bind(req.body.as_deref().map(str::trim))
    .bind(req.severity.map(annotation_severity_sql))
    .bind(req.status.map(annotation_status_sql))
    .bind(is_resolving)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(SpatialAnnotationDto {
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
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_slug_validation_enforces_lowercase_format_and_length() {
        assert!(validate_org_slug("studio").is_ok());
        assert!(validate_org_slug("studio-01").is_ok());
        assert!(validate_org_slug("a").is_ok());
        assert!(validate_org_slug(&"a".repeat(64)).is_ok());

        assert!(validate_org_slug("").is_err());
        assert!(validate_org_slug(&"a".repeat(65)).is_err());
        assert!(validate_org_slug("Studio").is_err());
        assert!(validate_org_slug("studio_01").is_err());
        assert!(validate_org_slug("studio 01").is_err());
    }

    #[test]
    fn budget_bounds_reject_zero_and_i32_overflow() {
        let valid = TechnicalBudgetSpec {
            max_poly_budget: 150_000,
            max_vram_mb: 128,
            max_draw_calls: 120,
            max_texture_res: 2048,
        };
        assert!(validate_budget_bounds(&valid).is_ok());

        for bad in [
            TechnicalBudgetSpec { max_poly_budget: 0, ..valid.clone() },
            TechnicalBudgetSpec { max_vram_mb: 0, ..valid.clone() },
            TechnicalBudgetSpec { max_draw_calls: 0, ..valid.clone() },
            TechnicalBudgetSpec { max_texture_res: 0, ..valid.clone() },
            TechnicalBudgetSpec { max_poly_budget: u32::MAX, ..valid.clone() },
            TechnicalBudgetSpec { max_texture_res: (i32::MAX as u32) + 1, ..valid },
        ] {
            let err = validate_budget_bounds(&bad).unwrap_err();
            assert_eq!(err.code(), "ERR_INVALID_BUDGET");
            assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
        }
    }
}
