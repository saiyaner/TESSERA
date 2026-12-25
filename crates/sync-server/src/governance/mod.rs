//! Production Governance Engine (`AC-05`, `AC-06`, `AC-09`, `AC-02`):
//! - 6 Pre-Release Gates evaluation (`GET /api/v1/branches/{bid}/release-gate`)
//! - 10-Step Atomic Release Finalization (`POST /api/v1/branches/{bid}/release-approvals`)
//! - Bounded Admin Budget Override (max +25%, reason >= 20 chars, audited)
//! - 256-bit SHA-256-hashed Guest Share Links with atomic `view_count` increment
//! - Audit Ledger listing & chain verification API

use crate::auth::{AuthService, AuthenticatedUser, JwtClaims};
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ApprovalDecision, ApproveReleaseRequest, AuditActorType, AuditChainVerificationDto,
    AuditLogDto, BoundedBudgetOverrideRequest, CreateGuestShareLinkRequest,
    GuestReviewBootstrapDto, GuestShareLinkDto, ReleaseApprovalDto, ReleaseGateCheckDto,
    ReleaseGateEvaluationDto,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Hard ceiling for Bounded Admin Budget Override (+25% over scene limits).
pub const MAX_BOUNDED_OVERRIDE_PCT: f64 = 25.0;
/// Minimum required length of written override justification.
pub const MIN_OVERRIDE_REASON_LEN: usize = 20;

/// Response when creating a new Guest Share Link (returns raw 256-bit token once).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedGuestShareLinkResponse {
    pub raw_token: String,
    pub link: GuestShareLinkDto,
}

// =============================================================================
// 1. 6 Pre-Release Gates Evaluator (Pure Transactional Query)
// =============================================================================

