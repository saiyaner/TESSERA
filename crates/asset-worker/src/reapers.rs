//! Background Governance & Collaboration Relays:
//! - **Outbox Relay**: publishes ordered `outbox_events` to Redis/WebSocket.
//! - **Lock Reaper** (3s): expires stale `scene_node_locks` and broadcasts `NodeLockExpired`.
//! - **WORM Audit Checkpointer**: computes per-org SHA-256 Merkle Root, signs with Ed25519,
//!   archives to MinIO WORM bucket (`MINIO_BUCKET_WORM`), and records `audit_hash_checkpoints`.

use crate::error::WorkerError;
use crate::s3::{WorkerS3Client, WORM_DEFAULT_RETENTION_DAYS};
use crate::worker::begin_worker_org_tx;
use base64::Engine;
use ed25519_dalek::pkcs8::DecodePrivateKey;
use ed25519_dalek::{Signer, SigningKey};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{ArtifactType, ReviewStatus};
use shared_protocol::ws::{encode_frame, WsEvent, WsFrame, WsMessageType};
use sqlx::PgPool;
use uuid::Uuid;

pub const LOCK_REAPER_INTERVAL_SECONDS: u64 = 3;
pub const OUTBOX_RELAY_INTERVAL_MS: u64 = 1000;
pub const AUDIT_CHECKPOINT_INTERVAL_SECONDS: u64 = 15 * 60;

pub fn is_production_env() -> bool {
    for var in ["TESSERA_ENV", "APP_ENV", "RUST_ENV"] {
        if let Ok(val) = std::env::var(var) {
            let norm = val.trim().to_ascii_lowercase();
            if norm == "production" || norm == "prod" {
                return true;
            }
        }
    }
    false
}

/// Parses an Ed25519 private key from PKCS#8 PEM (supports literal `\n`) or a 64-char hex seed.
pub fn parse_ed25519_private_key(raw: &str) -> Result<SigningKey, WorkerError> {
    let normalized = raw.trim().replace("\\n", "\n");
    if normalized.contains("BEGIN") {
        let b64: String = normalized
            .lines()
            .filter(|line| {
                let l = line.trim();
                !l.is_empty() && !l.starts_with("-----")
            })
            .map(str::trim)
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| WorkerError::Internal(format!("invalid WORM Ed25519 PEM base64: {e}")))?;
        return SigningKey::from_pkcs8_der(&der)
            .map_err(|e| WorkerError::Internal(format!("invalid WORM Ed25519 PKCS#8 DER: {e}")));
    }

    let seed = hex::decode(normalized).map_err(|e| {
        WorkerError::Internal(format!("invalid WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM: {e}"))
    })?;
    let arr: [u8; 32] = seed.try_into().map_err(|_| {
        WorkerError::Internal(
            "WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM must be PKCS#8 PEM or 64-char hex seed".into(),
        )
    })?;
    Ok(SigningKey::from_bytes(&arr))
}

/// Resolves the persistent Ed25519 signing key for WORM Merkle checkpoint anchoring.
/// Fails fast in production when missing; derives a deterministic dev key otherwise.
pub fn load_worm_signing_key_from_values(
    is_prod: bool,
    key_raw: Option<&str>,
) -> Result<SigningKey, WorkerError> {
    match key_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_ed25519_private_key(raw),
        None if is_prod => Err(WorkerError::Internal(
            "WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM must be set in production".into(),
        )),
        None => {
            tracing::warn!(
                "WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM not set; using deterministic dev Ed25519 signing key (set env var in production)"
            );
            let seed: [u8; 32] =
                Sha256::digest(b"tessera-v3.1-dev-worm-checkpoint-ed25519-key").into();
            Ok(SigningKey::from_bytes(&seed))
        }
    }
}

/// Explicit key-resolution policy (`SA5-18`): release builds fail closed when the WORM
/// signing key env var is missing unless `ALLOW_DEV_WORM_KEY=true` is set for non-production
/// development. Production always fails closed when the key is missing.
pub fn load_worm_signing_key_with_policy(
    is_prod: bool,
    is_release_build: bool,
    allow_dev_key: bool,
    key_raw: Option<&str>,
) -> Result<SigningKey, WorkerError> {
    let has_key = key_raw.map(str::trim).is_some_and(|s| !s.is_empty());
    if !has_key && (is_prod || is_release_build) && !allow_dev_key {
        return Err(WorkerError::Internal(
            "WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM must be set in production/release builds (set ALLOW_DEV_WORM_KEY=true only for non-production development)"
                .into(),
        ));
    }
    load_worm_signing_key_from_values(is_prod, key_raw)
}

