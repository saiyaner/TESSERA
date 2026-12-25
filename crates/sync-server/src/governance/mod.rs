//! Production Governance Engine (`AC-05`, `AC-06`, `AC-09`, `AC-02`):
//! - 6 Pre-Release Gates evaluation (`GET /api/v1/branches/{bid}/release-gate`)
//! - 10-Step Atomic Release Finalization (`POST /api/v1/branches/{bid}/release-approvals`)
//! - Bounded Admin Budget Override (max +25%, reason >= 20 chars, audited)
//! - 256-bit SHA-256-hashed Guest Share Links with atomic `view_count` increment
//! - Audit Ledger listing & chain verification API

use crate::auth::rbac;
use crate::auth::service::TotpCheckResult;
use crate::auth::{AuthService, AuthenticatedUser, ClientIp, JwtClaims};
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use futures_util::StreamExt;
use rand::rngs::OsRng;
use rand::RngCore;
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    AnnotationSeverity, AnnotationStatus, ApprovalDecision, ApproveReleaseRequest, AuditActorType,
    AuditChainVerificationDto, AuditLogDto, BoundedBudgetOverrideRequest,
    CreateGuestShareLinkRequest, GuestReviewBootstrapDto, GuestShareLinkDto, ReleaseApprovalDto,
    ReleaseGateCheckDto, ReleaseGateEvaluationDto, ReviewStatus, SpatialAnnotationDto, Vec3,
    WorkspaceRole,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

/// Hard ceiling for Bounded Admin Budget Override (+25% over scene limits).
pub const MAX_BOUNDED_OVERRIDE_PCT: f64 = 25.0;
/// Minimum required length of written override justification.
pub const MIN_OVERRIDE_REASON_LEN: usize = 20;
/// Maximum lifetime (seconds) of a single-use Redis guest asset download ticket.
pub const GUEST_ASSET_TICKET_TTL_SECS: u64 = 120;
/// Key prefix for single-use Redis guest asset tickets.
pub const GUEST_ASSET_TICKET_PREFIX: &str = "tessera:guest_asset:";

pub const MIN_GUEST_MAX_VIEWS: u32 = 1;
pub const MAX_GUEST_MAX_VIEWS: u32 = 10_000;
pub const MIN_GUEST_TTL_HOURS: u32 = 1;
/// Maximum guest share link lifetime = 1 year (8,760 hours).
pub const MAX_GUEST_TTL_HOURS: u32 = 8_760;
/// Maximum object size served to anonymous guest downloads (128 MiB).
pub const MAX_GUEST_ASSET_DOWNLOAD_BYTES: usize = 128 * 1024 * 1024;
/// Maximum concurrent anonymous guest asset downloads (bounds S3 streams/memory).
pub const MAX_CONCURRENT_GUEST_ASSET_DOWNLOADS: usize = 8;
/// Maximum guest annotation title length (Unicode scalar values).
pub const MAX_GUEST_ANNOTATION_TITLE_CHARS: usize = 200;
/// Maximum guest annotation body length (Unicode scalar values).
pub const MAX_GUEST_ANNOTATION_BODY_CHARS: usize = 4_000;
/// Maximum guest display name length (Unicode scalar values).
pub const MAX_GUEST_DISPLAY_NAME_CHARS: usize = 120;

type GuestAssetBodyStream =
    Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static>>;

fn guest_download_semaphore() -> &'static Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::const_new(MAX_CONCURRENT_GUEST_ASSET_DOWNLOADS)))
}

/// Keeps the global download permit alive for the full lifetime of the streamed
/// response body, releasing it only when the body finishes or is dropped.
fn hold_guest_download_permit(
    permit: OwnedSemaphorePermit,
    stream: crate::s3::BoundedS3ObjectStream,
) -> GuestAssetBodyStream {
    let guarded = futures_util::stream::unfold(
        (stream, permit),
        |(mut stream, permit)| async move {
            let next_chunk = stream.next().await;
            next_chunk.map(|item| (item, (stream, permit)))
        },
    );
    Box::pin(guarded)
}

/// Response when creating a new Guest Share Link (returns raw 256-bit token once).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedGuestShareLinkResponse {
    pub raw_token: String,
    pub link: GuestShareLinkDto,
}

/// Release gate response including the current branch CRDT sequence so clients
/// can pass `expected_branch_sequence` when approving a release.
#[derive(Debug, Clone, Serialize)]
pub struct ReleaseGateResponseDto {
    #[serde(flatten)]
    pub evaluation: ReleaseGateEvaluationDto,
    pub current_branch_sequence: i64,
}

/// Metadata view of a guest share link — never includes raw token or token hash.
#[derive(Debug, Clone, Serialize)]
pub struct GuestShareLinkListItemDto {
    pub id: Uuid,
    pub branch_id: Uuid,
    pub label: String,
    pub watermark_text: String,
    pub allow_commenting: bool,
    pub max_views: u32,
    pub view_count: u32,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
struct GuestShareLinkListRow {
    id: Uuid,
    branch_id: Uuid,
    label: String,
    watermark_text: String,
    allow_commenting: bool,
    max_views: i32,
    view_count: i32,
    expires_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
    created_by: Uuid,
    created_at: DateTime<Utc>,
}

/// Guest annotation position accepts both `[x, y, z]` arrays (web client) and
/// legacy `{x, y, z}` objects.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum GuestAnnotationPosition {
    Array([f64; 3]),
    Object(Vec3),
}

impl GuestAnnotationPosition {
    fn into_vec3(self) -> Vec3 {
        match self {
            GuestAnnotationPosition::Array([x, y, z]) => Vec3 { x, y, z },
            GuestAnnotationPosition::Object(vec) => vec,
        }
    }
}

/// Token-gated guest annotation payload (token supplied in the URL path).
#[derive(Debug, Deserialize)]
pub struct CreateGuestAnnotationRequest {
    #[serde(default)]
    pub asset_version_id: Option<Uuid>,
    #[serde(default)]
    pub position: Option<GuestAnnotationPosition>,
    #[serde(default)]
    pub normal: Option<Vec3>,
    #[serde(default)]
    pub camera_position: Option<Vec3>,
    #[serde(default)]
    pub camera_target: Option<Vec3>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub severity: Option<AnnotationSeverity>,
    #[serde(default, alias = "guest_name", alias = "display_name")]
    pub guest_display_name: Option<String>,
    #[serde(default)]
    pub author_label: Option<String>,
    #[serde(default)]
    pub anchor_node_path: Option<String>,
}

// Query row type aliases (keeps clippy `type_complexity` clean).
type BranchGateRow = (Uuid, Uuid, Option<Uuid>, Option<Uuid>, bool, i32, i32);
type AssetGateRow = (String, String, String, Option<f64>, Option<String>, i32, f64);
type ReleaseBranchLockRow = (Uuid, Option<Uuid>, Option<Uuid>, bool, i64);
type OverrideAssetRow = (Uuid, Uuid, Uuid, i32, f64, i32, i32, bool);
type RedeemGuestLinkRow = (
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
);
type AuditLogRow = (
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
);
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

