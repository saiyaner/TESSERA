//! Multipart S3 Asset Upload Initiation, Streaming Full-Object SHA-256 Finalization (`AC-09`),
//! and 15-Minute Expired Upload Session Cleaner.

use crate::auth::{AuthenticatedUser, JwtClaims};
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::s3::S3Client;
use crate::AppState;
use axum::extract::{Path, State};
use axum::Json;
use chrono::{Duration, Utc};
use shared_protocol::rest::{
    AssetVersionDto, BudgetStatus, CompleteUploadRequest, InitiateUploadRequest,
    InitiateUploadResponse, PresignedPartUrl, ProcessingStatus, ValidationStatus,
};
use sqlx::PgPool;
use uuid::Uuid;

/// Minimum S3 multipart chunk size = 5 MiB.
pub const MIN_PART_SIZE_BYTES: u32 = 5 * 1024 * 1024;
/// Upload session TTL = 1 hour.
pub const UPLOAD_SESSION_TTL_SECS: i64 = 3600;

/// Initiates a tenant-isolated multipart upload in MinIO S3 (`POST /api/v1/branches/{bid}/uploads/initiate`).
pub async fn initiate_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &InitiateUploadRequest,
) -> Result<InitiateUploadResponse, AppError> {
    if req.expected_size_bytes == 0 || req.expected_sha256.len() != 64 {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_UPLOAD_REQUEST",
            message: "expected_size_bytes must be > 0 and expected_sha256 must be 64 hex chars".into(),
        });
    }
    let part_size = req.part_size_bytes.max(MIN_PART_SIZE_BYTES);
    let total_parts = req.expected_size_bytes.div_ceil(part_size as u64).max(1) as u32;

    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Check organization storage quota
    let (quota, used): (i64, i64) = sqlx::query_as(
        "SELECT storage_quota_bytes, storage_used_bytes FROM organizations WHERE id = $1",
    )
    .bind(claims.org_id)
    .fetch_one(&mut *tx)
    .await?;

    if used.saturating_add(req.expected_size_bytes as i64) > quota {
        return Err(AppError::Unprocessable {
            code: "ERR_STORAGE_QUOTA_EXCEEDED",
            message: format!(
                "organization storage quota exceeded ({used} + {} > {quota})",
                req.expected_size_bytes
            ),
        });
    }

    // Check target branch exists and is not release-locked
    let branch_row: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT scene_id, is_release_locked FROM scene_branches WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((scene_id, is_locked)) = branch_row else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };
    if is_locked {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: format!("branch {branch_id} is release-locked"),
        });
    }

    let session_id = Uuid::new_v4();
    let safe_name: String = req
        .original_filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let raw_storage_key = format!(
        "{}/{}/{}/{}/{}",
        claims.org_id, scene_id, branch_id, session_id, safe_name
    );

    let s3_upload_id = s3
        .create_multipart_upload(&s3.buckets.raw, &raw_storage_key)
        .await?;

    let expires_at = Utc::now() + Duration::seconds(UPLOAD_SESSION_TTL_SECS);
    sqlx::query(
        "INSERT INTO asset_upload_sessions (
            id, org_id, scene_id, branch_id, uploaded_by,
            s3_multipart_upload_id, raw_storage_key, original_filename,
            expected_size_bytes, expected_sha256, part_size_bytes, total_parts,
            status, expires_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'INITIATED', $13)",
    )
    .bind(session_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(claims.sub)
    .bind(&s3_upload_id)
    .bind(&raw_storage_key)
    .bind(&req.original_filename)
    .bind(req.expected_size_bytes as i64)
    .bind(req.expected_sha256.to_ascii_lowercase())
    .bind(part_size as i32)
    .bind(total_parts as i32)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    let parts = (1..=total_parts)
        .map(|part_number| PresignedPartUrl {
            part_number,
            put_url: s3.presign_upload_part(
                &s3.buckets.raw,
                &raw_storage_key,
                &s3_upload_id,
                part_number,
                UPLOAD_SESSION_TTL_SECS as u64,
            ),
        })
        .collect();

    Ok(InitiateUploadResponse {
        session_id,
        s3_multipart_upload_id: s3_upload_id,
        raw_storage_key,
        part_size_bytes: part_size,
        parts,
        expires_at,
    })
}

