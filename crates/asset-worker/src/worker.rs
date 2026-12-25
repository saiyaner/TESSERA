//! Lease-Monitored Worker Loop, Parallel 15s Heartbeat, Anti-Zombie Conditional
//! Completion, and Job Reaper (`AC-04`).

use crate::error::WorkerError;
use crate::pipeline::artifacts::{
    build_geometry_compressed_artifact_for_attempt, build_ktx2_pack_artifact_for_attempt,
    build_lod_manifests_for_attempt, build_thumbnail_artifact_for_attempt, GeneratedArtifact,
};
use crate::pipeline::sanitizer::sanitize_glb_bytes;
use crate::s3::WorkerS3Client;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, PgPool, Postgres, Transaction};
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::Instrument;
use uuid::Uuid;

pub const WORKER_LEASE_SECONDS: i32 = 45;
pub const WORKER_HEARTBEAT_SECONDS: u64 = 15;
pub const JOB_REAPER_INTERVAL_SECONDS: u64 = 10;
pub const WORKER_MAX_ATTEMPTS: i16 = 3;
/// Hard upper bound for immutable raw asset downloads (512 MiB, `SA5-14`).
pub const MAX_RAW_ASSET_BYTES: usize = 512 * 1024 * 1024;

type ClaimedJobRow = (
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    String,
    i16,
    i16,
    Uuid,
    DateTime<Utc>,
);

#[derive(Debug, Clone)]
pub struct ClaimedJob {
    pub job_id: Uuid,
    pub org_id: Uuid,
    pub scene_id: Uuid,
    pub branch_id: Uuid,
    pub asset_version_id: Uuid,
    pub job_type: String,
    pub attempt_count: i16,
    pub max_attempts: i16,
    pub worker_attempt_id: Uuid,
    pub lease_expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ReapedJob {
    pub job_id: Uuid,
    pub org_id: Uuid,
    pub new_status: String,
    pub attempt_count: i16,
    pub next_retry_at: DateTime<Utc>,
}

/// Builds a `PgPool` connecting as non-superuser `tessera_worker_role` with
/// `after_release("RESET ALL")` pool hygiene.
pub async fn build_worker_pool(
    worker_database_url: &str,
    max_connections: u32,
) -> Result<PgPool, WorkerError> {
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .after_release(|conn, _meta| {
            Box::pin(async move {
                conn.execute("RESET ALL").await?;
                Ok(true)
            })
        })
        .connect(worker_database_url)
        .await?;

    let (rolname, is_super, bypass_rls): (String, bool, bool) = sqlx::query_as(
        "SELECT rolname, rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&pool)
    .await?;

    if is_super || bypass_rls {
        return Err(WorkerError::UnsafeDbRole(format!(
            "asset-worker refuses to run as privileged role '{rolname}' (rolsuper={is_super}, rolbypassrls={bypass_rls}); use WORKER_DATABASE_URL with tessera_worker_role"
        )));
    }
    Ok(pool)
}

/// Begins a tenant-scoped transaction injecting `SET LOCAL app.current_org_id`
/// so PostgreSQL `FORCE ROW LEVEL SECURITY` confines the worker to a single tenant.
pub async fn begin_worker_org_tx(
    pool: &PgPool,
    org_id: Uuid,
) -> Result<Transaction<'_, Postgres>, WorkerError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.current_org_id', $1, true)")
        .bind(org_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Atomically claims the next runnable `QUEUED` job via `FOR UPDATE SKIP LOCKED`,
/// allocating a brand-new `worker_attempt_id` and setting `lease_expires_at = NOW() + lease_seconds`.
pub async fn claim_next_job(
    pool: &PgPool,
    worker_id: &str,
    lease_seconds: i32,
) -> Result<Option<ClaimedJob>, WorkerError> {
    let row: Option<ClaimedJobRow> = sqlx::query_as(
        "SELECT job_id, org_id, scene_id, branch_id, asset_version_id,
                job_type::text, attempt_count, max_attempts,
                worker_attempt_id, lease_expires_at
         FROM fn_worker_claim_next_job($1, $2)",
    )
    .bind(worker_id)
    .bind(lease_seconds)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| ClaimedJob {
        job_id: r.0,
        org_id: r.1,
        scene_id: r.2,
        branch_id: r.3,
        asset_version_id: r.4,
        job_type: r.5,
        attempt_count: r.6,
        max_attempts: r.7,
        worker_attempt_id: r.8,
        lease_expires_at: r.9,
    }))
}