// =============================================================================
// Shared Bounded Budget Override Math & Validation Helpers
// =============================================================================

/// Verifies a bounded override justification is at least `MIN_OVERRIDE_REASON_LEN`
/// Unicode characters after trimming (matching PostgreSQL `length(trim(...))`).
pub fn is_valid_override_reason(reason: &str) -> bool {
    reason.trim().chars().count() >= MIN_OVERRIDE_REASON_LEN
}

/// Converts a validated override percentage to integer basis points (1/100 of a
/// percent) matching the DB `NUMERIC(5,2)` precision, or `None` if invalid.
fn override_pct_basis_points(override_pct: f64) -> Option<i128> {
    if !override_pct.is_finite()
        || override_pct <= 0.0
        || override_pct > MAX_BOUNDED_OVERRIDE_PCT
    {
        return None;
    }
    let scaled = (override_pct * 100.0).round();
    if !scaled.is_finite() || scaled < 1.0 || scaled > MAX_BOUNDED_OVERRIDE_PCT * 100.0 {
        return None;
    }
    Some(scaled as i128)
}

/// Computes `floor(max_poly_budget * (1 + override_pct / 100))` using exact
/// integer basis-point arithmetic in `i128` (no float floor drift, no `i32`
/// saturation), returning `None` for invalid/non-finite inputs.
pub fn compute_bounded_poly_ceiling(max_poly_budget: i32, override_pct: f64) -> Option<i64> {
    if max_poly_budget <= 0 {
        return None;
    }
    let bp = override_pct_basis_points(override_pct)?;
    let scaled = (max_poly_budget as i128) * (10_000 + bp);
    let ceiling = scaled.div_euclid(10_000);
    i64::try_from(ceiling).ok()
}

/// Computes `max_vram_mb * (1 + override_pct / 100)` using exact integer
/// basis-point arithmetic, returning `None` for invalid/non-finite inputs.
pub fn compute_bounded_vram_ceiling(max_vram_mb: i32, override_pct: f64) -> Option<f64> {
    if max_vram_mb <= 0 {
        return None;
    }
    let bp = override_pct_basis_points(override_pct)?;
    let scaled = (max_vram_mb as i128) * (10_000 + bp);
    let ceiling = scaled as f64 / 10_000.0;
    if !ceiling.is_finite() || ceiling < 0.0 {
        return None;
    }
    Some(ceiling)
}

