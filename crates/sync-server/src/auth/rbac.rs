//! Transaction-scoped RBAC helpers shared by CRUD, Uploads, Merge and Governance.
//!
//! All database lookups run inside the caller's tenant transaction (`FORCE RLS`)
//! and are additionally scoped by `claims.org_id`.

use crate::auth::JwtClaims;
use crate::error::AppError;
use shared_protocol::rest::{OrgRole, WorkspaceRole};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// Returns `true` when the caller has an organization-wide admin role
/// (`ORG_OWNER` or `ORG_ADMIN`).
pub fn is_org_admin(claims: &JwtClaims) -> bool {
    matches!(claims.org_role, OrgRole::OrgOwner | OrgRole::OrgAdmin)
}

/// Requires the caller's organization role to be one of `allowed`.
pub fn require_org_role(claims: &JwtClaims, allowed: &[OrgRole]) -> Result<(), AppError> {
    if allowed.contains(&claims.org_role) {
        Ok(())
    } else {
        Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_ORG_ROLE",
            message: "organization role is not permitted for this action".into(),
        })
    }
}

/// Parses a `workspace_role_enum` textual representation.
fn parse_workspace_role(raw: &str) -> Option<WorkspaceRole> {
    match raw {
        "ADMIN" => Some(WorkspaceRole::Admin),
        "TECH_ARTIST" => Some(WorkspaceRole::TechArtist),
        "REVIEWER" => Some(WorkspaceRole::Reviewer),
        "VIEWER" => Some(WorkspaceRole::Viewer),
        _ => None,
    }
}

/// Resolves and enforces the caller's effective role in `workspace_id`.
///
/// Organization owners/admins with an active `organization_members` row of
/// role `ORG_OWNER`/`ORG_ADMIN` implicitly hold `WorkspaceRole::Admin` when
/// that role is allowed. Every other caller must have an active
/// `workspace_members` row whose role is contained in `allowed`.
pub async fn require_workspace_role(
    tx: &mut Transaction<'_, Postgres>,
    claims: &JwtClaims,
    workspace_id: Uuid,
    allowed: &[WorkspaceRole],
) -> Result<WorkspaceRole, AppError> {
    if is_org_admin(claims) {
        let active_org_admin: Option<i32> = sqlx::query_scalar(
            "SELECT 1
             FROM organization_members
             WHERE org_id = $1
               AND user_id = $2
               AND role IN ('ORG_OWNER', 'ORG_ADMIN')
               AND status = 'ACTIVE'
             LIMIT 1",
        )
        .bind(claims.org_id)
        .bind(claims.sub)
        .fetch_optional(&mut **tx)
        .await?;

        if active_org_admin.is_some() && allowed.contains(&WorkspaceRole::Admin) {
            return Ok(WorkspaceRole::Admin);
        }
    }

    let row: Option<(String,)> = sqlx::query_as(
        "SELECT role::text
         FROM workspace_members
         WHERE org_id = $1
           AND workspace_id = $2
           AND user_id = $3
           AND status = 'ACTIVE'
         LIMIT 1",
    )
    .bind(claims.org_id)
    .bind(workspace_id)
    .bind(claims.sub)
    .fetch_optional(&mut **tx)
    .await?;

    let role = row.and_then(|(role_str,)| parse_workspace_role(&role_str));

    match role {
        Some(role) if allowed.contains(&role) => Ok(role),
        _ => Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_WORKSPACE_ROLE",
            message: "workspace role is not permitted for this action".into(),
        }),
    }
}

/// Resolves a scene's workspace scoped to `claims.org_id` and enforces the
/// caller's workspace role. Returns `(workspace_id, role)`.
pub async fn require_scene_workspace_role(
    tx: &mut Transaction<'_, Postgres>,
    claims: &JwtClaims,
    scene_id: Uuid,
    allowed: &[WorkspaceRole],
) -> Result<(Uuid, WorkspaceRole), AppError> {
    let workspace_id: Option<Uuid> =
        sqlx::query_scalar("SELECT workspace_id FROM scenes WHERE org_id = $1 AND id = $2")
            .bind(claims.org_id)
            .bind(scene_id)
            .fetch_optional(&mut **tx)
            .await?;

    let workspace_id = workspace_id
        .ok_or_else(|| AppError::NotFound(format!("scene {scene_id} not found")))?;

    let role = require_workspace_role(tx, claims, workspace_id, allowed).await?;
    Ok((workspace_id, role))
}

/// Resolves a branch's scene and workspace scoped to `claims.org_id` and
/// enforces the caller's workspace role.
///
/// Returns `(scene_id, workspace_id, role)`.
pub async fn require_branch_workspace_role(
    tx: &mut Transaction<'_, Postgres>,
    claims: &JwtClaims,
    branch_id: Uuid,
    allowed: &[WorkspaceRole],
) -> Result<(Uuid, Uuid, WorkspaceRole), AppError> {
    let ids: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT b.scene_id, s.workspace_id
         FROM scene_branches b
         JOIN scenes s ON s.org_id = b.org_id AND s.id = b.scene_id
         WHERE b.org_id = $1 AND b.id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_optional(&mut **tx)
    .await?;

    let (scene_id, workspace_id) =
        ids.ok_or_else(|| AppError::NotFound(format!("branch {branch_id} not found")))?;

    let role = require_workspace_role(tx, claims, workspace_id, allowed).await?;
    Ok((scene_id, workspace_id, role))
}

/// Requires both the JWT `can_approve_release` claim and an active database
/// release-approver grant (`organization_members` active + active
/// `workspace_members` row with `can_approve_release = TRUE`).
pub async fn require_release_approver(
    tx: &mut Transaction<'_, Postgres>,
    claims: &JwtClaims,
) -> Result<(), AppError> {
    if !claims.can_approve_release {
        return Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_RELEASE_APPROVER",
            message: "release approval permission is required".into(),
        });
    }

    let active_org_member: Option<i32> = sqlx::query_scalar(
        "SELECT 1
         FROM organization_members
         WHERE org_id = $1
           AND user_id = $2
           AND status = 'ACTIVE'
         LIMIT 1",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .fetch_optional(&mut **tx)
    .await?;

    if active_org_member.is_none() {
        return Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_RELEASE_APPROVER",
            message: "release approval permission is required".into(),
        });
    }

    let approver_grant: Option<i32> = sqlx::query_scalar(
        "SELECT 1
         FROM workspace_members
         WHERE org_id = $1
           AND user_id = $2
           AND can_approve_release = TRUE
           AND status = 'ACTIVE'
         LIMIT 1",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .fetch_optional(&mut **tx)
    .await?;

    if approver_grant.is_none() {
        return Err(AppError::Forbidden {
            code: "ERR_FORBIDDEN_RELEASE_APPROVER",
            message: "release approval permission is required".into(),
        });
    }

    Ok(())
}
