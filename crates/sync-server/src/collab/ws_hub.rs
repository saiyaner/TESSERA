//! Durable `Yrs` CRDT Hub, 11-Step Mutation Pipeline, Ephemeral Cursor Broadcast,
//! Redis Pub/Sub Fan-Out, and Binary WebSocket Framing (`AC-01`, `AC-08`, `AC-10`).

use crate::collab::locks::{
    acquire_node_lock, list_active_node_locks, release_node_lock, renew_node_lock,
    validate_node_operations_in_tx,
};
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::resilience::{BroadcastBackpressure, RetryConfig};
use crate::AppState;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::response::IntoResponse;
use base64::Engine as _;
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shared_protocol::rest::BranchSnapshotResponse;
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, AcquireNodeLockRequest, FrameAck, NodeLockProof,
    ReleaseNodeLockRequest, RenewNodeLockRequest, ReplayFromSequence, WsEvent, WsFrame,
    WsMessageType,
};
use sqlx::PgPool;
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, mpsc, OnceCell};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

/// GLB binary container magic (`"glTF"` in little-endian) — strictly forbidden over WebSocket.
const GLB_MAGIC_BYTES: &[u8; 4] = b"glTF";

/// 4-byte prefix identifying echo-suppressing Redis Pub/Sub envelopes (`"TENV"` + 16-byte instance UUID).
const PUBSUB_ENVELOPE_MAGIC: &[u8; 4] = b"TENV";
const PUBSUB_ENVELOPE_HEADER_LEN: usize = 20;

fn wrap_pubsub_envelope(instance_id: Uuid, wire_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PUBSUB_ENVELOPE_HEADER_LEN + wire_bytes.len());
    out.extend_from_slice(PUBSUB_ENVELOPE_MAGIC);
    out.extend_from_slice(instance_id.as_bytes());
    out.extend_from_slice(wire_bytes);
    out
}

fn unwrap_pubsub_envelope(self_instance_id: Uuid, raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() >= PUBSUB_ENVELOPE_HEADER_LEN && &raw[..4] == PUBSUB_ENVELOPE_MAGIC {
        if &raw[4..20] == self_instance_id.as_bytes() {
            return None; // drop self-originated echo
        }
        return Some(raw[PUBSUB_ENVELOPE_HEADER_LEN..].to_vec());
    }
    // Raw binary frame published by external producers (e.g. `asset-worker` Lock Reaper)
    Some(raw.to_vec())
}

/// Result returned after executing the 11-step durable CRDT mutation pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrdtCommitResult {
    pub branch_sequence: u64,
    pub idempotent_replay: bool,
    pub ack: FrameAck,
}

/// Historical delta entry returned by `replay_from_sequence`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayDelta {
    pub branch_sequence: u64,
    pub client_op_id: Uuid,
    pub payload_hash: String,
    pub update_bytes: Vec<u8>,
}

/// Per-branch collaborative room maintaining the authoritative in-memory `yrs::Doc`
/// and local fan-out broadcast channel.
pub struct BranchRoom {
    pub doc: RwLock<Doc>,
    pub tx: broadcast::Sender<Vec<u8>>,
    pub rehydrated: OnceCell<()>,
    pub pubsub_started: OnceCell<()>,
    /// Tracks broadcast channel backpressure (dropped frames due to full buffer).
    pub backpressure: BroadcastBackpressure,
}

impl BranchRoom {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            doc: RwLock::new(Doc::new()),
            tx,
            rehydrated: OnceCell::new(),
            pubsub_started: OnceCell::new(),
            backpressure: BroadcastBackpressure::default(),
        }
    }

    /// Encodes the room's full `Yrs::Doc` state as a v1 binary update snapshot.
    pub fn encode_full_state_v1(&self) -> Vec<u8> {
        let doc = self.doc.read().expect("yrs doc lock");
        let txn = doc.transact();
        txn.encode_state_as_update_v1(&StateVector::default())
    }
}

/// Multi-branch WebSocket + Yrs CRDT Hub backed by PostgreSQL & Redis Pub/Sub.
#[derive(Clone)]
pub struct WsHub {
    rooms: Arc<DashMap<Uuid, Arc<BranchRoom>>>,
    redis: ConnectionManager,
    redis_url: Option<String>,
    instance_id: Uuid,
}

impl WsHub {
    pub fn new(redis: ConnectionManager) -> Self {
        Self {
            rooms: Arc::new(DashMap::new()),
            redis,
            redis_url: None,
            instance_id: Uuid::new_v4(),
        }
    }

    /// Constructs a `WsHub` with active Redis Pub/Sub fan-out subscriptions per branch.
    pub fn new_with_pubsub(redis: ConnectionManager, redis_url: String) -> Self {
        Self {
            rooms: Arc::new(DashMap::new()),
            redis,
            redis_url: Some(redis_url),
            instance_id: Uuid::new_v4(),
        }
    }

