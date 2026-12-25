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
    AssetVersionDto, BudgetStatus, CompleteUploadRequest, CompletedPartEtag, InitiateUploadRequest,
    InitiateUploadResponse, PresignedPartUrl, ProcessingStatus, ValidationStatus, WorkspaceRole,
};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// Minimum S3 multipart chunk size = 5 MiB.
pub const MIN_PART_SIZE_BYTES: u32 = 5 * 1024 * 1024;
/// Upload session TTL = 1 hour.
pub const UPLOAD_SESSION_TTL_SECS: i64 = 3600;
/// S3 hard limit on the number of parts per multipart upload.
pub const MAX_UPLOAD_PARTS: u64 = 10_000;
/// Maximum accepted original filename length (characters).
pub const MAX_FILENAME_CHARS: usize = 128;
/// Placeholder stored in the same tx as quota reservation before S3 init.
pub const PENDING_MULTIPART_UPLOAD_ID: &str = "PENDING_INIT";

fn invalid_upload_request(message: impl Into<String>) -> AppError {
    AppError::BadRequest {
        code: "ERR_INVALID_UPLOAD_REQUEST",
        message: message.into(),
    }
}

/// Validates that `expected_sha256` is exactly 64 ASCII hex characters (`SA5-17`).
pub fn validate_expected_sha256(expected_sha256: &str) -> Result<(), AppError> {
    if expected_sha256.len() != 64
        || !expected_sha256.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(invalid_upload_request(
            "expected_sha256 must be exactly 64 hexadecimal characters",
        ));
    }
    Ok(())
}

/// Sanitizes and validates an upload filename (`SA5-17`).
///
/// Rejects empty/whitespace-only inputs, embedded path separators/NUL bytes,
/// all-dot traversal names (`.`, `..`, ...), and overlong names.
pub fn sanitize_upload_filename(raw: &str) -> Result<String, AppError> {
    if raw.trim().is_empty() {
        return Err(invalid_upload_request(
            "original_filename must not be empty",
        ));
    }
    if raw.chars().any(|c| matches!(c, '/' | '\\' | '\0')) {
        return Err(invalid_upload_request(
            "original_filename must not contain path separators or NUL bytes",
        ));
    }
    if raw.chars().count() > MAX_FILENAME_CHARS {
        return Err(invalid_upload_request(format!(
            "original_filename exceeds maximum length of {MAX_FILENAME_CHARS} characters"
        )));
    }
    let safe_name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe_name.is_empty() || safe_name.chars().all(|c| c == '.') {
        return Err(invalid_upload_request(
            "original_filename sanitizes to an invalid path segment",
        ));
    }
    Ok(safe_name)
}

/// Validates and canonicalizes a client-reported multipart part ETag:
/// optional surrounding quotes, exactly 32 ASCII hex digits (MD5), lowercase.
/// Rejects arbitrary strings that could corrupt the S3 `CompleteMultipartUpload` XML.
pub fn normalize_part_etag(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    if unquoted.len() != 32 || !unquoted.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid_upload_request(
            "part etag must be exactly 32 ASCII hexadecimal characters",
        ));
    }
    Ok(unquoted.to_ascii_lowercase())
}

/// Validates part size bounds and computes the multipart part count with checked
/// arithmetic, enforcing S3's hard limit of `1..=10_000` parts (`SA5-17`).
pub fn compute_total_parts(expected_size_bytes: u64, part_size_bytes: u32) -> Result<u32, AppError> {
    if part_size_bytes == 0 || part_size_bytes > i32::MAX as u32 {
        return Err(invalid_upload_request(format!(
            "part_size_bytes must be between 1 and {}",
            i32::MAX
        )));
    }
    if expected_size_bytes == 0 || expected_size_bytes > i64::MAX as u64 {
        return Err(invalid_upload_request(
            "expected_size_bytes must be a positive i64-sized byte count",
        ));
    }
    let part_size = u64::from(part_size_bytes);
    let total_parts = expected_size_bytes
        .checked_sub(1)
        .and_then(|n| n.checked_div(part_size))
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| invalid_upload_request("total_parts arithmetic overflow"))?;
    if total_parts == 0 || total_parts > MAX_UPLOAD_PARTS {
        return Err(invalid_upload_request(format!(
            "upload requires {total_parts} parts which exceeds S3 limit of {MAX_UPLOAD_PARTS}"
        )));
    }
    Ok(total_parts as u32)
}