/// Finalizes multipart upload in MinIO S3, performs streaming full-object `SHA-256`
/// & size verification directly from MinIO (never trusting S3 ETag or browser WASM),
/// deletes the S3 object on mismatch, or atomically commits `asset_versions` + 5
/// `asset_processing_jobs` + `outbox_events` + `audit_logs` (`AC-09`).
#[tracing::instrument(skip(pool, s3, claims, req), fields(org_id = %claims.org_id, session_id = %session_id))]
pub async fn complete_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    session_id: Uuid,
    req: &CompleteUploadRequest,
) -> Result<AssetVersionDto, AppError> {
    // 1. Read upload session metadata outside final DB commit tx
    let (scene_id, branch_id, s3_upload_id, raw_storage_key, expected_size, expected_sha256) = {
        let mut rtx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
        let row: Option<(Uuid, Uuid, String, String, i64, String, String)> = sqlx::query_as(
            "SELECT scene_id, branch_id, s3_multipart_upload_id, raw_storage_key,
                    expected_size_bytes, expected_sha256, status::text
             FROM asset_upload_sessions
             WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(session_id)
        .fetch_optional(&mut *rtx)
        .await?;

        let Some((scene_id, branch_id, upload_id, key, exp_size, exp_sha, status)) = row else {
            return Err(AppError::NotFound(format!(
                "upload session {session_id} not found"
            )));
        };

        if status != "INITIATED" && status != "UPLOADING" {
            return Err(AppError::Conflict {
                code: "ERR_UPLOAD_SESSION_NOT_OPEN",
                message: format!("upload session {session_id} has status {status}"),
            });
        }
        rtx.commit().await?;
        (scene_id, branch_id, upload_id, key, exp_size as u64, exp_sha.trim().to_ascii_lowercase())
    };

    // 2. Finalize multipart upload in MinIO S3
    let part_pairs: Vec<(u32, String)> = req
        .parts
        .iter()
        .map(|p| (p.part_number, p.etag.clone()))
        .collect();
    s3.complete_multipart_upload(&s3.buckets.raw, &raw_storage_key, &s3_upload_id, &part_pairs)
        .await?;

    // 3. Streaming GET full-object SHA-256 + byte-size verification (O(1) RAM)
    let (actual_size_bytes, actual_sha256) = s3
        .stream_object_sha256_and_size(&s3.buckets.raw, &raw_storage_key)
        .await?;

    // 4. Integrity Check: on mismatch, DELETE the corrupted S3 object immediately & fail
    if actual_size_bytes != expected_size || actual_sha256 != expected_sha256 {
        tracing::warn!(
            org_id = %claims.org_id,
            session_id = %session_id,
            expected_size,
            actual_size_bytes,
            expected_sha256 = %expected_sha256,
            actual_sha256 = %actual_sha256,
            "streaming S3 verification failed; deleting corrupted object"
        );
        let _ = s3.delete_object(&s3.buckets.raw, &raw_storage_key).await;

        let mut ftx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
        sqlx::query(
            "UPDATE asset_upload_sessions
             SET status = 'FAILED', updated_at = NOW()
             WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(session_id)
        .execute(&mut *ftx)
        .await?;
        ftx.commit().await?;

        return Err(AppError::Unprocessable {
            code: "ERR_UPLOAD_CHECKSUM_MISMATCH",
            message: format!(
                "streaming S3 verification failed: expected ({expected_size}B, {expected_sha256}) got ({actual_size_bytes}B, {actual_sha256}); object deleted"
            ),
        });
    }

    // 5. Atomic DB commit: mark session COMPLETED + insert immutable asset_versions + 5 jobs + outbox + audit
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    // Lock branch row to serialize version_number allocation and enforce !is_release_locked
    let (is_locked,): (bool,) = sqlx::query_as(
        "SELECT is_release_locked FROM scene_branches WHERE org_id = $1 AND scene_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    if is_locked {
        let _ = s3.delete_object(&s3.buckets.raw, &raw_storage_key).await;
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "target branch was release-locked before upload finalized".into(),
        });
    }

    let (next_ver,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(version_number), 0) + 1
         FROM asset_versions
         WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    let asset_version_id = Uuid::new_v4();
    let (created_at,): (chrono::DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO asset_versions (
            id, org_id, scene_id, branch_id, upload_session_id,
            version_number, raw_storage_key, actual_size_bytes, sha256_hash,
            validation_status, budget_status, processing_status, created_by
        ) VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8, $9,
            'PENDING', 'PENDING', 'PENDING', $10
        )
        RETURNING created_at",
    )
    .bind(asset_version_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(session_id)
    .bind(next_ver)
    .bind(&raw_storage_key)
    .bind(actual_size_bytes as i64)
    .bind(&actual_sha256)
    .bind(claims.sub)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE asset_upload_sessions
         SET status = 'COMPLETED', completed_at = NOW(), updated_at = NOW()
         WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(session_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE organizations
         SET storage_used_bytes = storage_used_bytes + $1, updated_at = NOW()
         WHERE id = $2",
    )
    .bind(actual_size_bytes as i64)
    .bind(claims.org_id)
    .execute(&mut *tx)
    .await?;

    // Enqueue all 5 asynchronous processing pipeline jobs atomically
    let jobs: [(&str, i16); 5] = [
        ("SERVER_VALIDATE", 200),
        ("GEOMETRY_COMPRESS", 150),
        ("KTX2_TRANSCODE", 140),
        ("LOD_GENERATE", 130),
        ("THUMBNAIL_RENDER", 100),
    ];
    for (job_type, priority) in jobs {
        sqlx::query(
            "INSERT INTO asset_processing_jobs (
                org_id, scene_id, branch_id, asset_version_id,
                job_type, status, priority
            ) VALUES ($1, $2, $3, $4, $5::job_type_enum, 'QUEUED', $6)",
        )
        .bind(claims.org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(asset_version_id)
        .bind(job_type)
        .bind(priority)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, 'asset_version', $2, 'AssetUploadVerified', $3)",
    )
    .bind(claims.org_id)
    .bind(asset_version_id)
    .bind(serde_json::json!({
        "asset_version_id": asset_version_id,
        "branch_id": branch_id,
        "raw_storage_key": raw_storage_key,
        "actual_size_bytes": actual_size_bytes,
        "sha256_hash": actual_sha256
    }))
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, actor_session_id,
            action, resource_type, resource_id, branch_id, after_state
        ) VALUES ($1, 'USER', $2, $3, 'ASSET_UPLOAD_VERIFIED', 'asset_version', $4, $5, $6)",
    )
    .bind(claims.org_id)
    .bind(claims.sub)
    .bind(claims.session_id)
    .bind(asset_version_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "version_number": next_ver,
        "raw_storage_key": raw_storage_key,
        "actual_size_bytes": actual_size_bytes,
        "sha256_hash": actual_sha256
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(AssetVersionDto {
        id: asset_version_id,
        org_id: claims.org_id,
        scene_id,
        branch_id,
        version_number: next_ver as u32,
        raw_storage_key,
        actual_size_bytes,
        sha256_hash: actual_sha256,
        triangle_count: 0,
        vertex_count: 0,
        draw_calls: 0,
        max_texture_dimension: 0,
        estimated_vram_mb: 0.0,
        has_skinning: false,
        has_morph_targets: false,
        validation_status: ValidationStatus::Pending,
        budget_status: BudgetStatus::Pending,
        processing_status: ProcessingStatus::Pending,
        budget_override_pct: None,
        budget_override_reason: None,
        created_at,
    })
}