/// Evaluates Gate 3 (technical budget) against the **current** scene budgets
/// (`AUDIT-P1-15`), recomputing bounded-override ceilings instead of trusting
/// a stored `OVERRIDDEN` status.
pub fn evaluate_budget_gate(
    budget_status: &str,
    override_pct: Option<f64>,
    override_reason: Option<&str>,
    triangle_count: i32,
    estimated_vram_mb: f64,
    max_poly_budget: i32,
    max_vram_mb: i32,
) -> bool {
    if max_poly_budget <= 0
        || max_vram_mb <= 0
        || triangle_count < 0
        || !estimated_vram_mb.is_finite()
        || estimated_vram_mb < 0.0
    {
        return false;
    }

    match budget_status {
        "PASSED" => {
            (triangle_count as i64) <= max_poly_budget as i64
                && estimated_vram_mb <= max_vram_mb as f64
        }
        "OVERRIDDEN" => {
            let Some(pct) = override_pct else {
                return false;
            };
            if !pct.is_finite() || pct <= 0.0 || pct > MAX_BOUNDED_OVERRIDE_PCT {
                return false;
            }
            let Some(reason) = override_reason else {
                return false;
            };
            if !is_valid_override_reason(reason) {
                return false;
            }
            let Some(max_allowed_poly) = compute_bounded_poly_ceiling(max_poly_budget, pct) else {
                return false;
            };
            let Some(max_allowed_vram) = compute_bounded_vram_ceiling(max_vram_mb, pct) else {
                return false;
            };
            (triangle_count as i64) <= max_allowed_poly && estimated_vram_mb <= max_allowed_vram
        }
        _ => false,
    }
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
    let branch_row: Option<BranchGateRow> = sqlx::query_as(
        "SELECT b.scene_id, s.workspace_id, b.active_asset_version_id, b.head_snapshot_id,
                b.is_release_locked, s.max_poly_budget, s.max_vram_mb
         FROM scene_branches b
         JOIN scenes s ON s.org_id = b.org_id AND s.id = b.scene_id
         WHERE b.org_id = $1 AND b.id = $2
         FOR SHARE",
    )
    .bind(org_id)
    .bind(branch_id)
    .fetch_optional(&mut **tx)
    .await?;

    let Some((
        scene_id,
        workspace_id,
        active_asset_id,
        head_snapshot_id,
        _is_locked,
        max_poly_budget,
        max_vram_mb,
    )) = branch_row
    else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };

    // Asset status query (Gates 1, 2, 3) — FOR SHARE prevents concurrent metric/budget drift.
    let (gate1_pass, gate1_detail, gate2_pass, gate2_detail, gate3_pass, gate3_detail) =
        if let Some(av_id) = active_asset_id {
            let av: AssetGateRow = sqlx::query_as(
                "SELECT validation_status::text,
                        processing_status::text,
                        budget_status::text,
                        budget_override_pct::float8,
                        budget_override_reason,
                        triangle_count,
                        estimated_vram_mb::float8
                 FROM asset_versions
                 WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND id = $4
                 FOR SHARE",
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

            // Gate 3 always re-evaluates asset metrics against current scene budgets.
            let g3 = evaluate_budget_gate(
                &av.2,
                av.3,
                av.4.as_deref(),
                av.5,
                av.6,
                max_poly_budget,
                max_vram_mb,
            );
            let g3_msg = format!(
                "budget_status={}, tris={}/{}, vram_mb={:.2}/{}, override_pct={:?}",
                av.2, av.5, max_poly_budget, av.6, max_vram_mb, av.3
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
         WHERE org_id = $1 AND workspace_id = $2 AND user_id = $3 AND status = 'ACTIVE'
         FOR SHARE",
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

/// Evaluates the 6 Pre-Release Gates (read-only endpoint helper) and returns
/// the current branch CRDT sequence alongside the evaluation.
pub async fn get_release_gate_evaluation_with_sequence(
    pool: &PgPool,
    claims: &JwtClaims,
    branch_id: Uuid,
) -> Result<(ReleaseGateEvaluationDto, i64), AppError> {
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
    let (_scene_id, _av_id, _head_id, eval) = evaluate_release_gates_in_tx(
        &mut tx,
        claims.org_id,
        branch_id,
        claims.sub,
        claims.mfa_verified,
    )
    .await?;
    let (current_branch_sequence,): (i64,) = sqlx::query_as(
        "SELECT last_crdt_sequence
         FROM scene_branches
         WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((eval, current_branch_sequence))
}

/// Evaluates the 6 Pre-Release Gates (read-only endpoint helper).
pub async fn get_release_gate_evaluation(
    pool: &PgPool,
    claims: &JwtClaims,
    branch_id: Uuid,
) -> Result<ReleaseGateEvaluationDto, AppError> {
    Ok(get_release_gate_evaluation_with_sequence(pool, claims, branch_id)
        .await?
        .0)
}

// =============================================================================
// 2. 10-Step Atomic Release Finalization (`AC-05`)
// =============================================================================

struct ReleaseApprovalCommit {
    dto: ReleaseApprovalDto,
    release_sequence: u64,
    release_payload: Vec<u8>,
}

/// Executes the 6 Pre-Release Gates + 10-Step Atomic Release Finalization inside
/// a single PostgreSQL transaction (`AC-05`).
pub async fn approve_release_atomic(
    pool: &PgPool,
    auth: &AuthService,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &ApproveReleaseRequest,
) -> Result<ReleaseApprovalDto, AppError> {
    Ok(
        approve_release_atomic_inner(pool, auth, claims, branch_id, req, None)
            .await?
            .dto,
    )
}

/// Extended release approval entry point with optional optimistic branch
/// sequence guard (`expected_branch_sequence`).
pub async fn approve_release_atomic_with_sequence(
    pool: &PgPool,
    auth: &AuthService,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &ApproveReleaseRequest,
    expected_branch_sequence: Option<i64>,
) -> Result<ReleaseApprovalDto, AppError> {
    Ok(
        approve_release_atomic_inner(pool, auth, claims, branch_id, req, expected_branch_sequence)
            .await?
            .dto,
    )
}

/// Verifies and consumes the approver's live TOTP time-step in its own short,
/// separately committed tenant transaction. Running this BEFORE the release
/// lock / gate transaction guarantees that a failed gate or rolled-back release
/// can never make the same valid TOTP code replayable within the ±30s window.
async fn consume_release_totp_step(
    pool: &PgPool,
    auth: &AuthService,
    claims: &JwtClaims,
    totp_code: &str,
) -> Result<bool, AppError> {
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
    let (totp_enabled, totp_secret_enc): (bool, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT totp_enabled, totp_secret_enc FROM users WHERE id = $1",
    )
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    let mfa_live_ok = if totp_enabled {
        if let Some(enc) = totp_secret_enc.as_deref() {
            match auth
                .verify_and_consume_totp_in_tx(&mut tx, claims.sub, enc, totp_code)
                .await?
            {
                TotpCheckResult::Valid { .. } => true,
                TotpCheckResult::Replayed => {
                    return Err(AppError::Forbidden {
                        code: "ERR_TOTP_REPLAYED",
                        message: "TOTP code has already been used".into(),
                    });
                }
                TotpCheckResult::InvalidCode => {
                    return Err(AppError::Forbidden {
                        code: "ERR_TOTP_INVALID",
                        message: "invalid TOTP verification code".into(),
                    });
                }
            }
        } else {
            false
        }
    } else {
        false
    };

    tx.commit().await?;
    Ok(mfa_live_ok)
}

async fn approve_release_atomic_inner(
    pool: &PgPool,
    auth: &AuthService,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &ApproveReleaseRequest,
    expected_branch_sequence: Option<i64>,
) -> Result<ReleaseApprovalCommit, AppError> {
    // Rate-limit release approval / TOTP attempts per user (`AUDIT-P1-14`).
    auth.check_rate_limit(&format!("release_approve:{}", claims.sub), 5, 0.05)
        .await?;

    if req.decision != ApprovalDecision::Approved {
        return Err(AppError::BadRequest {
            code: "ERR_UNSUPPORTED_RELEASE_DECISION",
            message: "atomic release lock requires decision=APPROVED".into(),
        });
    }

    // Pre-flight TOTP consumption in a dedicated committed transaction BEFORE
    // evaluating Gates 1-6 or taking the release lock, so a failed gate or DB
    // rollback can never allow replay of the same TOTP step.
    let mfa_live_ok = consume_release_totp_step(pool, auth, claims, &req.totp_code).await?;

    // Step 1: Begin tenant transaction
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Step 2: Lock target branch row FOR UPDATE
    let lock_row: Option<ReleaseBranchLockRow> = sqlx::query_as(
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
    if let Some(expected_seq) = expected_branch_sequence {
        if last_crdt_seq != expected_seq {
            return Err(AppError::Conflict {
                code: "ERR_RELEASE_HEAD_DRIFT",
                message: format!(
                    "expected branch sequence {expected_seq} but current branch sequence is {last_crdt_seq}"
                ),
            });
        }
    }

    // Step 4: Live TOTP MFA was already verified and consumed in its dedicated
    // pre-flight transaction above (`mfa_live_ok`).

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

    // Step 6: Materialize the authoritative branch state from the latest snapshot
    //         plus all durable live WS `crdt_update_log` deltas (`AUDIT-P0-04`).
    let materialized = crate::collab::ws_hub::materialize_branch_doc_in_tx(
        &mut tx,
        claims.org_id,
        scene_id,
        branch_id,
    )
    .await?;
    let sv = materialized.state_vector;
    let payload = materialized.full_state_v1;
    let sha256 = materialized.payload_sha256;
    let release_seq = last_crdt_seq + 1;

    // Step 7: Insert `RELEASE_LOCK` snapshot at `last_crdt_sequence + 1` BEFORE
    //         flipping `is_release_locked = TRUE`, so live deltas are never
    //         replayed/skipped on restart.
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
    .bind(release_seq)
    .bind(&sv)
    .bind(&payload)
    .bind(&sha256)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;

    // Step 8: Insert `release_approvals` record with immutable `gate_snapshot`.
    // MUST occur BEFORE Step 9 flips `is_release_locked = TRUE` so the
    // `trg_guard_locked_release_approvals` trigger permits this initial approval
    // insert and blocks post-lock approval writes.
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

    // Step 9: Flip branch `review_status = 'APPROVED'`, `is_release_locked = TRUE`,
    //         `head_snapshot_id`, and `last_crdt_sequence = release_seq`.
    sqlx::query(
        "UPDATE scene_branches
         SET head_snapshot_id = $1,
             last_crdt_sequence = $2,
             review_status = 'APPROVED',
             is_release_locked = TRUE,
             release_locked_at = NOW(),
             updated_at = NOW()
         WHERE org_id = $3 AND scene_id = $4 AND id = $5",
    )
    .bind(release_snapshot_id)
    .bind(release_seq)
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

    Ok(ReleaseApprovalCommit {
        dto: ReleaseApprovalDto {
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
        },
        release_sequence: release_seq as u64,
        release_payload: payload,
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
    if !req.override_pct.is_finite()
        || req.override_pct <= 0.0
        || req.override_pct > MAX_BOUNDED_OVERRIDE_PCT
    {
        return Err(AppError::Unprocessable {
            code: "ERR_BUDGET_OVERRIDE_EXCEEDED",
            message: format!(
                "bounded budget override must be between >0% and <=25% (got {:.2}%)",
                req.override_pct
            ),
        });
    }
    if !is_valid_override_reason(&req.reason) {
        return Err(AppError::BadRequest {
            code: "ERR_OVERRIDE_REASON_TOO_SHORT",
            message: format!(
                "override justification must be at least {} characters",
                MIN_OVERRIDE_REASON_LEN
            ),
        });
    }

    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Fetch asset metrics + current scene budgets + release-lock flag.
    // `FOR UPDATE OF av` serializes concurrent overrides; `FOR SHARE OF b, s`
    // prevents the branch lock state or scene budgets from changing underneath us.
    let row: Option<OverrideAssetRow> = sqlx::query_as(
        "SELECT av.scene_id, av.branch_id, s.workspace_id,
                av.triangle_count, av.estimated_vram_mb::float8,
                s.max_poly_budget, s.max_vram_mb,
                b.is_release_locked
         FROM asset_versions av
         JOIN scenes s ON s.org_id = av.org_id AND s.id = av.scene_id
         JOIN scene_branches b
           ON b.org_id = av.org_id
          AND b.scene_id = av.scene_id
          AND b.id = av.branch_id
         WHERE av.org_id = $1 AND av.id = $2
         FOR UPDATE OF av
         FOR SHARE OF b, s",
    )
    .bind(claims.org_id)
    .bind(asset_version_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((
        scene_id,
        branch_id,
        workspace_id,
        tris,
        vram_mb,
        max_poly,
        max_vram,
        is_release_locked,
    )) = row
    else {
        return Err(AppError::NotFound(format!(
            "asset version {asset_version_id} not found"
        )));
    };

    if is_release_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: format!(
                "branch {branch_id} is release-locked; budget override is forbidden"
            ),
        });
    }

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

    // Hard mathematical cap: actual asset metrics must still fit within (1 + override_pct/100) <= 1.25x.
    // Uses i64/f64 ceilings so large scene budgets can never saturate an i32 cast.
    let Some(max_allowed_poly) = compute_bounded_poly_ceiling(max_poly, req.override_pct) else {
        return Err(AppError::Unprocessable {
            code: "ERR_BUDGET_OVERRIDE_EXCEEDED",
            message: "bounded budget override percentage is invalid or non-finite".into(),
        });
    };
    let Some(max_allowed_vram) = compute_bounded_vram_ceiling(max_vram, req.override_pct) else {
        return Err(AppError::Unprocessable {
            code: "ERR_BUDGET_OVERRIDE_EXCEEDED",
            message: "bounded budget override percentage is invalid or non-finite".into(),
        });
    };
    if (tris as i64) > max_allowed_poly || !vram_mb.is_finite() || vram_mb > max_allowed_vram {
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
    if !(MIN_GUEST_MAX_VIEWS..=MAX_GUEST_MAX_VIEWS).contains(&req.max_views)
        || !(MIN_GUEST_TTL_HOURS..=MAX_GUEST_TTL_HOURS).contains(&req.ttl_hours)
    {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_GUEST_LINK_PARAMS",
            message: format!(
                "max_views must be between {MIN_GUEST_MAX_VIEWS} and {MAX_GUEST_MAX_VIEWS}, and ttl_hours must be between {MIN_GUEST_TTL_HOURS} and {MAX_GUEST_TTL_HOURS}"
            ),
        });
    }

    // Generate 256-bit cryptographically random token; store ONLY SHA-256 hash
    let mut raw_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut raw_bytes);
    let raw_token = hex::encode(raw_bytes);
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));

    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Enforce Guest Share Link management RBAC (`AUDIT-P1-08`):
    // OrgOwner/OrgAdmin or Workspace ADMIN only.
    rbac::require_branch_workspace_role(&mut tx, claims, branch_id, &[WorkspaceRole::Admin]).await?;

    let (scene_id,): (Uuid,) = sqlx::query_as(
        "SELECT scene_id FROM scene_branches WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    let ttl_duration = Duration::try_hours(i64::from(req.ttl_hours)).ok_or_else(|| {
        AppError::BadRequest {
            code: "ERR_INVALID_GUEST_LINK_PARAMS",
            message: format!(
                "ttl_hours {} is out of range (must be {MIN_GUEST_TTL_HOURS}..={MAX_GUEST_TTL_HOURS})",
                req.ttl_hours
            ),
        }
    })?;
    let expires_at = Utc::now()
        .checked_add_signed(ttl_duration)
        .ok_or_else(|| AppError::BadRequest {
            code: "ERR_INVALID_GUEST_LINK_PARAMS",
            message: format!(
                "ttl_hours {} overflows expires_at timestamp",
                req.ttl_hours
            ),
        })?;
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
/// and executing `fn_redeem_guest_share_link` (`view_count = view_count + 1`),
/// returning `(link_id, branch_id, bootstrap_dto)`.
async fn redeem_guest_share_link_with_context(
    pool: &PgPool,
    raw_token: &str,
) -> Result<(Uuid, Uuid, GuestReviewBootstrapDto), AppError> {
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));

    let row: Option<RedeemGuestLinkRow> = sqlx::query_as(
        "SELECT id, org_id, scene_id, branch_id, scene_name, branch_name,
                watermark_text, allow_commenting, max_views, view_count, expires_at
         FROM fn_redeem_guest_share_link($1)",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?;

    let Some((
        link_id,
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
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is invalid, revoked, expired, or exceeded max_views".into(),
        });
    };

    let dto = GuestReviewBootstrapDto {
        scene_name,
        branch_name,
        watermark_text,
        allow_commenting,
        // Handler replaces this with a one-time ticket URL; never embed the raw token.
        asset_download_url: format!("/api/v1/guest-reviews/branches/{branch_id}/asset"),
        remaining_views: (max_views - view_count).max(0) as u32,
    };
    Ok((link_id, branch_id, dto))
}