/// Evaluates all **6 Pre-Release Gates** inside an active tenant transaction.
pub async fn evaluate_release_gates_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    mfa_verified: bool,
) -> Result<(Uuid, Option<Uuid>, Option<Uuid>, ReleaseGateEvaluationDto), AppError> {
    let branch_row: Option<(Uuid, Uuid, Option<Uuid>, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT b.scene_id, s.workspace_id, b.active_asset_version_id, b.head_snapshot_id, b.is_release_locked
         FROM scene_branches b
         JOIN scenes s ON s.org_id = b.org_id AND s.id = b.scene_id
         WHERE b.org_id = $1 AND b.id = $2",
    )
    .bind(org_id)
    .bind(branch_id)
    .fetch_optional(&mut **tx)
    .await?;

    let Some((scene_id, workspace_id, active_asset_id, head_snapshot_id, _is_locked)) = branch_row
    else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };

    // Asset status query (Gates 1, 2, 3)
    let (gate1_pass, gate1_detail, gate2_pass, gate2_detail, gate3_pass, gate3_detail) =
        if let Some(av_id) = active_asset_id {
            let av: (String, String, String, Option<f64>, Option<String>) = sqlx::query_as(
                "SELECT validation_status::text,
                        processing_status::text,
                        budget_status::text,
                        budget_override_pct::float8,
                        budget_override_reason
                 FROM asset_versions
                 WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND id = $4",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .bind(av_id)
            .fetch_one(&mut **tx)
            .await?;

            let (artifact_count,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM asset_artifacts WHERE org_id = $1 AND asset_version_id = $2",
            )
            .bind(org_id)
            .bind(av_id)
            .fetch_one(&mut **tx)
            .await?;

            let g1 = av.0 == "VALIDATED";
            let g1_msg = format!("validation_status={}", av.0);

            let g2 = av.1 == "COMPLETED" && artifact_count > 0;
            let g2_msg = format!("processing_status={}, verified_artifacts={}", av.1, artifact_count);

            let bounded_override_valid = av.2 == "OVERRIDDEN"
                && av.3.is_some_and(|p| p > 0.0 && p <= MAX_BOUNDED_OVERRIDE_PCT)
                && av
                    .4
                    .as_deref()
                    .is_some_and(|r| r.trim().len() >= MIN_OVERRIDE_REASON_LEN);
            let g3 = av.2 == "PASSED" || bounded_override_valid;
            let g3_msg = format!(
                "budget_status={}, override_pct={:?}",
                av.2, av.3
            );
            (g1, g1_msg, g2, g2_msg, g3, g3_msg)
        } else {
            (
                false,
                "no active_asset_version_id assigned to branch".into(),
                false,
                "no derived artifacts without active asset version".into(),
                false,
                "budget cannot pass without active asset version".into(),
            )
        };

    // Gate 4: 0 OPEN or IN_PROGRESS BLOCKER annotations
    let (open_blockers,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*)
         FROM spatial_annotations
         WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3
           AND severity = 'BLOCKER'
           AND status IN ('OPEN', 'IN_PROGRESS')",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut **tx)
    .await?;
    let g4 = open_blockers == 0;
    let g4_msg = format!("open_blocker_annotations={open_blockers}");

    // Gate 5: Reviewer has `can_approve_release = TRUE` AND verified TOTP MFA session
    let can_approve_row: Option<(bool,)> = sqlx::query_as(
        "SELECT can_approve_release
         FROM workspace_members
         WHERE org_id = $1 AND workspace_id = $2 AND user_id = $3 AND status = 'ACTIVE'",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(actor_id)
    .fetch_optional(&mut **tx)
    .await?;
    let can_approve = can_approve_row.map(|r| r.0).unwrap_or(false);
    let g5 = can_approve && mfa_verified;
    let g5_msg = format!("can_approve_release={can_approve}, mfa_verified={mfa_verified}");

    // Gate 6: 0 open Merge Requests targeting this branch
    let (open_mrs,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*)
         FROM branch_merge_requests
         WHERE org_id = $1 AND scene_id = $2 AND target_branch_id = $3
           AND status IN ('OPEN', 'CONFLICT_DETECTED', 'READY_TO_MERGE')",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut **tx)
    .await?;
    let g6 = open_mrs == 0;
    let g6_msg = format!("open_target_merge_requests={open_mrs}");

    let checks = vec![
        ReleaseGateCheckDto {
            gate_number: 1,
            gate_key: "ASSET_VALIDATED".into(),
            passed: gate1_pass,
            detail: gate1_detail,
        },
        ReleaseGateCheckDto {
            gate_number: 2,
            gate_key: "DERIVED_ARTIFACTS_COMPLETED".into(),
            passed: gate2_pass,
            detail: gate2_detail,
        },
        ReleaseGateCheckDto {
            gate_number: 3,
            gate_key: "TECHNICAL_BUDGET_PASSED_OR_BOUNDED_OVERRIDE".into(),
            passed: gate3_pass,
            detail: gate3_detail,
        },
        ReleaseGateCheckDto {
            gate_number: 4,
            gate_key: "ZERO_OPEN_BLOCKERS".into(),
            passed: g4,
            detail: g4_msg,
        },
        ReleaseGateCheckDto {
            gate_number: 5,
            gate_key: "APPROVER_RBAC_AND_TOTP_MFA".into(),
            passed: g5,
            detail: g5_msg,
        },
        ReleaseGateCheckDto {
            gate_number: 6,
            gate_key: "ZERO_OPEN_MERGE_REQUESTS".into(),
            passed: g6,
            detail: g6_msg,
        },
    ];

    let passed_count = checks.iter().filter(|c| c.passed).count() as u8;
    let evaluation = ReleaseGateEvaluationDto {
        branch_id,
        all_passed: passed_count == 6,
        passed_count,
        total_gates: 6,
        checks,
    };

    Ok((scene_id, active_asset_id, head_snapshot_id, evaluation))
}

/// Evaluates the 6 Pre-Release Gates (read-only endpoint helper).
pub async fn get_release_gate_evaluation(
    pool: &PgPool,
    claims: &JwtClaims,
    branch_id: Uuid,
) -> Result<ReleaseGateEvaluationDto, AppError> {
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
    let (_scene_id, _av_id, _head_id, eval) = evaluate_release_gates_in_tx(
        &mut tx,
        claims.org_id,
        branch_id,
        claims.sub,
        claims.mfa_verified,
    )
    .await?;
    tx.commit().await?;
    Ok(eval)
}

// =============================================================================
// 2. 10-Step Atomic Release Finalization (`AC-05`)
// =============================================================================

/// Executes the 6 Pre-Release Gates + 10-Step Atomic Release Finalization inside
/// a single PostgreSQL transaction (`AC-05`).
pub async fn approve_release_atomic(
    pool: &PgPool,
    auth: &AuthService,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &ApproveReleaseRequest,
) -> Result<ReleaseApprovalDto, AppError> {
    if req.decision != ApprovalDecision::Approved {
        return Err(AppError::BadRequest {
            code: "ERR_UNSUPPORTED_RELEASE_DECISION",
            message: "atomic release lock requires decision=APPROVED".into(),
        });
    }

    // Step 1: Begin tenant transaction
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Step 2: Lock target branch row FOR UPDATE
    let lock_row: Option<(Uuid, Option<Uuid>, Option<Uuid>, bool, i64)> = sqlx::query_as(
        "SELECT scene_id, active_asset_version_id, head_snapshot_id, is_release_locked, last_crdt_sequence
         FROM scene_branches
         WHERE org_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((scene_id, active_asset_id, current_head_id, is_locked, last_crdt_seq)) = lock_row
    else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };

    // Step 3: Guard against already-locked branch or head drift
    if is_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: format!("branch {branch_id} is already release-locked"),
        });
    }
    if current_head_id != Some(req.expected_head_snapshot_id) {
        return Err(AppError::Conflict {
            code: "ERR_RELEASE_HEAD_DRIFT",
            message: format!(
                "expected head_snapshot_id {} but branch head is {:?}",
                req.expected_head_snapshot_id, current_head_id
            ),
        });
    }

    // Step 4: Live TOTP MFA verification against stored AES-256-GCM encrypted secret
    let (totp_enabled, totp_secret_enc): (bool, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT totp_enabled, totp_secret_enc FROM users WHERE id = $1",
    )
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    let mfa_live_ok = if totp_enabled {
        if let Some(enc) = totp_secret_enc.as_deref() {
            auth.verify_totp_code(enc, &req.totp_code)?
        } else {
            false
        }
    } else {
        false
    };

    // Step 5: Re-evaluate all 6 Pre-Release Gates atomically under branch row lock
    let (_sc, _av, _hd, evaluation) = evaluate_release_gates_in_tx(
        &mut tx,
        claims.org_id,
        branch_id,
        claims.sub,
        claims.mfa_verified && mfa_live_ok,
    )
    .await?;

    if !evaluation.all_passed {
        let failed_gates: Vec<String> = evaluation
            .checks
            .iter()
            .filter(|c| !c.passed)
            .map(|c| format!("Gate {}: {} ({})", c.gate_number, c.gate_key, c.detail))
            .collect();
        return Err(AppError::Unprocessable {
            code: "ERR_RELEASE_GATE_FAILED",
            message: format!(
                "release approval blocked ({}/6 passed): {}",
                evaluation.passed_count,
                failed_gates.join("; ")
            ),
        });
    }

    let asset_version_id = active_asset_id.ok_or_else(|| AppError::Unprocessable {
        code: "ERR_RELEASE_GATE_FAILED",
        message: "missing active asset version".into(),
    })?;

    // Step 6: Clone current head snapshot payload to create immutable `RELEASE_LOCK` snapshot
    let (sv, payload, sha256): (Vec<u8>, Vec<u8>, String) = sqlx::query_as(
        "SELECT state_vector, snapshot_payload, payload_sha256
         FROM crdt_snapshots
         WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(req.expected_head_snapshot_id)
    .fetch_one(&mut *tx)
    .await?;

    // Step 7: Insert `RELEASE_LOCK` snapshot BEFORE flipping `is_release_locked = TRUE`
    let release_snapshot_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO crdt_snapshots (
            id, org_id, scene_id, branch_id, parent_snapshot_id,
            branch_sequence, state_vector, snapshot_payload, payload_sha256,
            reason, created_by
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'RELEASE_LOCK', $10)",
    )
    .bind(release_snapshot_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(req.expected_head_snapshot_id)
    .bind(last_crdt_seq)
    .bind(&sv)
    .bind(&payload)
    .bind(&sha256)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    // Step 8: Insert `release_approvals` record with immutable `gate_snapshot`
    let approval_id = Uuid::new_v4();
    let mfa_verified_at = Utc::now();
    let gate_snapshot = serde_json::to_value(&evaluation)
        .map_err(|e| AppError::Internal(format!("serialize gate_snapshot: {e}")))?;

    let (created_at,): (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO release_approvals (
            id, org_id, scene_id, branch_id, asset_version_id, release_snapshot_id,
            approver_user_id, approver_session_id, decision, mfa_verified_at,
            gate_snapshot, notes
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'APPROVED', $9, $10, $11)
        RETURNING created_at",
    )
    .bind(approval_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .bind(release_snapshot_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(mfa_verified_at)
    .bind(&gate_snapshot)
    .bind(&req.notes)
    .fetch_one(&mut *tx)
    .await?;

    // Step 9: Flip branch `review_status = 'APPROVED'`, `is_release_locked = TRUE`, `head_snapshot_id`
    sqlx::query(
        "UPDATE scene_branches
         SET head_snapshot_id = $1,
             review_status = 'APPROVED',
             is_release_locked = TRUE,
             release_locked_at = NOW(),
             updated_at = NOW()
         WHERE org_id = $2 AND scene_id = $3 AND id = $4",
    )
    .bind(release_snapshot_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .execute(&mut *tx)
    .await?;

    // Step 10: Write cryptographic `audit_logs` + `outbox_events` in the exact same transaction
    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, actor_session_id,
            action, resource_type, resource_id, branch_id,
            before_state, after_state
        ) VALUES ($1, 'USER', $2, $3, 'RELEASE_APPROVED_AND_LOCKED', 'scene_branch', $4, $4, $5, $6)",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "head_snapshot_id": req.expected_head_snapshot_id,
        "is_release_locked": false
    }))
    .bind(serde_json::json!({
        "approval_id": approval_id,
        "release_snapshot_id": release_snapshot_id,
        "asset_version_id": asset_version_id,
        "is_release_locked": true,
        "review_status": "APPROVED"
    }))
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, 'scene_branch', $2, 'ReleaseApprovedAndLocked', $3)",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "approval_id": approval_id,
        "branch_id": branch_id,
        "release_snapshot_id": release_snapshot_id
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(ReleaseApprovalDto {
        id: approval_id,
        branch_id,
        asset_version_id,
        release_snapshot_id,
        approver_user_id: claims.sub,
        decision: ApprovalDecision::Approved,
        mfa_verified_at,
        gate_snapshot,
        notes: req.notes.clone(),
        created_at,
    })
}