/// 15-minute background cleaner: scans `idx_partial_upload_sessions_expiring`,
/// marks expired sessions `EXPIRED`, and aborts orphaned multipart uploads in MinIO.
pub async fn clean_expired_upload_sessions_once(
    pool: &PgPool,
    s3: &S3Client,
) -> Result<usize, AppError> {
    let rows: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT session_id, org_id, s3_multipart_upload_id, raw_storage_key
         FROM fn_claim_expired_upload_sessions(50)",
    )
    .fetch_all(pool)
    .await?;

    let count = rows.len();
    for (session_id, org_id, upload_id, key) in rows {
        if let Err(err) = s3.abort_multipart_upload(&s3.buckets.raw, &key, &upload_id).await {
            tracing::warn!(
                org_id = %org_id,
                session_id = %session_id,
                key = %key,
                error = %err,
                "failed to abort expired multipart upload in MinIO"
            );
        }
    }
    Ok(count)
}

// =============================================================================
// Axum Route Handlers
// =============================================================================

pub async fn initiate_upload_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<InitiateUploadRequest>,
) -> Result<Json<InitiateUploadResponse>, AppError> {
    let resp = initiate_multipart_upload(&state.db, &state.s3, &claims, branch_id, &req).await?;
    Ok(Json(resp))
}

pub async fn complete_upload_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(session_id): Path<Uuid>,
    Json(req): Json<CompleteUploadRequest>,
) -> Result<Json<AssetVersionDto>, AppError> {
    let dto = complete_multipart_upload(&state.db, &state.s3, &claims, session_id, &req).await?;
    Ok(Json(dto))
}