/// Extends `lease_expires_at` by `lease_seconds` strictly while `worker_attempt_id`
/// still matches and the job is `RUNNING` with an unexpired lease.
pub async fn renew_job_lease(
    pool: &PgPool,
    org_id: Uuid,
    job_id: Uuid,
    worker_attempt_id: Uuid,
    lease_seconds: i32,
) -> Result<bool, WorkerError> {
    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    let res = sqlx::query(
        "UPDATE asset_processing_jobs
         SET last_heartbeat_at = NOW(),
             lease_expires_at  = NOW() + make_interval(secs => $1),
             updated_at        = NOW()
         WHERE id = $2
           AND worker_attempt_id = $3
           AND status = 'RUNNING'
           AND lease_expires_at > NOW()",
    )
    .bind(lease_seconds)
    .bind(job_id)
    .bind(worker_attempt_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected() == 1)
}

/// Spawns a parallel 15-second heartbeat task that renews the job lease until
/// the returned cancellation sender is dropped or signaled.
pub fn spawn_lease_heartbeat(
    pool: PgPool,
    org_id: Uuid,
    job_id: Uuid,
    worker_attempt_id: Uuid,
) -> oneshot::Sender<()> {
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(WORKER_HEARTBEAT_SECONDS));
        ticker.tick().await; // skip immediate tick
        loop {
            tokio::select! {
                _ = &mut cancel_rx => break,
                _ = ticker.tick() => {
                    match renew_job_lease(&pool, org_id, job_id, worker_attempt_id, WORKER_LEASE_SECONDS).await {
                        Ok(true) => {
                            tracing::debug!(%org_id, %job_id, %worker_attempt_id, "extended worker job lease");
                        }
                        Ok(false) => {
                            tracing::warn!(%org_id, %job_id, %worker_attempt_id, "lease lost; stopping heartbeat");
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(%org_id, %job_id, error = %err, "heartbeat renewal failed");
                        }
                    }
                }
            }
        }
    });
    cancel_tx
}

/// Conditional completion guard (`AC-04`): rejects zombie workers whose lease
/// expired or whose `worker_attempt_id` was superseded (`0 rows updated`).
pub async fn complete_job_conditionally(
    pool: &PgPool,
    org_id: Uuid,
    job_id: Uuid,
    worker_attempt_id: Uuid,
) -> Result<(), WorkerError> {
    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    let res = sqlx::query(
        "UPDATE asset_processing_jobs
         SET status = 'COMPLETED',
             completed_at = NOW(),
             updated_at = NOW()
         WHERE id = $1
           AND worker_attempt_id = $2
           AND status = 'RUNNING'
           AND lease_expires_at > NOW()",
    )
    .bind(job_id)
    .bind(worker_attempt_id)
    .execute(&mut *tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(WorkerError::ZombieAttemptRejected {
            job_id,
            attempt_id: worker_attempt_id,
        });
    }

    tx.commit().await?;
    Ok(())
}