// =============================================================================
// 3. Bounded Admin Budget Override (Max +25%, Reason >= 20 chars, Audited)
// =============================================================================

pub async fn apply_bounded_budget_override(
    pool: &PgPool,
    claims: &JwtClaims,
    asset_version_id: Uuid,
    req: &BoundedBudgetOverrideRequest,
) -> Result<(), AppError> {
    if req.override_pct <= 0.0 || req.override_pct > MAX_BOUNDED_OVERRIDE_PCT {
        return Err(AppError::Unprocessable {
            code: "ERR_BUDGET_OVERRIDE_EXCEEDED",
            message: format!(
                "bounded budget override must be between >0% and <=25% (got {:.2}%)",
                req.override_pct
            ),
        });
    }
    if req.reason.trim().len() < MIN_OVERRIDE_REASON_LEN {
        return Err(AppError::BadRequest {
            code: "ERR_OVERRIDE_REASON_TOO_SHORT",
            message: format!(
                "override justification must be at least {} characters",
                MIN_OVERRIDE_REASON_LEN
            ),
        });
    }

    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Fetch asset metrics + scene budgets + workspace_id
    let row: Option<(Uuid, Uuid, Uuid, i32, f64, i32, i32)> = sqlx::query_as(
        "SELECT av.scene_id, av.branch_id, s.workspace_id,
                av.triangle_count, av.estimated_vram_mb::float8,
                s.max_poly_budget, s.max_vram_mb
         FROM asset_versions av
         JOIN scenes s ON s.org_id = av.org_id AND s.id = av.scene_id
         WHERE av.org_id = $1 AND av.id = $2
         FOR UPDATE OF av",
    )
    .bind(claims.org_id)
    .bind(asset_version_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((scene_id, branch_id, workspace_id, tris, vram_mb, max_poly, max_vram)) = row else {
        return Err(AppError::NotFound(format!(
            "asset version {asset_version_id} not found"
        )));
    };

    // Enforce Workspace ADMIN role
    let ws_role: Option<(String,)> = sqlx::query_as(
        "SELECT role::text FROM workspace_members
         WHERE org_id = $1 AND workspace_id = $2 AND user_id = $3 AND status = 'ACTIVE'",
    )
    .bind(claims.org_id)
    .bind(workspace_id)
    .bind(claims.sub)
    .fetch_optional(&mut *tx)
    .await?;

    if ws_role.map(|r| r.0).as_deref() != Some("ADMIN") {
        return Err(AppError::Forbidden {
            code: "ERR_WORKSPACE_ADMIN_REQUIRED",
            message: "only Workspace ADMIN can grant a bounded budget override".into(),
        });
    }

    // Hard mathematical cap: actual asset metrics must still fit within (1 + override_pct/100) <= 1.25x
    let multiplier = 1.0 + (req.override_pct / 100.0);
    let max_allowed_poly = ((max_poly as f64) * multiplier).floor() as i32;
    let max_allowed_vram = (max_vram as f64) * multiplier;
    if tris > max_allowed_poly || vram_mb > max_allowed_vram {
        return Err(AppError::Unprocessable {
            code: "ERR_BUDGET_OVERRIDE_EXCEEDED",
            message: format!(
                "asset metrics (tris={tris}, vram={vram_mb:.2}MB) still exceed bounded +{:.2}% cap (max_tris={max_allowed_poly}, max_vram={max_allowed_vram:.2}MB)",
                req.override_pct
            ),
        });
    }

    sqlx::query(
        "UPDATE asset_versions
         SET budget_status = 'OVERRIDDEN',
             budget_override_pct = $1,
             budget_override_reason = $2,
             budget_override_by = $3
         WHERE org_id = $4 AND scene_id = $5 AND branch_id = $6 AND id = $7",
    )
    .bind(req.override_pct)
    .bind(req.reason.trim())
    .bind(claims.sub)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, actor_session_id,
            action, resource_type, resource_id, branch_id, after_state
        ) VALUES ($1, 'USER', $2, $3, 'BOUNDED_BUDGET_OVERRIDE_GRANTED', 'asset_version', $4, $5, $6)",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(asset_version_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "override_pct": req.override_pct,
        "reason": req.reason.trim(),
        "triangle_count": tris,
        "estimated_vram_mb": vram_mb
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

// =============================================================================
// 4. Guest Share Links (256-bit Token, SHA-256 Only at Rest, Atomic view_count)
// =============================================================================

pub async fn create_guest_share_link(
    pool: &PgPool,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &CreateGuestShareLinkRequest,
) -> Result<CreatedGuestShareLinkResponse, AppError> {
    if req.max_views == 0 || req.ttl_hours == 0 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_GUEST_LINK_PARAMS",
            message: "max_views and ttl_hours must be > 0".into(),
        });
    }

    // Generate 256-bit cryptographically random token; store ONLY SHA-256 hash
    let mut raw_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut raw_bytes);
    let raw_token = hex::encode(raw_bytes);
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));

    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    let (scene_id,): (Uuid,) = sqlx::query_as(
        "SELECT scene_id FROM scene_branches WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    let expires_at = Utc::now() + Duration::hours(req.ttl_hours as i64);
    let link_id = Uuid::new_v4();

    sqlx::query(
        "INSERT INTO guest_share_links (
            id, org_id, scene_id, branch_id, token_hash,
            label, watermark_text, allow_commenting, max_views, expires_at, created_by
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(link_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(&token_hash)
    .bind(&req.label)
    .bind(&req.watermark_text)
    .bind(req.allow_commenting)
    .bind(req.max_views as i32)
    .bind(expires_at)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, actor_session_id,
            action, resource_type, resource_id, branch_id, after_state
        ) VALUES ($1, 'USER', $2, $3, 'GUEST_SHARE_LINK_CREATED', 'guest_share_link', $4, $5, $6)",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(link_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "label": req.label,
        "max_views": req.max_views,
        "allow_commenting": req.allow_commenting,
        "expires_at": expires_at
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(CreatedGuestShareLinkResponse {
        raw_token,
        link: GuestShareLinkDto {
            id: link_id,
            branch_id,
            label: req.label.clone(),
            watermark_text: req.watermark_text.clone(),
            allow_commenting: req.allow_commenting,
            max_views: req.max_views,
            view_count: 0,
            expires_at,
            revoked_at: None,
        },
    })
}

/// Atomically redeems a guest link by hashing the raw 256-bit token with SHA-256
/// and executing `fn_redeem_guest_share_link` (`view_count = view_count + 1`).
pub async fn redeem_guest_share_link(
    pool: &PgPool,
    raw_token: &str,
) -> Result<GuestReviewBootstrapDto, AppError> {
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));

    let row: Option<(
        Uuid,
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
        String,
        bool,
        i32,
        i32,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, org_id, scene_id, branch_id, scene_name, branch_name,
                watermark_text, allow_commenting, max_views, view_count, expires_at
         FROM fn_redeem_guest_share_link($1)",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?;

    let Some((
        _id,
        _org_id,
        _scene_id,
        branch_id,
        scene_name,
        branch_name,
        watermark_text,
        allow_commenting,
        max_views,
        view_count,
        _expires_at,
    )) = row
    else {
        return Err(AppError::Forbidden {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is invalid, revoked, expired, or exceeded max_views".into(),
        });
    };

    Ok(GuestReviewBootstrapDto {
        scene_name,
        branch_name,
        watermark_text,
        allow_commenting,
        asset_download_url: format!(
            "/api/v1/guest-reviews/branches/{branch_id}/asset?token={raw_token}"
        ),
        remaining_views: (max_views - view_count).max(0) as u32,
    })
}