/// Loads the WORM checkpoint Ed25519 signing key from environment variables.
pub fn load_worm_signing_key_from_env() -> Result<SigningKey, WorkerError> {
    let raw = std::env::var("WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM").ok();
    let allow_dev_key = std::env::var("ALLOW_DEV_WORM_KEY")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes"
            )
        })
        .unwrap_or(false);
    load_worm_signing_key_with_policy(
        is_production_env(),
        !cfg!(debug_assertions),
        allow_dev_key,
        raw.as_deref(),
    )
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
                [first] => {
                    hasher.update(first);
                    hasher.update(first);
                }
                [] => continue,
            }
            next.push(hasher.finalize().to_vec());
        }
        level = next;
    }
    match level.first() {
        Some(root) => hex::encode(root),
        None => "0".repeat(64),
    }
}

/// Canonical domain-separated WORM checkpoint signing payload (`SA5-18`).
pub fn worm_signature_payload(
    org_id: Uuid,
    start_chain_sequence: i64,
    end_chain_sequence: i64,
    merkle_root: &str,
) -> String {
    format!(
        "tessera-worm-v1:{org_id}:{start_chain_sequence}:{end_chain_sequence}:{merkle_root}"
    )
}

/// Signs the domain-separated WORM checkpoint payload, returning `(payload, signature_b64)`.
pub fn sign_worm_checkpoint(
    signing_key: &SigningKey,
    org_id: Uuid,
    start_chain_sequence: i64,
    end_chain_sequence: i64,
    merkle_root: &str,
) -> (String, String) {
    let payload =
        worm_signature_payload(org_id, start_chain_sequence, end_chain_sequence, merkle_root);
    let sig = signing_key.sign(payload.as_bytes());
    let signature_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    (payload, signature_b64)
}