/// Atomically redeems a guest link by hashing the raw 256-bit token with SHA-256
/// and executing `fn_redeem_guest_share_link` (`view_count = view_count + 1`).
///
/// Signature preserved for direct callers/tests. Rate limiting and one-time Redis
/// asset ticket minting happen in `redeem_guest_link_handler`.
pub async fn redeem_guest_share_link(
    pool: &PgPool,
    raw_token: &str,
) -> Result<GuestReviewBootstrapDto, AppError> {
    let (_link_id, _branch_id, dto) =
        redeem_guest_share_link_with_context(pool, raw_token).await?;
    Ok(dto)
}

/// Payload stored in Redis for a short-lived single-use guest asset download ticket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuestAssetTicket {
    pub link_id: Uuid,
    pub branch_id: Uuid,
}

/// Builds the Redis key for a hashed one-time guest asset ticket.
pub fn guest_asset_ticket_key(ticket_hash: &str) -> String {
    format!("{GUEST_ASSET_TICKET_PREFIX}{ticket_hash}")
}

async fn mint_guest_asset_ticket(
    redis: &redis::aio::ConnectionManager,
    link_id: Uuid,
    branch_id: Uuid,
) -> Result<String, AppError> {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let raw_ticket = hex::encode(raw);
    let ticket_hash = hex::encode(Sha256::digest(raw_ticket.as_bytes()));
    let serialized = serde_json::to_string(&GuestAssetTicket { link_id, branch_id })
        .map_err(|e| AppError::Internal(format!("serialize guest asset ticket: {e}")))?;

    let mut conn = redis.clone();
    let _: () = conn
        .set_ex(
            guest_asset_ticket_key(&ticket_hash),
            serialized,
            GUEST_ASSET_TICKET_TTL_SECS,
        )
        .await?;
    Ok(raw_ticket)
}