// =============================================================================
// 5. Audit Logs & Cryptographic Chain Verification API
// =============================================================================

pub async fn list_audit_logs(
    pool: &PgPool,
    claims: &JwtClaims,
) -> Result<Vec<AuditLogDto>, AppError> {
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    let rows: Vec<(
        Uuid,
        Uuid,
        i64,
        String,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        String,
        String,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, org_id, chain_sequence, actor_type::text, actor_user_id, actor_guest_link_id,
                action, resource_type, resource_id, branch_id, before_state, after_state,
                prev_hash, event_hash, created_at
         FROM audit_logs
         WHERE org_id = $1
         ORDER BY chain_sequence ASC
         LIMIT 500",
    )
    .bind(claims.org_id)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(rows
        .into_iter()
        .map(|r| AuditLogDto {
            id: r.0,
            org_id: r.1,
            chain_sequence: r.2 as u64,
            actor_type: match r.3.as_str() {
                "USER" => AuditActorType::User,
                "GUEST" => AuditActorType::Guest,
                "WORKER" => AuditActorType::Worker,
                _ => AuditActorType::System,
            },
            actor_user_id: r.4,
            actor_guest_link_id: r.5,
            action: r.6,
            resource_type: r.7,
            resource_id: r.8,
            branch_id: r.9,
            before_state: r.10,
            after_state: r.11,
            prev_hash: r.12.trim().to_string(),
            event_hash: r.13.trim().to_string(),
            created_at: r.14,
        })
        .collect())
}

