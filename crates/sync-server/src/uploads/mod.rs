//! Multipart S3 Asset Upload Initiation with Atomic Quota Reservation,
//! Atomic Completion Claims, Expiry Enforcement, Streaming Full-Object SHA-256
//! Finalization (`AC-09`), and Idempotent Expired Upload Session Cleaner.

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

async fn compensate_release_org_reservation(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
    bytes: i64,
) {
    if bytes <= 0 {
        return;
    }
    if let Ok(mut tx) = begin_tenant_tx(pool, org_id, user_id).await {
        let _ = sqlx::query(
            "UPDATE organizations
             SET reserved_storage_bytes = GREATEST(0, reserved_storage_bytes - $1),
                 updated_at = NOW()
             WHERE id = $2",
        )
        .bind(bytes)
        .bind(org_id)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
    }
}

/// Idempotently marks an upload session with `new_status` and releases its
/// `reserved_bytes` from `organizations.reserved_storage_bytes` at most once.
async fn release_session_reservation_and_set_status(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
    session_id: Uuid,
    new_status: &str,
) -> Result<(), AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, user_id).await?;
    let released: Option<(i64,)> = sqlx::query_as(
        "WITH target AS (
            SELECT id, reserved_bytes, (reservation_released_at IS NULL) AS should_release
            FROM asset_upload_sessions
            WHERE org_id = $1 AND id = $2
            FOR UPDATE
        )
        UPDATE asset_upload_sessions s
        SET status                  = $3::upload_status_enum,
            reservation_released_at = COALESCE(s.reservation_released_at, NOW()),
            updated_at              = NOW()
        FROM target t
        WHERE s.id = t.id
        RETURNING CASE WHEN t.should_release THEN t.reserved_bytes ELSE 0::BIGINT END",
    )
    .bind(org_id)
    .bind(session_id)
    .bind(new_status)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some((bytes_to_release,)) = released {
        if bytes_to_release > 0 {
            sqlx::query(
                "UPDATE organizations
                 SET reserved_storage_bytes = GREATEST(0, reserved_storage_bytes - $1),
                     updated_at = NOW()
                 WHERE id = $2",
            )
            .bind(bytes_to_release)
            .bind(org_id)
            .execute(&mut *tx)
            .await?;
        }
    }

    tx.commit().await?;
    Ok(())
}

/// Initiates a tenant-isolated multipart upload in MinIO S3 (`POST /api/v1/branches/{bid}/uploads/initiate`).
///
/// Atomically reserves `expected_size_bytes` in `organizations.reserved_storage_bytes` inside SQL
/// (`storage_used_bytes + reserved_storage_bytes + size <= storage_quota_bytes`) so concurrent
/// uploads cannot bypass the organization's quota (`413 ERR_STORAGE_QUOTA_EXCEEDED`).
pub async fn initiate_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &InitiateUploadRequest,
) -> Result<InitiateUploadResponse, AppError> {
    if req.expected_size_bytes == 0
        || req.expected_size_bytes > i64::MAX as u64
        || req.expected_sha256.len() != 64
    {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_UPLOAD_REQUEST",
            message: "expected_size_bytes must be positive i64 and expected_sha256 must be 64 hex chars".into(),
        });
    }
    let expected_size_i64 = req.expected_size_bytes as i64;
    let part_size = req.part_size_bytes.max(MIN_PART_SIZE_BYTES);
    let total_parts = req.expected_size_bytes.div_ceil(part_size as u64).max(1) as u32;

    // 1. Validate branch & atomically reserve storage quota in PostgreSQL BEFORE S3 init
    let scene_id = {
        let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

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

        let reserved_org: Option<(Uuid,)> = sqlx::query_as(
            "UPDATE organizations
             SET reserved_storage_bytes = reserved_storage_bytes + $1,
                 updated_at = NOW()
             WHERE id = $2
               AND storage_used_bytes + reserved_storage_bytes + $1 <= storage_quota_bytes
             RETURNING id",
        )
        .bind(expected_size_i64)
        .bind(claims.org_id)
        .fetch_optional(&mut *tx)
        .await?;

        if reserved_org.is_none() {
            return Err(AppError::PayloadTooLarge {
                code: "ERR_STORAGE_QUOTA_EXCEEDED",
                message: format!(
                    "organization storage quota exceeded when reserving {} bytes",
                    req.expected_size_bytes
                ),
            });
        }

        tx.commit().await?;
        scene_id
    };

    let session_id = Uuid::new_v4();
    let safe_name: String = req
        .original_filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let raw_storage_key = format!(
        "{}/{}/{}/{}/{}",
        claims.org_id, scene_id, branch_id, session_id, safe_name
    );

    // 2. Initiate S3 multipart upload; compensate reservation if S3 fails
    let s3_upload_id = match s3
        .create_multipart_upload(&s3.buckets.raw, &raw_storage_key)
        .await
    {
        Ok(uid) => uid,
        Err(err) => {
            compensate_release_org_reservation(pool, claims.org_id, claims.sub, expected_size_i64)
                .await;
            return Err(err);
        }
    };

    // 3. Persist upload session bound to the reserved quota; compensate S3 & reservation on DB error
    let expires_at = Utc::now() + Duration::seconds(UPLOAD_SESSION_TTL_SECS);
    let insert_res = async {
        let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
        sqlx::query(
            "INSERT INTO asset_upload_sessions (
                id, org_id, scene_id, branch_id, uploaded_by,
                s3_multipart_upload_id, raw_storage_key, original_filename,
                expected_size_bytes, expected_sha256, part_size_bytes, total_parts,
                reserved_bytes, status, expires_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'INITIATED', $14)",
        )
        .bind(session_id)
        .bind(claims.org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(claims.sub)
        .bind(&s3_upload_id)
        .bind(&raw_storage_key)
        .bind(&req.original_filename)
        .bind(expected_size_i64)
        .bind(req.expected_sha256.to_ascii_lowercase())
        .bind(part_size as i32)
        .bind(total_parts as i32)
        .bind(expected_size_i64)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<(), AppError>(())
    }
    .await;

    if let Err(err) = insert_res {
        let _ = s3
            .abort_multipart_upload(&s3.buckets.raw, &raw_storage_key, &s3_upload_id)
            .await;
        compensate_release_org_reservation(pool, claims.org_id, claims.sub, expected_size_i64)
            .await;
        return Err(err);
    }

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