async fn consume_guest_asset_ticket(
    redis: &redis::aio::ConnectionManager,
    raw_ticket: &str,
) -> Result<GuestAssetTicket, AppError> {
    let ticket_hash = hex::encode(Sha256::digest(raw_ticket.as_bytes()));
    let key = guest_asset_ticket_key(&ticket_hash);
    let mut conn = redis.clone();
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(&key)
        .query_async(&mut conn)
        .await?;
    let json = raw.ok_or_else(|| AppError::Gone {
        code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
        message: "guest asset ticket is invalid, expired, or already consumed".into(),
    })?;
    serde_json::from_str(&json)
        .map_err(|e| AppError::Internal(format!("deserialize guest asset ticket: {e}")))
}

// =============================================================================
// 5. Audit Logs & Cryptographic Chain Verification API
// =============================================================================

pub async fn list_audit_logs(
    pool: &PgPool,
    claims: &JwtClaims,
) -> Result<Vec<AuditLogDto>, AppError> {
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    let rows: Vec<AuditLogRow> = sqlx::query_as(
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

    // Begin a consistent READ ONLY REPEATABLE READ snapshot so checkpoints
    // cannot appear/change mid-scan and cause a false worm_anchor_verified=false.
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('app.current_org_id', $1, true)")
        .bind(claims.org_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
        .bind(claims.sub.to_string())
        .execute(&mut *tx)
        .await?;

    // Pre-fetch checkpoint boundaries and Merkle roots ONCE inside the snapshot;
    // if no checkpoints exist, skip Merkle computation.
    let checkpoints: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT start_chain_sequence, end_chain_sequence, merkle_root
         FROM audit_hash_checkpoints
         WHERE org_id = $1
         ORDER BY start_chain_sequence ASC",
    )
    .bind(claims.org_id)
    .fetch_all(&mut *tx)
    .await?;

    // If there are checkpoint ranges, determine the min/max sequence we need to retain.
    let (min_needed_seq, max_needed_seq) = if !checkpoints.is_empty() {
        let min_s = checkpoints.iter().map(|(s, _, _)| *s).min().unwrap_or(i64::MAX);
        let max_e = checkpoints.iter().map(|(_, e, _)| *e).max().unwrap_or(i64::MIN);
        (min_s.min(0), max_e.max(0))
    } else {
        (i64::MAX, i64::MIN) // No checkpoints → never retain hashes
    };

    // Keep the tenant transaction open for the ENTIRE verification so every
    // `audit_logs` and `audit_hash_checkpoints` query runs under FORCE RLS with
    // `app.current_org_id` set (`AUDIT-P0-07`).
    let has_ranges_to_verify = min_needed_seq <= max_needed_seq && max_needed_seq > 0;
    let min_needed_u64 = if min_needed_seq > 0 { min_needed_seq as u64 } else { 1 };

    let mut expected_prev = "0".repeat(64);
    let mut contiguous = true;
    let mut hash_chain_valid = true;
    let mut verified_events = 0u64;
    let mut head_chain_sequence = 0u64;
    let mut head_event_hash = "0".repeat(64);

    // Map from chain_sequence -> event_hash for Merkle leaf lookups (only in-range entries).
    let mut in_range_hashes: std::collections::BTreeMap<u64, String> =
        std::collections::BTreeMap::new();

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
        .fetch_all(&mut *tx)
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

    // Verify stored Merkle Root checkpoints against the verified event_hash
    // sequence using the same snapshot checkpoint list fetched above.
    let mut worm_anchor_verified = true;
    for (start_seq, end_seq, stored_root) in checkpoints {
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

    tx.commit().await?;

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
            match pair {
                [first, second, ..] => {
                    hasher.update(first);
                    hasher.update(second);
                }
                [only] => {
                    hasher.update(only);
                    hasher.update(only);
                }
                [] => continue,
            }
            next.push(hasher.finalize().to_vec());
        }
        level = next;
    }
    level
        .first()
        .map(hex::encode)
        .unwrap_or_else(|| "0".repeat(64))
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
) -> Result<Json<ReleaseGateResponseDto>, AppError> {
    let (evaluation, current_branch_sequence) =
        get_release_gate_evaluation_with_sequence(&state.db, &claims, branch_id).await?;
    Ok(Json(ReleaseGateResponseDto {
        evaluation,
        current_branch_sequence,
    }))
}

pub async fn approve_release_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<ReleaseApprovalDto>, AppError> {
    if !body.is_object() {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_RELEASE_REQUEST",
            message: "request body must be a JSON object".into(),
        });
    }
    let expected_branch_sequence = match body.get("expected_branch_sequence") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_i64().ok_or_else(|| AppError::BadRequest {
            code: "ERR_INVALID_RELEASE_REQUEST",
            message: "expected_branch_sequence must be an integer".into(),
        })?),
    };
    let req: ApproveReleaseRequest = serde_json::from_value(body).map_err(|e| {
        AppError::BadRequest {
            code: "ERR_INVALID_RELEASE_REQUEST",
            message: format!("invalid release approval request: {e}"),
        }
    })?;
    let outcome = approve_release_atomic_inner(
        &state.db,
        &state.auth,
        &claims,
        branch_id,
        &req,
        expected_branch_sequence,
    )
    .await?;
    if let Err(err) = state
        .ws_hub
        .reload_and_broadcast_branch_epoch(
            branch_id,
            Some(outcome.dto.release_snapshot_id),
            outcome.release_sequence,
            &outcome.release_payload,
            ReviewStatus::Approved,
            true,
        )
        .await
    {
        tracing::error!(
            branch_id = %branch_id,
            error = %err,
            "release committed but branch epoch reload/broadcast failed"
        );
    }
    Ok(Json(outcome.dto))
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