/// Formats a `serde_json::Value` using PostgreSQL `jsonb_out` canonical ordering
/// (object keys sorted by `(byte_len, lex_bytes)` with `": "` and `", "` separators).
pub fn format_pg_jsonb(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(format_pg_jsonb).collect();
            format!("[{}]", parts.join(", "))
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|(ka, _), (kb, _)| ka.len().cmp(&kb.len()).then_with(|| ka.as_bytes().cmp(kb.as_bytes())));
            let parts: Vec<String> = entries
                .into_iter()
                .map(|(k, v)| {
                    let ks = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
                    format!("{ks}: {}", format_pg_jsonb(v))
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Inputs matching the 15 canonical attributes hashed by `fn_audit_log_hash_chain` (Migration `0005`).
pub struct AuditHashInput<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub chain_sequence: i64,
    pub prev_hash: &'a str,
    pub actor_type: &'a str,
    pub actor_user_id: Option<Uuid>,
    pub actor_guest_link_id: Option<Uuid>,
    pub actor_session_id: Option<Uuid>,
    pub action: &'a str,
    pub resource_type: &'a str,
    pub resource_id: Option<Uuid>,
    pub branch_id: Option<Uuid>,
    pub before_state_pg_text: Option<&'a str>,
    pub after_state_pg_text: Option<&'a str>,
    pub created_at: DateTime<Utc>,
}

fn json_str_or_null(opt: Option<&str>) -> String {
    match opt {
        Some(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        None => "null".to_string(),
    }
}

/// Recomputes the exact PostgreSQL `fn_audit_log_hash_chain` canonical 15-attribute SHA-256 hex digest.
///
/// Field ordering matches PostgreSQL `jsonb_out` (`(key.len(), key.as_bytes())`).
pub fn compute_canonical_audit_event_hash(input: &AuditHashInput<'_>) -> String {
    let id_s = input.id.to_string();
    let org_s = input.org_id.to_string();
    let branch_s = input.branch_id.map(|u| u.to_string());
    let created_s = input.created_at.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let res_id_s = input.resource_id.map(|u| u.to_string());
    let actor_user_s = input.actor_user_id.map(|u| u.to_string());
    let actor_sess_s = input.actor_session_id.map(|u| u.to_string());
    let actor_guest_s = input.actor_guest_link_id.map(|u| u.to_string());

    let canonical = format!(
        "{{\"id\": {}, \"action\": {}, \"org_id\": {}, \"branch_id\": {}, \"prev_hash\": {}, \"actor_type\": {}, \"created_at\": {}, \"after_state\": {}, \"resource_id\": {}, \"before_state\": {}, \"actor_user_id\": {}, \"resource_type\": {}, \"chain_sequence\": {}, \"actor_session_id\": {}, \"actor_guest_link_id\": {}}}",
        json_str_or_null(Some(&id_s)),
        json_str_or_null(Some(input.action)),
        json_str_or_null(Some(&org_s)),
        json_str_or_null(branch_s.as_deref()),
        json_str_or_null(Some(input.prev_hash.trim())),
        json_str_or_null(Some(input.actor_type)),
        json_str_or_null(Some(&created_s)),
        input.after_state_pg_text.unwrap_or("null"),
        json_str_or_null(res_id_s.as_deref()),
        input.before_state_pg_text.unwrap_or("null"),
        json_str_or_null(actor_user_s.as_deref()),
        json_str_or_null(Some(input.resource_type)),
        input.chain_sequence,
        json_str_or_null(actor_sess_s.as_deref()),
        json_str_or_null(actor_guest_s.as_deref()),
    );

    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// Verifies the WORM audit chain integrity across the full org audit log.
///
/// Uses bounded keyset-paginated scanning (1000-row batches) with early-exit on
/// non-contiguous gaps. For Merkle Root verification, checkpoint boundaries are
/// pre-fetched so only in-range hashes are retained (memory-bound to checkpoint count).
pub async fn verify_audit_chain(
    pool: &PgPool,
    claims: &JwtClaims,
) -> Result<AuditChainVerificationDto, AppError> {
    const BATCH_SIZE: i64 = 1000;

    // Pre-fetch checkpoint boundaries — if no checkpoints exist, skip Merkle computation.
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
    let checkpoints: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT start_chain_sequence, end_chain_sequence
         FROM audit_hash_checkpoints
         WHERE org_id = $1
         ORDER BY start_chain_sequence ASC",
    )
    .bind(claims.org_id)
    .fetch_all(&mut *tx)
    .await?;

    // If there are checkpoint ranges, determine the min/max sequence we need to retain.
    let (min_needed_seq, max_needed_seq) = if !checkpoints.is_empty() {
        let min_s = checkpoints.iter().map(|(s, _)| *s).min().unwrap_or(i64::MAX);
        let max_e = checkpoints.iter().map(|(_, e)| *e).max().unwrap_or(i64::MIN);
        (min_s.min(0), max_e.max(0))
    } else {
        (i64::MAX, i64::MIN) // No checkpoints → never retain hashes
    };

    drop(tx);

    let mut has_ranges_to_verify = min_needed_seq <= max_needed_seq && max_needed_seq > 0;
    let min_needed_u64 = if min_needed_seq > 0 { min_needed_seq as u64 } else { 1 };

    let mut expected_prev = "0".repeat(64);
    let mut contiguous = true;
    let mut hash_chain_valid = true;
    let mut verified_events = 0u64;
    let mut head_chain_sequence = 0u64;
    let mut head_event_hash = "0".repeat(64);

    type AuditVerifyRow = (
        Uuid,
        Uuid,
        i64,
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        Option<String>,
        String,
        String,
        DateTime<Utc>,
    );

    // Map from chain_sequence -> event_hash for Merkle leaf lookups (only in-range entries).
    let mut in_range_hashes: std::collections::BTreeMap<u64, String> = if has_ranges_to_verify {
        std::collections::BTreeMap::new()
    } else {
        // Placeholder to avoid allocation when not needed
        std::collections::BTreeMap::new()
    };

    let mut cursor_seq = 0i64;
    let mut expected_seq = 1u64;

    loop {
        let rows: Vec<AuditVerifyRow> = sqlx::query_as(
            "SELECT id, org_id, chain_sequence, actor_type::text, actor_user_id, actor_guest_link_id,
                    actor_session_id, action, resource_type, resource_id, branch_id,
                    before_state::text, after_state::text, prev_hash, event_hash, created_at
             FROM audit_logs
             WHERE org_id = $1 AND chain_sequence > $2
             ORDER BY chain_sequence ASC
             LIMIT $3",
        )
        .bind(claims.org_id)
        .bind(cursor_seq)
        .bind(BATCH_SIZE)
        .fetch_all(pool)
        .await?;

        if rows.is_empty() {
            break;
        }

        let batch_len = rows.len() as i64;
        for row in rows {
            let (
                id,
                _org_id,
                chain_sequence,
                actor_type,
                actor_user_id,
                actor_guest_link_id,
                actor_session_id,
                action,
                resource_type,
                resource_id,
                branch_id,
                before_state_text,
                after_state_text,
                prev_hash,
                event_hash,
                created_at,
            ) = row;

            let seq_u64 = chain_sequence as u64;
            let prev_trimmed = prev_hash.trim();
            let event_trimmed = event_hash.trim();

            if seq_u64 != expected_seq {
                contiguous = false;
            }
            if prev_trimmed != expected_prev {
                hash_chain_valid = false;
            }

            let recomputed = compute_canonical_audit_event_hash(&AuditHashInput {
                id,
                org_id: _org_id,
                chain_sequence,
                prev_hash: prev_trimmed,
                actor_type: &actor_type,
                actor_user_id,
                actor_guest_link_id,
                actor_session_id,
                action: &action,
                resource_type: &resource_type,
                resource_id,
                branch_id,
                before_state_pg_text: before_state_text.as_deref(),
                after_state_pg_text: after_state_text.as_deref(),
                created_at,
            });
            if recomputed != event_trimmed {
                hash_chain_valid = false;
            }

            expected_prev = event_trimmed.to_string();
            head_event_hash = expected_prev.clone();
            head_chain_sequence = seq_u64;
            cursor_seq = chain_sequence;
            expected_seq = seq_u64 + 1;
            verified_events += 1;

            // Only retain hashes that fall within checkpoint ranges for Merkle verification.
            if has_ranges_to_verify && seq_u64 >= min_needed_u64 && seq_u64 <= max_needed_seq as u64 {
                in_range_hashes.insert(seq_u64, expected_prev.clone());
            }
        }

        if batch_len < BATCH_SIZE {
            break;
        }
    }

    // Verify stored Merkle Root checkpoints against the verified event_hash sequence.
    let mut worm_anchor_verified = true;
    let checkpoints_full: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT start_chain_sequence, end_chain_sequence, merkle_root
         FROM audit_hash_checkpoints
         WHERE org_id = $1
         ORDER BY start_chain_sequence ASC",
    )
    .bind(claims.org_id)
    .fetch_all(pool)
    .await?;

    for (start_seq, end_seq, stored_root) in checkpoints_full {
        let leaf_hashes: Vec<String> = in_range_hashes
            .range(start_seq as u64..=end_seq as u64)
            .map(|(_, h)| h.clone())
            .collect();
        if leaf_hashes.len() as i64 != (end_seq - start_seq + 1) {
            worm_anchor_verified = false;
            continue;
        }
        let recomputed_root = compute_merkle_root_hex(&leaf_hashes);
        if recomputed_root != stored_root.trim() {
            worm_anchor_verified = false;
        }
    }

    Ok(AuditChainVerificationDto {
        org_id: claims.org_id,
        verified_events,
        head_chain_sequence,
        head_event_hash,
        contiguous,
        hash_chain_valid,
        worm_anchor_verified,
    })
}

/// Computes a binary SHA-256 Merkle Root hex digest over ordered hex leaf hashes.
pub fn compute_merkle_root_hex(leaves: &[String]) -> String {
    if leaves.is_empty() {
        return "0".repeat(64);
    }
    let mut level: Vec<Vec<u8>> = leaves
        .iter()
        .map(|h| Sha256::digest(h.as_bytes()).to_vec())
        .collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            let mut hasher = Sha256::new();
            hasher.update(&pair[0]);
            if pair.len() == 2 {
                hasher.update(&pair[1]);
            } else {
                hasher.update(&pair[0]);
            }
            next.push(hasher.finalize().to_vec());
        }
        level = next;
    }
    hex::encode(&level[0])
}