/// Validates client-reported completed parts against the session's `total_parts`:
/// non-empty, exact count, every part number in `1..=total_parts`, and all unique.
pub fn validate_completed_parts(
    parts: &[CompletedPartEtag],
    total_parts: u32,
) -> Result<(), AppError> {
    if total_parts == 0 || u64::from(total_parts) > MAX_UPLOAD_PARTS {
        return Err(invalid_upload_request(format!(
            "upload session has invalid total_parts: {total_parts}"
        )));
    }
    if parts.is_empty() {
        return Err(invalid_upload_request(
            "parts must not be empty when completing an upload",
        ));
    }
    if parts.len() != total_parts as usize {
        return Err(invalid_upload_request(format!(
            "expected exactly {total_parts} completed parts, got {}",
            parts.len()
        )));
    }
    let mut seen = HashSet::with_capacity(parts.len());
    for part in parts {
        if part.part_number == 0 || part.part_number > total_parts {
            return Err(invalid_upload_request(format!(
                "part_number {} is outside valid range 1..={total_parts}",
                part.part_number
            )));
        }
        normalize_part_etag(&part.etag)?;
        if !seen.insert(part.part_number) {
            return Err(invalid_upload_request(format!(
                "duplicate part_number {} in completed parts",
                part.part_number
            )));
        }
    }
    Ok(())
}

/// Idempotently marks an upload session with `new_status` and releases its
/// `reserved_bytes` via `fn_release_org_storage_quota` at most once.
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
            sqlx::query("SELECT fn_release_org_storage_quota($1, $2)")
                .bind(org_id)
                .bind(bytes_to_release)
                .execute(&mut *tx)
                .await?;
        }
    }

    tx.commit().await?;
    Ok(())
}

/// Best-effort idempotent cleanup after a failed completion while session is `COMPLETING`:
/// aborts any in-flight multipart upload, deletes any finalized S3 object, marks the
/// session `FAILED`, and releases its reserved quota (`AUDIT-P1-19`, `AUDIT-P1-20`).
async fn cleanup_failed_completion(
    pool: &PgPool,
    s3: &S3Client,
    org_id: Uuid,
    user_id: Uuid,
    session_id: Uuid,
    raw_storage_key: &str,
    upload_id: &str,
) {
    if let Err(err) = s3
        .abort_multipart_upload(&s3.buckets.raw, raw_storage_key, upload_id)
        .await
    {
        tracing::warn!(
            org_id = %org_id,
            session_id = %session_id,
            key = %raw_storage_key,
            error = %err,
            "failed to abort multipart upload during failed completion cleanup"
        );
    }
    if let Err(err) = s3
        .delete_object(&s3.buckets.raw, raw_storage_key)
        .await
    {
        tracing::warn!(
            org_id = %org_id,
            session_id = %session_id,
            key = %raw_storage_key,
            error = %err,
            "failed to delete S3 object during failed completion cleanup"
        );
    }
    if let Err(err) = release_session_reservation_and_set_status(
        pool,
        org_id,
        user_id,
        session_id,
        "FAILED",
    )
    .await
    {
        tracing::error!(
            org_id = %org_id,
            session_id = %session_id,
            error = %err,
            "failed to release upload reservation after failed completion"
        );
    }
}