/// Scans `idx_partial_jobs_expired_leases` for crashed workers, requeuing with
/// exponential backoff + jitter (`2^attempt * 10s + jitter`) or moving to
/// `DEAD_LETTER` after `max_attempts` while always preserving `raw_storage_key` (`AC-04`).
pub async fn run_job_reaper_once(
    pool: &PgPool,
    backoff_base_seconds: f64,
) -> Result<Vec<ReapedJob>, WorkerError> {
    let rows: Vec<(Uuid, Uuid, String, i16, DateTime<Utc>)> = sqlx::query_as(
        "SELECT job_id, org_id, new_status::text, attempt_count, next_retry_at
         FROM fn_worker_reap_expired_leases($1)",
    )
    .bind(backoff_base_seconds)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| ReapedJob {
            job_id: r.0,
            org_id: r.1,
            new_status: r.2,
            attempt_count: r.3,
            next_retry_at: r.4,
        })
        .collect())
}

/// Returns true for deterministic, non-retryable execution failures that must go
/// straight to `DEAD_LETTER` (`AUDIT-P1-22` / `SA5-19`): sanitizer rejections and
/// raw SHA-256/size verification mismatches (emitted as `SanitizerRejected`).
pub fn is_terminal_execution_error(err: &WorkerError) -> bool {
    match err {
        WorkerError::SanitizerRejected { .. } => true,
        WorkerError::Internal(msg) => msg.starts_with("unknown job_type"),
        _ => false,
    }
}

fn truncate_error_message(message: &str) -> String {
    const MAX_LEN: usize = 2000;
    if message.len() <= MAX_LEN {
        return message.to_string();
    }
    let mut end = MAX_LEN;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", message.get(..end).unwrap_or(message))
}