/// `GET /api/v1/branches/{bid}/guest-links` — list guest share link metadata
/// for the branch. Never returns raw tokens or token hashes.
pub async fn list_guest_links_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<Vec<GuestShareLinkListItemDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    rbac::require_branch_workspace_role(
        &mut tx,
        &claims,
        branch_id,
        &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
    )
    .await?;

    let rows: Vec<GuestShareLinkListRow> = sqlx::query_as(
        "SELECT id, branch_id, label, watermark_text, allow_commenting,
                max_views, view_count, expires_at, revoked_at, created_by, created_at
         FROM guest_share_links
         WHERE org_id = $1 AND branch_id = $2
         ORDER BY created_at DESC, id ASC",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(|row| GuestShareLinkListItemDto {
            id: row.id,
            branch_id: row.branch_id,
            label: row.label,
            watermark_text: row.watermark_text,
            allow_commenting: row.allow_commenting,
            max_views: row.max_views.max(0) as u32,
            view_count: row.view_count.max(0) as u32,
            expires_at: row.expires_at,
            revoked_at: row.revoked_at,
            created_by: row.created_by,
            created_at: row.created_at,
        })
        .collect();
    Ok(Json(items))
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
    ClientIp(client_ip): ClientIp,
    Path(raw_token): Path<String>,
) -> Result<Json<GuestReviewBootstrapDto>, AppError> {
    // Rate-limit redemption attempts keyed by the hashed share token and by IP
    // so random tokens cannot bypass the limiter (`AUDIT-P1-10`).
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));
    state
        .auth
        .check_rate_limit(&format!("guest_redeem:{token_hash}"), 20, 0.5)
        .await?;
    state
        .auth
        .check_rate_limit(&format!("guest_redeem_ip:{client_ip}"), 30, 0.2)
        .await?;

    let (link_id, branch_id, mut dto) =
        redeem_guest_share_link_with_context(&state.db, &raw_token).await?;

    // Mint a short-lived single-use Redis asset ticket; never leak the raw
    // share token in the asset URL query string (`AUDIT-P1-10`).
    let raw_ticket = mint_guest_asset_ticket(&state.auth.redis, link_id, branch_id).await?;
    dto.asset_download_url = format!(
        "/api/v1/guest-reviews/branches/{branch_id}/asset?ticket={raw_ticket}"
    );
    Ok(Json(dto))
}

#[derive(Debug, Deserialize)]
pub struct GuestAssetQuery {
    pub ticket: Option<String>,
    pub token: Option<String>,
}

fn extract_bearer_ticket(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let mut parts = value.split_whitespace();
    let scheme = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    parts.next().map(str::to_string)
}

/// `DELETE /api/v1/guest-links/{lid}` — revokes a guest share link and appends an audit entry.
pub async fn revoke_guest_link_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(link_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    // Look up the link's branch first and enforce RBAC before any mutation (`AUDIT-P1-08`).
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT branch_id
         FROM guest_share_links
         WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL
         FOR UPDATE",
    )
    .bind(claims.org_id)
    .bind(link_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((branch_id,)) = existing else {
        return Err(AppError::NotFound(format!(
            "active guest share link {link_id} not found"
        )));
    };

    rbac::require_branch_workspace_role(&mut tx, &claims, branch_id, &[WorkspaceRole::Admin])
        .await?;

    sqlx::query(
        "UPDATE guest_share_links
         SET revoked_at = NOW()
         WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL",
    )
    .bind(claims.org_id)
    .bind(link_id)
    .execute(&mut *tx)
    .await?;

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

/// `GET /api/v1/guest-reviews/branches/{bid}/asset?ticket=...` —
/// streams the active GLB asset (derived artifact if available, else raw uploaded `.glb`).
///
/// Accepts a single-use ticket via `Authorization: Bearer <ticket>` or `?ticket=...`
/// (consumed atomically via Redis `GETDEL`). Legacy `?token=<raw_token>` is
/// supported by atomically redeeming one view (`fn_redeem_guest_share_link`)
/// and returns `410 Gone` when exhausted (`AUDIT-P1-10`, `AUDIT-P2-08`).
pub async fn guest_branch_asset_handler(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    Path(branch_id): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<GuestAssetQuery>,
) -> Result<Response, AppError> {
    state
        .auth
        .check_rate_limit(&format!("guest_asset_ip:{client_ip}"), 60, 1.0)
        .await?;

    let ticket = extract_bearer_ticket(&headers)
        .or_else(|| query.ticket.clone())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());

    let (link_id, redeemed_branch_id) = if let Some(raw_ticket) = ticket.as_deref() {
        let ticket_hash = hex::encode(Sha256::digest(raw_ticket.as_bytes()));
        state
            .auth
            .check_rate_limit(&format!("guest_asset_ticket:{ticket_hash}"), 20, 0.5)
            .await?;
        let payload = consume_guest_asset_ticket(&state.auth.redis, raw_ticket).await?;
        (payload.link_id, payload.branch_id)
    } else if let Some(raw_token) = query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));
        state
            .auth
            .check_rate_limit(&format!("guest_asset_token:{token_hash}"), 20, 0.5)
            .await?;
        let redeemed: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id, branch_id FROM fn_redeem_guest_share_link($1)",
        )
        .bind(&token_hash)
        .fetch_optional(&state.db)
        .await?;

        let Some((link_id, redeemed_branch_id)) = redeemed else {
            return Err(AppError::Gone {
                code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
                message: "guest share link is revoked, expired, or exceeded max_views".into(),
            });
        };
        (link_id, redeemed_branch_id)
    } else {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "missing guest asset ticket or legacy token".into(),
        });
    };

    if redeemed_branch_id != branch_id {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest asset request does not match the share link branch".into(),
        });
    }

    // Per-link bucket shared across both one-time tickets and legacy tokens.
    state
        .auth
        .check_rate_limit(&format!("guest_asset_link:{link_id}"), 30, 0.5)
        .await?;

    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT raw_storage_key, derived_storage_key
         FROM fn_lookup_guest_branch_asset_by_link_id($1, $2)",
    )
    .bind(link_id)
    .bind(branch_id)
    .fetch_optional(&state.db)
    .await?;

    let Some((raw_key, derived_key)) = row else {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is revoked, expired, exhausted, or branch has no active asset"
                .into(),
        });
    };

    // Bound concurrent anonymous downloads so streams cannot exhaust connections/RAM.
    let permit = guest_download_semaphore()
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            AppError::TooManyRequests(
                "guest asset download capacity temporarily saturated; retry shortly".into(),
            )
        })?;

    let (content_length, stream) = if let Some(ref dkey) = derived_key {
        match state
            .s3
            .get_object_stream_bounded(
                &state.s3.buckets.artifacts,
                dkey,
                MAX_GUEST_ASSET_DOWNLOAD_BYTES,
            )
            .await
        {
            Ok(found) => found,
            Err(_) => {
                state
                    .s3
                    .get_object_stream_bounded(
                        &state.s3.buckets.raw,
                        &raw_key,
                        MAX_GUEST_ASSET_DOWNLOAD_BYTES,
                    )
                    .await?
            }
        }
    } else {
        state
            .s3
            .get_object_stream_bounded(
                &state.s3.buckets.raw,
                &raw_key,
                MAX_GUEST_ASSET_DOWNLOAD_BYTES,
            )
            .await?
    };

    let body_stream = hold_guest_download_permit(permit, stream);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "model/gltf-binary")
        .header("Cache-Control", "no-store")
        .header("Referrer-Policy", "no-referrer");
    if let Some(len) = content_length {
        builder = builder.header(CONTENT_LENGTH, len.to_string());
    }
    builder
        .body(axum::body::Body::from_stream(body_stream))
        .map_err(|e| AppError::Internal(format!("build guest asset response: {e}")))
}

