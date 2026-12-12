//! Background Governance & Collaboration Relays:
//! - **Outbox Relay**: publishes ordered `outbox_events` to Redis/WebSocket.
//! - **Lock Reaper** (3s): expires stale `scene_node_locks` and broadcasts `NodeLockExpired`.
//! - **WORM Audit Checkpointer**: computes per-org SHA-256 Merkle Root, signs with Ed25519,
//!   archives to MinIO WORM bucket (`MINIO_BUCKET_WORM`), and records `audit_hash_checkpoints`.

use crate::error::WorkerError;
use crate::s3::WorkerS3Client;
use crate::worker::begin_worker_org_tx;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use sha2::{Digest, Sha256};
use shared_protocol::ws::{encode_frame, WsEvent, WsFrame, WsMessageType};
use sqlx::PgPool;
use uuid::Uuid;

pub const LOCK_REAPER_INTERVAL_SECONDS: u64 = 3;
pub const OUTBOX_RELAY_INTERVAL_MS: u64 = 1000;
pub const AUDIT_CHECKPOINT_INTERVAL_SECONDS: u64 = 15 * 60;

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

/// Claims pending `outbox_events` ordered by `(created_at, branch_sequence)`,
/// publishes them to Redis Pub/Sub channels, and marks them `PUBLISHED`.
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
    let mut rconn = redis.clone();

    for (event_id, org_id, aggregate_type, aggregate_id, event_type, payload) in rows {
        let envelope = serde_json::json!({
            "event_id": event_id,
            "org_id": org_id,
            "aggregate_type": aggregate_type,
            "aggregate_id": aggregate_id,
            "event_type": event_type,
            "payload": payload,
        });
        let raw = serde_json::to_string(&envelope)
            .map_err(|e| WorkerError::Internal(format!("serialize outbox envelope: {e}")))?;

        let channel = format!("tessera:org:{org_id}:outbox");
        let pub_res: Result<i64, _> = rconn.publish(&channel, &raw).await;

        let mut tx = begin_worker_org_tx(pool, org_id).await?;
        match pub_res {
            Ok(_) => {
                sqlx::query(
                    "UPDATE outbox_events
                     SET status = 'PUBLISHED', published_at = NOW()
                     WHERE org_id = $1 AND id = $2",
                )
                .bind(org_id)
                .bind(event_id)
                .execute(&mut *tx)
                .await?;
                published += 1;
            }
            Err(err) => {
                sqlx::query(
                    "UPDATE outbox_events
                     SET status = 'FAILED',
                         last_error = $1,
                         next_retry_at = NOW() + INTERVAL '10 seconds'
                     WHERE org_id = $2 AND id = $3",
                )
                .bind(err.to_string())
                .bind(org_id)
                .bind(event_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
    }

    Ok(published)
}

/// Scans `idx_partial_node_locks_expires` (every 3s), releases expired node leases,
/// and publishes binary `NodeLockExpired` frames to Redis Pub/Sub.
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

    for (_org_id, branch_id, node_uuid_path, fencing_token) in expired {
        let evt = WsEvent::NodeLockExpired {
            branch_id,
            node_uuid_path,
            fencing_token: fencing_token as u64,
        };
        if let Ok(payload) = serde_json::to_vec(&evt) {
            if let Ok(frame) = WsFrame::new_reliable(
                WsMessageType::NodeLockExpired,
                fencing_token as u64,
                0,
                0,
                payload,
                false,
            ) {
                if let Ok(wire) = encode_frame(&frame) {
                    let channel = format!("tessera:branch:{branch_id}:durable");
                    let _: Result<i64, _> = rconn.publish(channel, wire).await;
                }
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

/// Computes per-organization SHA-256 Merkle Roots over uncheckpointed `audit_logs`,
/// signs each root with Ed25519, archives the canonical JSON proof into `MINIO_BUCKET_WORM`,
/// and records the anchor in `audit_hash_checkpoints`.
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
        let mut tx = begin_worker_org_tx(pool, org_id).await?;
        let events: Vec<(i64, String)> = sqlx::query_as(
            "SELECT chain_sequence, event_hash
             FROM audit_logs
             WHERE org_id = $1 AND chain_sequence > $2
             ORDER BY chain_sequence ASC
             LIMIT 500",
        )
        .bind(org_id)
        .bind(last_cp_seq)
        .fetch_all(&mut *tx)
        .await?;

        if events.is_empty() {
            tx.commit().await?;
            continue;
        }

        let start_seq = events.first().unwrap().0;
        let end_seq = events.last().unwrap().0;
        let event_count = events.len() as i32;
        let leaf_hashes: Vec<String> = events.iter().map(|(_, h)| h.trim().to_string()).collect();
        let merkle_root = compute_merkle_root_hex(&leaf_hashes);

        let sig = signing_key.sign(merkle_root.as_bytes());
        let signature_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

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

        let worm_version_id = s3
            .put_object(&s3.buckets.worm, &worm_object_key, anchor_doc, "application/json")
            .await?;

        sqlx::query(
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
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        created.push(AuditCheckpointCreated {
            org_id,
            start_chain_sequence: start_seq,
            end_chain_sequence: end_seq,
            merkle_root,
            worm_object_key,
        });
    }

    Ok(created)
}