    /// Ensures the branch room's authoritative `yrs::Doc` has been rehydrated from DB once.
    pub async fn ensure_rehydrated(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(), AppError> {
        let room = self.get_or_create_room(branch_id);
        room.rehydrated
            .get_or_try_init(|| async {
                self.rehydrate_branch_doc(pool, org_id, scene_id, branch_id, actor_id)
                    .await?;
                Ok::<(), AppError>(())
            })
            .await?;
        Ok(())
    }

    /// Spawns a background Redis Pub/Sub subscriber task for `branch_id` once per room
    /// when `redis_url` is configured, forwarding remote replica & worker events to `room.tx`.
    pub async fn ensure_pubsub_subscriber(&self, branch_id: Uuid) {
        let Some(redis_url) = self.redis_url.clone() else {
            return;
        };
        let room = self.get_or_create_room(branch_id);
        let room_tx = room.tx.clone();
        let instance_id = self.instance_id;
        let _ = room
            .pubsub_started
            .get_or_init(|| async move {
                tokio::spawn(async move {
                    let durable_ch = format!("tessera:branch:{branch_id}:durable");
                    let ephemeral_ch = format!("tessera:branch:{branch_id}:ephemeral");
                    let Ok(client) = redis::Client::open(redis_url) else {
                        tracing::warn!(%branch_id, "failed to open Redis client for branch Pub/Sub");
                        return;
                    };
                    let Ok(mut pubsub) = client.get_async_pubsub().await else {
                        tracing::warn!(%branch_id, "failed to open Redis Pub/Sub connection");
                        return;
                    };
                    if pubsub.subscribe(&[&durable_ch, &ephemeral_ch]).await.is_err() {
                        tracing::warn!(%branch_id, "failed to subscribe to branch Redis channels");
                        return;
                    }
                    let mut stream = pubsub.on_message();
                    while let Some(msg) = stream.next().await {
                        if let Some(frame_bytes) =
                            unwrap_pubsub_envelope(instance_id, msg.get_payload_bytes())
                        {
                            let _ = room_tx.send(frame_bytes);
                        }
                    }
                });
            })
            .await;
    }

    /// Encodes and broadcasts a durable `WsEvent` to local room subscribers and Redis Pub/Sub.
    pub async fn publish_durable_event(
        &self,
        branch_id: Uuid,
        message_type: WsMessageType,
        message_id: u64,
        branch_sequence: u64,
        event: &WsEvent,
    ) {
        let Ok(payload) = serde_json::to_vec(event) else {
            return;
        };
        let Ok(frame) =
            WsFrame::new_reliable(message_type, message_id, 0, branch_sequence, payload, false)
        else {
            return;
        };
        let Ok(wire_bytes) = encode_frame(&frame) else {
            return;
        };
        let room = self.get_or_create_room(branch_id);
        let _ = room.tx.send(wire_bytes.clone());

        let mut conn = self.redis.clone();
        let channel = format!("tessera:branch:{branch_id}:durable");
        let enveloped = wrap_pubsub_envelope(self.instance_id, &wire_bytes);
        let _: Result<i64, _> = conn.publish(channel, enveloped).await;
    }

    /// Returns a bootstrap snapshot containing the rehydrated Yrs full state (Base64),
    /// current `head_snapshot_id`, `branch_sequence`, and all active node locks.
    pub async fn build_snapshot_response(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<BranchSnapshotResponse, AppError> {
        let (scene_id, head_snapshot_id, branch_sequence) = {
            let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
            let row: Option<(Uuid, Option<Uuid>, i64)> = sqlx::query_as(
                "SELECT scene_id, head_snapshot_id, last_crdt_sequence
                 FROM scene_branches
                 WHERE org_id = $1 AND id = $2",
            )
            .bind(org_id)
            .bind(branch_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            row.ok_or_else(|| AppError::NotFound(format!("branch {branch_id} not found")))?
        };

        self.ensure_rehydrated(pool, org_id, scene_id, branch_id, actor_id)
            .await?;
        let room = self.get_or_create_room(branch_id);
        let state_bytes = room.encode_full_state_v1();
        let active_locks = list_active_node_locks(pool, org_id, scene_id, branch_id, actor_id).await?;

        Ok(BranchSnapshotResponse {
            branch_id,
            head_snapshot_id,
            branch_sequence: branch_sequence.max(0) as u64,
            state_update_b64: base64::engine::general_purpose::STANDARD.encode(&state_bytes),
            active_locks,
        })
    }

    /// Returns (or lazily initializes) the room for `branch_id`.
    pub fn get_or_create_room(&self, branch_id: Uuid) -> Arc<BranchRoom> {
        self.rooms
            .entry(branch_id)
            .or_insert_with(|| Arc::new(BranchRoom::new()))
            .clone()
    }

    /// Rejects raw binary GLB payloads on WebSocket frames (`FR-02` / `WORKFLOW §1.1`).
    pub fn reject_raw_glb_payload(bytes: &[u8]) -> Result<(), AppError> {
        if bytes.len() >= 4 && &bytes[..4] == GLB_MAGIC_BYTES {
            return Err(AppError::BadRequest {
                code: "ERR_BINARY_GLB_FORBIDDEN_ON_WS",
                message: "raw GLB binary uploads are forbidden over WebSocket; use presigned S3 multipart upload".into(),
            });
        }
        Ok(())
    }

    /// Ephemeral path (`CursorMovement` 30–60 Hz): zero DB writes, immediate room
    /// broadcast + Redis Pub/Sub fan-out.
    pub async fn handle_ephemeral_frame(
        &self,
        branch_id: Uuid,
        frame: &WsFrame,
    ) -> Result<(), AppError> {
        Self::reject_raw_glb_payload(&frame.payload)?;
        if (frame.header.flags & frame_flags::EPHEMERAL) == 0 {
            return Err(AppError::BadRequest {
                code: "ERR_EXPECTED_EPHEMERAL_FRAME",
                message: "expected EPHEMERAL flag on ephemeral path".into(),
            });
        }
        let encoded = encode_frame(frame).map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_WS_FRAME",
            message: e.to_string(),
        })?;

        let room = self.get_or_create_room(branch_id);
        room.backpressure.record_attempt();
        if room.tx.send(encoded.clone()).is_err() {
            room.backpressure.record_dropped();
            tracing::warn!(branch_id = %branch_id, "ephemeral frame dropped — broadcast buffer full");
        }

        // Fan-out via Redis Pub/Sub with retry logic.
        let channel = format!("tessera:branch:{branch_id}:ephemeral");
        let enveloped = wrap_pubsub_envelope(self.instance_id, &encoded);
        let retry_config = RetryConfig::default();
        let _: Result<i64, _> = retry_config
            .execute_async(|| async {
                let mut conn = self.redis.clone();
                let n = redis::AsyncCommands::publish(&mut conn, &channel, &enveloped).await
                    .map_err(|e| format!("redis publish failed: {e}"))?;
                Ok::<i64, String>(n)
            })
            .await;
        Ok(())
    }

    /// Executes the 11-step durable `CrdtUpdate` mutation pipeline (`AC-01`, `AC-08`, `AC-10`):
    ///
    /// 1. Reject raw GLB payload & verify `payload_hash == sha256(update_bytes)` + valid Yrs update.
    /// 2. Open tenant-scoped DB transaction (`SET LOCAL app.current_org_id`, `app.current_user_id`).
    /// 3. Lock `scene_branches` row (`FOR UPDATE`) & assert `is_release_locked = FALSE`.
    /// 4. Validate all `NodeLockProof`s via `validate_node_operations_in_tx` (exact 5-point match).
    /// 5. Check `(branch_id, client_op_id)` + `payload_hash` in `crdt_update_log`:
    ///    - Matching hash -> return idempotent ACK with original `branch_sequence`.
    ///    - Mismatched hash -> reject `409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH`.
    /// 6. Increment `scene_branches.last_crdt_sequence` atomically.
    /// 7. Insert durable row into `crdt_update_log`.
    /// 8. Insert `CrdtUpdateCommitted` event into `outbox_events`.
    /// 9. Commit PostgreSQL transaction.
    /// 10. Apply decoded `yrs::Update` into in-memory `BranchRoom`'s `yrs::Doc`.
    /// 11. Build `FrameAck` for sender and fan-out binary frame via room + Redis Pub/Sub.
    #[allow(clippy::too_many_arguments)]
    pub async fn process_crdt_update(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
        session_id: Uuid,
        message_id: u64,
        client_op_id: Uuid,
        payload_hash: &str,
        update_bytes: &[u8],
        lock_proofs: &[NodeLockProof],
    ) -> Result<CrdtCommitResult, AppError> {
        // Step 1: Reject raw GLB + verify SHA-256 payload_hash + validate Yrs v1 binary update
        Self::reject_raw_glb_payload(update_bytes)?;

        let computed_hash = hex::encode(Sha256::digest(update_bytes));
        if computed_hash != payload_hash.to_ascii_lowercase() {
            return Err(AppError::BadRequest {
                code: "ERR_PAYLOAD_HASH_MISMATCH",
                message: format!(
                    "declared payload_hash '{}' does not match actual SHA-256 '{}'",
                    payload_hash, computed_hash
                ),
            });
        }

        // Validate Yrs v1 binary update synchronously and drop `!Send` Update before any `.await`
        let _ = Update::decode_v1(update_bytes).map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_YRS_UPDATE",
            message: format!("failed to decode Yrs v1 update: {e}"),
        })?;