/// Records an execution failure for a claimed job (`AUDIT-P1-22`).
///
/// - Deterministic sanitizer/hash/size rejections go straight to `DEAD_LETTER` and
///   mark the owning `asset_version` as `validation_status = 'FAILED'` (when still
///   `PENDING`) and `processing_status = 'FAILED'`.
/// - Transient S3/DB errors return the job to `QUEUED` with exponential backoff and
///   `error_message`, or `DEAD_LETTER` once `attempt_count >= max_attempts`.
pub async fn record_job_execution_failure(
    pool: &PgPool,
    job: &ClaimedJob,
    err: &WorkerError,
) -> Result<(), WorkerError> {
    if matches!(err, WorkerError::ZombieAttemptRejected { .. }) {
        tracing::warn!(
            org_id = %job.org_id,
            job_id = %job.job_id,
            worker_attempt_id = %job.worker_attempt_id,
            "not recording failure for zombie/rejected attempt"
        );
        return Ok(());
    }

    let error_message = truncate_error_message(&err.to_string());
    let terminal = is_terminal_execution_error(err);
    let exhausted = job.attempt_count >= job.max_attempts;
    let dead_letter = terminal || exhausted;

    let mut tx = begin_worker_org_tx(pool, job.org_id).await?;
    let res = if dead_letter {
        sqlx::query(
            "UPDATE asset_processing_jobs
             SET status = 'DEAD_LETTER',
                 error_message = $1,
                 worker_id = NULL,
                 worker_attempt_id = NULL,
                 lease_expires_at = NULL,
                 updated_at = NOW()
             WHERE id = $2
               AND worker_attempt_id = $3
               AND status = 'RUNNING'",
        )
        .bind(&error_message)
        .bind(job.job_id)
        .bind(job.worker_attempt_id)
        .execute(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "UPDATE asset_processing_jobs
             SET status = 'QUEUED',
                 error_message = $1,
                 worker_id = NULL,
                 worker_attempt_id = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = NOW() + make_interval(
                     secs => (power(2.0, GREATEST(attempt_count, 1)::double precision) * 10.0)
                             + (random() * 5.0)
                 ),
                 updated_at = NOW()
             WHERE id = $2
               AND worker_attempt_id = $3
               AND status = 'RUNNING'",
        )
        .bind(&error_message)
        .bind(job.job_id)
        .bind(job.worker_attempt_id)
        .execute(&mut *tx)
        .await?
    };

    if res.rows_affected() == 0 {
        tx.commit().await?;
        tracing::warn!(
            org_id = %job.org_id,
            job_id = %job.job_id,
            worker_attempt_id = %job.worker_attempt_id,
            "job attempt no longer RUNNING; skipping failure state transition"
        );
        return Ok(());
    }

    if dead_letter {
        // `fn_guard_asset_version_immutability` forbids changing validation_status
        // after it has left PENDING, so only flip PENDING -> FAILED while always
        // marking processing_status FAILED.
        sqlx::query(
            "UPDATE asset_versions
             SET validation_status = CASE
                     WHEN validation_status = 'PENDING' THEN 'FAILED'::validation_status_enum
                     ELSE validation_status
                 END,
                 processing_status = 'FAILED'
             WHERE org_id = $1 AND id = $2",
        )
        .bind(job.org_id)
        .bind(job.asset_version_id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    tracing::warn!(
        org_id = %job.org_id,
        job_id = %job.job_id,
        attempt = job.attempt_count,
        max_attempts = job.max_attempts,
        terminal,
        dead_letter,
        error = %err,
        "recorded worker job execution failure"
    );
    Ok(())
}

async fn ensure_job_lease_active(
    pool: &PgPool,
    job: &ClaimedJob,
) -> Result<(), WorkerError> {
    let mut tx = begin_worker_org_tx(pool, job.org_id).await?;
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id
         FROM asset_processing_jobs
         WHERE org_id = $1
           AND id = $2
           AND worker_attempt_id = $3
           AND status = 'RUNNING'
           AND lease_expires_at > NOW()",
    )
    .bind(job.org_id)
    .bind(job.job_id)
    .bind(job.worker_attempt_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    if row.is_none() {
        return Err(WorkerError::ZombieAttemptRejected {
            job_id: job.job_id,
            attempt_id: job.worker_attempt_id,
        });
    }
    Ok(())
}

async fn cleanup_orphan_artifacts(
    pool: &PgPool,
    job: &ClaimedJob,
    s3: &WorkerS3Client,
    artifacts: &[GeneratedArtifact],
) {
    for artifact in artifacts {
        // Defense-in-depth: never delete a storage key still referenced by a committed
        // artifact row (the valid retry may have committed with a collision-free key).
        let reference_check: Result<Option<(Uuid,)>, WorkerError> = async {
            let mut tx = begin_worker_org_tx(pool, job.org_id).await?;
            let row = sqlx::query_as(
                "SELECT id
                 FROM asset_artifacts
                 WHERE org_id = $1 AND storage_key = $2
                 LIMIT 1",
            )
            .bind(job.org_id)
            .bind(&artifact.storage_key)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(row)
        }
        .await;

        match reference_check {
            Ok(Some(_)) => {
                tracing::warn!(
                    job_id = %job.job_id,
                    storage_key = %artifact.storage_key,
                    "skipping orphan cleanup: artifact key is referenced by a committed row"
                );
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    job_id = %job.job_id,
                    storage_key = %artifact.storage_key,
                    error = %err,
                    "skipping orphan cleanup: artifact reference check failed"
                );
                continue;
            }
        }

        if let Err(err) = s3
            .delete_object(&s3.buckets.artifacts, &artifact.storage_key)
            .await
        {
            tracing::warn!(
                storage_key = %artifact.storage_key,
                error = %err,
                "best-effort cleanup of orphan artifact after zombie rejection failed"
            );
        }
    }
}

async fn persist_artifact_and_outbox(
    tx: &mut Transaction<'_, Postgres>,
    job: &ClaimedJob,
    artifact: &GeneratedArtifact,
) -> Result<(), WorkerError> {
    sqlx::query(
        "INSERT INTO asset_artifacts (
            org_id, scene_id, branch_id, asset_version_id,
            artifact_type, storage_key, size_bytes, sha256_hash,
            compression_codec, lod_level, metadata
        ) VALUES ($1, $2, $3, $4, $5::artifact_type_enum, $6, $7, $8, $9, $10, $11)
        ON CONFLICT (org_id, asset_version_id, artifact_type)
        DO UPDATE SET
            storage_key       = EXCLUDED.storage_key,
            size_bytes        = EXCLUDED.size_bytes,
            sha256_hash       = EXCLUDED.sha256_hash,
            compression_codec = EXCLUDED.compression_codec,
            lod_level         = EXCLUDED.lod_level,
            metadata          = EXCLUDED.metadata",
    )
    .bind(job.org_id)
    .bind(job.scene_id)
    .bind(job.branch_id)
    .bind(job.asset_version_id)
    .bind(artifact.db_enum_name)
    .bind(&artifact.storage_key)
    .bind(artifact.size_bytes as i64)
    .bind(&artifact.sha256_hash)
    .bind(&artifact.compression_codec)
    .bind(artifact.lod_level)
    .bind(&artifact.metadata)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, 'asset_version', $2, 'ASSET_PROCESSING_COMPLETED', $3)",
    )
    .bind(job.org_id)
    .bind(job.asset_version_id)
    .bind(serde_json::json!({
        "org_id": job.org_id,
        "branch_id": job.branch_id,
        "asset_version_id": job.asset_version_id,
        "artifact_type": artifact.db_enum_name,
        "storage_key": artifact.storage_key,
        "sha256_hash": artifact.sha256_hash,
        "job_id": job.job_id,
    }))
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Executes a claimed asset processing job end-to-end with parallel 15s heartbeat,
/// pre-sanitize raw size/SHA-256 verification, server-side GLB sanitization +
/// decompression bomb protection, adaptive derived artifact generation, lease
/// re-check before artifact upload, conditional anti-zombie completion, and outbox
/// notification.
pub async fn execute_claimed_job(
    pool: &PgPool,
    s3: &WorkerS3Client,
    job: &ClaimedJob,
) -> Result<(), WorkerError> {
    let trace_id = hex::encode(Uuid::new_v4().as_bytes());
    let span = tracing::info_span!(
        "worker_job",
        trace_id = %trace_id,
        org_id = %job.org_id,
        job_id = %job.job_id,
        job_type = %job.job_type,
        worker_attempt_id = %job.worker_attempt_id,
        attempt = job.attempt_count
    );

    async move {
        let _hb_cancel =
            spawn_lease_heartbeat(pool.clone(), job.org_id, job.job_id, job.worker_attempt_id);

        // 1. Read immutable source metadata & scene technical budgets under FORCE RLS
        let (
            raw_storage_key,
            actual_size_bytes,
            expected_sha256,
            max_poly,
            max_vram,
            max_draw,
            max_tex_res,
        ): (String, i64, String, i32, i32, i32, i32) = {
            let mut rtx = begin_worker_org_tx(pool, job.org_id).await?;
            let row = sqlx::query_as(
                "SELECT av.raw_storage_key, av.actual_size_bytes, av.sha256_hash,
                        s.max_poly_budget, s.max_vram_mb,
                        s.max_draw_calls, s.max_texture_res
                 FROM asset_versions av
                 JOIN scenes s ON s.org_id = av.org_id AND s.id = av.scene_id
                 WHERE av.org_id = $1 AND av.id = $2",
            )
            .bind(job.org_id)
            .bind(job.asset_version_id)
            .fetch_one(&mut *rtx)
            .await?;
            rtx.commit().await?;
            row
        };

        if actual_size_bytes <= 0 || actual_size_bytes > MAX_RAW_ASSET_BYTES as i64 {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_RAW_ASSET_SIZE_INVALID",
                message: format!(
                    "declared actual_size_bytes {actual_size_bytes} is outside allowed range 1..={MAX_RAW_ASSET_BYTES}"
                ),
            });
        }

        // 2. Bounded download from MinIO RAW bucket & pre-sanitize integrity checks (`SA5-19`)
        let raw_bytes = s3
            .get_object_bytes_bounded(
                &s3.buckets.raw,
                &raw_storage_key,
                MAX_RAW_ASSET_BYTES,
            )
            .await?;
        if raw_bytes.len() as i64 != actual_size_bytes {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_RAW_SIZE_MISMATCH",
                message: format!(
                    "raw asset size mismatch for '{raw_storage_key}': downloaded {} bytes != declared {actual_size_bytes}",
                    raw_bytes.len()
                ),
            });
        }
        let computed_sha256 = hex::encode(Sha256::digest(&raw_bytes));
        if !computed_sha256.eq_ignore_ascii_case(expected_sha256.trim()) {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_RAW_SHA256_MISMATCH",
                message: format!(
                    "raw asset SHA-256 mismatch for '{raw_storage_key}': computed {computed_sha256} != expected {}",
                    expected_sha256.trim()
                ),
            });
        }

        let metrics = sanitize_glb_bytes(&raw_bytes, max_tex_res as u32)?;

        // Verify the attempt lease is still active right before uploading derived
        // artifacts to S3 (`SA5-10`).
        if job.job_type != "SERVER_VALIDATE" {
            ensure_job_lease_active(pool, job).await?;
        }

        // 3. Execute job-type specific pipeline step
        let mut generated: Vec<GeneratedArtifact> = Vec::new();
        match job.job_type.as_str() {
            "SERVER_VALIDATE" => {}
            "GEOMETRY_COMPRESS" => {
                generated.push(
                    build_geometry_compressed_artifact_for_attempt(
                        s3,
                        job.org_id,
                        job.scene_id,
                        job.branch_id,
                        job.asset_version_id,
                        job.worker_attempt_id,
                        raw_bytes,
                        &metrics,
                    )
                    .await?,
                );
            }
            "KTX2_TRANSCODE" => {
                generated.push(
                    build_ktx2_pack_artifact_for_attempt(
                        s3,
                        job.org_id,
                        job.scene_id,
                        job.branch_id,
                        job.asset_version_id,
                        job.worker_attempt_id,
                        &metrics,
                    )
                    .await?,
                );
            }
            "LOD_GENERATE" => {
                generated.extend(
                    build_lod_manifests_for_attempt(
                        s3,
                        job.org_id,
                        job.scene_id,
                        job.branch_id,
                        job.asset_version_id,
                        job.worker_attempt_id,
                        &metrics,
                    )
                    .await?,
                );
            }
            "THUMBNAIL_RENDER" => {
                generated.push(
                    build_thumbnail_artifact_for_attempt(
                        s3,
                        job.org_id,
                        job.scene_id,
                        job.branch_id,
                        job.asset_version_id,
                        job.worker_attempt_id,
                        &metrics,
                    )
                    .await?,
                );
            }
            other => {
                return Err(WorkerError::Internal(format!("unknown job_type '{other}'")));
            }
        }

        // 4. Atomic conditional completion + artifact persistence + outbox notification
        let mut tx = begin_worker_org_tx(pool, job.org_id).await?;

        // Serialize concurrent job completions for the same asset_version so the
        // "all jobs COMPLETED?" count cannot race (`AUDIT-P1-22` / `SA5-08`).
        let _locked_version: (Uuid,) = sqlx::query_as(
            "SELECT id
             FROM asset_versions
             WHERE org_id = $1 AND id = $2
             FOR UPDATE",
        )
        .bind(job.org_id)
        .bind(job.asset_version_id)
        .fetch_one(&mut *tx)
        .await?;

        let completed = sqlx::query(
            "UPDATE asset_processing_jobs
             SET status = 'COMPLETED', completed_at = NOW(), updated_at = NOW()
             WHERE id = $1
               AND worker_attempt_id = $2
               AND status = 'RUNNING'
               AND lease_expires_at > NOW()",
        )
        .bind(job.job_id)
        .bind(job.worker_attempt_id)
        .execute(&mut *tx)
        .await?;

        if completed.rows_affected() == 0 {
            drop(tx);
            cleanup_orphan_artifacts(pool, job, s3, &generated).await;
            return Err(WorkerError::ZombieAttemptRejected {
                job_id: job.job_id,
                attempt_id: job.worker_attempt_id,
            });
        }

        if job.job_type == "SERVER_VALIDATE" {
            let budget_passed = metrics.triangle_count <= max_poly as u64
                && metrics.estimated_vram_mb <= max_vram as f64
                && metrics.draw_calls <= max_draw as u32
                && metrics.max_texture_dimension <= max_tex_res as u32;
            let budget_status = if budget_passed { "PASSED" } else { "EXCEEDED" };

            sqlx::query(
                "UPDATE asset_versions
                 SET triangle_count        = $1,
                     vertex_count          = $2,
                     draw_calls            = $3,
                     max_texture_dimension = $4,
                     estimated_vram_mb     = $5,
                     has_skinning          = $6,
                     has_morph_targets     = $7,
                     validation_status     = 'VALIDATED',
                     budget_status         = $8::budget_status_enum,
                     processing_status     = 'PROCESSING'
                 WHERE org_id = $9 AND id = $10",
            )
            .bind(metrics.triangle_count as i32)
            .bind(metrics.vertex_count as i32)
            .bind(metrics.draw_calls as i32)
            .bind(metrics.max_texture_dimension as i32)
            .bind(metrics.estimated_vram_mb)
            .bind(metrics.has_skinning)
            .bind(metrics.has_morph_targets)
            .bind(budget_status)
            .bind(job.org_id)
            .bind(job.asset_version_id)
            .execute(&mut *tx)
            .await?;

            // Automatically promote the validated asset as the branch's active version
            // when the branch is not release-locked.
            sqlx::query(
                "UPDATE scene_branches
                 SET active_asset_version_id = $1,
                     updated_at              = NOW()
                 WHERE org_id = $2
                   AND scene_id = $3
                   AND id = $4
                   AND is_release_locked = FALSE",
            )
            .bind(job.asset_version_id)
            .bind(job.org_id)
            .bind(job.scene_id)
            .bind(job.branch_id)
            .execute(&mut *tx)
            .await?;
        }

        for art in &generated {
            persist_artifact_and_outbox(&mut tx, job, art).await?;
        }

        // If all jobs for this asset_version are COMPLETED, mark asset_version processing_status = 'COMPLETED'
        let (remaining,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*)
             FROM asset_processing_jobs
             WHERE org_id = $1 AND asset_version_id = $2 AND status <> 'COMPLETED'",
        )
        .bind(job.org_id)
        .bind(job.asset_version_id)
        .fetch_one(&mut *tx)
        .await?;

        if remaining == 0 {
            sqlx::query(
                "UPDATE asset_versions
                 SET processing_status = 'COMPLETED'
                 WHERE org_id = $1 AND id = $2",
            )
            .bind(job.org_id)
            .bind(job.asset_version_id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        tracing::info!("worker job completed cleanly");
        Ok(())
    }
    .instrument(span)
    .await
}

#[cfg(test)]
mod tests {
    use super::truncate_error_message;

    #[test]
    fn truncate_error_message_preserves_utf8_boundaries() {
        assert_eq!(truncate_error_message("short"), "short");

        let ascii = "a".repeat(2100);
        let truncated_ascii = truncate_error_message(&ascii);
        assert_eq!(truncated_ascii.len(), 2003);
        assert!(truncated_ascii.ends_with("..."));

        let multibyte = format!("a{}", "é".repeat(1200));
        let truncated_multibyte = truncate_error_message(&multibyte);
        assert!(truncated_multibyte.ends_with("..."));
        assert!(truncated_multibyte.len() <= 2003);
    }
}