/// Marks an outbox event `FAILED` with exponential retry backoff.
async fn mark_outbox_event_failed(
    pool: &PgPool,
    org_id: Uuid,
    event_id: Uuid,
    error_message: &str,
) -> Result<(), WorkerError> {
    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    sqlx::query(
        "UPDATE outbox_events
         SET status = 'FAILED',
             last_error = $1,
             next_retry_at = NOW() + make_interval(
                 secs => LEAST(300.0, 5.0 * power(2.0, LEAST(attempt_count, 6)::double precision))
             )
         WHERE org_id = $2 AND id = $3 AND status = 'PROCESSING'",
    )
    .bind(error_message)
    .bind(org_id)
    .bind(event_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

struct ClaimedOutboxEvent {
    event_id: Uuid,
    org_id: Uuid,
    aggregate_type: String,
    aggregate_id: Uuid,
    event_type: String,
    payload: serde_json::Value,
}

struct BranchDurableMeta {
    head_snapshot_id: Option<Uuid>,
    branch_sequence: u64,
    review_status: ReviewStatus,
    is_release_locked: bool,
}

fn parse_review_status(raw: &str) -> ReviewStatus {
    match raw {
        "QA_GATE" => ReviewStatus::QaGate,
        "CLIENT_REVIEW" => ReviewStatus::ClientReview,
        "APPROVED" => ReviewStatus::Approved,
        "REJECTED" => ReviewStatus::Rejected,
        _ => ReviewStatus::Wip,
    }
}

async fn load_branch_durable_meta(
    pool: &PgPool,
    org_id: Uuid,
    branch_id: Uuid,
) -> Result<Option<BranchDurableMeta>, WorkerError> {
    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    let row: Option<(Option<Uuid>, i64, String, bool)> = sqlx::query_as(
        "SELECT head_snapshot_id, last_crdt_sequence, review_status::text, is_release_locked
         FROM scene_branches
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|(head, seq, review, locked)| BranchDurableMeta {
        head_snapshot_id: head,
        branch_sequence: seq.max(0) as u64,
        review_status: parse_review_status(&review),
        is_release_locked: locked,
    }))
}

fn payload_uuid(payload: &serde_json::Value, key: &str) -> Option<Uuid> {
    payload
        .get(key)
        .and_then(|value| value.as_str())
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

fn payload_u64(payload: &serde_json::Value, key: &str) -> Option<u64> {
    payload.get(key).and_then(|value| value.as_u64())
}

fn encode_ws_event_frame(
    message_type: WsMessageType,
    message_id: u64,
    branch_sequence: u64,
    event: &WsEvent,
) -> Result<Vec<u8>, WorkerError> {
    let payload = serde_json::to_vec(event)
        .map_err(|err| WorkerError::Internal(format!("serialize durable WS event: {err}")))?;
    let frame = WsFrame::new_reliable(
        message_type,
        message_id,
        0,
        branch_sequence,
        payload,
        false,
    )
    .map_err(|err| WorkerError::Internal(format!("build durable WS frame: {err}")))?;
    frame
        .header
        .validate_js_safe_u64_fields()
        .map_err(|err| {
            WorkerError::Internal(format!(
                "durable WS frame u64 field exceeds JS safe integer boundary: {err}"
            ))
        })?;
    encode_frame(&frame)
        .map_err(|err| WorkerError::Internal(format!("encode durable WS frame: {err}")))
}

async fn build_branch_updated_frame(
    pool: &PgPool,
    org_id: Uuid,
    branch_id: Uuid,
    override_sequence: Option<u64>,
    override_head_snapshot_id: Option<Uuid>,
    requires_full_reload: bool,
) -> Result<Option<(Uuid, Vec<u8>)>, WorkerError> {
    let Some(meta) = load_branch_durable_meta(pool, org_id, branch_id).await? else {
        return Ok(None);
    };
    let branch_sequence = override_sequence.unwrap_or(meta.branch_sequence);
    let event = WsEvent::BranchUpdated {
        branch_id,
        head_snapshot_id: override_head_snapshot_id.or(meta.head_snapshot_id),
        branch_sequence,
        requires_full_reload,
        review_status: meta.review_status,
        is_release_locked: meta.is_release_locked,
    };
    let wire = encode_ws_event_frame(
        WsMessageType::BranchUpdated,
        branch_sequence,
        branch_sequence,
        &event,
    )?;
    Ok(Some((branch_id, wire)))
}

/// Builds a branch-scoped durable binary WS frame for an outbox event so that active
/// `ws_hub` rooms subscribed to `tessera:branch:{branch_id}:durable` receive merge,
/// worker, lock-reaper fallback, and `CrdtUpdateCommitted` outbox events end-to-end.
async fn build_outbox_branch_frame(
    pool: &PgPool,
    org_id: &Uuid,
    aggregate_type: &str,
    aggregate_id: &Uuid,
    event_type: &str,
    payload: &serde_json::Value,
) -> Result<Option<(Uuid, Vec<u8>)>, WorkerError> {
    let branch_from_payload = payload_uuid(payload, "branch_id");
    let branch_from_aggregate = (aggregate_type == "scene_branch").then_some(*aggregate_id);

    match event_type {
        "CrdtUpdateCommitted" => {
            let Some(branch_id) = branch_from_payload.or(branch_from_aggregate) else {
                return Ok(None);
            };
            build_branch_updated_frame(
                pool,
                *org_id,
                branch_id,
                payload_u64(payload, "branch_sequence"),
                None,
                false,
            )
            .await
        }
        "BranchMerged" => {
            let branch_id = payload_uuid(payload, "target_branch_id")
                .or(branch_from_payload)
                .or(branch_from_aggregate);
            let Some(branch_id) = branch_id else {
                return Ok(None);
            };
            build_branch_updated_frame(
                pool,
                *org_id,
                branch_id,
                payload_u64(payload, "branch_sequence"),
                payload_uuid(payload, "merged_snapshot_id"),
                true,
            )
            .await
        }
        "ReleaseApprovedAndLocked" => {
            let Some(branch_id) = branch_from_payload.or(branch_from_aggregate) else {
                return Ok(None);
            };
            build_branch_updated_frame(
                pool,
                *org_id,
                branch_id,
                payload_u64(payload, "branch_sequence"),
                payload_uuid(payload, "release_snapshot_id"),
                true,
            )
            .await
        }
        "NodeLockExpired" => {
            let Some(branch_id) = branch_from_payload.or(branch_from_aggregate) else {
                return Ok(None);
            };
            let Some(node_uuid_path) = payload
                .get("node_uuid_path")
                .and_then(|value| value.as_str())
            else {
                return Ok(None);
            };
            let fencing_token = payload_u64(payload, "fencing_token").unwrap_or(0);
            let event = WsEvent::NodeLockExpired {
                branch_id,
                node_uuid_path: node_uuid_path.to_string(),
                fencing_token,
            };
            let wire = encode_ws_event_frame(
                WsMessageType::NodeLockExpired,
                fencing_token,
                0,
                &event,
            )?;
            Ok(Some((branch_id, wire)))
        }
        "ASSET_PROCESSING_COMPLETED" => {
            let Some(branch_id) = branch_from_payload.or(branch_from_aggregate) else {
                return Ok(None);
            };
            let asset_version_id = payload_uuid(payload, "asset_version_id");
            let artifact_type = payload
                .get("artifact_type")
                .and_then(|value| serde_json::from_value::<ArtifactType>(value.clone()).ok());
            let storage_key = payload
                .get("storage_key")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            let sha256_hash = payload
                .get("sha256_hash")
                .and_then(|value| value.as_str())
                .map(str::to_string);

            if let (Some(asset_version_id), Some(artifact_type), Some(storage_key), Some(sha256_hash)) =
                (asset_version_id, artifact_type, storage_key, sha256_hash)
            {
                let branch_sequence = load_branch_durable_meta(pool, *org_id, branch_id)
                    .await?
                    .map(|meta| meta.branch_sequence)
                    .unwrap_or(0);
                let event = WsEvent::AssetProcessingCompleted {
                    org_id: *org_id,
                    branch_id,
                    asset_version_id,
                    artifact_type,
                    storage_key,
                    sha256_hash,
                };
                let wire = encode_ws_event_frame(
                    WsMessageType::AssetProcessingCompleted,
                    branch_sequence,
                    branch_sequence,
                    &event,
                )?;
                Ok(Some((branch_id, wire)))
            } else {
                build_branch_updated_frame(pool, *org_id, branch_id, None, None, false).await
            }
        }
        _ => {
            let Some(branch_id) = branch_from_payload.or(branch_from_aggregate) else {
                return Ok(None);
            };
            build_branch_updated_frame(pool, *org_id, branch_id, None, None, false).await
        }
    }
}

async fn process_outbox_event(
    pool: &PgPool,
    redis: &ConnectionManager,
    event: ClaimedOutboxEvent,
) -> Result<bool, WorkerError> {
    let ClaimedOutboxEvent {
        event_id,
        org_id,
        aggregate_type,
        aggregate_id,
        event_type,
        payload,
    } = event;
    let envelope = serde_json::json!({
        "event_id": event_id,
        "org_id": org_id,
        "aggregate_type": aggregate_type,
        "aggregate_id": aggregate_id,
        "event_type": event_type,
        "payload": payload,
    });
    let raw = match serde_json::to_string(&envelope) {
        Ok(raw) => raw,
        Err(err) => {
            let msg = format!("serialize outbox envelope: {err}");
            tracing::error!(%event_id, %org_id, error = %msg, "outbox envelope serialization failed; scheduling retry");
            mark_outbox_event_failed(pool, org_id, event_id, &msg).await?;
            return Ok(false);
        }
    };

    let branch_frame = match build_outbox_branch_frame(
        pool,
        &org_id,
        &aggregate_type,
        &aggregate_id,
        &event_type,
        &payload,
    )
    .await
    {
        Ok(frame) => frame,
        Err(err) => {
            let msg = format!("build branch durable outbox frame: {err}");
            tracing::error!(
                %event_id,
                %org_id,
                error = %err,
                "outbox branch durable frame build failed; marking FAILED with backoff"
            );
            mark_outbox_event_failed(pool, org_id, event_id, &msg).await?;
            return Ok(false);
        }
    };

    let channel = format!("tessera:org:{org_id}:outbox");
    let mut rconn = redis.clone();
    let mut publish_error: Option<String> = match rconn
        .publish::<_, _, i64>(&channel, &raw)
        .await
    {
        Ok(_) => None,
        Err(err) => Some(format!("org outbox Redis publish failed: {err}")),
    };

    if publish_error.is_none() {
        if let Some((branch_id, wire)) = branch_frame {
            let branch_channel = format!("tessera:branch:{branch_id}:durable");
            if let Err(err) = rconn
                .publish::<_, _, i64>(&branch_channel, wire)
                .await
            {
                publish_error = Some(format!("branch durable Redis publish failed: {err}"));
            }
        }
    }

    if let Some(msg) = publish_error {
        tracing::error!(
            %event_id,
            %org_id,
            error = %msg,
            "outbox Redis publish failed; marking FAILED with backoff"
        );
        mark_outbox_event_failed(pool, org_id, event_id, &msg).await?;
        return Ok(false);
    }

    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    let res = sqlx::query(
        "UPDATE outbox_events
         SET status = 'PUBLISHED', published_at = NOW()
         WHERE org_id = $1 AND id = $2 AND status = 'PROCESSING'",
    )
    .bind(org_id)
    .bind(event_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected() == 1)
}

/// Claims pending `outbox_events` ordered by `(created_at, branch_sequence)`,
/// publishes them to Redis Pub/Sub channels, and marks them `PUBLISHED`.
/// Per-event failures are isolated and recorded with backoff so the rest of the batch
/// continues (`AUDIT-P1-22` / `SA5-04`).
pub async fn run_outbox_relay_once(
    pool: &PgPool,
    redis: &ConnectionManager,
    batch_limit: i32,
) -> Result<usize, WorkerError> {
    let rows: Vec<(Uuid, Uuid, String, Uuid, String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, org_id, aggregate_type, aggregate_id, event_type, payload
         FROM fn_worker_claim_outbox_batch($1)",
    )
    .bind(batch_limit)
    .fetch_all(pool)
    .await?;

    let mut published = 0usize;
    for (event_id, org_id, aggregate_type, aggregate_id, event_type, payload) in rows {
        let event = ClaimedOutboxEvent {
            event_id,
            org_id,
            aggregate_type,
            aggregate_id,
            event_type,
            payload,
        };
        let event_id = event.event_id;
        let org_id = event.org_id;
        match process_outbox_event(pool, redis, event).await {
            Ok(true) => published += 1,
            Ok(false) => {}
            Err(err) => {
                tracing::error!(
                    %event_id,
                    %org_id,
                    error = %err,
                    "outbox event processing failed; continuing with remaining batch"
                );
            }
        }
    }

    Ok(published)
}

async fn write_lock_expired_outbox_fallback(
    pool: &PgPool,
    org_id: Uuid,
    branch_id: Uuid,
    node_uuid_path: &str,
    fencing_token: i64,
) -> Result<(), WorkerError> {
    let mut tx = begin_worker_org_tx(pool, org_id).await?;
    sqlx::query(
        "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, 'scene_branch', $2, 'NodeLockExpired', $3)",
    )
    .bind(org_id)
    .bind(branch_id)
    .bind(serde_json::json!({
        "org_id": org_id,
        "branch_id": branch_id,
        "node_uuid_path": node_uuid_path,
        "fencing_token": fencing_token as u64,
    }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Scans `idx_partial_node_locks_expires` (every 3s), releases expired node leases,
/// and publishes binary `NodeLockExpired` frames to Redis Pub/Sub. Publish failures are
/// logged and persisted as a fallback `outbox_events` row (`SA5-15`).
pub async fn run_lock_reaper_once(
    pool: &PgPool,
    redis: &ConnectionManager,
) -> Result<usize, WorkerError> {
    let expired: Vec<(Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT org_id, branch_id, node_id, fencing_token
         FROM fn_worker_reap_expired_node_locks()",
    )
    .fetch_all(pool)
    .await?;

    let count = expired.len();
    let mut rconn = redis.clone();

    for (org_id, branch_id, node_uuid_path, fencing_token) in expired {
        let evt = WsEvent::NodeLockExpired {
            branch_id,
            node_uuid_path: node_uuid_path.clone(),
            fencing_token: fencing_token as u64,
        };
        let payload = match serde_json::to_vec(&evt) {
            Ok(payload) => payload,
            Err(err) => {
                tracing::error!(
                    %org_id,
                    %branch_id,
                    node = %node_uuid_path,
                    error = %err,
                    "failed to serialize NodeLockExpired event"
                );
                continue;
            }
        };
        let frame = match WsFrame::new_reliable(
            WsMessageType::NodeLockExpired,
            fencing_token as u64,
            0,
            0,
            payload,
            false,
        ) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::error!(
                    %org_id,
                    %branch_id,
                    node = %node_uuid_path,
                    error = %err,
                    "failed to build NodeLockExpired frame"
                );
                continue;
            }
        };
        let wire = match encode_frame(&frame) {
            Ok(wire) => wire,
            Err(err) => {
                tracing::error!(
                    %org_id,
                    %branch_id,
                    node = %node_uuid_path,
                    error = %err,
                    "failed to encode NodeLockExpired frame"
                );
                continue;
            }
        };
        let channel = format!("tessera:branch:{branch_id}:durable");
        let publish_res: redis::RedisResult<i64> = rconn.publish(channel, wire).await;
        if let Err(err) = publish_res {
            tracing::error!(
                %org_id,
                %branch_id,
                node = %node_uuid_path,
                error = %err,
                "lock reaper Redis publish failed; writing outbox fallback"
            );
            if let Err(db_err) = write_lock_expired_outbox_fallback(
                pool,
                org_id,
                branch_id,
                &node_uuid_path,
                fencing_token,
            )
            .await
            {
                tracing::error!(
                    %org_id,
                    %branch_id,
                    node = %node_uuid_path,
                    error = %db_err,
                    "failed to persist NodeLockExpired outbox fallback"
                );
            }
        }
    }

    Ok(count)
}

#[derive(Debug, Clone)]
pub struct AuditCheckpointCreated {
    pub org_id: Uuid,
    pub start_chain_sequence: i64,
    pub end_chain_sequence: i64,
    pub merkle_root: String,
    pub worm_object_key: String,
}

async fn acquire_checkpoint_advisory_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
) -> Result<(), WorkerError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('audit_checkpoint:' || $1::text))")
        .bind(org_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Checkpoints a single organization without holding a database transaction across the
/// slow S3 WORM PUT: read range + release tx -> WORM PUT -> short tx with advisory lock
/// and `ON CONFLICT DO NOTHING` insert checking `rows_affected() == 1` (`SA5-11`).
async fn checkpoint_org_once(
    pool: &PgPool,
    s3: &WorkerS3Client,
    signing_key: &SigningKey,
    kms_key_id: &str,
    org_id: Uuid,
    last_cp_seq: i64,
) -> Result<Option<AuditCheckpointCreated>, WorkerError> {
    // Phase 1: read uncheckpointed events under tenant RLS + per-org advisory lock.
    let mut read_tx = begin_worker_org_tx(pool, org_id).await?;
    acquire_checkpoint_advisory_lock(&mut read_tx, org_id).await?;
    let events: Vec<(i64, String)> = sqlx::query_as(
        "SELECT chain_sequence, event_hash
         FROM audit_logs
         WHERE org_id = $1 AND chain_sequence > $2
         ORDER BY chain_sequence ASC
         LIMIT 500",
    )
    .bind(org_id)
    .bind(last_cp_seq)
    .fetch_all(&mut *read_tx)
    .await?;

    let Some(first) = events.first() else {
        read_tx.commit().await?;
        return Ok(None);
    };
    let Some(last) = events.last() else {
        read_tx.commit().await?;
        return Ok(None);
    };
    let start_seq = first.0;
    let end_seq = last.0;
    let event_count = events.len() as i32;
    let leaf_hashes: Vec<String> = events.iter().map(|(_, h)| h.trim().to_string()).collect();
    let merkle_root = compute_merkle_root_hex(&leaf_hashes);

    let (_signature_payload, signature_b64) =
        sign_worm_checkpoint(signing_key, org_id, start_seq, end_seq, &merkle_root);

    let worm_object_key = format!(
        "{}/checkpoints/seq_{:012}_{:012}.json",
        org_id, start_seq, end_seq
    );
    let anchor_doc = serde_json::to_vec_pretty(&serde_json::json!({
        "org_id": org_id,
        "start_chain_sequence": start_seq,
        "end_chain_sequence": end_seq,
        "event_count": event_count,
        "merkle_root": merkle_root,
        "kms_key_id": kms_key_id,
        "signature_b64": signature_b64,
    }))
    .map_err(|e| WorkerError::Internal(e.to_string()))?;

    // Release the read transaction (and advisory xact lock) BEFORE the S3 PUT.
    read_tx.commit().await?;

    // Phase 2: archive signed anchor to WORM with COMPLIANCE retention outside any DB tx.
    let worm_version_id = s3
        .put_object_with_worm_retention(
            &s3.buckets.worm,
            &worm_object_key,
            anchor_doc,
            "application/json",
            WORM_DEFAULT_RETENTION_DAYS,
        )
        .await?;

    // Phase 3: short tx with advisory lock + idempotent insert.
    let mut insert_tx = begin_worker_org_tx(pool, org_id).await?;
    acquire_checkpoint_advisory_lock(&mut insert_tx, org_id).await?;
    let inserted = sqlx::query(
        "INSERT INTO audit_hash_checkpoints (
            org_id, start_chain_sequence, end_chain_sequence, event_count,
            merkle_root, kms_key_id, signature_b64,
            worm_bucket, worm_object_key, worm_version_id
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        ON CONFLICT (org_id, start_chain_sequence, end_chain_sequence) DO NOTHING",
    )
    .bind(org_id)
    .bind(start_seq)
    .bind(end_seq)
    .bind(event_count)
    .bind(&merkle_root)
    .bind(kms_key_id)
    .bind(&signature_b64)
    .bind(&s3.buckets.worm)
    .bind(&worm_object_key)
    .bind(&worm_version_id)
    .execute(&mut *insert_tx)
    .await?;
    insert_tx.commit().await?;

    if inserted.rows_affected() != 1 {
        tracing::warn!(
            %org_id,
            start_seq,
            end_seq,
            "audit checkpoint already recorded by concurrent worker; skipping duplicate"
        );
        return Ok(None);
    }

    Ok(Some(AuditCheckpointCreated {
        org_id,
        start_chain_sequence: start_seq,
        end_chain_sequence: end_seq,
        merkle_root,
        worm_object_key,
    }))
}

/// Computes per-organization SHA-256 Merkle Roots over uncheckpointed `audit_logs`,
/// signs each domain-separated root with Ed25519, archives the canonical JSON proof into
/// `MINIO_BUCKET_WORM` with Object Lock retention, and records the anchor in
/// `audit_hash_checkpoints`. Per-org errors are isolated (`SA5-11`).
pub async fn run_audit_checkpointer_once(
    pool: &PgPool,
    s3: &WorkerS3Client,
    signing_key: &SigningKey,
    kms_key_id: &str,
) -> Result<Vec<AuditCheckpointCreated>, WorkerError> {
    let orgs: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "SELECT org_id, last_checkpointed_seq, head_chain_sequence
         FROM fn_worker_list_orgs_needing_audit_checkpoint()",
    )
    .fetch_all(pool)
    .await?;

    let mut created = Vec::new();
    for (org_id, last_cp_seq, _head_seq) in orgs {
        match checkpoint_org_once(pool, s3, signing_key, kms_key_id, org_id, last_cp_seq).await {
            Ok(Some(cp)) => created.push(cp),
            Ok(None) => {}
            Err(err) => {
                tracing::error!(
                    %org_id,
                    error = %err,
                    "audit checkpoint failed for org; continuing remaining orgs"
                );
            }
        }
    }

    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::pkcs8::EncodePrivateKey;

    #[test]
    fn worm_signing_key_fails_fast_in_production_when_missing() {
        assert!(load_worm_signing_key_from_values(true, None).is_err());
        assert!(load_worm_signing_key_from_values(true, Some("   ")).is_err());
    }

    #[test]
    fn worm_signing_key_parses_pkcs8_pem_and_hex_and_uses_deterministic_dev_fallback() {
        let k1 = load_worm_signing_key_from_values(false, None).expect("dev fallback 1");
        let k2 = load_worm_signing_key_from_values(false, None).expect("dev fallback 2");
        assert_eq!(k1.to_bytes(), k2.to_bytes());

        let seed = [0x24u8; 32];
        let expected = SigningKey::from_bytes(&seed);
        let hex_seed = hex::encode(seed);
        assert_eq!(
            load_worm_signing_key_from_values(true, Some(&hex_seed))
                .unwrap()
                .to_bytes(),
            expected.to_bytes()
        );

        let der = expected.to_pkcs8_der().expect("encode pkcs8 der");
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_bytes());
        let escaped_pem = format!(
            "-----BEGIN PRIVATE KEY-----\\n{b64}\\n-----END PRIVATE KEY-----"
        );
        assert_eq!(
            load_worm_signing_key_from_values(true, Some(&escaped_pem))
                .unwrap()
                .to_bytes(),
            expected.to_bytes()
        );
    }

    #[test]
    fn release_build_key_resolution_fails_closed_unless_explicit_dev_opt_in() {
        // Release build without key fails closed.
        assert!(load_worm_signing_key_with_policy(false, true, false, None).is_err());
        // Even production + explicit dev opt-in stays fail-closed.
        assert!(load_worm_signing_key_with_policy(true, false, true, None).is_err());
        // Release non-production with explicit opt-in can still use the dev key.
        assert!(load_worm_signing_key_with_policy(false, true, true, None).is_ok());
        // Debug non-production keeps deterministic dev fallback.
        assert!(load_worm_signing_key_with_policy(false, false, false, None).is_ok());
    }

    #[test]
    fn worm_signature_domain_separation_changes_with_org_and_start_sequence() {
        let signing_key = SigningKey::from_bytes(&[0x33u8; 32]);
        let org_a = Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let org_b = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        let root = "a".repeat(64);

        let (payload_a, sig_a) =
            sign_worm_checkpoint(&signing_key, org_a, 1, 10, &root);
        let (payload_org_b, sig_org_b) =
            sign_worm_checkpoint(&signing_key, org_b, 1, 10, &root);
        let (payload_start_2, sig_start_2) =
            sign_worm_checkpoint(&signing_key, org_a, 2, 10, &root);
        let (payload_end_20, sig_end_20) =
            sign_worm_checkpoint(&signing_key, org_a, 1, 20, &root);
        let (payload_again, sig_again) =
            sign_worm_checkpoint(&signing_key, org_a, 1, 10, &root);

        assert_eq!(
            payload_a,
            format!("tessera-worm-v1:{org_a}:1:10:{root}")
        );
        assert_ne!(payload_a, payload_org_b);
        assert_ne!(payload_org_b, payload_start_2);
        assert_ne!(payload_start_2, payload_end_20);
        assert_ne!(sig_a, sig_org_b);
        assert_ne!(sig_a, sig_start_2);
        assert_ne!(sig_a, sig_end_20);
        assert_eq!(payload_a, payload_again);
        assert_eq!(sig_a, sig_again);

        // Signature verifies against the domain-separated payload, NOT raw merkle_root.
        let signature = ed25519_dalek::Signature::from_slice(
            &base64::engine::general_purpose::STANDARD
                .decode(&sig_a)
                .unwrap(),
        )
        .unwrap();
        assert!(signing_key.verify(payload_a.as_bytes(), &signature).is_ok());
        assert!(signing_key.verify(root.as_bytes(), &signature).is_err());
    }

    #[test]
    fn merkle_root_handles_empty_single_and_odd_leaf_counts() {
        assert_eq!(compute_merkle_root_hex(&[]), "0".repeat(64));

        let one = ["a".repeat(64)];
        assert_eq!(compute_merkle_root_hex(&one).len(), 64);

        let two = ["a".repeat(64), "b".repeat(64)];
        let three = ["a".repeat(64), "b".repeat(64), "c".repeat(64)];
        let root_two = compute_merkle_root_hex(&two);
        let root_three = compute_merkle_root_hex(&three);
        assert_eq!(root_two.len(), 64);
        assert_eq!(root_three.len(), 64);
        assert_ne!(root_three, root_two);
    }
}