        // Step 2: Tenant-scoped DB transaction
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

        // Step 3: Lock branch & check is_release_locked = FALSE
        let branch_row: Option<(bool, i64)> = sqlx::query_as(
            "SELECT is_release_locked, last_crdt_sequence
             FROM scene_branches
             WHERE org_id = $1 AND scene_id = $2 AND id = $3
             FOR UPDATE",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some((is_locked, _current_seq)) = branch_row else {
            return Err(AppError::NotFound(format!("branch {branch_id} not found")));
        };
        if is_locked {
            return Err(AppError::Conflict {
                code: "ERR_BRANCH_RELEASE_LOCKED",
                message: format!("branch {branch_id} is release-locked; CRDT writes forbidden"),
            });
        }

        // Step 4: Exact-match node lock validation (lexicographical FOR UPDATE)
        validate_node_operations_in_tx(
            &mut tx,
            org_id,
            scene_id,
            branch_id,
            actor_id,
            session_id,
            lock_proofs,
        )
        .await?;

        // Step 5: Idempotency check on (branch_id, client_op_id) + payload_hash
        let existing_op: Option<(i64, String)> = sqlx::query_as(
            "SELECT branch_sequence, payload_hash
             FROM crdt_update_log
             WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND client_op_id = $4",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(client_op_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((existing_seq, existing_hash)) = existing_op {
            if existing_hash.trim() == computed_hash {
                tx.commit().await?;
                let seq = existing_seq as u64;
                return Ok(CrdtCommitResult {
                    branch_sequence: seq,
                    idempotent_replay: true,
                    ack: FrameAck {
                        acked_message_id: message_id,
                        client_op_id: Some(client_op_id),
                        branch_sequence: seq,
                        accepted: true,
                        error_code: None,
                    },
                });
            }
            return Err(AppError::Conflict {
                code: "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH",
                message: format!(
                    "client_op_id {} was previously committed with a different payload_hash",
                    client_op_id
                ),
            });
        }