/// Initiates a tenant-isolated multipart upload in MinIO S3 (`POST /api/v1/branches/{bid}/uploads/initiate`).
///
/// Atomically reserves `expected_size_bytes` via `fn_reserve_org_storage_quota` and inserts the
/// `INITIATED` session row (with a `PENDING_INIT` S3 upload-id placeholder) in the SAME tenant
/// transaction so crashes cannot leak `reserved_storage_bytes` (`AUDIT-P2-01`).
pub async fn initiate_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    branch_id: Uuid,
    req: &InitiateUploadRequest,
) -> Result<InitiateUploadResponse, AppError> {
    // 0. Strict input validation (`SA5-17`)
    if req.part_size_bytes == 0 || req.part_size_bytes > i32::MAX as u32 {
        return Err(invalid_upload_request(format!(
            "part_size_bytes must be between 1 and {}",
            i32::MAX
        )));
    }
    validate_expected_sha256(&req.expected_sha256)?;
    let safe_name = sanitize_upload_filename(&req.original_filename)?;
    let expected_size_i64 = i64::try_from(req.expected_size_bytes).map_err(|_| {
        invalid_upload_request("expected_size_bytes must be a positive i64-sized byte count")
    })?;
    if expected_size_i64 <= 0 {
        return Err(invalid_upload_request(
            "expected_size_bytes must be a positive i64-sized byte count",
        ));
    }
    let part_size = req.part_size_bytes.max(MIN_PART_SIZE_BYTES);
    let total_parts = compute_total_parts(req.expected_size_bytes, part_size)?;

    let session_id = Uuid::new_v4();
    let expires_at = Utc::now() + Duration::seconds(UPLOAD_SESSION_TTL_SECS);

    // 1. Enforce RBAC, validate branch, atomically reserve quota + insert session in ONE tx
    let raw_storage_key = {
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

        crate::auth::rbac::require_branch_workspace_role(
            &mut tx,
            claims,
            branch_id,
            &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        )
        .await?;

        if is_locked {
            return Err(AppError::Conflict {
                code: "ERR_BRANCH_RELEASE_LOCKED",
                message: format!("branch {branch_id} is release-locked"),
            });
        }

        let (reserved,): (bool,) = sqlx::query_as(
            "SELECT fn_reserve_org_storage_quota($1, $2)",
        )
        .bind(claims.org_id)
        .bind(expected_size_i64)
        .fetch_one(&mut *tx)
        .await?;

        if !reserved {
            return Err(AppError::PayloadTooLarge {
                code: "ERR_STORAGE_QUOTA_EXCEEDED",
                message: format!(
                    "organization storage quota exceeded when reserving {} bytes",
                    req.expected_size_bytes
                ),
            });
        }

        let raw_storage_key = format!(
            "{}/{}/{}/{}/{}",
            claims.org_id, scene_id, branch_id, session_id, safe_name
        );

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
        .bind(PENDING_MULTIPART_UPLOAD_ID)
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
        raw_storage_key
    };

    // 2. Initiate S3 multipart upload; on failure mark session FAILED + release reservation
    let s3_upload_id = match s3
        .create_multipart_upload(&s3.buckets.raw, &raw_storage_key)
        .await
    {
        Ok(uid) => uid,
        Err(err) => {
            if let Err(rel_err) = release_session_reservation_and_set_status(
                pool,
                claims.org_id,
                claims.sub,
                session_id,
                "FAILED",
            )
            .await
            {
                tracing::error!(
                    org_id = %claims.org_id,
                    session_id = %session_id,
                    error = %rel_err,
                    "failed to release upload reservation after S3 create_multipart_upload failure"
                );
            }
            return Err(err);
        }
    };

    // 3. Persist real S3 UploadId; on failure abort S3 + mark FAILED + release reservation
    let update_res = async {
        let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;
        let result = sqlx::query(
            "UPDATE asset_upload_sessions
             SET s3_multipart_upload_id = $1,
                 updated_at = NOW()
             WHERE org_id = $2
               AND id = $3
               AND status = 'INITIATED'
               AND s3_multipart_upload_id = $4",
        )
        .bind(&s3_upload_id)
        .bind(claims.org_id)
        .bind(session_id)
        .bind(PENDING_MULTIPART_UPLOAD_ID)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(AppError::Conflict {
                code: "ERR_UPLOAD_SESSION_NOT_OPEN",
                message: "upload session changed while initiating multipart upload".into(),
            });
        }
        tx.commit().await?;
        Ok::<(), AppError>(())
    }
    .await;

    if let Err(err) = update_res {
        if let Err(abort_err) = s3
            .abort_multipart_upload(&s3.buckets.raw, &raw_storage_key, &s3_upload_id)
            .await
        {
            tracing::warn!(
                org_id = %claims.org_id,
                session_id = %session_id,
                key = %raw_storage_key,
                error = %abort_err,
                "failed to abort multipart upload after session update failure"
            );
        }
        if let Err(rel_err) = release_session_reservation_and_set_status(
            pool,
            claims.org_id,
            claims.sub,
            session_id,
            "FAILED",
        )
        .await
        {
            tracing::error!(
                org_id = %claims.org_id,
                session_id = %session_id,
                error = %rel_err,
                "failed to release upload reservation after session update failure"
            );
        }
        return Err(err);
    }

    let mut parts = Vec::new();
    for part_number in 1..=total_parts {
        parts.push(PresignedPartUrl {
            part_number,
            put_url: s3.presign_upload_part(
                &s3.buckets.raw,
                &raw_storage_key,
                &s3_upload_id,
                part_number,
                UPLOAD_SESSION_TTL_SECS as u64,
            )?,
        });
    }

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
/// 1. Enforces RBAC and atomically claims the session (`status = 'COMPLETING'`) where
///    `status IN ('INITIATED', 'UPLOADING') AND expires_at > NOW()`, rejecting expired
///    sessions (`410 ERR_UPLOAD_SESSION_EXPIRED`) and duplicate/non-open claims
///    (`409 ERR_UPLOAD_SESSION_NOT_OPEN`).
/// 2. Validates completed parts, completes multipart in S3, verifies `HEAD Content-Length`
///    before streaming, and performs bounded full-object `SHA-256` verification.
/// 3. ANY error after the claim runs `cleanup_failed_completion` (abort/delete S3 object,
///    mark session `FAILED`, and release `reserved_storage_bytes` idempotently) so no
///    session ever remains stuck in `COMPLETING` (`AUDIT-P1-19`).
/// 4. On success, atomically commits quota via `fn_commit_org_storage_quota` and writes
///    `asset_versions`, 5 processing jobs, `outbox_events`, and `audit_logs` (`AC-09`).
#[tracing::instrument(skip(pool, s3, claims, req), fields(org_id = %claims.org_id, session_id = %session_id))]
pub async fn complete_multipart_upload(
    pool: &PgPool,
    s3: &S3Client,
    claims: &JwtClaims,
    session_id: Uuid,
    req: &CompleteUploadRequest,
) -> Result<AssetVersionDto, AppError> {
    // 1. Enforce RBAC + atomically claim completion BEFORE calling S3
    let (
        scene_id,
        branch_id,
        s3_upload_id,
        raw_storage_key,
        expected_size,
        expected_sha256,
        total_parts,
    ) = {
        let mut rtx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

        let branch_row: Option<(Uuid,)> = sqlx::query_as(
            "SELECT branch_id FROM asset_upload_sessions WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(session_id)
        .fetch_optional(&mut *rtx)
        .await?;

        let Some((branch_id_for_rbac,)) = branch_row else {
            return Err(AppError::NotFound(format!(
                "upload session {session_id} not found"
            )));
        };

        crate::auth::rbac::require_branch_workspace_role(
            &mut rtx,
            claims,
            branch_id_for_rbac,
            &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        )
        .await?;

        let claimed: Option<(Uuid, Uuid, String, String, i64, String, i32)> = sqlx::query_as(
            "UPDATE asset_upload_sessions
             SET status = 'COMPLETING', updated_at = NOW()
             WHERE org_id = $1
               AND id = $2
               AND status IN ('INITIATED', 'UPLOADING')
               AND expires_at > NOW()
             RETURNING scene_id, branch_id, s3_multipart_upload_id, raw_storage_key,
                       expected_size_bytes, expected_sha256, total_parts",
        )
        .bind(claims.org_id)
        .bind(session_id)
        .fetch_optional(&mut *rtx)
        .await?;

        if let Some((
            scene_id,
            branch_id,
            upload_id,
            key,
            exp_size,
            exp_sha,
            total_parts,
        )) = claimed
        {
            rtx.commit().await?;
            (
                scene_id,
                branch_id,
                upload_id,
                key,
                exp_size as u64,
                exp_sha.trim().to_ascii_lowercase(),
                total_parts as u32,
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
                if let Err(err) = s3
                    .abort_multipart_upload(&s3.buckets.raw, &key, &upload_id)
                    .await
                {
                    tracing::warn!(
                        org_id = %claims.org_id,
                        session_id = %session_id,
                        key = %key,
                        upload_id = %upload_id,
                        error = %err,
                        "failed to abort expired multipart upload during completion"
                    );
                }
                if let Err(err) = s3.delete_object(&s3.buckets.raw, &key).await {
                    tracing::warn!(
                        org_id = %claims.org_id,
                        session_id = %session_id,
                        key = %key,
                        error = %err,
                        "failed to delete expired upload object during completion"
                    );
                }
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

    // 2. Everything after the COMPLETING claim is wrapped so ANY error cleans up
    //    S3 state, session status, and reserved quota idempotently (`AUDIT-P1-19`).
    let result: Result<AssetVersionDto, AppError> = async {
        // 2a. Validate client-reported completed parts (`SA5-17`)
        validate_completed_parts(&req.parts, total_parts)?;

        let part_pairs: Vec<(u32, String)> = req
            .parts
            .iter()
            .map(|p| {
                normalize_part_etag(&p.etag).map(|etag| (p.part_number, etag))
            })
            .collect::<Result<Vec<_>, AppError>>()?;

        // 2b. Finalize multipart upload in MinIO S3
        s3.complete_multipart_upload(
            &s3.buckets.raw,
            &raw_storage_key,
            &s3_upload_id,
            &part_pairs,
        )
        .await?;

        // 2c. HEAD Content-Length pre-check before any streaming (`AUDIT-P1-21`)
        let content_length = s3
            .head_object_content_length(&s3.buckets.raw, &raw_storage_key)
            .await?;
        if content_length != expected_size {
            if content_length > expected_size {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "uploaded object size {content_length} exceeds expected {expected_size} bytes"
                    ),
                });
            }
            return Err(AppError::Unprocessable {
                code: "ERR_UPLOAD_CHECKSUM_MISMATCH",
                message: format!(
                    "uploaded object size {content_length} does not match expected {expected_size} bytes"
                ),
            });
        }

        // 2d. Bounded streaming GET full-object SHA-256 verification (O(1) RAM)
        let (actual_sha256, actual_size_bytes) = s3
            .stream_object_sha256_and_size_bounded(
                &s3.buckets.raw,
                &raw_storage_key,
                expected_size,
            )
            .await?;

        // 2e. Integrity check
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
            return Err(AppError::Unprocessable {
                code: "ERR_UPLOAD_CHECKSUM_MISMATCH",
                message: format!(
                    "streaming S3 verification failed: expected ({expected_size}B, {expected_sha256}) got ({actual_size_bytes}B, {actual_sha256}); object deleted"
                ),
            });
        }

        // 2f. Atomic DB commit: verify branch unlocked, transfer reservation -> used,
        //     insert asset_versions + 5 jobs + outbox + audit.
        let mut tx = begin_tenant_tx(pool, claims.org_id, claims.sub).await?;

        let lock_row: Option<(bool,)> = sqlx::query_as(
            "SELECT is_release_locked FROM scene_branches
             WHERE org_id = $1 AND scene_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(claims.org_id)
        .bind(scene_id)
        .bind(branch_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some((is_locked,)) = lock_row else {
            return Err(AppError::NotFound(format!("branch {branch_id} not found")));
        };

        if is_locked {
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

        // Atomic transfer reserved -> used inside tenant tx via DB function (`AUDIT-P2-01`)
        let (committed,): (bool,) = sqlx::query_as(
            "SELECT fn_commit_org_storage_quota($1, $2, $3)",
        )
        .bind(claims.org_id)
        .bind(reserved_to_release)
        .bind(actual_size_bytes as i64)
        .fetch_one(&mut *tx)
        .await?;

        if !committed {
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
            raw_storage_key: raw_storage_key.clone(),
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
    .await;

    match result {
        Ok(dto) => Ok(dto),
        Err(err) => {
            cleanup_failed_completion(
                pool,
                s3,
                claims.org_id,
                claims.sub,
                session_id,
                &raw_storage_key,
                &s3_upload_id,
            )
            .await;
            Err(err)
        }
    }
}

/// 15-minute background cleaner: scans `idx_partial_upload_sessions_expiring`,
/// marks expired sessions `EXPIRED`, idempotently releases `reserved_storage_bytes`,
/// reclaims stale `COMPLETING` sessions, and aborts orphaned multipart uploads in MinIO.
/// Uses the worker-role-only global claim function `fn_claim_expired_upload_sessions`.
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
        if upload_id != PENDING_MULTIPART_UPLOAD_ID {
            if let Err(err) = s3
                .abort_multipart_upload(&s3.buckets.raw, &key, &upload_id)
                .await
            {
                tracing::warn!(
                    org_id = %org_id,
                    session_id = %session_id,
                    key = %key,
                    error = %err,
                    "failed to abort expired multipart upload in MinIO"
                );
            }
        }
        // 404-tolerant delete ensures objects finalized right before a crash
        // are never orphaned under the raw prefix.
        if let Err(err) = s3.delete_object(&s3.buckets.raw, &key).await {
            tracing::warn!(
                org_id = %org_id,
                session_id = %session_id,
                key = %key,
                error = %err,
                "failed to delete residual object for expired upload session in MinIO"
            );
        }
    }
    Ok(count)
}

/// Tenant-scoped expired/stale-completing upload session cleaner using the
/// `tessera_app_role`-accessible `fn_claim_tenant_expired_upload_sessions` function
/// inside a tenant-bound transaction.
pub async fn clean_tenant_expired_upload_sessions_once(
    pool: &PgPool,
    s3: &S3Client,
    org_id: Uuid,
    actor_id: Uuid,
) -> Result<usize, AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
    let rows: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT session_id, org_id, s3_multipart_upload_id, raw_storage_key
         FROM fn_claim_tenant_expired_upload_sessions(50)",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let count = rows.len();
    for (session_id, row_org_id, upload_id, key) in rows {
        if upload_id != PENDING_MULTIPART_UPLOAD_ID {
            if let Err(err) = s3
                .abort_multipart_upload(&s3.buckets.raw, &key, &upload_id)
                .await
            {
                tracing::warn!(
                    org_id = %row_org_id,
                    session_id = %session_id,
                    key = %key,
                    error = %err,
                    "failed to abort tenant expired multipart upload in MinIO"
                );
            }
        }
        if let Err(err) = s3.delete_object(&s3.buckets.raw, &key).await {
            tracing::warn!(
                org_id = %row_org_id,
                session_id = %session_id,
                key = %key,
                error = %err,
                "failed to delete residual object for tenant expired upload session in MinIO"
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s3::{
        S3Buckets, S3Client, DEV_DEFAULT_MINIO_ACCESS_KEY, DEV_DEFAULT_MINIO_SECRET_KEY,
    };

    fn completed_part(part_number: u32) -> CompletedPartEtag {
        CompletedPartEtag {
            part_number,
            etag: "0123456789abcdef0123456789abcdef".into(),
        }
    }

    #[test]
    fn filename_sanitization_rejects_empty_dot_dotdot_and_overlong() {
        assert!(sanitize_upload_filename("").is_err());
        assert!(sanitize_upload_filename("   ").is_err());
        assert!(sanitize_upload_filename(".").is_err());
        assert!(sanitize_upload_filename("..").is_err());
        assert!(sanitize_upload_filename("...").is_err());
        assert!(sanitize_upload_filename("../escape.glb").is_err());
        assert!(sanitize_upload_filename("dir\\escape.glb").is_err());
        assert!(sanitize_upload_filename("null\0byte.glb").is_err());
        assert!(sanitize_upload_filename(&"a".repeat(MAX_FILENAME_CHARS + 1)).is_err());

        assert_eq!(
            sanitize_upload_filename("model final (v2).glb").unwrap(),
            "model_final__v2_.glb"
        );
        assert!(sanitize_upload_filename(&"a".repeat(MAX_FILENAME_CHARS)).is_ok());
    }

    #[test]
    fn part_etag_requires_exact_32_ascii_hex_and_normalizes() {
        let lower = "0123456789abcdef0123456789abcdef";
        assert_eq!(normalize_part_etag(lower).unwrap(), lower);
        assert_eq!(
            normalize_part_etag(&format!("\"{}\"", lower.to_ascii_uppercase())).unwrap(),
            lower
        );
        assert!(normalize_part_etag("").is_err());
        assert!(normalize_part_etag("etag").is_err());
        assert!(normalize_part_etag("deadbeef").is_err());
        assert!(normalize_part_etag(&"g".repeat(32)).is_err());
        assert!(normalize_part_etag(&"a".repeat(33)).is_err());
        assert!(normalize_part_etag(&"a".repeat(31)).is_err());
        assert!(normalize_part_etag(&format!(
            "{lower}</ETag><Injected>"
        ))
        .is_err());
    }

    #[test]
    fn sha256_hex_validation_requires_64_ascii_hex_chars() {
        assert!(validate_expected_sha256(&"a".repeat(64)).is_ok());
        assert!(validate_expected_sha256(&"A1".repeat(32)).is_ok());
        assert!(validate_expected_sha256(&"a".repeat(63)).is_err());
        assert!(validate_expected_sha256(&"a".repeat(65)).is_err());
        assert!(validate_expected_sha256(&format!("{}g", "a".repeat(63))).is_err());
        assert!(validate_expected_sha256("").is_err());
    }

    #[test]
    fn total_parts_enforces_bounds_overflow_and_10k_limit() {
        const FIVE_MIB: u64 = 5 * 1024 * 1024;
        assert_eq!(compute_total_parts(1, FIVE_MIB as u32).unwrap(), 1);
        assert_eq!(compute_total_parts(FIVE_MIB + 1, FIVE_MIB as u32).unwrap(), 2);
        assert_eq!(
            compute_total_parts(FIVE_MIB * MAX_UPLOAD_PARTS, FIVE_MIB as u32).unwrap(),
            MAX_UPLOAD_PARTS as u32
        );
        assert!(
            compute_total_parts(FIVE_MIB * MAX_UPLOAD_PARTS + 1, FIVE_MIB as u32).is_err(),
            "10,001 parts must be rejected"
        );
        assert!(compute_total_parts(1, 0).is_err());
        assert!(compute_total_parts(1, i32::MAX as u32 + 1).is_err());
        assert!(compute_total_parts(0, FIVE_MIB as u32).is_err());
        assert!(compute_total_parts(u64::MAX, FIVE_MIB as u32).is_err());
    }

    #[test]
    fn completed_parts_require_exact_count_unique_and_in_range() {
        assert!(validate_completed_parts(&[], 1).is_err());
        assert!(validate_completed_parts(&[completed_part(1)], 2).is_err());
        assert!(validate_completed_parts(&[completed_part(1), completed_part(1)], 2).is_err());
        assert!(validate_completed_parts(&[completed_part(0)], 1).is_err());
        assert!(validate_completed_parts(&[completed_part(2)], 1).is_err());
        assert!(validate_completed_parts(&[completed_part(1), completed_part(2)], 2).is_ok());
        assert!(validate_completed_parts(&[completed_part(1)], 0).is_err());
        let mut bad_etag = completed_part(1);
        bad_etag.etag = "not-a-valid-etag".into();
        assert!(validate_completed_parts(&[bad_etag], 1).is_err());
    }

    #[test]
    fn s3_prod_credentials_fail_closed() {
        let buckets = || S3Buckets {
            raw: "raw".into(),
            artifacts: "artifacts".into(),
            worm: "worm".into(),
        };
        let prod = true;

        // Missing endpoint / credentials must fail closed in production.
        assert!(S3Client::from_env_values(prod, None, Some("good_access".into()), Some("good_secret".into()), buckets()).is_err());
        assert!(S3Client::from_env_values(prod, Some("http://127.0.0.1:9000".into()), None, Some("good_secret".into()), buckets()).is_err());
        assert!(S3Client::from_env_values(prod, Some("http://127.0.0.1:9000".into()), Some("good_access".into()), None, buckets()).is_err());
        assert!(S3Client::from_env_values(prod, Some("   ".into()), Some("good_access".into()), Some("good_secret".into()), buckets()).is_err());
        assert!(S3Client::from_env_values(prod, Some("http://127.0.0.1:9000".into()), Some("  ".into()), Some("good_secret".into()), buckets()).is_err());

        // Weak/default credentials must be rejected in production.
        assert!(S3Client::from_env_values(
            prod,
            Some("http://127.0.0.1:9000".into()),
            Some(DEV_DEFAULT_MINIO_ACCESS_KEY.into()),
            Some("good_secret".into()),
            buckets(),
        )
        .is_err());
        assert!(S3Client::from_env_values(
            prod,
            Some("http://127.0.0.1:9000".into()),
            Some("good_access".into()),
            Some(DEV_DEFAULT_MINIO_SECRET_KEY.into()),
            buckets(),
        )
        .is_err());
        assert!(S3Client::from_env_values(
            prod,
            Some("http://127.0.0.1:9000".into()),
            Some(DEV_DEFAULT_MINIO_ACCESS_KEY.into()),
            Some(DEV_DEFAULT_MINIO_SECRET_KEY.into()),
            buckets(),
        )
        .is_err());

        // Explicit strong credentials succeed; dev allows fallback.
        assert!(S3Client::from_env_values(
            prod,
            Some("http://127.0.0.1:9000".into()),
            Some("prod_access".into()),
            Some("prod_secret".into()),
            buckets(),
        )
        .is_ok());
        assert!(S3Client::from_env_values(false, None, None, None, buckets()).is_ok());
    }
}