/// Finalizes multipart upload in MinIO S3:
/// 1. Atomically claims the session (`status = 'COMPLETING'`) where `status IN ('INITIATED', 'UPLOADING') AND expires_at > NOW()`,
///    rejecting expired sessions (`410 ERR_UPLOAD_SESSION_EXPIRED`) and duplicate/non-open claims (`409 ERR_UPLOAD_SESSION_NOT_OPEN`).
/// 2. Completes multipart in S3 and performs streaming full-object `SHA-256` & byte-size verification.
/// 3. On failure/mismatch, deletes S3 object & idempotently releases `reserved_storage_bytes`.
/// 4. On success, atomically moves bytes from `reserved_storage_bytes` to `storage_used_bytes` and writes
///    `asset_versions`, 5 processing jobs, `outbox_events`, and `audit_logs` (`AC-09`).
#[tracing::instrument(skip(pool, s3, claims, req), fields(org_id = %claims.org_id, session_id = %session_id))]
pub async fn complete_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    session_id: Uuid,
    req: &CompleteUploadRequest,
) -> Result<AssetVersionDto, AppError> {
    // 1. Atomically claim completion BEFORE calling S3
    let (scene_id, branch_id, s3_upload_id, raw_storage_key, expected_size, expected_sha256) = {
        let mut rtx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
        let claimed: Option<(Uuid, Uuid, String, String, i64, String)> = sqlx::query_as(
            "UPDATE asset_upload_sessions
             SET status = 'COMPLETING', updated_at = NOW()
             WHERE org_id = $1
               AND id = $2
               AND status IN ('INITIATED', 'UPLOADING')
               AND expires_at > NOW()
             RETURNING scene_id, branch_id, s3_multipart_upload_id, raw_storage_key,
                       expected_size_bytes, expected_sha256",
        )
        .bind(claims.org_id)
        .bind(session_id)
        .fetch_optional(&mut *rtx)
        .await?;

        if let Some((scene_id, branch_id, upload_id, key, exp_size, exp_sha)) = claimed {
            rtx.commit().await?;
            (
                scene_id,
                branch_id,
                upload_id,
                key,
                exp_size as u64,
                exp_sha.trim().to_ascii_lowercase(),
            )
        } else {
            let current: Option<(String, bool, String, String)> = sqlx::query_as(
                "SELECT status::text, (expires_at <= NOW()), s3_multipart_upload_id, raw_storage_key
                 FROM asset_upload_sessions
                 WHERE org_id = $1 AND id = $2",
            )
            .bind(claims.org_id)
            .bind(session_id)
            .fetch_optional(&mut *rtx)
            .await?;
            rtx.commit().await?;

            let Some((status, is_expired, upload_id, key)) = current else {
                return Err(AppError::NotFound(format!(
                    "upload session {session_id} not found"
                )));
            };

            if status == "EXPIRED"
                || ((status == "INITIATED" || status == "UPLOADING") && is_expired)
            {
                let _ = s3.abort_multipart_upload(&s3.buckets.raw, &key, &upload_id).await;
                release_session_reservation_and_set_status(
                    pool,
                    claims.org_id,
                    claims.sub,
                    session_id,
                    "EXPIRED",
                )
                .await?;
                return Err(AppError::Gone {
                    code: "ERR_UPLOAD_SESSION_EXPIRED",
                    message: format!("upload session {session_id} has expired"),
                });
            }

            return Err(AppError::Conflict {
                code: "ERR_UPLOAD_SESSION_NOT_OPEN",
                message: format!("upload session {session_id} has status {status}"),
            });
        }
    };

    // 2. Finalize multipart upload in MinIO S3
    let part_pairs: Vec<(u32, String)> = req
        .parts
        .iter()
        .map(|p| (p.part_number, p.etag.clone()))
        .collect();
    if let Err(err) = s3
        .complete_multipart_upload(&s3.buckets.raw, &raw_storage_key, &s3_upload_id, &part_pairs)
        .await
    {
        let _ = s3
            .abort_multipart_upload(&s3.buckets.raw, &raw_storage_key, &s3_upload_id)
            .await;
        let _ = release_session_reservation_and_set_status(
            pool,
            claims.org_id,
            claims.sub,
            session_id,
            "FAILED",
        )
        .await;
        return Err(err);
    }

    // 3. Streaming GET full-object SHA-256 + byte-size verification (O(1) RAM)
    let (actual_size_bytes, actual_sha256) = match s3
        .stream_object_sha256_and_size(&s3.buckets.raw, &raw_storage_key)
        .await
    {
        Ok(res) => res,
        Err(err) => {
            let _ = s3.delete_object(&s3.buckets.raw, &raw_storage_key).await;
            let _ = release_session_reservation_and_set_status(
                pool,
                claims.org_id,
                claims.sub,
                session_id,
                "FAILED",
            )
            .await;
            return Err(err);
        }
    };

    // 4. Integrity Check: on mismatch, DELETE the corrupted S3 object, release reservation & fail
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
        release_session_reservation_and_set_status(
            pool,
            claims.org_id,
            claims.sub,
            session_id,
            "FAILED",
        )
        .await?;

        return Err(AppError::Unprocessable {
            code: "ERR_UPLOAD_CHECKSUM_MISMATCH",
            message: format!(
                "streaming S3 verification failed: expected ({expected_size}B, {expected_sha256}) got ({actual_size_bytes}B, {actual_sha256}); object deleted"
            ),
        });
    }

    // 5. Atomic DB commit: verify branch unlocked, transition reservation -> used, insert asset_versions + 5 jobs + outbox + audit
    let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

    let (is_locked,): (bool,) = sqlx::query_as(
        "SELECT is_release_locked FROM scene_branches WHERE org_id = $1 AND scene_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;

    if is_locked {
        drop(tx);
        let _ = s3.delete_object(&s3.buckets.raw, &raw_storage_key).await;
        let _ = release_session_reservation_and_set_status(
            pool,
            claims.org_id,
            claims.sub,
            session_id,
            "FAILED",
        )
        .await;
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "target branch was release-locked before upload finalized".into(),
        });
    }

    // Transition session COMPLETING -> COMPLETED and consume its reservation exactly once
    let claimed_reserved: Option<(i64,)> = sqlx::query_as(
        "WITH target AS (
            SELECT id, reserved_bytes, (reservation_released_at IS NULL) AS should_release
            FROM asset_upload_sessions
            WHERE org_id = $1 AND id = $2 AND status = 'COMPLETING'
            FOR UPDATE
        )
        UPDATE asset_upload_sessions s
        SET status                  = 'COMPLETED',
            completed_at            = NOW(),
            reservation_released_at = COALESCE(s.reservation_released_at, NOW()),
            updated_at              = NOW()
        FROM target t
        WHERE s.id = t.id
        RETURNING CASE WHEN t.should_release THEN t.reserved_bytes ELSE 0::BIGINT END",
    )
    .bind(claims.org_id)
    .bind(session_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((reserved_to_release,)) = claimed_reserved else {
        return Err(AppError::Conflict {
            code: "ERR_UPLOAD_SESSION_NOT_OPEN",
            message: format!("upload session {session_id} is no longer completing"),
        });
    };

    // Account safely for actual_size_bytes vs reserved_bytes inside quota constraint
    let org_updated: Option<(Uuid,)> = sqlx::query_as(
        "UPDATE organizations
         SET reserved_storage_bytes = GREATEST(0, reserved_storage_bytes - $1),
             storage_used_bytes     = storage_used_bytes + $2,
             updated_at             = NOW()
         WHERE id = $3
           AND storage_used_bytes + $2 + GREATEST(0, reserved_storage_bytes - $1) <= storage_quota_bytes
         RETURNING id",
    )
    .bind(reserved_to_release)
    .bind(actual_size_bytes as i64)
    .bind(claims.org_id)
    .fetch_optional(&mut *tx)
    .await?;

    if org_updated.is_none() {
        drop(tx);
        let _ = s3.delete_object(&s3.buckets.raw, &raw_storage_key).await;
        let _ = release_session_reservation_and_set_status(
            pool,
            claims.org_id,
            claims.sub,
            session_id,
            "FAILED",
        )
        .await;
        return Err(AppError::PayloadTooLarge {
            code: "ERR_STORAGE_QUOTA_EXCEEDED",
            message: "organization storage quota exceeded upon completion".into(),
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
/// marks expired sessions `EXPIRED`, idempotently releases `reserved_storage_bytes`,
/// and aborts orphaned multipart uploads in MinIO.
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