        // Step 6: Increment `scene_branches.last_crdt_sequence`
        let (next_seq_i64,): (i64,) = sqlx::query_as(
            "UPDATE scene_branches
             SET last_crdt_sequence = last_crdt_sequence + 1,
                 updated_at = NOW()
             WHERE org_id = $1 AND scene_id = $2 AND id = $3
             RETURNING last_crdt_sequence",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .fetch_one(&mut *tx)
        .await?;
        let next_seq = next_seq_i64 as u64;

        // Step 7: Insert durable record into `crdt_update_log`
        let proofs_json = serde_json::to_value(lock_proofs)
            .map_err(|e| AppError::Internal(format!("serialize lock proofs: {e}")))?;

        sqlx::query(
            "INSERT INTO crdt_update_log (
                org_id, scene_id, branch_id, branch_sequence,
                client_op_id, payload_hash, update_payload,
                actor_user_id, actor_session_id, fencing_tokens
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(next_seq_i64)
        .bind(client_op_id)
        .bind(&computed_hash)
        .bind(update_bytes)
        .bind(actor_id)
        .bind(session_id)
        .bind(&proofs_json)
        .execute(&mut *tx)
        .await?;

        // Step 8: Insert outbox event
        sqlx::query(
            "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
             VALUES ($1, 'scene_branch', $2, 'CrdtUpdateCommitted', $3)",
        )
        .bind(org_id)
        .bind(branch_id)
        .bind(serde_json::json!({
            "branch_id": branch_id,
            "branch_sequence": next_seq,
            "client_op_id": client_op_id,
            "payload_hash": computed_hash,
            "actor_user_id": actor_id,
        }))
        .execute(&mut *tx)
        .await?;

        // Step 9: Commit PostgreSQL transaction
        tx.commit().await?;

        // Step 10: Apply update to authoritative in-memory Yrs::Doc (no `.await` while `!Send` Update is live)
        let room = self.get_or_create_room(branch_id);
        {
            let decoded_update = Update::decode_v1(update_bytes).map_err(|e| {
                AppError::Internal(format!("re-decode validated Yrs update: {e}"))
            })?;
            let doc = room.doc.write().expect("yrs doc write lock");
            let mut ytxn = doc.transact_mut();
            ytxn.apply_update(decoded_update)
                .map_err(|e| AppError::Internal(format!("apply Yrs update: {e}")))?;
        }

        // Step 11: Build ACK & fan-out binary frame via local room + Redis Pub/Sub
        let broadcast_event = WsEvent::CrdtUpdate {
            branch_id,
            client_op_id,
            payload_hash: computed_hash,
            update_bytes: update_bytes.to_vec(),
            lock_proofs: lock_proofs.to_vec(),
        };
        let event_payload = serde_json::to_vec(&broadcast_event)
            .map_err(|e| AppError::Internal(format!("serialize crdt broadcast: {e}")))?;

        if let Ok(broadcast_frame) = WsFrame::new_reliable(
            WsMessageType::CrdtUpdate,
            message_id,
            0,
            next_seq,
            event_payload,
            false,
        ) {
            if let Ok(wire_bytes) = encode_frame(&broadcast_frame) {
                room.backpressure.record_attempt();
                if room.tx.send(wire_bytes.clone()).is_err() {
                    room.backpressure.record_dropped();
                    tracing::warn!(branch_id = %branch_id, "durable frame dropped — broadcast buffer full");
                }

                // Fan-out via Redis Pub/Sub with retry.
                let channel = format!("tessera:branch:{branch_id}:durable");
                let enveloped = wrap_pubsub_envelope(self.instance_id, &wire_bytes);
                let retry_config = RetryConfig::default();
                let _: Result<i64, _> = retry_config
                    .execute_async(|| async {
                        let mut conn = self.redis.clone();
                        let n = redis::AsyncCommands::publish(&mut conn, &channel, &enveloped).await
                            .map_err(|e| format!("redis publish failed: {e}"))?;
                        Ok::<i64, String>(n)
                    })
                    .await;
            }
        }

        Ok(CrdtCommitResult {
            branch_sequence: next_seq,
            idempotent_replay: false,
            ack: FrameAck {
                acked_message_id: message_id,
                client_op_id: Some(client_op_id),
                branch_sequence: next_seq,
                accepted: true,
                error_code: None,
            },
        })
    }

    /// Reconstructs a branch's authoritative in-memory `yrs::Doc` after a `sync-server`
    /// restart by loading the latest `crdt_snapshots` row and replaying all subsequent
    /// durable `crdt_update_log` entries ordered by `branch_sequence ASC` (`AC-07`).
    pub async fn rehydrate_branch_doc(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(u64, usize), AppError> {
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

        let latest_snap: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT branch_sequence, snapshot_payload
             FROM crdt_snapshots
             WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3
             ORDER BY branch_sequence DESC, created_at DESC
             LIMIT 1",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .fetch_optional(&mut *tx)
        .await?;

        let snap_seq = latest_snap.as_ref().map(|(s, _)| *s).unwrap_or(0);

        let deltas: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT branch_sequence, update_payload
             FROM crdt_update_log
             WHERE org_id = $1
               AND scene_id = $2
               AND branch_id = $3
               AND branch_sequence > $4
             ORDER BY branch_sequence ASC",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(snap_seq)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        let room = self.get_or_create_room(branch_id);
        let mut highest_seq = snap_seq as u64;
        let delta_count = deltas.len();

        {
            let doc = room.doc.write().expect("yrs doc write lock");
            let mut ytxn = doc.transact_mut();
            if let Some((_, snap_bytes)) = latest_snap {
                if !snap_bytes.is_empty() {
                    let upd = Update::decode_v1(&snap_bytes).map_err(|e| {
                        AppError::Internal(format!("rehydrate decode snapshot: {e}"))
                    })?;
                    ytxn.apply_update(upd)
                        .map_err(|e| AppError::Internal(format!("rehydrate apply snapshot: {e}")))?;
                }
            }
            for (seq, update_bytes) in deltas {
                let upd = Update::decode_v1(&update_bytes).map_err(|e| {
                    AppError::Internal(format!("rehydrate decode delta seq {seq}: {e}"))
                })?;
                ytxn.apply_update(upd)
                    .map_err(|e| AppError::Internal(format!("rehydrate apply delta seq {seq}: {e}")))?;
                highest_seq = highest_seq.max(seq as u64);
            }
        }

        Ok((highest_seq, delta_count))
    }

    /// Reconnect catch-up (`ReplayFromSequence`): returns all durable updates strictly
    /// after `last_acked_branch_sequence` ordered by `branch_sequence ASC` (`AC-08`).
    pub async fn replay_from_sequence(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        actor_id: Uuid,
        req: &ReplayFromSequence,
    ) -> Result<Vec<ReplayDelta>, AppError> {
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

        let rows: Vec<(i64, Uuid, String, Vec<u8>)> = sqlx::query_as(
            "SELECT branch_sequence, client_op_id, payload_hash, update_payload
             FROM crdt_update_log
             WHERE org_id = $1
               AND scene_id = $2
               AND branch_id = $3
               AND branch_sequence > $4
             ORDER BY branch_sequence ASC",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(req.branch_id)
        .bind(req.last_acked_branch_sequence as i64)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(|(seq, op_id, hash, bytes)| ReplayDelta {
                branch_sequence: seq as u64,
                client_op_id: op_id,
                payload_hash: hash.trim().to_string(),
                update_bytes: bytes,
            })
            .collect())
    }

    /// Gracefully shuts down the WebSocket hub.
    /// Logs all active branch rooms before dropping them.
    pub async fn shutdown(&self) {
        let room_count = self.rooms.len();
        if room_count > 0 {
            tracing::info!(room_count, "draining branch rooms");
            for entry in self.rooms.iter() {
                let branch_id = *entry.key();
                tracing::info!(%branch_id, "branch room drained");
            }
        }
        // DashMap entries are automatically dropped when Arc drops.
        // Broadcast channels will be closed once all receivers drop.
        tracing::info!("WsHub shutdown complete");
    }
}

#[derive(Debug, Deserialize)]
pub struct WsUpgradeQuery {
    pub ticket: String,
}

/// `GET /ws/v1/branches/{branch_id}?ticket=<one-time-30s-ticket>`
pub async fn ws_branch_handler(
    ws: WebSocketUpgrade,
    Path(branch_id): Path<Uuid>,
    Query(query): Query<WsUpgradeQuery>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, AppError> {
    let ticket_payload = state.auth.consume_ws_ticket(&query.ticket).await?;
    if ticket_payload.branch_id != branch_id {
        return Err(AppError::Forbidden {
            code: "ERR_WS_TICKET_BRANCH_MISMATCH",
            message: "WebSocket ticket does not match requested branch_id".into(),
        });
    }

    // Resolve scene_id once under RLS
    let mut tx = begin_tenant_tx(&state.db, ticket_payload.org_id, ticket_payload.user_id).await?;
    let (scene_id,): (Uuid,) = sqlx::query_as(
        "SELECT scene_id FROM scene_branches WHERE org_id = $1 AND id = $2",
    )
    .bind(ticket_payload.org_id)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    // Rehydrate authoritative Yrs::Doc once before upgrading so errors surface cleanly
    state
        .ws_hub
        .ensure_rehydrated(
            &state.db,
            ticket_payload.org_id,
            scene_id,
            branch_id,
            ticket_payload.user_id,
        )
        .await?;

    Ok(ws.on_upgrade(move |socket| {
        handle_ws_connection(
            socket,
            state,
            ticket_payload.org_id,
            scene_id,
            branch_id,
            ticket_payload.user_id,
            ticket_payload.session_id,
            ticket_payload.display_name,
        )
    }))
}

fn send_ack(direct_tx: &mpsc::UnboundedSender<Vec<u8>>, ack: &FrameAck, correlation_id: u64) {
    let Ok(payload) = serde_json::to_vec(ack) else {
        return;
    };
    if let Ok(frame) =
        WsFrame::new_reliable(WsMessageType::FrameAck, ack.acked_message_id, correlation_id, ack.branch_sequence, payload, false)
    {
        if let Ok(wire) = encode_frame(&frame) {
            let _ = direct_tx.send(wire);
        }
    }
}

fn send_direct_event(
    direct_tx: &mpsc::UnboundedSender<Vec<u8>>,
    message_type: WsMessageType,
    message_id: u64,
    branch_sequence: u64,
    event: &WsEvent,
) -> Result<(), String> {
    let payload = serde_json::to_vec(event).map_err(|e| e.to_string())?;
    let frame =
        WsFrame::new_reliable(message_type, message_id, 0, branch_sequence, payload, false)
            .map_err(|e| e.to_string())?;
    let wire = encode_frame(&frame).map_err(|e| e.to_string())?;
    let _ = direct_tx.send(wire);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_ws_connection(
    socket: WebSocket,
    state: AppState,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    user_id: Uuid,
    session_id: Uuid,
    display_name: String,
) {
    state.ws_hub.ensure_pubsub_subscriber(branch_id).await;
    let room = state.ws_hub.get_or_create_room(branch_id);
    let mut room_rx = room.tx.subscribe();
    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (mut ws_tx, mut ws_rx) = socket.split();

    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(direct_bytes) = direct_rx.recv() => {
                    if ws_tx.send(Message::Binary(direct_bytes.into())).await.is_err() {
                        break;
                    }
                }
                Ok(room_bytes) = room_rx.recv() => {
                    if ws_tx.send(Message::Binary(room_bytes.into())).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    // Presence join broadcast
    state
        .ws_hub
        .publish_durable_event(
            branch_id,
            WsMessageType::UserJoined,
            0,
            0,
            &WsEvent::UserJoined {
                branch_id,
                user_id,
                session_id,
                display_name,
            },
        )
        .await;

    while let Some(Ok(msg)) = ws_rx.next().await {
        if let Message::Binary(raw) = msg {
            if WsHub::reject_raw_glb_payload(&raw).is_err() {
                break;
            }
            let Ok(frame) = decode_frame(&raw) else {
                continue;
            };
            let msg_id = frame.header.message_id;

            match frame.header.message_type {
                WsMessageType::CursorMovement => {
                    let _ = state.ws_hub.handle_ephemeral_frame(branch_id, &frame).await;
                }
                WsMessageType::CrdtUpdate => {
                    if let Ok(WsEvent::CrdtUpdate {
                        client_op_id,
                        payload_hash,
                        update_bytes,
                        lock_proofs,
                        ..
                    }) = serde_json::from_slice::<WsEvent>(&frame.payload)
                    {
                        match state
                            .ws_hub
                            .process_crdt_update(
                                &state.db,
                                org_id,
                                scene_id,
                                branch_id,
                                user_id,
                                session_id,
                                msg_id,
                                client_op_id,
                                &payload_hash,
                                &update_bytes,
                                &lock_proofs,
                            )
                            .await
                        {
                            Ok(commit) => {
                                send_ack(&direct_tx, &commit.ack, frame.header.correlation_id);
                            }
                            Err(err) => {
                                send_ack(
                                    &direct_tx,
                                    &FrameAck {
                                        acked_message_id: msg_id,
                                        client_op_id: Some(client_op_id),
                                        branch_sequence: 0,
                                        accepted: false,
                                        error_code: Some(err.code().to_string()),
                                    },
                                    frame.header.correlation_id,
                                );
                            }
                        }
                    } else {
                        send_ack(
                            &direct_tx,
                            &FrameAck {
                                acked_message_id: msg_id,
                                client_op_id: None,
                                branch_sequence: 0,
                                accepted: false,
                                error_code: Some("ERR_INVALID_CRDT_EVENT".to_string()),
                            },
                            frame.header.correlation_id,
                        );
                    }
                }
                WsMessageType::AcquireNodeLock => {
                    match serde_json::from_slice::<AcquireNodeLockRequest>(&frame.payload) {
                        Ok(req) if req.branch_id == branch_id => {
                            match acquire_node_lock(
                                &state.db,
                                org_id,
                                scene_id,
                                branch_id,
                                &req.node_uuid_path,
                                user_id,
                                session_id,
                                req.acquire_request_id,
                            )
                            .await
                            {
                                Ok(lock) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: Some(req.acquire_request_id),
                                            branch_sequence: lock.fencing_token,
                                            accepted: true,
                                            error_code: None,
                                        },
                                        frame.header.correlation_id,
                                    );
                                    state
                                        .ws_hub
                                        .publish_durable_event(
                                            branch_id,
                                            WsMessageType::NodeLockAcquired,
                                            lock.fencing_token,
                                            0,
                                            &WsEvent::NodeLockAcquired {
                                                branch_id,
                                                node_uuid_path: lock.node_uuid_path,
                                                holder_user_id: lock.holder_user_id,
                                                holder_session_id: lock.holder_session_id,
                                                acquire_request_id: lock.acquire_request_id,
                                                fencing_token: lock.fencing_token,
                                                expires_at_epoch_ms: lock
                                                    .expires_at
                                                    .timestamp_millis()
                                                    .max(0)
                                                    as u64,
                                            },
                                        )
                                        .await;
                                }
                                Err(err) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: Some(req.acquire_request_id),
                                            branch_sequence: 0,
                                            accepted: false,
                                            error_code: Some(err.code().to_string()),
                                        },
                                        frame.header.correlation_id,
                                    );
                                }
                            }
                        }
                        _ => {
                            send_ack(
                                &direct_tx,
                                &FrameAck {
                                    acked_message_id: msg_id,
                                    client_op_id: None,
                                    branch_sequence: 0,
                                    accepted: false,
                                    error_code: Some("ERR_INVALID_LOCK_REQUEST".to_string()),
                                },
                                frame.header.correlation_id,
                            );
                        }
                    }
                }
                WsMessageType::RenewNodeLock => {
                    match serde_json::from_slice::<RenewNodeLockRequest>(&frame.payload) {
                        Ok(req) if req.branch_id == branch_id => {
                            match renew_node_lock(
                                &state.db,
                                org_id,
                                scene_id,
                                branch_id,
                                &req.node_uuid_path,
                                user_id,
                                session_id,
                                req.fencing_token,
                            )
                            .await
                            {
                                Ok(expires_at) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: None,
                                            branch_sequence: req.fencing_token,
                                            accepted: true,
                                            error_code: None,
                                        },
                                        frame.header.correlation_id,
                                    );
                                    state
                                        .ws_hub
                                        .publish_durable_event(
                                            branch_id,
                                            WsMessageType::NodeLockRenewed,
                                            req.fencing_token,
                                            0,
                                            &WsEvent::NodeLockRenewed {
                                                branch_id,
                                                node_uuid_path: req.node_uuid_path,
                                                fencing_token: req.fencing_token,
                                                expires_at_epoch_ms: expires_at
                                                    .timestamp_millis()
                                                    .max(0)
                                                    as u64,
                                            },
                                        )
                                        .await;
                                }
                                Err(err) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: None,
                                            branch_sequence: 0,
                                            accepted: false,
                                            error_code: Some(err.code().to_string()),
                                        },
                                        frame.header.correlation_id,
                                    );
                                }
                            }
                        }
                        _ => {
                            send_ack(
                                &direct_tx,
                                &FrameAck {
                                    acked_message_id: msg_id,
                                    client_op_id: None,
                                    branch_sequence: 0,
                                    accepted: false,
                                    error_code: Some("ERR_INVALID_LOCK_REQUEST".to_string()),
                                },
                                frame.header.correlation_id,
                            );
                        }
                    }
                }
                WsMessageType::ReleaseNodeLock => {
                    match serde_json::from_slice::<ReleaseNodeLockRequest>(&frame.payload) {
                        Ok(req) if req.branch_id == branch_id => {
                            match release_node_lock(
                                &state.db,
                                org_id,
                                scene_id,
                                branch_id,
                                &req.node_uuid_path,
                                user_id,
                                session_id,
                                req.fencing_token,
                            )
                            .await
                            {
                                Ok(()) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: None,
                                            branch_sequence: req.fencing_token,
                                            accepted: true,
                                            error_code: None,
                                        },
                                        frame.header.correlation_id,
                                    );
                                    state
                                        .ws_hub
                                        .publish_durable_event(
                                            branch_id,
                                            WsMessageType::NodeLockReleased,
                                            req.fencing_token,
                                            0,
                                            &WsEvent::NodeLockReleased {
                                                branch_id,
                                                node_uuid_path: req.node_uuid_path,
                                                fencing_token: req.fencing_token,
                                            },
                                        )
                                        .await;
                                }
                                Err(err) => {
                                    send_ack(
                                        &direct_tx,
                                        &FrameAck {
                                            acked_message_id: msg_id,
                                            client_op_id: None,
                                            branch_sequence: 0,
                                            accepted: false,
                                            error_code: Some(err.code().to_string()),
                                        },
                                        frame.header.correlation_id,
                                    );
                                }
                            }
                        }
                        _ => {
                            send_ack(
                                &direct_tx,
                                &FrameAck {
                                    acked_message_id: msg_id,
                                    client_op_id: None,
                                    branch_sequence: 0,
                                    accepted: false,
                                    error_code: Some("ERR_INVALID_LOCK_REQUEST".to_string()),
                                },
                                frame.header.correlation_id,
                            );
                        }
                    }
                }
                WsMessageType::ReplayFromSequence => {
                    match serde_json::from_slice::<ReplayFromSequence>(&frame.payload) {
                        Ok(req) if req.branch_id == branch_id => {
                            let mut highest_seq = req.last_acked_branch_sequence;
                            let mut replay_ok = true;

                            // When starting from sequence 0, send full rehydrated room state first
                            // if it fits inside the 256 KiB WS frame cap; otherwise advise REST snapshot bootstrap.
                            if req.last_acked_branch_sequence == 0 {
                                let full_state = room.encode_full_state_v1();
                                if !full_state.is_empty() {
                                    let sha = hex::encode(Sha256::digest(&full_state));
                                    let evt = WsEvent::CrdtUpdate {
                                        branch_id,
                                        client_op_id: Uuid::nil(),
                                        payload_hash: sha,
                                        update_bytes: full_state,
                                        lock_proofs: vec![],
                                    };
                                    if send_direct_event(
                                        &direct_tx,
                                        WsMessageType::CrdtUpdate,
                                        msg_id,
                                        0,
                                        &evt,
                                    )
                                    .is_err()
                                    {
                                        replay_ok = false;
                                        send_ack(
                                            &direct_tx,
                                            &FrameAck {
                                                acked_message_id: msg_id,
                                                client_op_id: None,
                                                branch_sequence: 0,
                                                accepted: false,
                                                error_code: Some("ERR_SNAPSHOT_TOO_LARGE_USE_REST".to_string()),
                                            },
                                            frame.header.correlation_id,
                                        );
                                    }
                                }
                            }

                            if replay_ok {
                                match state
                                    .ws_hub
                                    .replay_from_sequence(&state.db, org_id, scene_id, user_id, &req)
                                    .await
                                {
                                    Ok(deltas) => {
                                        for d in deltas {
                                            highest_seq = highest_seq.max(d.branch_sequence);
                                            let evt = WsEvent::CrdtUpdate {
                                                branch_id,
                                                client_op_id: d.client_op_id,
                                                payload_hash: d.payload_hash,
                                                update_bytes: d.update_bytes,
                                                lock_proofs: vec![],
                                            };
                                            let _ = send_direct_event(
                                                &direct_tx,
                                                WsMessageType::CrdtUpdate,
                                                msg_id,
                                                d.branch_sequence,
                                                &evt,
                                            );
                                        }
                                        if let Ok(locks) = list_active_node_locks(
                                            &state.db, org_id, scene_id, branch_id, user_id,
                                        )
                                        .await
                                        {
                                            for lock in locks {
                                                let evt = WsEvent::NodeLockAcquired {
                                                    branch_id,
                                                    node_uuid_path: lock.node_uuid_path,
                                                    holder_user_id: lock.holder_user_id,
                                                    holder_session_id: lock.holder_session_id,
                                                    acquire_request_id: Uuid::nil(),
                                                    fencing_token: lock.fencing_token,
                                                    expires_at_epoch_ms: lock
                                                        .expires_at
                                                        .timestamp_millis()
                                                        .max(0)
                                                        as u64,
                                                };
                                                let _ = send_direct_event(
                                                    &direct_tx,
                                                    WsMessageType::NodeLockAcquired,
                                                    lock.fencing_token,
                                                    highest_seq,
                                                    &evt,
                                                );
                                            }
                                        }
                                        send_ack(
                                            &direct_tx,
                                            &FrameAck {
                                                acked_message_id: msg_id,
                                                client_op_id: None,
                                                branch_sequence: highest_seq,
                                                accepted: true,
                                                error_code: None,
                                            },
                                            frame.header.correlation_id,
                                        );
                                    }
                                    Err(err) => {
                                        send_ack(
                                            &direct_tx,
                                            &FrameAck {
                                                acked_message_id: msg_id,
                                                client_op_id: None,
                                                branch_sequence: 0,
                                                accepted: false,
                                                error_code: Some(err.code().to_string()),
                                            },
                                            frame.header.correlation_id,
                                        );
                                    }
                                }
                            }
                        }
                        _ => {
                            send_ack(
                                &direct_tx,
                                &FrameAck {
                                    acked_message_id: msg_id,
                                    client_op_id: None,
                                    branch_sequence: 0,
                                    accepted: false,
                                    error_code: Some("ERR_INVALID_REPLAY_REQUEST".to_string()),
                                },
                                frame.header.correlation_id,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Presence leave broadcast
    state
        .ws_hub
        .publish_durable_event(
            branch_id,
            WsMessageType::UserLeft,
            0,
            0,
            &WsEvent::UserLeft {
                branch_id,
                user_id,
                session_id,
            },
        )
        .await;

    send_task.abort();
}