fn guest_annotation_severity_sql(severity: AnnotationSeverity) -> &'static str {
    match severity {
        AnnotationSeverity::Info => "INFO",
        AnnotationSeverity::Minor => "MINOR",
        AnnotationSeverity::Blocker => "BLOCKER",
    }
}

/// `POST /api/v1/guest-reviews/{token}/annotations` — token-gated guest
/// annotation creation. Rejects expired/revoked links with `410 Gone`,
/// disabled commenting with `403`, and never leaks raw tokens.
pub async fn create_guest_annotation_handler(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    Path(raw_token): Path<String>,
    Json(req): Json<CreateGuestAnnotationRequest>,
) -> Result<(StatusCode, Json<SpatialAnnotationDto>), AppError> {
    if raw_token.is_empty() || raw_token.len() > 256 {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is invalid, revoked, expired, or exhausted".into(),
        });
    }
    let token_hash = hex::encode(Sha256::digest(raw_token.as_bytes()));

    state
        .auth
        .check_rate_limit(&format!("guest_annotation:{token_hash}"), 10, 0.2)
        .await?;
    state
        .auth
        .check_rate_limit(&format!("guest_annotation_ip:{client_ip}"), 30, 0.2)
        .await?;

    // Anonymous guest links may only author INFO/MINOR annotations so they can
    // never intentionally fail Release Gate 4 with a BLOCKER annotation.
    let severity = match req.severity.unwrap_or(AnnotationSeverity::Minor) {
        AnnotationSeverity::Info => AnnotationSeverity::Info,
        AnnotationSeverity::Minor => AnnotationSeverity::Minor,
        AnnotationSeverity::Blocker => {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_INPUT",
                message: "guest annotations may only use INFO or MINOR severity".into(),
            });
        }
    };

    // Validate the guest link without consuming a view: call the SECURITY
    // DEFINER redemption function inside a transaction and roll it back.
    let mut lookup_tx = state.db.begin().await?;
    let redeemed: Option<RedeemGuestLinkRow> = sqlx::query_as(
        "SELECT id, org_id, scene_id, branch_id, scene_name, branch_name,
                watermark_text, allow_commenting, max_views, view_count, expires_at
         FROM fn_redeem_guest_share_link($1)",
    )
    .bind(&token_hash)
    .fetch_optional(&mut *lookup_tx)
    .await?;
    lookup_tx.rollback().await?;

    let Some((
        link_id,
        org_id,
        scene_id,
        branch_id,
        _scene_name,
        _branch_name,
        _watermark_text,
        allow_commenting,
        _max_views,
        _view_count,
        _expires_at,
    )) = redeemed
    else {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is invalid, revoked, expired, or exhausted".into(),
        });
    };

    if !allow_commenting {
        return Err(AppError::Forbidden {
            code: "ERR_GUEST_COMMENTING_DISABLED",
            message: "commenting is disabled for this guest share link".into(),
        });
    }

    let title_raw = req.title.trim();
    let body_raw = req.body.trim();
    if title_raw.is_empty() && body_raw.is_empty() {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: "annotation title or body is required".into(),
        });
    }
    let title: String = if title_raw.is_empty() {
        body_raw.chars().take(80).collect()
    } else {
        title_raw.to_string()
    };
    if title.chars().count() > MAX_GUEST_ANNOTATION_TITLE_CHARS {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: format!(
                "annotation title must be at most {MAX_GUEST_ANNOTATION_TITLE_CHARS} characters"
            ),
        });
    }
    if body_raw.chars().count() > MAX_GUEST_ANNOTATION_BODY_CHARS {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: format!(
                "annotation body must be at most {MAX_GUEST_ANNOTATION_BODY_CHARS} characters"
            ),
        });
    }
    let guest_display_name = req
        .guest_display_name
        .as_deref()
        .or(req.author_label.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Guest Reviewer")
        .to_string();
    let anchor_node_path = req
        .anchor_node_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string);
    if guest_display_name.chars().count() > MAX_GUEST_DISPLAY_NAME_CHARS {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: format!(
                "guest display name must be at most {MAX_GUEST_DISPLAY_NAME_CHARS} characters"
            ),
        });
    }

    let mut tx = begin_tenant_tx(&state.db, org_id, Uuid::nil()).await?;

    // Re-verify link metadata under tenant RLS inside the write transaction.
    let link_state: Option<(bool, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT allow_commenting, expires_at, revoked_at
         FROM guest_share_links
         WHERE org_id = $1 AND id = $2
         FOR SHARE",
    )
    .bind(org_id)
    .bind(link_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((allow_commenting_now, expires_at, revoked_at)) = link_state else {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is invalid, revoked, expired, or exhausted".into(),
        });
    };
    if revoked_at.is_some() || expires_at <= Utc::now() {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link is revoked or expired".into(),
        });
    }
    if !allow_commenting_now {
        return Err(AppError::Forbidden {
            code: "ERR_GUEST_COMMENTING_DISABLED",
            message: "commenting is disabled for this guest share link".into(),
        });
    }

    let branch: Option<(Uuid, bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT scene_id, is_release_locked, active_asset_version_id
         FROM scene_branches
         WHERE org_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((branch_scene_id, is_locked, active_asset_version_id)) = branch else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };
    if branch_scene_id != scene_id {
        return Err(AppError::Gone {
            code: "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED",
            message: "guest share link branch mismatch".into(),
        });
    }
    if is_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "cannot add annotations to a release-locked branch".into(),
        });
    }

    let asset_version_id = match req.asset_version_id.or(active_asset_version_id) {
        Some(id) => id,
        None => {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_ANNOTATION",
                message: "asset_version_id is required (branch has no active asset version)".into(),
            })
        }
    };
    let asset_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM asset_versions
         WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND id = $4",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .fetch_optional(&mut *tx)
    .await?;
    if asset_exists.is_none() {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_ANNOTATION",
            message: "asset_version_id does not belong to the shared branch".into(),
        });
    }

    let (next_pin,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(pin_number), 0) + 1
         FROM spatial_annotations
         WHERE org_id = $1 AND branch_id = $2",
    )
    .bind(org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    let position = req
        .position
        .map(GuestAnnotationPosition::into_vec3)
        .unwrap_or(Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        });
    let normal = req.normal.unwrap_or(Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    });
    let camera_position = req.camera_position.unwrap_or(Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    });
    let camera_target = req.camera_target.unwrap_or(Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    });

    let (annotation_id, created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO spatial_annotations (
            org_id, scene_id, branch_id, asset_version_id, pin_number,
            pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
            cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
            title, body, severity, status, author_guest_link_id, guest_display_name
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                 $18, $19, $20::annotation_severity_enum, 'OPEN', $21, $22)
         RETURNING id, created_at",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(asset_version_id)
    .bind(next_pin)
    .bind(position.x)
    .bind(position.y)
    .bind(position.z)
    .bind(normal.x)
    .bind(normal.y)
    .bind(normal.z)
    .bind(camera_position.x)
    .bind(camera_position.y)
    .bind(camera_position.z)
    .bind(camera_target.x)
    .bind(camera_target.y)
    .bind(camera_target.z)
    .bind(&title)
    .bind(body_raw)
    .bind(guest_annotation_severity_sql(severity))
    .bind(link_id)
    .bind(&guest_display_name)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_guest_link_id,
            action, resource_type, resource_id, branch_id, after_state
         ) VALUES ($1, 'GUEST', $2, 'GUEST_ANNOTATION_CREATED', 'spatial_annotation', $3, $4, $5)",
    )
    .bind(org_id)
    .bind(link_id)
    .bind(annotation_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "annotation_id": annotation_id,
        "pin_number": next_pin,
        "severity": guest_annotation_severity_sql(severity),
        "title": title,
        "anchor_node_path": anchor_node_path
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(SpatialAnnotationDto {
            id: annotation_id,
            branch_id,
            asset_version_id,
            pin_number: next_pin as u32,
            position,
            normal,
            camera_position,
            camera_target,
            title,
            body: body_raw.to_string(),
            severity,
            status: AnnotationStatus::Open,
            author_user_id: None,
            author_guest_link_id: Some(link_id),
            guest_display_name: Some(guest_display_name),
            created_at,
        }),
    ))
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

    #[test]
    fn bounded_override_ceilings_use_safe_non_saturating_math() {
        assert_eq!(compute_bounded_poly_ceiling(100_000, 20.0), Some(120_000));
        assert_eq!(compute_bounded_poly_ceiling(100_000, 25.0), Some(125_000));
        assert_eq!(compute_bounded_poly_ceiling(100_000, 15.0), Some(115_000));

        // i32::MAX * 1.25 must not saturate to i32::MAX.
        let big = compute_bounded_poly_ceiling(i32::MAX, 25.0).expect("i32 max ceiling");
        assert_eq!(big, 2_684_354_558i64);
        assert!(big > i32::MAX as i64);

        assert_eq!(compute_bounded_vram_ceiling(100, 25.0), Some(125.0));

        // Non-finite / out-of-range percentages are rejected.
        assert_eq!(compute_bounded_poly_ceiling(100_000, f64::NAN), None);
        assert_eq!(compute_bounded_poly_ceiling(100_000, f64::INFINITY), None);
        assert_eq!(compute_bounded_poly_ceiling(100_000, f64::NEG_INFINITY), None);
        assert_eq!(compute_bounded_poly_ceiling(100_000, 0.0), None);
        assert_eq!(compute_bounded_poly_ceiling(100_000, -5.0), None);
        assert_eq!(compute_bounded_poly_ceiling(100_000, 25.01), None);
        assert_eq!(compute_bounded_vram_ceiling(100, f64::NAN), None);
        assert_eq!(compute_bounded_vram_ceiling(100, 26.0), None);
    }

    #[test]
    fn budget_gate_recomputes_override_against_lowered_scene_limits() {
        let reason = "Approved hero showcase vehicle tolerance for Q4 marketing launch.";
        // 115k tris / 95 MB within +20% of 100k / 100 -> passes.
        assert!(evaluate_budget_gate(
            "OVERRIDDEN",
            Some(20.0),
            Some(reason),
            115_000,
            95.0,
            100_000,
            100
        ));

        // Scene budgets lowered to 80k tris / 80 MB -> +20% cap is 96k tris / 96 MB;
        // triangle count now exceeds the capped budget and MUST fail.
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(20.0),
            Some(reason),
            115_000,
            95.0,
            80_000,
            80
        ));

        // Lowered VRAM budget: +20% of 70 MB = 84 MB < 95 MB -> MUST fail.
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(20.0),
            Some(reason),
            115_000,
            95.0,
            100_000,
            70
        ));

        // PASSED status is also verified against current scene limits.
        assert!(!evaluate_budget_gate(
            "PASSED", None, None, 115_000, 95.0, 100_000, 100
        ));
        assert!(evaluate_budget_gate(
            "PASSED", None, None, 100_000, 100.0, 100_000, 100
        ));

        // Non-finite / invalid override pct rejected.
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(f64::NAN),
            Some(reason),
            115_000,
            95.0,
            100_000,
            100
        ));
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(25.01),
            Some(reason),
            115_000,
            95.0,
            100_000,
            100
        ));
    }

    #[test]
    fn override_reason_uses_unicode_char_count_not_utf8_byte_len() {
        // 7 chars but 21 UTF-8 bytes: must be rejected despite >= 20 bytes.
        let too_short_multibyte = "测".repeat(7);
        assert_eq!(too_short_multibyte.len(), 21);
        assert_eq!(too_short_multibyte.chars().count(), 7);
        assert!(!is_valid_override_reason(&too_short_multibyte));
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(20.0),
            Some(&too_short_multibyte),
            115_000,
            95.0,
            100_000,
            100
        ));

        // 20 Unicode chars (60 UTF-8 bytes) must be accepted.
        let twenty_chars = "测".repeat(20);
        assert!(is_valid_override_reason(&twenty_chars));
        assert!(evaluate_budget_gate(
            "OVERRIDDEN",
            Some(20.0),
            Some(&twenty_chars),
            115_000,
            95.0,
            100_000,
            100
        ));

        // Trimmed character count is what matters.
        let padded = format!("  {}  ", "测".repeat(19));
        assert!(!is_valid_override_reason(&padded));
    }

    #[test]
    fn guest_asset_ticket_key_and_payload_roundtrip() {
        let hash = "a".repeat(64);
        assert_eq!(
            guest_asset_ticket_key(&hash),
            format!("{GUEST_ASSET_TICKET_PREFIX}{hash}")
        );
        let ticket = GuestAssetTicket {
            link_id: Uuid::from_u128(1),
            branch_id: Uuid::from_u128(2),
        };
        let json = serde_json::to_string(&ticket).expect("serialize ticket");
        assert!(json.contains("\"link_id\""));
        assert!(json.contains("\"branch_id\""));
        let roundtrip: GuestAssetTicket = serde_json::from_str(&json).expect("deserialize ticket");
        assert_eq!(roundtrip, ticket);
    }
}