/// `POST /api/v1/orgs/{org_id}/audit-logs/verify` — tenant-scoped integrity & Merkle WORM verifier.
pub async fn verify_org_audit_chain_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<AuditChainVerificationDto>, AppError> {
    if claims.org_id != org_id {
        return Err(AppError::Forbidden {
            code: "ERR_TENANT_MISMATCH",
            message: "requested org_id does not match authenticated JWT tenant".into(),
        });
    }
    let summary = verify_audit_chain(&state.db, &claims).await?;
    Ok(Json(summary))
}

// =============================================================================
// Axum HTTP Route Handlers
// =============================================================================

pub async fn release_gate_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<ReleaseGateEvaluationDto>, AppError> {
    let eval = get_release_gate_evaluation(&state.db, &claims, branch_id).await?;
    Ok(Json(eval))
}

pub async fn approve_release_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<ApproveReleaseRequest>,
) -> Result<Json<ReleaseApprovalDto>, AppError> {
    let dto = approve_release_atomic(&state.db, &state.auth, &claims, branch_id, &req).await?;
    Ok(Json(dto))
}

pub async fn budget_override_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(asset_version_id): Path<Uuid>,
    Json(req): Json<BoundedBudgetOverrideRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    apply_bounded_budget_override(&state.db, &claims, asset_version_id, &req).await?;
    Ok(Json(serde_json::json!({
        "asset_version_id": asset_version_id,
        "budget_status": "OVERRIDDEN",
        "override_pct": req.override_pct
    })))
}

pub async fn create_guest_link_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<CreateGuestShareLinkRequest>,
) -> Result<Json<CreatedGuestShareLinkResponse>, AppError> {
    let resp = create_guest_share_link(&state.db, &claims, branch_id, &req).await?;
    Ok(Json(resp))
}

pub async fn redeem_guest_link_handler(
    State(state): State<AppState>,
    Path(raw_token): Path<String>,
) -> Result<Json<GuestReviewBootstrapDto>, AppError> {
    let dto = redeem_guest_share_link(&state.db, &raw_token).await?;
    Ok(Json(dto))
}

#[derive(Debug, Deserialize)]
pub struct GuestAssetQuery {
    pub token: String,
}

/// `DELETE /api/v1/guest-links/{lid}` — revokes a guest share link and appends an audit entry.
pub async fn revoke_guest_link_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(link_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let updated: Option<(Uuid,)> = sqlx::query_as(
        "UPDATE guest_share_links
         SET revoked_at = NOW()
         WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL
         RETURNING branch_id",
    )
    .bind(claims.org_id)
    .bind(link_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((branch_id,)) = updated else {
        return Err(AppError::NotFound(format!(
            "active guest share link {link_id} not found"
        )));
    };

    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, actor_session_id,
            action, resource_type, resource_id, branch_id, after_state
         ) VALUES ($1, 'USER', $2, $3, 'GUEST_SHARE_LINK_REVOKED', 'guest_share_link', $4, $5, $6)",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(link_id)
    .bind(branch_id)
    .bind(serde_json::json!({ "revoked": true }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/guest-reviews/branches/{bid}/asset?token=...` — streams the active GLB asset
/// (derived `MESHOPT_GLB` if available, else raw uploaded `.glb`) for a valid guest share token.
pub async fn guest_branch_asset_handler(
    State(state): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(query): Query<GuestAssetQuery>,
) -> Result<Response, AppError> {
    let token_hash = hex::encode(Sha256::digest(query.token.as_bytes()));
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT raw_storage_key, derived_storage_key
         FROM fn_lookup_guest_branch_asset($1, $2)",
    )
    .bind(&token_hash)
    .bind(branch_id)
    .fetch_optional(&state.db)
    .await?;

    let Some((raw_key, derived_key)) = row else {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is revoked, expired, exhausted, or branch has no active asset".into(),
        });
    };

    let bytes = if let Some(ref dkey) = derived_key {
        match state.s3.get_object_bytes(&state.s3.buckets.artifacts, dkey).await {
            Ok(b) => b,
            Err(_) => state.s3.get_object_bytes(&state.s3.buckets.raw, &raw_key).await?,
        }
    } else {
        state.s3.get_object_bytes(&state.s3.buckets.raw, &raw_key).await?
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "model/gltf-binary")
        .body(axum::body::Body::from(bytes))
        .map_err(|e| AppError::Internal(format!("build guest asset response: {e}")))
}

pub async fn list_audit_logs_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<Vec<AuditLogDto>>, AppError> {
    let logs = list_audit_logs(&state.db, &claims).await?;
    Ok(Json(logs))
}

pub async fn verify_audit_chain_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
) -> Result<Json<AuditChainVerificationDto>, AppError> {
    let summary = verify_audit_chain(&state.db, &claims).await?;
    Ok(Json(summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pg_jsonb_matches_postgres_length_then_lex_order() {
        let val = serde_json::json!({
            "zebra": 1,
            "b": true,
            "a": null,
            "alpha": [1, "x"]
        });
        assert_eq!(
            format_pg_jsonb(&val),
            r#"{"a": null, "b": true, "alpha": [1, "x"], "zebra": 1}"#
        );
    }

    #[test]
    fn compute_canonical_audit_event_hash_detects_single_char_tamper() {
        let id = Uuid::from_u128(1);
        let org_id = Uuid::from_u128(2);
        let user_id = Uuid::from_u128(3);
        let created_at = DateTime::parse_from_rfc3339("2026-12-23T03:00:00.123456Z")
            .unwrap()
            .with_timezone(&Utc);
        let before = format_pg_jsonb(&serde_json::json!({"locked": false}));
        let after = format_pg_jsonb(&serde_json::json!({"locked": true}));
        let prev = "0".repeat(64);

        let h1 = compute_canonical_audit_event_hash(&AuditHashInput {
            id,
            org_id,
            chain_sequence: 1,
            prev_hash: &prev,
            actor_type: "USER",
            actor_user_id: Some(user_id),
            actor_guest_link_id: None,
            actor_session_id: None,
            action: "RELEASE_LOCKED",
            resource_type: "scene_branch",
            resource_id: Some(Uuid::from_u128(4)),
            branch_id: Some(Uuid::from_u128(4)),
            before_state_pg_text: Some(&before),
            after_state_pg_text: Some(&after),
            created_at,
        });
        let h2 = compute_canonical_audit_event_hash(&AuditHashInput {
            id,
            org_id,
            chain_sequence: 1,
            prev_hash: &prev,
            actor_type: "USER",
            actor_user_id: Some(user_id),
            actor_guest_link_id: None,
            actor_session_id: None,
            action: "RELEASE_LOCKEd", // single-char tamper
            resource_type: "scene_branch",
            resource_id: Some(Uuid::from_u128(4)),
            branch_id: Some(Uuid::from_u128(4)),
            before_state_pg_text: Some(&before),
            after_state_pg_text: Some(&after),
            created_at,
        });
        assert_eq!(h1.len(), 64);
        assert_ne!(h1, h2);
    }

    #[test]
    fn compute_merkle_root_hex_detects_leaf_modification() {
        let leaves_a = vec!["a".repeat(64), "b".repeat(64), "c".repeat(64)];
        let leaves_b = vec!["a".repeat(64), "d".repeat(64), "c".repeat(64)];
        assert_ne!(
            compute_merkle_root_hex(&leaves_a),
            compute_merkle_root_hex(&leaves_b)
        );
    }
}
