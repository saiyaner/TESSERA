//! Durable `Yrs` CRDT Hub, 11-Step Mutation Pipeline, Ephemeral Cursor Broadcast,
//! Redis Pub/Sub Fan-Out, and Binary WebSocket Framing (`AC-01`, `AC-08`, `AC-10`).

use crate::auth::JwtClaims;
use crate::collab::locks::{
    acquire_node_lock, list_active_node_locks, release_node_lock, renew_node_lock,
    validate_node_operations_with_touched_in_tx,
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
use shared_protocol::rest::{
    BranchSnapshotResponse, OrgRole, ReviewStatus, WorkspaceRole,
};
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, AcquireNodeLockRequest, FrameAck, NodeLockProof,
    ReleaseNodeLockRequest, RenewNodeLockRequest, ReplayFromSequence, WsEvent, WsFrame,
    WsMessageType, MAX_FRAME_BYTES,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use uuid::Uuid;
use yrs::types::ToJson;
use yrs::updates::decoder::{Decode, Decoder, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Any, Doc, Map, Out, ReadTxn, StateVector, Transact, Update};

/// GLB binary container magic (`"glTF"` in little-endian) — strictly forbidden over WebSocket.
const GLB_MAGIC_BYTES: &[u8; 4] = b"glTF";

/// 4-byte prefix identifying echo-suppressing Redis Pub/Sub envelopes (`"TENV"` + 16-byte instance UUID).
const PUBSUB_ENVELOPE_MAGIC: &[u8; 4] = b"TENV";
const PUBSUB_ENVELOPE_HEADER_LEN: usize = 20;

/// Maximum accepted JSON payload size for an ephemeral `CursorMovement` frame (2 KiB).
pub const MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES: usize = 2048;

/// Maximum number of `ReplayFromSequence` deltas returned per request.
pub const REPLAY_PAGE_LIMIT: i64 = 500;

/// Maximum number of cursor frames accepted per connection per second.
pub const MAX_CURSOR_FRAMES_PER_SECOND: u32 = 60;

/// Write a `PERIODIC` compaction snapshot every N committed CRDT updates.
pub const PERIODIC_SNAPSHOT_INTERVAL: u64 = 50;

fn wrap_pubsub_envelope(instance_id: Uuid, wire_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PUBSUB_ENVELOPE_HEADER_LEN + wire_bytes.len());
    out.extend_from_slice(PUBSUB_ENVELOPE_MAGIC);
    out.extend_from_slice(instance_id.as_bytes());
    out.extend_from_slice(wire_bytes);
    out
}

fn unwrap_pubsub_envelope(
    self_instance_id: Uuid,
    raw: &[u8],
) -> Result<Option<&[u8]>, AppError> {
    let max_enveloped_len = MAX_FRAME_BYTES + PUBSUB_ENVELOPE_HEADER_LEN;
    if raw.len() > max_enveloped_len {
        return Err(AppError::PayloadTooLarge {
            code: "ERR_PUBSUB_PAYLOAD_TOO_LARGE",
            message: format!(
                "Redis Pub/Sub payload {} bytes exceeds hard cap {max_enveloped_len}",
                raw.len()
            ),
        });
    }
    if raw.len() >= 4 && &raw[..4] == PUBSUB_ENVELOPE_MAGIC {
        if raw.len() < PUBSUB_ENVELOPE_HEADER_LEN {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_PUBSUB_ENVELOPE",
                message: format!(
                    "truncated Redis Pub/Sub envelope: {} bytes < {PUBSUB_ENVELOPE_HEADER_LEN}",
                    raw.len()
                ),
            });
        }
        if &raw[4..20] == self_instance_id.as_bytes() {
            return Ok(None); // drop self-originated echo
        }
        let frame_bytes = &raw[PUBSUB_ENVELOPE_HEADER_LEN..];
        if frame_bytes.len() > MAX_FRAME_BYTES {
            return Err(AppError::PayloadTooLarge {
                code: "ERR_PUBSUB_PAYLOAD_TOO_LARGE",
                message: format!(
                    "Redis Pub/Sub enveloped frame {} bytes exceeds hard cap {MAX_FRAME_BYTES}",
                    frame_bytes.len()
                ),
            });
        }
        return Ok(Some(frame_bytes));
    }
    if raw.len() > MAX_FRAME_BYTES {
        return Err(AppError::PayloadTooLarge {
            code: "ERR_PUBSUB_PAYLOAD_TOO_LARGE",
            message: format!(
                "raw Redis Pub/Sub frame {} bytes exceeds hard cap {MAX_FRAME_BYTES}",
                raw.len()
            ),
        });
    }
    Ok(Some(raw))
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

/// Materialized authoritative branch state loaded from `crdt_snapshots` +
/// `crdt_update_log` inside a caller's DB transaction.
pub struct MaterializedBranchState {
    pub doc: Doc,
    pub base_snapshot_id: Option<Uuid>,
    pub branch_sequence: u64,
    pub state_vector: Vec<u8>,
    pub full_state_v1: Vec<u8>,
    pub payload_sha256: String,
    pub delta_count: usize,
}

/// Loads latest `crdt_snapshots` (verifying `payload_sha256`!) + all
/// `crdt_update_log` deltas with `branch_sequence > snap_seq` inside `tx`
/// into a fresh `yrs::Doc`. Never misses live WS deltas (`AUDIT-P0-04`).
pub async fn materialize_branch_doc_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
) -> Result<MaterializedBranchState, AppError> {
    let latest_snap: Option<(Uuid, i64, Vec<u8>, String)> = sqlx::query_as(
        "SELECT id, branch_sequence, snapshot_payload, payload_sha256
         FROM crdt_snapshots
         WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3
         ORDER BY branch_sequence DESC, created_at DESC
         LIMIT 1",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_optional(&mut **tx)
    .await?;

    let (base_snapshot_id, snap_seq, snap_payload) = match latest_snap {
        Some((id, seq, payload, declared_sha)) => {
            let computed_sha = hex::encode(Sha256::digest(&payload));
            if !declared_sha.trim().eq_ignore_ascii_case(&computed_sha) {
                return Err(AppError::Internal(format!(
                    "crdt snapshot {id} payload_sha256 mismatch (declared '{}', computed '{}')",
                    declared_sha.trim(),
                    computed_sha
                )));
            }
            (Some(id), seq, Some(payload))
        }
        None => (None, 0, None),
    };

    let deltas: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT branch_sequence, payload_hash, update_payload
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
    .fetch_all(&mut **tx)
    .await?;

    let doc = Doc::new();
    let mut highest_seq = snap_seq.max(0) as u64;
    let delta_count = deltas.len();
    {
        let mut ytxn = doc.transact_mut();
        if let Some(payload) = snap_payload {
            if !payload.is_empty() {
                let upd = Update::decode_v1(&payload)
                    .map_err(|e| AppError::Internal(format!("decode crdt snapshot: {e}")))?;
                ytxn.apply_update(upd)
                    .map_err(|e| AppError::Internal(format!("apply crdt snapshot: {e}")))?;
            }
        }
        for (seq, declared_hash, update_bytes) in &deltas {
            let computed_hash = hex::encode(Sha256::digest(update_bytes));
            if !declared_hash.trim().eq_ignore_ascii_case(&computed_hash) {
                return Err(AppError::Internal(format!(
                    "crdt delta seq {seq} payload_hash mismatch (declared '{}', computed '{}')",
                    declared_hash.trim(),
                    computed_hash
                )));
            }
            let upd = Update::decode_v1(update_bytes).map_err(|e| {
                AppError::Internal(format!("decode crdt delta seq {seq}: {e}"))
            })?;
            ytxn.apply_update(upd).map_err(|e| {
                AppError::Internal(format!("apply crdt delta seq {seq}: {e}"))
            })?;
            highest_seq = highest_seq.max((*seq).max(0) as u64);
        }
    }

    let (state_vector, full_state_v1) = {
        let read = doc.transact();
        (
            read.state_vector().encode_v1(),
            read.encode_state_as_update_v1(&StateVector::default()),
        )
    };
    let payload_sha256 = hex::encode(Sha256::digest(&full_state_v1));

    Ok(MaterializedBranchState {
        doc,
        base_snapshot_id,
        branch_sequence: highest_seq,
        state_vector,
        full_state_v1,
        payload_sha256,
        delta_count,
    })
}

fn doc_from_update_bytes(bytes: &[u8]) -> Result<Doc, AppError> {
    let doc = Doc::new();
    if !bytes.is_empty() {
        let upd = decode_yrs_update_v1_strict(bytes)
            .map_err(|e| AppError::Internal(format!("decode authoritative branch state: {e}")))?;
        let mut txn = doc.transact_mut();
        txn.apply_update(upd)
            .map_err(|e| AppError::Internal(format!("apply authoritative branch state: {e}")))?;
    }
    Ok(doc)
}

/// Canonical, injective JSON projection of a [`yrs::Any`] value used to compare
/// `scene.nodes` snapshots before and after an update.
///
/// Every `Any` variant carries an explicit type tag (and raw numeric/Buffer
/// payloads) so distinct values — including non-JSON `Buffer`, `Undefined`,
/// non-finite `Number` bit patterns, and `BigInt` — can never collapse to the
/// same JSON value and hide a locked-node mutation (`AC-01`).
fn any_to_canonical_json(value: &Any) -> serde_json::Value {
    match value {
        Any::Null => serde_json::json!(["null"]),
        Any::Undefined => serde_json::json!(["undefined"]),
        Any::Bool(b) => serde_json::json!(["bool", b]),
        Any::Number(n) => serde_json::json!(["number", n.to_bits()]),
        Any::BigInt(i) => serde_json::json!(["bigint", i.to_string()]),
        Any::String(s) => serde_json::json!(["string", s.as_ref()]),
        Any::Buffer(buf) => serde_json::json!(["buffer", hex::encode(buf.as_ref())]),
        Any::Array(items) => serde_json::json!([
            "array",
            items
                .iter()
                .map(any_to_canonical_json)
                .collect::<Vec<serde_json::Value>>()
        ]),
        Any::Map(map) => {
            let mut entries: Vec<(&str, serde_json::Value)> = map
                .iter()
                .map(|(k, v)| (k.as_ref(), any_to_canonical_json(v)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            serde_json::json!(["map", entries])
        }
    }
}

fn snapshot_scene_nodes(doc: &Doc) -> BTreeMap<String, String> {
    let txn = doc.transact();
    let mut out = BTreeMap::new();
    let Some(root) = txn.get_map("scene") else {
        return out;
    };
    let Some(Out::YMap(nodes)) = root.get(&txn, "nodes") else {
        return out;
    };
    for (key, value) in nodes.iter(&txn) {
        let any = value.to_json(&txn);
        let canonical = serde_json::to_string(&any_to_canonical_json(&any))
            .unwrap_or_else(|_| String::new());
        out.insert(key.to_string(), canonical);
    }
    out
}

/// Strictly decodes a Yrs v1 update, rejecting malformed or trailing-garbage bytes (`AC-01`).
fn decode_yrs_update_v1_strict(bytes: &[u8]) -> Result<Update, String> {
    let mut decoder = DecoderV1::from(bytes);
    let update = Update::decode(&mut decoder).map_err(|e| e.to_string())?;
    let trailing_len = decoder
        .read_to_end()
        .map_err(|e| e.to_string())?
        .len();
    if trailing_len != 0 {
        return Err(format!(
            "{trailing_len} trailing byte(s) after Yrs v1 update"
        ));
    }
    Ok(update)
}

/// Derives the exact set of `scene.nodes` keys added, removed, or modified by
/// `update_bytes` relative to `base_doc`. Non-node edits (e.g. `scene.environment`)
/// yield an empty set (`AUDIT-P0-03`).
pub fn extract_touched_node_paths(
    base_doc: &Doc,
    update_bytes: &[u8],
) -> Result<BTreeSet<String>, AppError> {
    let base_state = {
        let txn = base_doc.transact();
        txn.encode_state_as_update_v1(&StateVector::default())
    };

    let temp = Doc::new();
    if !base_state.is_empty() {
        let base_update = Update::decode_v1(&base_state)
            .map_err(|e| AppError::Internal(format!("clone base Yrs state: {e}")))?;
        let mut txn = temp.transact_mut();
        txn.apply_update(base_update)
            .map_err(|e| AppError::Internal(format!("apply base Yrs state: {e}")))?;
    }

    let before = snapshot_scene_nodes(&temp);

    let update = decode_yrs_update_v1_strict(update_bytes).map_err(|e| AppError::BadRequest {
        code: "ERR_INVALID_YRS_UPDATE",
        message: format!("failed to decode Yrs v1 update: {e}"),
    })?;
    {
        let mut txn = temp.transact_mut();
        txn.apply_update(update).map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_YRS_UPDATE",
            message: format!("failed to apply Yrs v1 update: {e}"),
        })?;
    }

    let after = snapshot_scene_nodes(&temp);
    let mut touched = BTreeSet::new();
    for key in before.keys().chain(after.keys()) {
        if before.get(key) != after.get(key) {
            touched.insert(key.clone());
        }
    }
    Ok(touched)
}

/// Inner mutable state of a `BranchRoom` protected by a single lock so the
/// authoritative `Doc` and its `applied_sequence` / `epoch` / `rehydrated` flags
/// always move together.
pub struct RoomDocState {
    pub doc: Doc,
    pub applied_sequence: u64,
    pub rehydrated: bool,
    pub epoch: u64,
    pub last_active_at: Instant,
}

impl Deref for RoomDocState {
    type Target = Doc;

    fn deref(&self) -> &Self::Target {
        &self.doc
    }
}

impl DerefMut for RoomDocState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.doc
    }
}

struct PubSubSupervisor {
    cancel_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
    has_catch_up: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteFrameOutcome {
    Forward,
    Ignored,
    GapDetected { expected: u64, received: u64 },
    /// Non-reload `BranchUpdated` catch-up signal with `branch_sequence > applied_sequence`.
    /// The room must catch up from PostgreSQL without forcing clients into a full reload.
    CatchUpNeeded { target_sequence: u64 },
}

#[derive(Debug)]
enum PubSubRoute {
    Forward(Vec<u8>),
    Ignored,
    GapDetected { expected: u64, received: u64 },
    CatchUpNeeded { target_sequence: u64 },
}

#[derive(Debug, Clone)]
struct PubSubCatchUpContext {
    pool: PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    actor_id: Uuid,
}

#[derive(Debug, Clone)]
struct BranchDurableMeta {
    head_snapshot_id: Option<Uuid>,
    branch_sequence: u64,
    review_status: ReviewStatus,
    is_release_locked: bool,
}

#[derive(Debug, Clone)]
struct BranchReplayMetadata {
    meta: BranchDurableMeta,
    snapshot_epoch_gap: bool,
}

fn parse_review_status_db(raw: &str) -> ReviewStatus {
    match raw {
        "QA_GATE" => ReviewStatus::QaGate,
        "CLIENT_REVIEW" => ReviewStatus::ClientReview,
        "APPROVED" => ReviewStatus::Approved,
        "REJECTED" => ReviewStatus::Rejected,
        _ => ReviewStatus::Wip,
    }
}

/// Per-branch collaborative room maintaining the authoritative in-memory `yrs::Doc`
/// and local fan-out broadcast channel.
pub struct BranchRoom {
    /// Authoritative doc + synchronized metadata. Named `doc` for compatibility with
    /// existing callers; `RoomDocState` derefs to `yrs::Doc`.
    pub doc: RwLock<RoomDocState>,
    pub tx: broadcast::Sender<Vec<u8>>,
    rehydrate_lock: Mutex<()>,
    pubsub: Mutex<Option<PubSubSupervisor>>,
    active_subscribers: AtomicUsize,
    /// Tracks broadcast channel backpressure (dropped frames due to full buffer).
    pub backpressure: BroadcastBackpressure,
}

impl BranchRoom {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            doc: RwLock::new(RoomDocState {
                doc: Doc::new(),
                applied_sequence: 0,
                rehydrated: false,
                epoch: 0,
                last_active_at: Instant::now(),
            }),
            tx,
            rehydrate_lock: Mutex::new(()),
            pubsub: Mutex::new(None),
            active_subscribers: AtomicUsize::new(0),
            backpressure: BroadcastBackpressure::default(),
        }
    }

    /// Encodes the room's full `Yrs::Doc` state as a v1 binary update snapshot.
    pub fn encode_full_state_v1(&self) -> Vec<u8> {
        let state = self.doc.read().unwrap_or_else(|p| p.into_inner());
        let txn = state.doc.transact();
        txn.encode_state_as_update_v1(&StateVector::default())
    }

    /// Atomically reads the full state bytes and the matching `applied_sequence`.
    pub fn encode_full_state_and_sequence(&self) -> (Vec<u8>, u64) {
        let state = self.doc.read().unwrap_or_else(|p| p.into_inner());
        let txn = state.doc.transact();
        let bytes = txn.encode_state_as_update_v1(&StateVector::default());
        (bytes, state.applied_sequence)
    }

    /// Atomically captures the state vector, full state, and sequence under one lock.
    pub fn encode_snapshot_bundle(&self) -> (Vec<u8>, Vec<u8>, u64) {
        let state = self.doc.read().unwrap_or_else(|p| p.into_inner());
        let txn = state.doc.transact();
        (
            txn.state_vector().encode_v1(),
            txn.encode_state_as_update_v1(&StateVector::default()),
            state.applied_sequence,
        )
    }

    pub fn applied_sequence(&self) -> u64 {
        self.doc
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .applied_sequence
    }

    pub fn epoch(&self) -> u64 {
        self.doc
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .epoch
    }

    pub fn is_rehydrated(&self) -> bool {
        self.doc
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .rehydrated
    }

    pub fn active_subscriber_count(&self) -> usize {
        self.active_subscribers.load(Ordering::Acquire)
    }

    fn mark_subscriber_joined(&self) {
        self.active_subscribers.fetch_add(1, Ordering::AcqRel);
        self.touch_last_active();
    }

    fn mark_subscriber_left(&self) {
        self.active_subscribers.fetch_sub(1, Ordering::AcqRel);
        self.touch_last_active();
    }

    fn touch_last_active(&self) {
        let mut state = self.doc.write().unwrap_or_else(|p| p.into_inner());
        state.last_active_at = Instant::now();
    }

    /// Replaces the in-memory doc from a full authoritative state update,
    /// advancing `applied_sequence` and `epoch` atomically (`AUDIT-P0-06`).
    pub fn replace_doc_from_update(
        &self,
        authoritative_state_v1: &[u8],
        new_branch_sequence: u64,
    ) -> Result<(), AppError> {
        let doc = doc_from_update_bytes(authoritative_state_v1)?;
        self.swap_doc(doc, new_branch_sequence, true);
        Ok(())
    }

    fn swap_doc(&self, new_doc: Doc, new_branch_sequence: u64, rehydrated: bool) {
        let mut state = self.doc.write().unwrap_or_else(|p| p.into_inner());
        state.doc = new_doc;
        state.applied_sequence = new_branch_sequence;
        state.rehydrated = rehydrated;
        state.epoch = state.epoch.wrapping_add(1);
        state.last_active_at = Instant::now();
    }

    /// Marks the room as requiring a fresh DB rehydration on next access.
    fn mark_needs_rehydrate(&self) {
        let mut state = self.doc.write().unwrap_or_else(|p| p.into_inner());
        state.rehydrated = false;
        state.last_active_at = Instant::now();
    }

    /// Returns true when the room has no active subscribers and has been idle for at least `max_idle`.
    pub fn is_idle(&self, max_idle: Duration) -> bool {
        if self.active_subscribers.load(Ordering::Acquire) != 0 {
            return false;
        }
        let state = self.doc.read().unwrap_or_else(|p| p.into_inner());
        state.last_active_at.elapsed() >= max_idle
    }

    async fn stop_pubsub(&self) {
        let mut guard = self.pubsub.lock().await;
        if let Some(supervisor) = guard.take() {
            let _ = supervisor.cancel_tx.send(true);
            supervisor.handle.abort();
        }
    }
}

impl Default for BranchRoom {
    fn default() -> Self {
        Self::new()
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

    /// Loads the authoritative branch metadata needed for replay/reload decisions and
    /// detects whether any snapshot/merge epoch after `cursor` is absent from
    /// `crdt_update_log` (e.g. `POST_MERGE` / `RELEASE_LOCK` snapshots).
    async fn load_branch_replay_metadata(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
        cursor: u64,
    ) -> Result<BranchReplayMetadata, AppError> {
        let meta = load_branch_durable_meta(pool, org_id, scene_id, branch_id, actor_id).await?;
        let cursor_i64 = replay_cursor_to_i64(cursor)?;
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
        let snapshot_epoch_gap: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM crdt_snapshots s
                WHERE s.org_id = $1
                  AND s.scene_id = $2
                  AND s.branch_id = $3
                  AND s.branch_sequence > $4
            )",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(cursor_i64)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(BranchReplayMetadata {
            meta,
            snapshot_epoch_gap,
        })
    }

    /// Returns (or lazily initializes) the room for `branch_id`.
    pub fn get_or_create_room(&self, branch_id: Uuid) -> Arc<BranchRoom> {
        self.rooms
            .entry(branch_id)
            .or_insert_with(|| Arc::new(BranchRoom::new()))
            .clone()
    }

    /// Ensures the branch room's authoritative `yrs::Doc` has been rehydrated from DB
    /// (and is invalidatable so merges/release locks can force reloads).
    pub async fn ensure_rehydrated(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(), AppError> {
        let room = self.get_or_create_room(branch_id);
        if room.is_rehydrated() {
            return Ok(());
        }
        let _guard = room.rehydrate_lock.lock().await;
        if room.is_rehydrated() {
            return Ok(());
        }
        self.rehydrate_branch_doc_inner(pool, org_id, scene_id, branch_id, actor_id)
            .await?;
        Ok(())
    }

    /// Forces the room to rehydrate from PostgreSQL on next access.
    pub async fn invalidate_branch_room(&self, branch_id: Uuid) {
        if let Some(room) = self.rooms.get(&branch_id) {
            room.mark_needs_rehydrate();
        }
    }

    /// Atomically replaces the in-memory `BranchRoom` doc with `authoritative_state_v1`
    /// at `new_branch_sequence` (advancing room epoch), AND broadcasts a durable
    /// `WsEvent::BranchUpdated { branch_id, head_snapshot_id, branch_sequence: new_branch_sequence,
    /// requires_full_reload: true, review_status, is_release_locked }` locally + via Redis
    /// Pub/Sub (`AUDIT-P0-06`).
    #[allow(clippy::too_many_arguments)]
    pub async fn reload_and_broadcast_branch_epoch(
        &self,
        branch_id: Uuid,
        head_snapshot_id: Option<Uuid>,
        new_branch_sequence: u64,
        authoritative_state_v1: &[u8],
        review_status: ReviewStatus,
        is_release_locked: bool,
    ) -> Result<(), AppError> {
        let room = self.get_or_create_room(branch_id);
        room.replace_doc_from_update(authoritative_state_v1, new_branch_sequence)?;

        let event = WsEvent::BranchUpdated {
            branch_id,
            head_snapshot_id,
            branch_sequence: new_branch_sequence,
            requires_full_reload: true,
            review_status,
            is_release_locked,
        };
        self.publish_durable_event(
            branch_id,
            WsMessageType::BranchUpdated,
            0,
            new_branch_sequence,
            &event,
        )
        .await;
        Ok(())
    }

    /// Spawns/supervises a background Redis Pub/Sub subscriber task for `branch_id`
    /// when `redis_url` is configured. The task reconnects with exponential backoff
    /// (`500ms..15s`) and is cancelled cleanly on room eviction / hub shutdown.
    pub async fn ensure_pubsub_subscriber(&self, branch_id: Uuid) {
        self.spawn_pubsub_supervisor(branch_id, None).await;
    }

    /// Spawns the branch Pub/Sub subscriber with tenant DB context so reconnects and
    /// sequence gaps trigger an authoritative DB catch-up/rehydration.
    pub async fn ensure_pubsub_subscriber_with_catchup(
        &self,
        branch_id: Uuid,
        pool: PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        actor_id: Uuid,
    ) {
        self.spawn_pubsub_supervisor(
            branch_id,
            Some(PubSubCatchUpContext {
                pool,
                org_id,
                scene_id,
                actor_id,
            }),
        )
        .await;
    }

    async fn spawn_pubsub_supervisor(
        &self,
        branch_id: Uuid,
        catch_up: Option<PubSubCatchUpContext>,
    ) {
        let Some(redis_url) = self.redis_url.clone() else {
            return;
        };
        let room = self.get_or_create_room(branch_id);
        let mut guard = room.pubsub.lock().await;
        let has_catch_up = catch_up.is_some();
        let needs_spawn = match guard.as_ref() {
            Some(supervisor) => {
                supervisor.handle.is_finished()
                    || (has_catch_up && !supervisor.has_catch_up)
            }
            None => true,
        };
        if !needs_spawn {
            return;
        }
        if let Some(old) = guard.take() {
            let _ = old.cancel_tx.send(true);
            old.handle.abort();
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let room_tx = room.tx.clone();
        let room_for_task = room.clone();
        let instance_id = self.instance_id;
        let handle = tokio::spawn(async move {
            run_pubsub_supervisor(
                branch_id,
                redis_url,
                instance_id,
                room_for_task,
                room_tx,
                catch_up,
                cancel_rx,
            )
            .await;
        });
        *guard = Some(PubSubSupervisor {
            cancel_tx,
            handle,
            has_catch_up,
        });
    }

    /// Evicts idle branch rooms (no active subscribers and last activity older than
    /// `max_idle`), cancelling each room's supervised Pub/Sub task. Returns eviction count.
    pub async fn evict_idle_rooms(&self, max_idle: Duration) -> usize {
        let candidates: Vec<Uuid> = self
            .rooms
            .iter()
            .filter(|entry| entry.value().is_idle(max_idle))
            .map(|entry| *entry.key())
            .collect();
        let mut evicted = 0;
        for branch_id in candidates {
            if let Some((_, room)) = self
                .rooms
                .remove_if(&branch_id, |_, candidate| candidate.is_idle(max_idle))
            {
                room.stop_pubsub().await;
                evicted += 1;
                tracing::info!(%branch_id, "evicted idle branch room");
            }
        }
        evicted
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
        let payload = match serde_json::to_vec(event) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::error!(
                    branch_id = %branch_id,
                    ?message_type,
                    error = %error,
                    "failed to serialize durable WS event"
                );
                return;
            }
        };
        let frame = match WsFrame::new_reliable(
            message_type,
            message_id,
            0,
            branch_sequence,
            payload,
            false,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                tracing::error!(
                    branch_id = %branch_id,
                    ?message_type,
                    error = %error,
                    "failed to build durable WS frame"
                );
                return;
            }
        };
        if let Err(error) = frame.header.validate_js_safe_u64_fields() {
            tracing::error!(
                branch_id = %branch_id,
                ?message_type,
                error = %error,
                "durable WS frame header exceeds JS safe integer boundary; refusing to broadcast"
            );
            return;
        }
        let wire_bytes = match encode_frame(&frame) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::error!(
                    branch_id = %branch_id,
                    ?message_type,
                    error = %error,
                    "failed to encode durable WS frame"
                );
                return;
            }
        };

        let room = self.get_or_create_room(branch_id);
        room.backpressure.record_attempt();
        let _ = room.tx.send(wire_bytes.clone());

        let mut conn = self.redis.clone();
        let channel = format!("tessera:branch:{branch_id}:durable");
        let enveloped = wrap_pubsub_envelope(self.instance_id, &wire_bytes);
        let publish_result: Result<i64, redis::RedisError> =
            conn.publish(channel, enveloped).await;
        if let Err(error) = publish_result {
            tracing::warn!(
                branch_id = %branch_id,
                ?message_type,
                branch_sequence,
                error = %error,
                "durable Redis Pub/Sub publish failed"
            );
        }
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
        let (scene_id, head_snapshot_id, db_last_sequence) = {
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
        let target_sequence = db_last_sequence.max(0) as u64;
        self.catch_up_room_to(
            pool,
            org_id,
            scene_id,
            branch_id,
            actor_id,
            &room,
            target_sequence,
        )
        .await?;

        let (state_bytes, applied_sequence) = room.encode_full_state_and_sequence();
        let active_locks =
            list_active_node_locks(pool, org_id, scene_id, branch_id, actor_id).await?;

        Ok(BranchSnapshotResponse {
            branch_id,
            head_snapshot_id,
            branch_sequence: applied_sequence,
            state_update_b64: base64::engine::general_purpose::STANDARD.encode(&state_bytes),
            active_locks,
        })
    }

    /// Returns a consistent full-state snapshot from the room after catching up to DB.
    pub async fn current_room_snapshot(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(Vec<u8>, u64), AppError> {
        let row: Option<(i64,)> = {
            let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
            let row = sqlx::query_as(
                "SELECT last_crdt_sequence
                 FROM scene_branches
                 WHERE org_id = $1 AND scene_id = $2 AND id = $3",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            row
        };
        let Some((last_seq,)) = row else {
            return Err(AppError::NotFound(format!("branch {branch_id} not found")));
        };

        self.ensure_rehydrated(pool, org_id, scene_id, branch_id, actor_id)
            .await?;
        let room = self.get_or_create_room(branch_id);
        self.catch_up_room_to(
            pool,
            org_id,
            scene_id,
            branch_id,
            actor_id,
            &room,
            last_seq.max(0) as u64,
        )
        .await?;
        Ok(room.encode_full_state_and_sequence())
    }

    /// If the in-memory room lags the DB `crdt_update_log`, replay missing deltas
    /// before any snapshot response is encoded (`SA3-09`).
    #[allow(clippy::too_many_arguments)]
    async fn catch_up_room_to(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
        room: &Arc<BranchRoom>,
        target_sequence: u64,
    ) -> Result<(), AppError> {
        catch_up_room_to_inner(
            pool,
            org_id,
            scene_id,
            branch_id,
            actor_id,
            room,
            target_sequence,
        )
        .await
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

    /// Validates an ephemeral cursor frame against the authenticated connection and
    /// returns a server-sanitized copy with `user_id`/`session_id` overwritten (`SA3-06`).
    pub fn validate_ephemeral_cursor_frame(
        connection_branch_id: Uuid,
        authenticated_user_id: Uuid,
        authenticated_session_id: Uuid,
        frame: &WsFrame,
    ) -> Result<WsFrame, AppError> {
        Self::reject_raw_glb_payload(&frame.payload)?;
        if frame.header.message_type != WsMessageType::CursorMovement {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_CURSOR_EVENT",
                message: "ephemeral path only accepts CursorMovement frames".into(),
            });
        }
        if frame.header.branch_sequence != 0 {
            return Err(AppError::BadRequest {
                code: "ERR_EPHEMERAL_SEQUENCE_NONZERO",
                message: "ephemeral cursor frames must carry branch_sequence = 0".into(),
            });
        }
        if frame.header.flags != frame_flags::EPHEMERAL {
            return Err(AppError::BadRequest {
                code: "ERR_EXPECTED_EPHEMERAL_FRAME",
                message: "expected exactly EPHEMERAL flag on ephemeral path".into(),
            });
        }
        if frame.payload.len() > MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES {
            return Err(AppError::PayloadTooLarge {
                code: "ERR_EPHEMERAL_PAYLOAD_TOO_LARGE",
                message: format!(
                    "ephemeral cursor payload {} bytes exceeds {} byte cap",
                    frame.payload.len(),
                    MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES
                ),
            });
        }

        let event: WsEvent = serde_json::from_slice(&frame.payload).map_err(|e| {
            AppError::BadRequest {
                code: "ERR_INVALID_CURSOR_EVENT",
                message: format!("invalid CursorMovement payload: {e}"),
            }
        })?;
        let WsEvent::CursorMovement {
            branch_id,
            position,
            target,
            ..
        } = event
        else {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_CURSOR_EVENT",
                message: "ephemeral payload must be a CursorMovement event".into(),
            });
        };
        if branch_id != connection_branch_id {
            return Err(AppError::Forbidden {
                code: "ERR_WS_TICKET_BRANCH_MISMATCH",
                message: "cursor branch_id does not match WebSocket connection branch".into(),
            });
        }

        // Server-stamped identity: clients can never spoof another user/session.
        let sanitized = WsEvent::CursorMovement {
            branch_id: connection_branch_id,
            user_id: authenticated_user_id,
            session_id: authenticated_session_id,
            position,
            target,
        };
        let payload = serde_json::to_vec(&sanitized).map_err(|e| {
            AppError::Internal(format!("serialize sanitized cursor event: {e}"))
        })?;
        WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            frame.header.message_id,
            frame.header.correlation_id,
            payload,
        )
        .map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_WS_FRAME",
            message: e.to_string(),
        })
    }

    /// Ephemeral path (`CursorMovement` 30–60 Hz): zero DB writes, immediate room
    /// broadcast + Redis Pub/Sub fan-out.
    pub async fn handle_ephemeral_frame(
        &self,
        branch_id: Uuid,
        frame: &WsFrame,
    ) -> Result<(), AppError> {
        Self::reject_raw_glb_payload(&frame.payload)?;
        if frame.header.message_type != WsMessageType::CursorMovement {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_CURSOR_EVENT",
                message: "ephemeral path only accepts CursorMovement frames".into(),
            });
        }
        if frame.header.flags != frame_flags::EPHEMERAL {
            return Err(AppError::BadRequest {
                code: "ERR_EXPECTED_EPHEMERAL_FRAME",
                message: "expected exactly EPHEMERAL flag on ephemeral path".into(),
            });
        }
        if frame.header.branch_sequence != 0 {
            return Err(AppError::BadRequest {
                code: "ERR_EPHEMERAL_SEQUENCE_NONZERO",
                message: "ephemeral cursor frames must carry branch_sequence = 0".into(),
            });
        }
        if frame.payload.len() > MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES {
            return Err(AppError::PayloadTooLarge {
                code: "ERR_EPHEMERAL_PAYLOAD_TOO_LARGE",
                message: "ephemeral cursor payload exceeds 2 KiB cap".into(),
            });
        }
        if let Err(err) = frame.header.validate_js_safe_u64_fields() {
            return Err(AppError::BadRequest {
                code: "ERR_INVALID_WS_FRAME",
                message: format!("ephemeral frame u64 header field exceeds JS safe boundary: {err}"),
            });
        }
        let encoded = encode_frame(frame).map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_WS_FRAME",
            message: e.to_string(),
        })?;

        let room = self.get_or_create_room(branch_id);
        room.backpressure.record_attempt();
        if room.tx.send(encoded.clone()).is_err() {
            // No local receivers is normal; broadcast buffer overflow is tracked separately.
            tracing::debug!(branch_id = %branch_id, "ephemeral frame had no local subscribers");
        }

        // Fan-out via Redis Pub/Sub with retry logic.
        let channel = format!("tessera:branch:{branch_id}:ephemeral");
        let enveloped = wrap_pubsub_envelope(self.instance_id, &encoded);
        let retry_config = RetryConfig::default();
        let publish_result = retry_config
            .execute_async(|| async {
                let mut conn = self.redis.clone();
                let n = conn.publish::<_, _, i64>(&channel, &enveloped)
                    .await
                    .map_err(|e| format!("redis publish failed: {e}"))?;
                Ok::<i64, String>(n)
            })
            .await;
        if let Err(error) = publish_result {
            tracing::warn!(
                branch_id = %branch_id,
                error = %error,
                "ephemeral Redis Pub/Sub publish failed after retries"
            );
        }
        Ok(())
    }

    /// Authenticated ephemeral cursor path used by the WebSocket connection handler.
    pub async fn handle_ephemeral_cursor_frame(
        &self,
        branch_id: Uuid,
        user_id: Uuid,
        session_id: Uuid,
        frame: &WsFrame,
    ) -> Result<(), AppError> {
        let sanitized =
            Self::validate_ephemeral_cursor_frame(branch_id, user_id, session_id, frame)?;
        self.handle_ephemeral_frame(branch_id, &sanitized).await
    }

    /// Executes the 11-step durable `CrdtUpdate` mutation pipeline (`AC-01`, `AC-08`, `AC-10`):
    ///
    /// 1. Reject raw GLB payload & verify `payload_hash == sha256(update_bytes)` + valid Yrs update.
    /// 2. Extract exact touched `scene.nodes` keys and open a tenant-scoped DB transaction.
    /// 3. Lock `scene_branches` row (`FOR UPDATE`) & assert `is_release_locked = FALSE`.
    /// 4. Check `(branch_id, client_op_id)` + `payload_hash` idempotency BEFORE lock proofs.
    /// 5. Validate all touched locked nodes AND all explicit `NodeLockProof`s (5-point exact match).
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
        decode_yrs_update_v1_strict(update_bytes).map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_YRS_UPDATE",
            message: format!("failed to decode Yrs v1 update: {e}"),
        })?;

        // Ensure we have an authoritative base doc; it is caught up to the
        // transaction's committed branch sequence before touched paths are derived.
        self.ensure_rehydrated(pool, org_id, scene_id, branch_id, actor_id)
            .await?;
        let room = self.get_or_create_room(branch_id);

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

        let Some((is_locked, current_seq)) = branch_row else {
            return Err(AppError::NotFound(format!("branch {branch_id} not found")));
        };
        if is_locked {
            return Err(AppError::Conflict {
                code: "ERR_BRANCH_RELEASE_LOCKED",
                message: format!("branch {branch_id} is release-locked; CRDT writes forbidden"),
            });
        }

        // Step 4: Idempotency check BEFORE lock validation so retries of already-committed
        // operations still succeed even after the 15s lock lease has expired (`SA3-15`).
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
                let seq = existing_seq.max(0) as u64;
                return Ok(CrdtCommitResult {
                    branch_sequence: seq,
                    idempotent_replay: true,
                    ack: FrameAck {
                        acked_message_id: message_id,
                        client_op_id: Some(client_op_id),
                        branch_sequence: seq,
                        accepted: true,
                        error_code: None,
                        fencing_token: None,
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

        // Step 4b: Catch the authoritative in-memory doc up to the branch sequence
        // locked in this transaction BEFORE deriving touched scene.nodes paths so a
        // stale room can never miss a locked-node edit and bypass AC-01.
        let committed_sequence = current_seq.max(0) as u64;
        if room.applied_sequence() < committed_sequence || !room.is_rehydrated() {
            self.catch_up_room_to(
                pool,
                org_id,
                scene_id,
                branch_id,
                actor_id,
                &room,
                committed_sequence,
            )
            .await?;
        }
        let touched_node_paths = {
            let state = room.doc.read().unwrap_or_else(|p| p.into_inner());
            extract_touched_node_paths(&state.doc, update_bytes)?
        };

        // Step 5: Lock validation bound to actually-mutated Yrs node paths + exact proofs
        validate_node_operations_with_touched_in_tx(
            &mut tx,
            org_id,
            scene_id,
            branch_id,
            actor_id,
            session_id,
            &touched_node_paths,
            lock_proofs,
        )
        .await?;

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
        let next_seq = next_seq_i64.max(0) as u64;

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

        // Catch up any remote deltas committed while this instance's room was behind
        // (e.g. missed Pub/Sub frame) before applying our new delta so no sequence is skipped.
        let pre_commit_sequence = current_seq.max(0) as u64;
        if room.applied_sequence() < pre_commit_sequence {
            if let Err(error) = self
                .catch_up_room_to(
                    pool,
                    org_id,
                    scene_id,
                    branch_id,
                    actor_id,
                    &room,
                    pre_commit_sequence,
                )
                .await
            {
                tracing::warn!(
                    branch_id = %branch_id,
                    pre_commit_sequence,
                    error = %error,
                    "failed to catch up branch room before applying local CRDT update"
                );
            }
        }

        // Step 10: Apply update to authoritative in-memory Yrs::Doc and capture periodic
        // compaction snapshot atomically while holding the room write lock.
        let periodic_snapshot = {
            let decoded_update = Update::decode_v1(update_bytes).map_err(|e| {
                AppError::BadRequest {
                    code: "ERR_INVALID_YRS_UPDATE",
                    message: format!("re-decode validated Yrs update: {e}"),
                }
            })?;
            let mut state = room.doc.write().unwrap_or_else(|p| p.into_inner());
            {
                let mut ytxn = state.doc.transact_mut();
                ytxn.apply_update(decoded_update)
                    .map_err(|e| AppError::Internal(format!("apply Yrs update: {e}")))?;
            }
            state.applied_sequence = state.applied_sequence.max(next_seq);
            state.last_active_at = Instant::now();

            if next_seq.is_multiple_of(PERIODIC_SNAPSHOT_INTERVAL)
                && state.applied_sequence == next_seq
            {
                let read = state.doc.transact();
                let state_vector = read.state_vector().encode_v1();
                let full_state = read.encode_state_as_update_v1(&StateVector::default());
                let payload_sha = hex::encode(Sha256::digest(&full_state));
                Some((state_vector, full_state, payload_sha))
            } else {
                None
            }
        };

        // Periodic compaction (`SA3-10`): write a PERIODIC snapshot and advance head_snapshot_id.
        if let Some((state_vector, full_state, payload_sha256)) = periodic_snapshot {
            self.write_periodic_snapshot(
                pool,
                org_id,
                scene_id,
                branch_id,
                actor_id,
                next_seq,
                state_vector,
                full_state,
                payload_sha256,
            )
            .await;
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

        let broadcast_frame = WsFrame::new_reliable(
            WsMessageType::CrdtUpdate,
            message_id,
            0,
            next_seq,
            event_payload,
            false,
        );
        match broadcast_frame {
            Ok(frame) => {
                if let Err(error) = frame.header.validate_js_safe_u64_fields() {
                    tracing::error!(
                        %branch_id,
                        message_id,
                        branch_sequence = next_seq,
                        error = %error,
                        "CRDT broadcast frame header exceeds JS safe integer boundary; skipping fan-out"
                    );
                } else {
                    match encode_frame(&frame) {
                        Ok(wire_bytes) => {
                            room.backpressure.record_attempt();
                            let _ = room.tx.send(wire_bytes.clone());

                            // Fan-out via Redis Pub/Sub with retry.
                            let channel = format!("tessera:branch:{branch_id}:durable");
                            let enveloped = wrap_pubsub_envelope(self.instance_id, &wire_bytes);
                            let retry_config = RetryConfig::default();
                            let publish_result = retry_config
                                .execute_async(|| async {
                                    let mut conn = self.redis.clone();
                                    let n = conn
                                        .publish::<_, _, i64>(&channel, &enveloped)
                                        .await
                                        .map_err(|e| format!("redis publish failed: {e}"))?;
                                    Ok::<i64, String>(n)
                                })
                                .await;
                            if let Err(error) = publish_result {
                                tracing::warn!(
                                    branch_id = %branch_id,
                                    branch_sequence = next_seq,
                                    error = %error,
                                    "durable CRDT Redis Pub/Sub publish failed after retries"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                %branch_id,
                                branch_sequence = next_seq,
                                error = %error,
                                "failed to encode CRDT broadcast frame for fan-out"
                            );
                        }
                    }
                }
            }
            Err(error) => {
                tracing::error!(
                    %branch_id,
                    message_id,
                    branch_sequence = next_seq,
                    error = %error,
                    "failed to build CRDT broadcast WS frame"
                );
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
                fencing_token: None,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_periodic_snapshot(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
        branch_sequence: u64,
        state_vector: Vec<u8>,
        full_state_v1: Vec<u8>,
        payload_sha256: String,
    ) {
        let result: Result<(), AppError> = async {
            let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
            let branch_row: Option<(bool, Option<Uuid>, i64)> = sqlx::query_as(
                "SELECT is_release_locked, head_snapshot_id, last_crdt_sequence
                 FROM scene_branches
                 WHERE org_id = $1 AND scene_id = $2 AND id = $3
                 FOR UPDATE",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((is_locked, parent_snapshot_id, last_crdt_sequence)) = branch_row else {
                return Err(AppError::NotFound(format!("branch {branch_id} not found")));
            };
            if is_locked {
                return Err(AppError::Conflict {
                    code: "ERR_BRANCH_RELEASE_LOCKED",
                    message: format!("branch {branch_id} became release-locked before compaction"),
                });
            }
            if last_crdt_sequence.max(0) as u64 != branch_sequence {
                // A newer update already advanced the branch past this late periodic
                // snapshot; skip cleanly so `head_snapshot_id` can never regress.
                tracing::debug!(
                    branch_id = %branch_id,
                    branch_sequence,
                    last_crdt_sequence,
                    "skipping stale periodic CRDT snapshot"
                );
                tx.rollback().await?;
                return Ok(());
            }

            let (new_snapshot_id,): (Uuid,) = sqlx::query_as(
                "INSERT INTO crdt_snapshots (
                    org_id, scene_id, branch_id, parent_snapshot_id,
                    branch_sequence, state_vector, snapshot_payload, payload_sha256,
                    reason, created_by
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'PERIODIC', $9)
                RETURNING id",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .bind(parent_snapshot_id)
            .bind(branch_sequence as i64)
            .bind(&state_vector)
            .bind(&full_state_v1)
            .bind(&payload_sha256)
            .bind(actor_id)
            .fetch_one(&mut *tx)
            .await?;

            let branch_updated = sqlx::query(
                "UPDATE scene_branches
                 SET head_snapshot_id = $1, updated_at = NOW()
                 WHERE id = $2 AND last_crdt_sequence = $3",
            )
            .bind(new_snapshot_id)
            .bind(branch_id)
            .bind(branch_sequence as i64)
            .execute(&mut *tx)
            .await?;
            if branch_updated.rows_affected() == 0 {
                // Guarded update lost to a newer branch sequence; roll back the
                // snapshot insert instead of regressing `head_snapshot_id`.
                tracing::debug!(
                    branch_id = %branch_id,
                    branch_sequence,
                    "periodic CRDT snapshot guarded update skipped"
                );
                tx.rollback().await?;
                return Ok(());
            }

            tx.commit().await?;
            Ok(())
        }
        .await;

        if let Err(error) = result {
            tracing::warn!(
                branch_id = %branch_id,
                branch_sequence,
                error = %error,
                "periodic CRDT snapshot compaction failed"
            );
        }
    }

    /// Reconstructs a branch's authoritative in-memory `yrs::Doc` after a `sync-server`
    /// restart by loading the latest `crdt_snapshots` row (verified against
    /// `payload_sha256`) and replaying all subsequent durable `crdt_update_log` entries
    /// ordered by `branch_sequence ASC` into a fresh `Doc` before atomic swap (`AC-07`).
    pub async fn rehydrate_branch_doc(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(u64, usize), AppError> {
        let room = self.get_or_create_room(branch_id);
        let _guard = room.rehydrate_lock.lock().await;
        self.rehydrate_branch_doc_inner(pool, org_id, scene_id, branch_id, actor_id)
            .await
    }

    async fn rehydrate_branch_doc_inner(
        &self,
        pool: &PgPool,
        org_id: Uuid,
        scene_id: Uuid,
        branch_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(u64, usize), AppError> {
        let room = self.get_or_create_room(branch_id);
        rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, &room).await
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
        let last_acked = replay_cursor_to_i64(req.last_acked_branch_sequence)?;
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

        let rows: Vec<(i64, Uuid, String, Vec<u8>)> = sqlx::query_as(
            "SELECT branch_sequence, client_op_id, payload_hash, update_payload
             FROM crdt_update_log
             WHERE org_id = $1
               AND scene_id = $2
               AND branch_id = $3
               AND branch_sequence > $4
             ORDER BY branch_sequence ASC
             LIMIT $5",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(req.branch_id)
        .bind(last_acked)
        .bind(REPLAY_PAGE_LIMIT)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(|(seq, op_id, hash, bytes)| ReplayDelta {
                branch_sequence: seq.max(0) as u64,
                client_op_id: op_id,
                payload_hash: hash.trim().to_string(),
                update_bytes: bytes,
            })
            .collect())
    }

    /// Gracefully shuts down the WebSocket hub: cancels all Pub/Sub subscriber
    /// tasks and clears every branch room (`SA3-08`).
    pub async fn shutdown(&self) {
        let rooms: Vec<(Uuid, Arc<BranchRoom>)> = self
            .rooms
            .iter()
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        let room_count = rooms.len();
        if room_count > 0 {
            tracing::info!(room_count, "draining branch rooms");
            for (branch_id, room) in rooms {
                room.stop_pubsub().await;
                tracing::info!(%branch_id, "branch room drained");
            }
        }
        self.rooms.clear();
        tracing::info!("WsHub shutdown complete");
    }
}

async fn rehydrate_room_from_db(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    room: &BranchRoom,
) -> Result<(u64, usize), AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
    let materialized = materialize_branch_doc_in_tx(&mut tx, org_id, scene_id, branch_id).await?;
    tx.commit().await?;

    let seq = materialized.branch_sequence;
    let delta_count = materialized.delta_count;
    room.swap_doc(materialized.doc, seq, true);
    Ok((seq, delta_count))
}

async fn catch_up_room_to_inner(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    room: &Arc<BranchRoom>,
    target_sequence: u64,
) -> Result<(), AppError> {
    if room.applied_sequence() >= target_sequence && room.is_rehydrated() {
        return Ok(());
    }
    let _guard = room.rehydrate_lock.lock().await;

    if !room.is_rehydrated() {
        rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, room).await?;
        if room.applied_sequence() >= target_sequence {
            return Ok(());
        }
    }

    loop {
        let applied = room.applied_sequence();
        if applied >= target_sequence {
            break;
        }
        let rows: Vec<(i64, String, Vec<u8>)> = {
            let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
            let rows = sqlx::query_as(
                "SELECT branch_sequence, payload_hash, update_payload
                 FROM crdt_update_log
                 WHERE org_id = $1
                   AND scene_id = $2
                   AND branch_id = $3
                   AND branch_sequence > $4
                   AND branch_sequence <= $5
                 ORDER BY branch_sequence ASC
                 LIMIT 1000",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .bind(applied as i64)
            .bind(target_sequence as i64)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            rows
        };
        if rows.is_empty() {
            // A merge/release snapshot may have advanced the branch sequence without
            // a corresponding delta row; fall back to full DB rehydration in that case.
            if room.applied_sequence() < target_sequence {
                rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, room).await?;
            }
            break;
        }

        // Reject any non-contiguous delta range (e.g. a merge/release epoch snapshot
        // between `applied` and the next delta) and switch to full DB rehydration.
        let mut expected = applied.saturating_add(1);
        let mut has_gap = false;
        for (seq, _, _) in &rows {
            let seq = (*seq).max(0) as u64;
            if seq < expected {
                continue;
            }
            if seq != expected {
                has_gap = true;
                break;
            }
            expected = seq.saturating_add(1);
        }
        if has_gap {
            rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, room).await?;
            break;
        }

        let mut progressed = false;
        let mut discontinuity = false;
        {
            // Build catch-up on a private candidate `Doc` and swap it in only after every
            // delta hash, decode, and apply succeeds (`SA3-21`: no in-place partial mutation).
            let mut state = room.doc.write().unwrap_or_else(|p| p.into_inner());
            let base_state = state
                .doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            let candidate = doc_from_update_bytes(&base_state)?;
            let mut next_sequence = state.applied_sequence;
            for (seq, declared_hash, update_bytes) in rows {
                let seq = seq.max(0) as u64;
                if seq <= state.applied_sequence {
                    continue;
                }
                if seq != next_sequence.saturating_add(1) {
                    discontinuity = true;
                    break;
                }
                let computed_hash = hex::encode(Sha256::digest(&update_bytes));
                if !declared_hash.trim().eq_ignore_ascii_case(&computed_hash) {
                    return Err(AppError::Internal(format!(
                        "catch-up crdt delta seq {seq} payload_hash mismatch (declared '{}', computed '{}')",
                        declared_hash.trim(),
                        computed_hash
                    )));
                }
                let upd = Update::decode_v1(&update_bytes).map_err(|e| {
                    AppError::Internal(format!("catch-up decode delta seq {seq}: {e}"))
                })?;
                {
                    let mut ytxn = candidate.transact_mut();
                    ytxn.apply_update(upd).map_err(|e| {
                        AppError::Internal(format!("catch-up apply delta seq {seq}: {e}"))
                    })?;
                }
                next_sequence = seq;
                progressed = true;
            }
            if !discontinuity && progressed {
                state.doc = candidate;
                state.applied_sequence = next_sequence;
                state.rehydrated = true;
                state.last_active_at = Instant::now();
            }
        }
        if discontinuity {
            rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, room).await?;
            break;
        }
        if !progressed {
            if room.applied_sequence() < target_sequence {
                rehydrate_room_from_db(pool, org_id, scene_id, branch_id, actor_id, room).await?;
            }
            break;
        }
    }
    Ok(())
}

async fn load_branch_durable_meta(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
) -> Result<BranchDurableMeta, AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
    let row: Option<(Option<Uuid>, i64, String, bool)> = sqlx::query_as(
        "SELECT head_snapshot_id, last_crdt_sequence, review_status::text, is_release_locked
         FROM scene_branches
         WHERE org_id = $1 AND scene_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some((head_snapshot_id, last_crdt_sequence, review_status, is_release_locked)) = row else {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    };
    Ok(BranchDurableMeta {
        head_snapshot_id,
        branch_sequence: last_crdt_sequence.max(0) as u64,
        review_status: parse_review_status_db(&review_status),
        is_release_locked,
    })
}

async fn sync_room_to_db_head(
    ctx: &PubSubCatchUpContext,
    branch_id: Uuid,
    room: &Arc<BranchRoom>,
) -> Result<BranchDurableMeta, AppError> {
    let meta = load_branch_durable_meta(
        &ctx.pool,
        ctx.org_id,
        ctx.scene_id,
        branch_id,
        ctx.actor_id,
    )
    .await?;
    catch_up_room_to_inner(
        &ctx.pool,
        ctx.org_id,
        ctx.scene_id,
        branch_id,
        ctx.actor_id,
        room,
        meta.branch_sequence,
    )
    .await?;
    Ok(meta)
}

fn build_branch_updated_reload_wire(
    message_id: u64,
    branch_id: Uuid,
    meta: &BranchDurableMeta,
    branch_sequence: u64,
) -> Result<Vec<u8>, String> {
    let event = WsEvent::BranchUpdated {
        branch_id,
        head_snapshot_id: meta.head_snapshot_id,
        branch_sequence,
        requires_full_reload: true,
        review_status: meta.review_status,
        is_release_locked: meta.is_release_locked,
    };
    build_direct_event_wire(
        WsMessageType::BranchUpdated,
        message_id,
        branch_sequence,
        &event,
    )
}

async fn load_replay_reload_meta(
    ws_hub: &WsHub,
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    cursor: u64,
) -> BranchDurableMeta {
    match ws_hub
        .load_branch_replay_metadata(pool, org_id, scene_id, branch_id, actor_id, cursor)
        .await
    {
        Ok(metadata) => metadata.meta,
        Err(error) => {
            tracing::warn!(
                %branch_id,
                error = %error,
                "failed to load branch metadata for replay full reload; using fallback metadata"
            );
            BranchDurableMeta {
                head_snapshot_id: None,
                branch_sequence: cursor,
                review_status: ReviewStatus::Wip,
                is_release_locked: false,
            }
        }
    }
}

async fn resync_room_after_subscribe(
    ctx: &PubSubCatchUpContext,
    branch_id: Uuid,
    room: &Arc<BranchRoom>,
    room_tx: &broadcast::Sender<Vec<u8>>,
) {
    let was_rehydrated = room.is_rehydrated();
    let before = room.applied_sequence();
    match sync_room_to_db_head(ctx, branch_id, room).await {
        Ok(meta) => {
            let after = room.applied_sequence();
            if !was_rehydrated || after != before {
                if let Ok(wire) = build_branch_updated_reload_wire(
                    0,
                    branch_id,
                    &meta,
                    after.max(meta.branch_sequence),
                ) {
                    room.backpressure.record_attempt();
                    let _ = room_tx.send(wire);
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                %branch_id,
                error = %error,
                "failed to resync branch room after Pub/Sub (re)connect"
            );
            room.mark_needs_rehydrate();
        }
    }
}

async fn resync_room_after_gap(
    ctx: &PubSubCatchUpContext,
    branch_id: Uuid,
    room: &Arc<BranchRoom>,
    room_tx: &broadcast::Sender<Vec<u8>>,
) {
    let before = room.applied_sequence();
    match sync_room_to_db_head(ctx, branch_id, room).await {
        Ok(meta) => {
            let after = room.applied_sequence();
            if let Ok(wire) = build_branch_updated_reload_wire(
                0,
                branch_id,
                &meta,
                after.max(meta.branch_sequence),
            ) {
                room.backpressure.record_attempt();
                let _ = room_tx.send(wire);
            }
            tracing::info!(
                %branch_id,
                before,
                after,
                "resynced branch room after Pub/Sub sequence gap"
            );
        }
        Err(error) => {
            tracing::error!(
                %branch_id,
                error = %error,
                "branch room gap catch-up failed; marking for rehydration"
            );
            room.mark_needs_rehydrate();
            if let Ok(meta) = load_branch_durable_meta(
                &ctx.pool,
                ctx.org_id,
                ctx.scene_id,
                branch_id,
                ctx.actor_id,
            )
            .await
            {
                if let Ok(wire) =
                    build_branch_updated_reload_wire(0, branch_id, &meta, before)
                {
                    room.backpressure.record_attempt();
                    let _ = room_tx.send(wire);
                }
            }
        }
    }
}

/// Handles a non-reload `BranchUpdated` catch-up signal when the room lags DB:
/// syncs the room's `Yrs::Doc` from PostgreSQL, then streams the missing durable
/// `CrdtUpdate` deltas to local subscribers (or full authoritative state as a
/// `CrdtUpdate` when deltas cannot bridge the gap) so clients converge without a
/// `BranchUpdated { requires_full_reload: true }` reset.
async fn resync_room_after_catchup_signal(
    ctx: &PubSubCatchUpContext,
    branch_id: Uuid,
    room: &Arc<BranchRoom>,
    room_tx: &broadcast::Sender<Vec<u8>>,
    target_sequence: u64,
) {
    let before = room.applied_sequence();
    match sync_room_to_db_head(ctx, branch_id, room).await {
        Ok(meta) => {
            let after = room.applied_sequence();
            if after > before {
                let delivered =
                    broadcast_missing_crdt_deltas(ctx, branch_id, room, room_tx, before, after)
                        .await;
                if !delivered {
                    let (full_state, sequence) = room.encode_full_state_and_sequence();
                    let full_state_wire = if full_state.is_empty() {
                        None
                    } else {
                        let sha = hex::encode(Sha256::digest(&full_state));
                        let event = WsEvent::CrdtUpdate {
                            branch_id,
                            client_op_id: Uuid::nil(),
                            payload_hash: sha,
                            update_bytes: full_state,
                            lock_proofs: vec![],
                        };
                        build_direct_event_wire(
                            WsMessageType::CrdtUpdate,
                            sequence,
                            sequence,
                            &event,
                        )
                        .ok()
                    };
                    let wire = full_state_wire.or_else(|| {
                        build_branch_updated_reload_wire(
                            0,
                            branch_id,
                            &meta,
                            after.max(meta.branch_sequence),
                        )
                        .ok()
                    });
                    if let Some(wire) = wire {
                        room.backpressure.record_attempt();
                        let _ = room_tx.send(wire);
                    }
                }
                tracing::info!(
                    %branch_id,
                    before,
                    after,
                    target_sequence,
                    "synced branch room after non-reload BranchUpdated catch-up signal"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                %branch_id,
                target_sequence,
                error = %error,
                "branch room DB catch-up after BranchUpdated signal failed; marking for rehydration"
            );
            room.mark_needs_rehydrate();
        }
    }
}

async fn broadcast_missing_crdt_deltas(
    ctx: &PubSubCatchUpContext,
    branch_id: Uuid,
    room: &Arc<BranchRoom>,
    room_tx: &broadcast::Sender<Vec<u8>>,
    from_sequence: u64,
    to_sequence: u64,
) -> bool {
    if to_sequence <= from_sequence {
        return true;
    }
    let mut tx = match begin_tenant_tx(&ctx.pool, ctx.org_id, ctx.actor_id).await {
        Ok(tx) => tx,
        Err(_) => return false,
    };
    let rows: Vec<(i64, Uuid, String, Vec<u8>)> = match sqlx::query_as(
        "SELECT branch_sequence, client_op_id, payload_hash, update_payload
         FROM crdt_update_log
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND branch_sequence > $4
           AND branch_sequence <= $5
         ORDER BY branch_sequence ASC",
    )
    .bind(ctx.org_id)
    .bind(ctx.scene_id)
    .bind(branch_id)
    .bind(from_sequence as i64)
    .bind(to_sequence as i64)
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return false,
    };
    if tx.commit().await.is_err() {
        return false;
    }
    let mut expected = from_sequence.saturating_add(1);
    for (seq, _, _, _) in &rows {
        let seq = (*seq).max(0) as u64;
        if seq != expected {
            return false;
        }
        expected = seq.saturating_add(1);
    }
    if expected != to_sequence.saturating_add(1) {
        return false;
    }
    for (seq, client_op_id, payload_hash, update_bytes) in rows {
        let seq = seq.max(0) as u64;
        let event = WsEvent::CrdtUpdate {
            branch_id,
            client_op_id,
            payload_hash: payload_hash.trim().to_string(),
            update_bytes,
            lock_proofs: vec![],
        };
        let Ok(wire) = build_direct_event_wire(WsMessageType::CrdtUpdate, seq, seq, &event)
        else {
            return false;
        };
        room.backpressure.record_attempt();
        let _ = room_tx.send(wire);
    }
    true
}

/// Validates that a replay cursor fits in PostgreSQL BIGINT (`SA3-05`).
pub fn replay_cursor_to_i64(last_acked_branch_sequence: u64) -> Result<i64, AppError> {
    i64::try_from(last_acked_branch_sequence).map_err(|_| AppError::BadRequest {
        code: "ERR_INVALID_REPLAY_REQUEST",
        message: format!(
            "last_acked_branch_sequence {last_acked_branch_sequence} exceeds i64::MAX"
        ),
    })
}

/// Per-connection rate limiter for ephemeral cursor frames (`SA3-06`).
pub struct CursorRateLimiter {
    window_start: Instant,
    count: u32,
    max_per_second: u32,
}

impl CursorRateLimiter {
    pub fn new(max_per_second: u32) -> Self {
        Self {
            window_start: Instant::now(),
            count: 0,
            max_per_second: max_per_second.max(1),
        }
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        if now.duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.count = 0;
        }
        if self.count >= self.max_per_second {
            false
        } else {
            self.count += 1;
            true
        }
    }
}

async fn sleep_or_cancel(cancel_rx: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    if *cancel_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = cancel_rx.changed() => true,
        _ = tokio::time::sleep(delay) => *cancel_rx.borrow(),
    }
}

async fn run_pubsub_supervisor(
    branch_id: Uuid,
    redis_url: String,
    instance_id: Uuid,
    room: Arc<BranchRoom>,
    room_tx: broadcast::Sender<Vec<u8>>,
    catch_up: Option<PubSubCatchUpContext>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let durable_ch = format!("tessera:branch:{branch_id}:durable");
    let ephemeral_ch = format!("tessera:branch:{branch_id}:ephemeral");
    let mut backoff = Duration::from_millis(500);
    let max_backoff = Duration::from_secs(15);

    'outer: loop {
        if *cancel_rx.borrow() {
            break;
        }

        let connect_fut = async {
            let client = redis::Client::open(redis_url.as_str()).map_err(|e| e.to_string())?;
            let mut pubsub = client
                .get_async_pubsub()
                .await
                .map_err(|e| e.to_string())?;
            pubsub
                .subscribe(&[durable_ch.as_str(), ephemeral_ch.as_str()])
                .await
                .map_err(|e| e.to_string())?;
            Ok::<redis::aio::PubSub, String>(pubsub)
        };

        let pubsub_result = tokio::select! {
            _ = cancel_rx.changed() => break 'outer,
            result = connect_fut => result,
        };

        let mut pubsub = match pubsub_result {
            Ok(pubsub) => {
                backoff = Duration::from_millis(500);
                pubsub
            }
            Err(error) => {
                tracing::warn!(
                    %branch_id,
                    error = %error,
                    backoff_ms = backoff.as_millis(),
                    "branch Redis Pub/Sub connect/subscribe failed; retrying"
                );
                if sleep_or_cancel(&mut cancel_rx, backoff).await {
                    break 'outer;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        tracing::info!(%branch_id, "subscribed to branch Redis Pub/Sub channels");
        // Resync/catch up the active room after every successful subscribe/reconnect so
        // updates committed while disconnected are never silently dropped.
        if let Some(ctx) = catch_up.as_ref() {
            resync_room_after_subscribe(ctx, branch_id, &room, &room_tx).await;
            if *cancel_rx.borrow() {
                break 'outer;
            }
        }
        let mut stream = pubsub.on_message();
        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() || cancel_rx.has_changed().is_err() {
                        break 'outer;
                    }
                }
                message = stream.next() => {
                    match message {
                        Some(msg) => {
                            let channel = msg.get_channel_name().to_string();
                            let payload_bytes = msg.get_payload_bytes().len();
                            let route = route_pubsub_payload(
                                &room,
                                branch_id,
                                instance_id,
                                msg.get_payload_bytes(),
                                channel == ephemeral_ch,
                            );
                            match route {
                                Ok(PubSubRoute::Forward(frame_bytes)) => {
                                    room.backpressure.record_attempt();
                                    let _ = room_tx.send(frame_bytes);
                                }
                                Ok(PubSubRoute::Ignored) => {}
                                Ok(PubSubRoute::GapDetected { expected, received }) => {
                                    tracing::warn!(
                                        %branch_id,
                                        expected,
                                        received,
                                        "non-contiguous remote CrdtUpdate sequence; triggering DB catch-up"
                                    );
                                    if let Some(ctx) = catch_up.as_ref() {
                                        resync_room_after_gap(ctx, branch_id, &room, &room_tx)
                                            .await;
                                    } else {
                                        room.mark_needs_rehydrate();
                                    }
                                }
                                Ok(PubSubRoute::CatchUpNeeded { target_sequence }) => {
                                    tracing::info!(
                                        %branch_id,
                                        target_sequence,
                                        "non-reload BranchUpdated catch-up signal; syncing branch room from DB"
                                    );
                                    if let Some(ctx) = catch_up.as_ref() {
                                        resync_room_after_catchup_signal(
                                            ctx,
                                            branch_id,
                                            &room,
                                            &room_tx,
                                            target_sequence,
                                        )
                                        .await;
                                    } else {
                                        room.mark_needs_rehydrate();
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %branch_id,
                                        channel = %channel,
                                        payload_bytes,
                                        error = %error,
                                        "dropping invalid Redis Pub/Sub payload"
                                    );
                                }
                            }
                        }
                        None => {
                            tracing::warn!(%branch_id, "branch Redis Pub/Sub stream ended; reconnecting");
                            break;
                        }
                    }
                }
            }
        }

        if sleep_or_cancel(&mut cancel_rx, backoff).await {
            break;
        }
        backoff = (backoff * 2).min(max_backoff);
    }

    tracing::debug!(%branch_id, "branch Redis Pub/Sub supervisor stopped");
}

fn route_pubsub_payload(
    room: &BranchRoom,
    expected_branch_id: Uuid,
    self_instance_id: Uuid,
    raw: &[u8],
    is_ephemeral_channel: bool,
) -> Result<PubSubRoute, AppError> {
    let Some(frame_bytes) = unwrap_pubsub_envelope(self_instance_id, raw)? else {
        return Ok(PubSubRoute::Ignored);
    };
    if frame_bytes.len() > MAX_FRAME_BYTES {
        return Err(AppError::PayloadTooLarge {
            code: "ERR_PUBSUB_PAYLOAD_TOO_LARGE",
            message: format!(
                "Redis Pub/Sub frame {} bytes exceeds hard cap {MAX_FRAME_BYTES}",
                frame_bytes.len()
            ),
        });
    }
    let frame = decode_frame(frame_bytes).map_err(|e| AppError::BadRequest {
        code: "ERR_INVALID_WS_FRAME",
        message: format!("invalid Redis Pub/Sub WS frame: {e}"),
    })?;
    frame.header.validate_js_safe_u64_fields().map_err(|e| {
        AppError::BadRequest {
            code: "ERR_INVALID_WS_FRAME",
            message: format!("Redis Pub/Sub WS frame has unsafe JS u64 field: {e}"),
        }
    })?;
    frame
        .header
        .validate_delivery_semantics()
        .map_err(|e| AppError::BadRequest {
            code: "ERR_INVALID_WS_FRAME",
            message: format!("Redis Pub/Sub WS frame violates delivery flag semantics: {e}"),
        })?;
    if frame.header.message_type.is_ephemeral_only() != is_ephemeral_channel {
        return Err(AppError::BadRequest {
            code: "ERR_PUBSUB_CHANNEL_MISMATCH",
            message: format!(
                "message type {:?} is not allowed on the {} Redis Pub/Sub channel",
                frame.header.message_type,
                if is_ephemeral_channel { "ephemeral" } else { "durable" }
            ),
        });
    }
    match handle_remote_pubsub_frame(room, expected_branch_id, &frame)? {
        RemoteFrameOutcome::Forward => Ok(PubSubRoute::Forward(frame_bytes.to_vec())),
        RemoteFrameOutcome::Ignored => Ok(PubSubRoute::Ignored),
        RemoteFrameOutcome::GapDetected { expected, received } => {
            Ok(PubSubRoute::GapDetected { expected, received })
        }
        RemoteFrameOutcome::CatchUpNeeded { target_sequence } => {
            Ok(PubSubRoute::CatchUpNeeded { target_sequence })
        }
    }
}

/// Applies an already-validated remote frame to the in-memory room state before it is
/// forwarded to local subscribers:
/// - durable `CrdtUpdate` must be contiguous (`seq == applied_sequence + 1`): duplicates
///   (`seq <= applied_sequence`) are ignored, and gaps (`seq > applied_sequence + 1`)
///   mark the room for DB catch-up/rehydration WITHOUT advancing `applied_sequence`
///   (`AUDIT-P0-05`).
/// - `BranchUpdated` with `requires_full_reload = true` -> mark room for DB rehydration (`AUDIT-P0-06`).
/// - `BranchUpdated` with `requires_full_reload = false` -> catch-up signal:
///   `branch_sequence > 0 && branch_sequence <= applied_sequence` is ignored as
///   already up-to-date; `branch_sequence > applied_sequence` triggers a clean DB
///   catch-up without forcing clients into a full reload.
fn handle_remote_pubsub_frame(
    room: &BranchRoom,
    expected_branch_id: Uuid,
    frame: &WsFrame,
) -> Result<RemoteFrameOutcome, AppError> {
    match frame.header.message_type {
        WsMessageType::CrdtUpdate => {
            let event: WsEvent = serde_json::from_slice(&frame.payload).map_err(|e| {
                AppError::BadRequest {
                    code: "ERR_INVALID_CRDT_EVENT",
                    message: format!("invalid remote CrdtUpdate payload: {e}"),
                }
            })?;
            let WsEvent::CrdtUpdate {
                branch_id,
                payload_hash,
                update_bytes,
                ..
            } = event
            else {
                return Err(AppError::BadRequest {
                    code: "ERR_INVALID_CRDT_EVENT",
                    message: "remote CrdtUpdate frame payload is not a CrdtUpdate event".into(),
                });
            };
            if branch_id != expected_branch_id {
                return Err(AppError::Forbidden {
                    code: "ERR_WS_TICKET_BRANCH_MISMATCH",
                    message: "remote CRDT update branch_id does not match Pub/Sub channel".into(),
                });
            }
            let computed_hash = hex::encode(Sha256::digest(&update_bytes));
            if !payload_hash.trim().eq_ignore_ascii_case(&computed_hash) {
                return Err(AppError::BadRequest {
                    code: "ERR_PAYLOAD_HASH_MISMATCH",
                    message: format!(
                        "remote CRDT update payload_hash '{}' does not match SHA-256 '{computed_hash}'",
                        payload_hash.trim()
                    ),
                });
            }
            let update = decode_yrs_update_v1_strict(&update_bytes).map_err(|e| {
                AppError::BadRequest {
                    code: "ERR_INVALID_YRS_UPDATE",
                    message: format!("failed to decode remote Yrs update: {e}"),
                }
            })?;

            let mut state = room.doc.write().unwrap_or_else(|p| p.into_inner());
            let received = frame.header.branch_sequence;
            let applied = state.applied_sequence;
            if received <= applied {
                return Ok(RemoteFrameOutcome::Ignored);
            }
            if received != applied.saturating_add(1) {
                state.rehydrated = false;
                state.last_active_at = Instant::now();
                return Ok(RemoteFrameOutcome::GapDetected {
                    expected: applied.saturating_add(1),
                    received,
                });
            }

            {
                let mut ytxn = state.doc.transact_mut();
                ytxn.apply_update(update).map_err(|e| {
                    AppError::BadRequest {
                        code: "ERR_INVALID_YRS_UPDATE",
                        message: format!("failed to apply remote Yrs update: {e}"),
                    }
                })?;
            }
            state.applied_sequence = received;
            state.last_active_at = Instant::now();
            Ok(RemoteFrameOutcome::Forward)
        }
        WsMessageType::BranchUpdated => {
            let event: WsEvent = serde_json::from_slice(&frame.payload).map_err(|e| {
                AppError::BadRequest {
                    code: "ERR_INVALID_BRANCH_UPDATED_EVENT",
                    message: format!("invalid remote BranchUpdated payload: {e}"),
                }
            })?;
            let WsEvent::BranchUpdated {
                branch_id,
                branch_sequence,
                requires_full_reload,
                ..
            } = event
            else {
                return Err(AppError::BadRequest {
                    code: "ERR_INVALID_BRANCH_UPDATED_EVENT",
                    message: "remote BranchUpdated frame payload is not a BranchUpdated event"
                        .into(),
                });
            };
            if branch_id != expected_branch_id {
                return Err(AppError::Forbidden {
                    code: "ERR_WS_TICKET_BRANCH_MISMATCH",
                    message: "remote BranchUpdated branch_id does not match Pub/Sub channel".into(),
                });
            }
            if requires_full_reload {
                room.mark_needs_rehydrate();
                return Ok(RemoteFrameOutcome::Forward);
            }
            if branch_sequence > 0 {
                let applied = room.applied_sequence();
                if branch_sequence <= applied {
                    // Non-reload catch-up signal for an update we already applied
                    // (e.g. outbox relay of our own CrdtUpdateCommitted): ignore it
                    // entirely so connected clients never get a forced full reload.
                    return Ok(RemoteFrameOutcome::Ignored);
                }
                // Room is behind DB: trigger a clean DB catch-up instead of forcing
                // clients into a full reload.
                return Ok(RemoteFrameOutcome::CatchUpNeeded {
                    target_sequence: branch_sequence,
                });
            }
            Ok(RemoteFrameOutcome::Forward)
        }
        _ => Ok(RemoteFrameOutcome::Forward),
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

    // Resolve scene_id + workspace role under RLS (`AUDIT-P1-08`).
    let mut tx =
        begin_tenant_tx(&state.db, ticket_payload.org_id, ticket_payload.user_id).await?;
    let org_role_str: Option<String> = sqlx::query_scalar(
        "SELECT role::text
         FROM organization_members
         WHERE org_id = $1 AND user_id = $2 AND status = 'ACTIVE'
         LIMIT 1",
    )
    .bind(ticket_payload.org_id)
    .bind(ticket_payload.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let org_role = match org_role_str.as_deref() {
        Some("ORG_OWNER") => OrgRole::OrgOwner,
        Some("ORG_ADMIN") => OrgRole::OrgAdmin,
        _ => OrgRole::Member,
    };
    let claims_like = JwtClaims {
        sub: ticket_payload.user_id,
        org_id: ticket_payload.org_id,
        session_id: ticket_payload.session_id,
        org_role,
        can_approve_release: false,
        mfa_verified: false,
        mfa_verified_at: None,
        iat: 0,
        exp: 0,
    };
    let (scene_id, _workspace_id, role) = crate::auth::rbac::require_branch_workspace_role(
        &mut tx,
        &claims_like,
        branch_id,
        &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
    )
    .await?;
    tx.commit().await?;
    let can_mutate = role != WorkspaceRole::Viewer;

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

    let ws = ws
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES);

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
            can_mutate,
        )
    }))
}

fn send_ack(
    direct_tx: &mpsc::Sender<Vec<u8>>,
    ack: &FrameAck,
    correlation_id: u64,
) -> Result<(), ()> {
    let payload = match serde_json::to_vec(ack) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                acked_message_id = ack.acked_message_id,
                error = %error,
                "failed to serialize FrameAck payload"
            );
            return Ok(());
        }
    };
    let frame = match WsFrame::new_reliable(
        WsMessageType::FrameAck,
        ack.acked_message_id,
        correlation_id,
        ack.branch_sequence,
        payload,
        false,
    ) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(
                acked_message_id = ack.acked_message_id,
                error = %error,
                "failed to build FrameAck WS frame"
            );
            return Ok(());
        }
    };
    if let Err(error) = frame.header.validate_js_safe_u64_fields() {
        tracing::warn!(
            acked_message_id = ack.acked_message_id,
            error = %error,
            "FrameAck WS header exceeds JS safe integer boundary"
        );
        return Ok(());
    }
    let wire = match encode_frame(&frame) {
        Ok(wire) => wire,
        Err(error) => {
            tracing::warn!(
                acked_message_id = ack.acked_message_id,
                error = %error,
                "failed to encode FrameAck WS frame"
            );
            return Ok(());
        }
    };
    direct_tx.try_send(wire).map(|_| ()).map_err(|_| ())
}

fn build_direct_event_wire(
    message_type: WsMessageType,
    message_id: u64,
    branch_sequence: u64,
    event: &WsEvent,
) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(event).map_err(|e| e.to_string())?;
    let frame =
        WsFrame::new_reliable(message_type, message_id, 0, branch_sequence, payload, false)
            .map_err(|e| e.to_string())?;
    frame
        .header
        .validate_js_safe_u64_fields()
        .map_err(|e| e.to_string())?;
    encode_frame(&frame).map_err(|e| e.to_string())
}

fn send_direct_bytes(direct_tx: &mpsc::Sender<Vec<u8>>, wire: Vec<u8>) -> Result<(), ()> {
    direct_tx.try_send(wire).map(|_| ()).map_err(|_| ())
}

fn error_ack(
    message_id: u64,
    client_op_id: Option<Uuid>,
    error_code: &str,
) -> FrameAck {
    FrameAck {
        acked_message_id: message_id,
        client_op_id,
        branch_sequence: 0,
        accepted: false,
        error_code: Some(error_code.to_string()),
        fencing_token: None,
    }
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
    can_mutate: bool,
) {
    state
        .ws_hub
        .ensure_pubsub_subscriber_with_catchup(
            branch_id,
            state.db.clone(),
            org_id,
            scene_id,
            user_id,
        )
        .await;
    let room = state.ws_hub.get_or_create_room(branch_id);
    room.mark_subscriber_joined();
    let mut room_rx = room.tx.subscribe();
    let (direct_tx, mut direct_rx) = mpsc::channel::<Vec<u8>>(256);
    let (close_tx, mut close_rx) = mpsc::channel::<()>(1);
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut cursor_limiter = CursorRateLimiter::new(MAX_CURSOR_FRAMES_PER_SECOND);

    let room_for_send = room.clone();
    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                direct_message = direct_rx.recv() => {
                    match direct_message {
                        Some(direct_bytes) => {
                            if ws_tx.send(Message::Binary(direct_bytes.into())).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                room_message = room_rx.recv() => {
                    match room_message {
                        Ok(room_bytes) => {
                            if ws_tx.send(Message::Binary(room_bytes.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            room_for_send.backpressure.record_dropped();
                            tracing::warn!(
                                branch_id = %branch_id,
                                skipped,
                                "WS broadcast receiver lagged; closing slow connection for replay resync"
                            );
                            break;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        let _ = close_tx.try_send(());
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

    'conn: loop {
        let next_message = tokio::select! {
            _ = close_rx.recv() => break 'conn,
            message = ws_rx.next() => message,
        };
        let Some(Ok(msg)) = next_message else {
            break 'conn;
        };
        let Message::Binary(raw) = msg else {
            if matches!(msg, Message::Close(_)) {
                break 'conn;
            }
            continue;
        };

        if WsHub::reject_raw_glb_payload(&raw).is_err() {
            break 'conn;
        }
        let Ok(frame) = decode_frame(&raw) else {
            continue;
        };
        let msg_id = frame.header.message_id;
        if !frame.header.has_js_safe_u64_fields() {
            tracing::warn!(
                %branch_id,
                message_id = msg_id,
                "closing WS connection: frame header u64 field exceeds JS safe integer boundary"
            );
            break 'conn;
        }

        if let Err(error) = frame.header.validate_delivery_semantics() {
            if frame.header.message_type == WsMessageType::CursorMovement {
                tracing::warn!(
                    %branch_id,
                    error = %error,
                    "dropping CursorMovement frame without exact EPHEMERAL flags"
                );
                continue;
            }
            if send_ack(
                &direct_tx,
                &error_ack(msg_id, None, "ERR_INVALID_FRAME_FLAGS"),
                frame.header.correlation_id,
            )
            .is_err()
            {
                break 'conn;
            }
            continue;
        }

        match frame.header.message_type {
            WsMessageType::CursorMovement => {
                match WsHub::validate_ephemeral_cursor_frame(
                    branch_id, user_id, session_id, &frame,
                ) {
                    Ok(sanitized) => {
                        if !cursor_limiter.allow(Instant::now()) {
                            tracing::warn!(
                                %branch_id,
                                user_id = %user_id,
                                "cursor frame rate limit exceeded; dropping frame"
                            );
                            continue;
                        }
                        if let Err(error) = state
                            .ws_hub
                            .handle_ephemeral_frame(branch_id, &sanitized)
                            .await
                        {
                            tracing::warn!(
                                %branch_id,
                                error = %error,
                                "failed to broadcast sanitized ephemeral cursor frame"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::debug!(
                            %branch_id,
                            error = %error,
                            "dropping invalid ephemeral cursor frame"
                        );
                    }
                }
            }
            WsMessageType::CrdtUpdate => {
                if !can_mutate {
                    if send_ack(
                        &direct_tx,
                        &error_ack(msg_id, None, "ERR_FORBIDDEN_READ_ONLY"),
                        frame.header.correlation_id,
                    )
                    .is_err()
                    {
                        break 'conn;
                    }
                    continue;
                }
                if let Ok(WsEvent::CrdtUpdate {
                    branch_id: event_branch,
                    client_op_id,
                    payload_hash,
                    update_bytes,
                    lock_proofs,
                }) = serde_json::from_slice::<WsEvent>(&frame.payload)
                {
                    if event_branch != branch_id {
                        if send_ack(
                            &direct_tx,
                            &error_ack(
                                msg_id,
                                Some(client_op_id),
                                "ERR_INVALID_CRDT_EVENT",
                            ),
                            frame.header.correlation_id,
                        )
                        .is_err()
                        {
                            break 'conn;
                        }
                        continue;
                    }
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
                            if send_ack(&direct_tx, &commit.ack, frame.header.correlation_id)
                                .is_err()
                            {
                                break 'conn;
                            }
                        }
                        Err(err) => {
                            if send_ack(
                                &direct_tx,
                                &error_ack(msg_id, Some(client_op_id), err.code()),
                                frame.header.correlation_id,
                            )
                            .is_err()
                            {
                                break 'conn;
                            }
                        }
                    }
                } else if send_ack(
                    &direct_tx,
                    &error_ack(msg_id, None, "ERR_INVALID_CRDT_EVENT"),
                    frame.header.correlation_id,
                )
                .is_err()
                {
                    break 'conn;
                }
            }
            WsMessageType::AcquireNodeLock => {
                if !can_mutate {
                    if send_ack(
                        &direct_tx,
                        &error_ack(msg_id, None, "ERR_FORBIDDEN_READ_ONLY"),
                        frame.header.correlation_id,
                    )
                    .is_err()
                    {
                        break 'conn;
                    }
                    continue;
                }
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
                                if send_ack(
                                    &direct_tx,
                                    &FrameAck {
                                        acked_message_id: msg_id,
                                        client_op_id: Some(req.acquire_request_id),
                                        branch_sequence: 0,
                                        accepted: true,
                                        error_code: None,
                                        fencing_token: Some(lock.fencing_token),
                                    },
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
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
                                if send_ack(
                                    &direct_tx,
                                    &error_ack(
                                        msg_id,
                                        Some(req.acquire_request_id),
                                        err.code(),
                                    ),
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
                            }
                        }
                    }
                    _ => {
                        if send_ack(
                            &direct_tx,
                            &error_ack(msg_id, None, "ERR_INVALID_LOCK_REQUEST"),
                            frame.header.correlation_id,
                        )
                        .is_err()
                        {
                            break 'conn;
                        }
                    }
                }
            }
            WsMessageType::RenewNodeLock => {
                if !can_mutate {
                    if send_ack(
                        &direct_tx,
                        &error_ack(msg_id, None, "ERR_FORBIDDEN_READ_ONLY"),
                        frame.header.correlation_id,
                    )
                    .is_err()
                    {
                        break 'conn;
                    }
                    continue;
                }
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
                                if send_ack(
                                    &direct_tx,
                                    &FrameAck {
                                        acked_message_id: msg_id,
                                        client_op_id: None,
                                        branch_sequence: 0,
                                        accepted: true,
                                        error_code: None,
                                        fencing_token: Some(req.fencing_token),
                                    },
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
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
                                if send_ack(
                                    &direct_tx,
                                    &error_ack(msg_id, None, err.code()),
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
                            }
                        }
                    }
                    _ => {
                        if send_ack(
                            &direct_tx,
                            &error_ack(msg_id, None, "ERR_INVALID_LOCK_REQUEST"),
                            frame.header.correlation_id,
                        )
                        .is_err()
                        {
                            break 'conn;
                        }
                    }
                }
            }
            WsMessageType::ReleaseNodeLock => {
                if !can_mutate {
                    if send_ack(
                        &direct_tx,
                        &error_ack(msg_id, None, "ERR_FORBIDDEN_READ_ONLY"),
                        frame.header.correlation_id,
                    )
                    .is_err()
                    {
                        break 'conn;
                    }
                    continue;
                }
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
                                if send_ack(
                                    &direct_tx,
                                    &FrameAck {
                                        acked_message_id: msg_id,
                                        client_op_id: None,
                                        branch_sequence: 0,
                                        accepted: true,
                                        error_code: None,
                                        fencing_token: Some(req.fencing_token),
                                    },
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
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
                                if send_ack(
                                    &direct_tx,
                                    &error_ack(msg_id, None, err.code()),
                                    frame.header.correlation_id,
                                )
                                .is_err()
                                {
                                    break 'conn;
                                }
                            }
                        }
                    }
                    _ => {
                        if send_ack(
                            &direct_tx,
                            &error_ack(msg_id, None, "ERR_INVALID_LOCK_REQUEST"),
                            frame.header.correlation_id,
                        )
                        .is_err()
                        {
                            break 'conn;
                        }
                    }
                }
            }
            WsMessageType::ReplayFromSequence => {
                match serde_json::from_slice::<ReplayFromSequence>(&frame.payload) {
                    Ok(mut req) if req.branch_id == branch_id => {
                        if replay_cursor_to_i64(req.last_acked_branch_sequence).is_err() {
                            if send_ack(
                                &direct_tx,
                                &error_ack(msg_id, None, "ERR_INVALID_REPLAY_REQUEST"),
                                frame.header.correlation_id,
                            )
                            .is_err()
                            {
                                break 'conn;
                            }
                            continue;
                        }
                        let mut highest_seq = req.last_acked_branch_sequence;
                        let mut replay_ok = true;

                        // When starting from sequence 0, send full rehydrated room state first
                        // if it fits inside the 256 KiB WS frame cap; an oversized frame aborts
                        // replay with BranchUpdated{requires_full_reload:true} instead of an ACK.
                        if req.last_acked_branch_sequence == 0 {
                            match state
                                .ws_hub
                                .current_room_snapshot(
                                    &state.db,
                                    org_id,
                                    scene_id,
                                    branch_id,
                                    user_id,
                                )
                                .await
                            {
                                Ok((full_state, sequence)) => {
                                    if !full_state.is_empty() {
                                        let sha = hex::encode(Sha256::digest(&full_state));
                                        let evt = WsEvent::CrdtUpdate {
                                            branch_id,
                                            client_op_id: Uuid::nil(),
                                            payload_hash: sha,
                                            update_bytes: full_state,
                                            lock_proofs: vec![],
                                        };
                                        match build_direct_event_wire(
                                            WsMessageType::CrdtUpdate,
                                            msg_id,
                                            sequence,
                                            &evt,
                                        ) {
                                            Ok(wire) => {
                                                if send_direct_bytes(&direct_tx, wire).is_err()
                                                {
                                                    break 'conn;
                                                }
                                                highest_seq = highest_seq.max(sequence);
                                                req.last_acked_branch_sequence = sequence;
                                            }
                                            Err(error) => {
                                                tracing::warn!(
                                                    %branch_id,
                                                    branch_sequence = sequence,
                                                    error = %error,
                                                    "failed to encode replay snapshot frame; requesting full reload"
                                                );
                                                replay_ok = false;
                                                let meta = load_replay_reload_meta(
                                                    &state.ws_hub,
                                                    &state.db,
                                                    org_id,
                                                    scene_id,
                                                    branch_id,
                                                    user_id,
                                                    highest_seq,
                                                )
                                                .await;
                                                if let Ok(wire) = build_branch_updated_reload_wire(
                                                    msg_id,
                                                    branch_id,
                                                    &meta,
                                                    meta.branch_sequence,
                                                ) {
                                                    if send_direct_bytes(&direct_tx, wire)
                                                        .is_err()
                                                    {
                                                        break 'conn;
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        highest_seq = highest_seq.max(sequence);
                                        req.last_acked_branch_sequence = sequence;
                                    }
                                }
                                Err(err) => {
                                    replay_ok = false;
                                    if send_ack(
                                        &direct_tx,
                                        &error_ack(msg_id, None, err.code()),
                                        frame.header.correlation_id,
                                    )
                                    .is_err()
                                    {
                                        break 'conn;
                                    }
                                }
                            }
                        }

                        // Never silently skip a snapshot/merge epoch absent from
                        // crdt_update_log: advise full reload instead.
                        if replay_ok {
                            match state
                                .ws_hub
                                .load_branch_replay_metadata(
                                    &state.db,
                                    org_id,
                                    scene_id,
                                    branch_id,
                                    user_id,
                                    req.last_acked_branch_sequence,
                                )
                                .await
                            {
                                Ok(metadata) if metadata.snapshot_epoch_gap => {
                                    replay_ok = false;
                                    tracing::info!(
                                        %branch_id,
                                        client_cursor = req.last_acked_branch_sequence,
                                        latest_sequence = metadata.meta.branch_sequence,
                                        "replay requested across snapshot/merge epoch; sending BranchUpdated full reload"
                                    );
                                    if let Ok(wire) = build_branch_updated_reload_wire(
                                        msg_id,
                                        branch_id,
                                        &metadata.meta,
                                        metadata.meta.branch_sequence,
                                    ) {
                                        if send_direct_bytes(&direct_tx, wire).is_err() {
                                            break 'conn;
                                        }
                                    }
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    replay_ok = false;
                                    if send_ack(
                                        &direct_tx,
                                        &error_ack(msg_id, None, err.code()),
                                        frame.header.correlation_id,
                                    )
                                    .is_err()
                                    {
                                        break 'conn;
                                    }
                                }
                            }
                        }

                        if replay_ok {
                            match state
                                .ws_hub
                                .replay_from_sequence(
                                    &state.db,
                                    org_id,
                                    scene_id,
                                    user_id,
                                    &req,
                                )
                                .await
                            {
                                Ok(deltas) => {
                                    let mut replay_aborted = false;
                                    for d in deltas {
                                        let evt = WsEvent::CrdtUpdate {
                                            branch_id,
                                            client_op_id: d.client_op_id,
                                            payload_hash: d.payload_hash,
                                            update_bytes: d.update_bytes,
                                            lock_proofs: vec![],
                                        };
                                        match build_direct_event_wire(
                                            WsMessageType::CrdtUpdate,
                                            msg_id,
                                            d.branch_sequence,
                                            &evt,
                                        ) {
                                            Ok(wire) => {
                                                if send_direct_bytes(&direct_tx, wire).is_err()
                                                {
                                                    break 'conn;
                                                }
                                                highest_seq =
                                                    highest_seq.max(d.branch_sequence);
                                            }
                                            Err(error) => {
                                                tracing::warn!(
                                                    %branch_id,
                                                    branch_sequence = d.branch_sequence,
                                                    error = %error,
                                                    "failed to encode replay delta frame; aborting replay and requesting full reload"
                                                );
                                                replay_aborted = true;
                                                let meta = load_replay_reload_meta(
                                                    &state.ws_hub,
                                                    &state.db,
                                                    org_id,
                                                    scene_id,
                                                    branch_id,
                                                    user_id,
                                                    highest_seq,
                                                )
                                                .await;
                                                if let Ok(wire) = build_branch_updated_reload_wire(
                                                    msg_id,
                                                    branch_id,
                                                    &meta,
                                                    meta.branch_sequence.max(highest_seq),
                                                ) {
                                                    if send_direct_bytes(&direct_tx, wire)
                                                        .is_err()
                                                    {
                                                        break 'conn;
                                                    }
                                                }
                                                break;
                                            }
                                        }
                                    }
                                    if replay_aborted {
                                        replay_ok = false;
                                    }
                                }
                                Err(err) => {
                                    replay_ok = false;
                                    if send_ack(
                                        &direct_tx,
                                        &error_ack(msg_id, None, err.code()),
                                        frame.header.correlation_id,
                                    )
                                    .is_err()
                                    {
                                        break 'conn;
                                    }
                                }
                            }
                        }

                        if replay_ok {
                            if let Ok(locks) = list_active_node_locks(
                                &state.db, org_id, scene_id, branch_id, user_id,
                            )
                            .await
                            {
                                for lock in locks {
                                    let evt = WsEvent::NodeLockAcquired {
                                        branch_id,
                                        node_uuid_path: lock.node_uuid_path.clone(),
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
                                    match build_direct_event_wire(
                                        WsMessageType::NodeLockAcquired,
                                        lock.fencing_token,
                                        highest_seq,
                                        &evt,
                                    ) {
                                        Ok(wire) => {
                                            if send_direct_bytes(&direct_tx, wire).is_err() {
                                                break 'conn;
                                            }
                                        }
                                        Err(error) => {
                                            tracing::warn!(
                                                %branch_id,
                                                node = %lock.node_uuid_path,
                                                error = %error,
                                                "failed to encode active lock replay frame"
                                            );
                                        }
                                    }
                                }
                            }
                            if send_ack(
                                &direct_tx,
                                &FrameAck {
                                    acked_message_id: msg_id,
                                    client_op_id: None,
                                    branch_sequence: highest_seq,
                                    accepted: true,
                                    error_code: None,
                                    fencing_token: None,
                                },
                                frame.header.correlation_id,
                            )
                            .is_err()
                            {
                                break 'conn;
                            }
                        }
                    }
                    _ => {
                        if send_ack(
                            &direct_tx,
                            &error_ack(msg_id, None, "ERR_INVALID_REPLAY_REQUEST"),
                            frame.header.correlation_id,
                        )
                        .is_err()
                        {
                            break 'conn;
                        }
                    }
                }
            }
            _ => {}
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
    room.mark_subscriber_left();
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared_protocol::rest::Vec3;
    use yrs::{GetString, MapPrelim, StateVector, Text};

    fn clone_doc(base: &Doc) -> Doc {
        let state = base
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let doc = Doc::new();
        {
            let upd = Update::decode_v1(&state).unwrap();
            let mut txn = doc.transact_mut();
            txn.apply_update(upd).unwrap();
        }
        doc
    }

    fn delta_since(base: &Doc, next: &Doc) -> Vec<u8> {
        let sv = base.transact().state_vector();
        next.transact().encode_state_as_update_v1(&sv)
    }

    fn build_scene_doc() -> Doc {
        let doc = Doc::new();
        let root = doc.get_or_insert_map("scene");
        {
            let mut txn = doc.transact_mut();
            let nodes = root.insert(&mut txn, "nodes", MapPrelim::default());
            let n1 = nodes.insert(&mut txn, "node-a", MapPrelim::default());
            n1.insert(&mut txn, "name", "A");
            let n2 = nodes.insert(&mut txn, "node-b", MapPrelim::default());
            n2.insert(&mut txn, "name", "B");
            root.insert(&mut txn, "active_asset_version_id", Any::Null);
        }
        doc
    }

    #[test]
    fn extract_touched_node_paths_detects_added_modified_deleted_and_ignores_non_node_edits() {
        let base = build_scene_doc();

        // Modify node-a
        let modified = clone_doc(&base);
        {
            let root = modified.get_or_insert_map("scene");
            let mut txn = modified.transact_mut();
            let Out::YMap(nodes) = root.get(&txn, "nodes").unwrap() else {
                panic!("scene.nodes must be a map");
            };
            let Out::YMap(node_a) = nodes.get(&txn, "node-a").unwrap() else {
                panic!("node-a must be a map");
            };
            node_a.insert(&mut txn, "name", "A-tweaked");
        }
        let delta = delta_since(&base, &modified);
        let touched = extract_touched_node_paths(&base, &delta).unwrap();
        assert_eq!(
            touched.into_iter().collect::<Vec<_>>(),
            vec!["node-a".to_string()]
        );

        // Add node-c
        let added = clone_doc(&base);
        {
            let root = added.get_or_insert_map("scene");
            let mut txn = added.transact_mut();
            let Out::YMap(nodes) = root.get(&txn, "nodes").unwrap() else {
                panic!("scene.nodes must be a map");
            };
            let n3 = nodes.insert(&mut txn, "node-c", MapPrelim::default());
            n3.insert(&mut txn, "name", "C");
        }
        let delta = delta_since(&base, &added);
        let touched = extract_touched_node_paths(&base, &delta).unwrap();
        assert_eq!(
            touched.into_iter().collect::<Vec<_>>(),
            vec!["node-c".to_string()]
        );

        // Delete node-b
        let deleted = clone_doc(&base);
        {
            let root = deleted.get_or_insert_map("scene");
            let mut txn = deleted.transact_mut();
            let Out::YMap(nodes) = root.get(&txn, "nodes").unwrap() else {
                panic!("scene.nodes must be a map");
            };
            nodes.remove(&mut txn, "node-b");
        }
        let delta = delta_since(&base, &deleted);
        let touched = extract_touched_node_paths(&base, &delta).unwrap();
        assert_eq!(
            touched.into_iter().collect::<Vec<_>>(),
            vec!["node-b".to_string()]
        );

        // Non-node edit (environment / active asset version) leaves touched set empty
        let env_edit = clone_doc(&base);
        {
            let root = env_edit.get_or_insert_map("scene");
            let mut txn = env_edit.transact_mut();
            root.insert(&mut txn, "active_asset_version_id", "asset-version-1");
            let env = root.insert(&mut txn, "environment", MapPrelim::default());
            env.insert(&mut txn, "preset", "studio");
        }
        let delta = delta_since(&base, &env_edit);
        let touched = extract_touched_node_paths(&base, &delta).unwrap();
        assert!(touched.is_empty());
    }

    #[test]
    fn branch_room_epoch_reload_replaces_doc_and_advances_sequence_and_epoch() {
        let room = BranchRoom::new();
        let initial_epoch = room.epoch();

        let doc1 = Doc::new();
        {
            let txt = doc1.get_or_insert_text("scene_log");
            let mut txn = doc1.transact_mut();
            txt.insert(&mut txn, 0, "first");
        }
        let bytes1 = doc1
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        room.replace_doc_from_update(&bytes1, 3).unwrap();

        assert_eq!(room.applied_sequence(), 3);
        assert_eq!(room.epoch(), initial_epoch + 1);
        {
            let state = room.doc.read().unwrap();
            let txt = state.doc.get_or_insert_text("scene_log");
            assert_eq!(txt.get_string(&state.doc.transact()), "first");
        }

        let doc2 = Doc::new();
        {
            let txt = doc2.get_or_insert_text("scene_log");
            let mut txn = doc2.transact_mut();
            txt.insert(&mut txn, 0, "second");
        }
        let bytes2 = doc2
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        room.replace_doc_from_update(&bytes2, 9).unwrap();

        assert_eq!(room.applied_sequence(), 9);
        assert_eq!(room.epoch(), initial_epoch + 2);
        {
            let state = room.doc.read().unwrap();
            let txt = state.doc.get_or_insert_text("scene_log");
            assert_eq!(txt.get_string(&state.doc.transact()), "second");
        }
    }

    fn crdt_update_frame(
        branch_id: Uuid,
        sequence: u64,
        text: &str,
    ) -> WsFrame {
        let doc = Doc::new();
        {
            let txt = doc.get_or_insert_text("scene_log");
            let mut txn = doc.transact_mut();
            txt.insert(&mut txn, 0, text);
        }
        let update_bytes = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let payload_hash = hex::encode(Sha256::digest(&update_bytes));
        let event = WsEvent::CrdtUpdate {
            branch_id,
            client_op_id: Uuid::new_v4(),
            payload_hash,
            update_bytes,
            lock_proofs: vec![],
        };
        WsFrame::new_reliable(
            WsMessageType::CrdtUpdate,
            7,
            0,
            sequence,
            serde_json::to_vec(&event).unwrap(),
            false,
        )
        .unwrap()
    }

    #[test]
    fn remote_crdt_update_frame_is_applied_contiguously_and_ignores_duplicates() {
        let room = BranchRoom::new();
        let branch_id = Uuid::new_v4();

        let frame = crdt_update_frame(branch_id, 1, "from-peer");
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &frame).unwrap(),
            RemoteFrameOutcome::Forward
        );
        assert_eq!(room.applied_sequence(), 1);
        {
            let state = room.doc.read().unwrap();
            let txt = state.doc.get_or_insert_text("scene_log");
            assert_eq!(txt.get_string(&state.doc.transact()), "from-peer");
        }

        // Replayed/duplicate sequence is ignored and never regresses state.
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &frame).unwrap(),
            RemoteFrameOutcome::Ignored
        );
        assert_eq!(room.applied_sequence(), 1);
    }

    #[test]
    fn remote_crdt_update_gap_is_detected_without_advancing_sequence() {
        let room = BranchRoom::new();
        let branch_id = Uuid::new_v4();
        let room = Arc::new(room);

        let frame = crdt_update_frame(branch_id, 4, "gap-peer");
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &frame).unwrap(),
            RemoteFrameOutcome::GapDetected {
                expected: 1,
                received: 4,
            }
        );
        assert_eq!(room.applied_sequence(), 0);
        assert!(!room.is_rehydrated());
    }

    #[test]
    fn remote_pubsub_route_rejects_undecodable_payloads_and_enforces_contiguous_sequence() {
        let room = BranchRoom::new();
        let branch_id = Uuid::new_v4();
        let self_id = Uuid::new_v4();
        let other_id = Uuid::new_v4();

        // Raw garbage is rejected by decode_frame before forwarding.
        assert!(
            route_pubsub_payload(&room, branch_id, self_id, b"not-a-frame", false).is_err()
        );

        // Self-originated envelope is dropped silently.
        let raw = wrap_pubsub_envelope(self_id, b"anything");
        assert!(matches!(
            route_pubsub_payload(&room, branch_id, self_id, &raw, false).unwrap(),
            PubSubRoute::Ignored
        ));

        // A contiguous frame wrapped by another instance is forwarded.
        let frame = crdt_update_frame(branch_id, 1, "peer-1");
        let wire = encode_frame(&frame).unwrap();
        let raw = wrap_pubsub_envelope(other_id, &wire);
        match route_pubsub_payload(&room, branch_id, self_id, &raw, false).unwrap() {
            PubSubRoute::Forward(forwarded) => assert_eq!(forwarded, wire),
            _ => panic!("expected contiguous legal frame to be forwarded"),
        }
        assert_eq!(room.applied_sequence(), 1);

        // Duplicate sequence is ignored.
        let dup_raw = wrap_pubsub_envelope(other_id, &wire);
        assert!(matches!(
            route_pubsub_payload(&room, branch_id, self_id, &dup_raw, false).unwrap(),
            PubSubRoute::Ignored
        ));

        // Non-contiguous sequence yields a gap signal and does not advance state.
        let gap_frame = crdt_update_frame(branch_id, 3, "peer-3");
        let gap_wire = encode_frame(&gap_frame).unwrap();
        let gap_raw = wrap_pubsub_envelope(other_id, &gap_wire);
        assert!(matches!(
            route_pubsub_payload(&room, branch_id, self_id, &gap_raw, false).unwrap(),
            PubSubRoute::GapDetected {
                expected: 2,
                received: 3,
            }
        ));
        assert_eq!(room.applied_sequence(), 1);
        assert!(!room.is_rehydrated());

        // Oversized envelopes are rejected before decoding/copying.
        let oversized = vec![0u8; MAX_FRAME_BYTES + PUBSUB_ENVELOPE_HEADER_LEN + 1];
        let err = route_pubsub_payload(&room, branch_id, self_id, &oversized, false)
            .unwrap_err();
        assert_eq!(err.code(), "ERR_PUBSUB_PAYLOAD_TOO_LARGE");

        // Truncated envelopes are rejected instead of treated as raw frames.
        let truncated_env = b"TENVshort".to_vec();
        let err =
            route_pubsub_payload(&room, branch_id, self_id, &truncated_env, false).unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_PUBSUB_ENVELOPE");

        // Durable frame on the ephemeral channel and ephemeral frame on durable channel
        // are both rejected.
        let err = route_pubsub_payload(&room, branch_id, self_id, &raw, true).unwrap_err();
        assert_eq!(err.code(), "ERR_PUBSUB_CHANNEL_MISMATCH");

        let cursor_event = WsEvent::CursorMovement {
            branch_id,
            user_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            position: Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            target: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        };
        let cursor_frame = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            1,
            0,
            serde_json::to_vec(&cursor_event).unwrap(),
        )
        .unwrap();
        let cursor_wire = encode_frame(&cursor_frame).unwrap();
        let cursor_env = wrap_pubsub_envelope(other_id, &cursor_wire);
        match route_pubsub_payload(&room, branch_id, self_id, &cursor_env, true).unwrap() {
            PubSubRoute::Forward(forwarded) => assert_eq!(forwarded, cursor_wire),
            _ => panic!("expected ephemeral cursor frame to be forwarded on ephemeral channel"),
        }
        let err = route_pubsub_payload(&room, branch_id, self_id, &cursor_env, false)
            .unwrap_err();
        assert_eq!(err.code(), "ERR_PUBSUB_CHANNEL_MISMATCH");

        // Durable-delivery message type marked EPHEMERAL violates flag semantics.
        let ephemeral_crdt = WsFrame {
            header: shared_protocol::ws::WsFrameHeader {
                magic: shared_protocol::ws::PROTOCOL_MAGIC,
                protocol_version: shared_protocol::ws::PROTOCOL_VERSION,
                flags: frame_flags::EPHEMERAL,
                message_type: WsMessageType::CrdtUpdate,
                payload_len: frame.payload.len() as u32,
                message_id: 2,
                correlation_id: 0,
                branch_sequence: 1,
            },
            payload: frame.payload.clone(),
        };
        let bad_wire = encode_frame(&ephemeral_crdt).unwrap();
        let bad_env = wrap_pubsub_envelope(other_id, &bad_wire);
        let err =
            route_pubsub_payload(&room, branch_id, self_id, &bad_env, true).unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_WS_FRAME");
    }

    #[test]
    fn ephemeral_cursor_validation_rejects_oversize_and_non_cursor_and_overwrites_identity() {
        let branch_id = Uuid::new_v4();
        let auth_user = Uuid::new_v4();
        let auth_session = Uuid::new_v4();
        let spoof_user = Uuid::new_v4();
        let spoof_session = Uuid::new_v4();

        let valid_event = WsEvent::CursorMovement {
            branch_id,
            user_id: spoof_user,
            session_id: spoof_session,
            position: Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            target: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        };
        let valid_frame = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            1,
            0,
            serde_json::to_vec(&valid_event).unwrap(),
        )
        .unwrap();
        let sanitized = WsHub::validate_ephemeral_cursor_frame(
            branch_id, auth_user, auth_session, &valid_frame,
        )
        .unwrap();
        let sanitized_event: WsEvent = serde_json::from_slice(&sanitized.payload).unwrap();
        match sanitized_event {
            WsEvent::CursorMovement {
                user_id,
                session_id,
                ..
            } => {
                assert_eq!(user_id, auth_user);
                assert_eq!(session_id, auth_session);
            }
            _ => panic!("expected CursorMovement"),
        }

        // Oversized (> 2 KiB) payload is rejected.
        let oversize = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            2,
            0,
            vec![b' '; MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES + 1],
        )
        .unwrap();
        let err = WsHub::validate_ephemeral_cursor_frame(
            branch_id, auth_user, auth_session, &oversize,
        )
        .unwrap_err();
        assert_eq!(err.code(), "ERR_EPHEMERAL_PAYLOAD_TOO_LARGE");

        // Non-CursorMovement JSON is rejected.
        let user_joined = WsEvent::UserJoined {
            branch_id,
            user_id: spoof_user,
            session_id: spoof_session,
            display_name: "spoof".into(),
        };
        let non_cursor = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            3,
            0,
            serde_json::to_vec(&user_joined).unwrap(),
        )
        .unwrap();
        let err = WsHub::validate_ephemeral_cursor_frame(
            branch_id, auth_user, auth_session, &non_cursor,
        )
        .unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_CURSOR_EVENT");

        // Wrong branch_id is rejected.
        let wrong_branch_event = WsEvent::CursorMovement {
            branch_id: Uuid::new_v4(),
            user_id: auth_user,
            session_id: auth_session,
            position: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            target: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        };
        let wrong_branch = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            4,
            0,
            serde_json::to_vec(&wrong_branch_event).unwrap(),
        )
        .unwrap();
        assert!(WsHub::validate_ephemeral_cursor_frame(
            branch_id, auth_user, auth_session, &wrong_branch,
        )
        .is_err());
    }

    #[test]
    fn replay_rejects_sequence_above_i64_max() {
        assert_eq!(
            replay_cursor_to_i64(0).unwrap(),
            0
        );
        assert_eq!(
            replay_cursor_to_i64(i64::MAX as u64).unwrap(),
            i64::MAX
        );
        let err = replay_cursor_to_i64(i64::MAX as u64 + 1).unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_REPLAY_REQUEST");
        let err = replay_cursor_to_i64(u64::MAX).unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_REPLAY_REQUEST");
    }

    #[test]
    fn cursor_rate_limiter_caps_frames_per_second() {
        let mut limiter = CursorRateLimiter::new(60);
        let now = Instant::now();
        for _ in 0..60 {
            assert!(limiter.allow(now));
        }
        assert!(!limiter.allow(now));
        assert!(limiter.allow(now + Duration::from_secs(1)));
    }

    fn branch_updated_frame(
        branch_id: Uuid,
        sequence: u64,
        requires_full_reload: bool,
    ) -> WsFrame {
        let event = WsEvent::BranchUpdated {
            branch_id,
            head_snapshot_id: None,
            branch_sequence: sequence,
            requires_full_reload,
            review_status: ReviewStatus::Wip,
            is_release_locked: false,
        };
        WsFrame::new_reliable(
            WsMessageType::BranchUpdated,
            11,
            0,
            sequence,
            serde_json::to_vec(&event).unwrap(),
            false,
        )
        .unwrap()
    }

    #[test]
    fn remote_non_reload_branch_updated_signal_ignores_stale_and_requests_catchup_when_behind() {
        let room = BranchRoom::new();
        room.replace_doc_from_update(&[], 5).unwrap();
        assert_eq!(room.applied_sequence(), 5);
        assert!(room.is_rehydrated());
        let epoch_before = room.epoch();
        let branch_id = Uuid::new_v4();
        let self_id = Uuid::new_v4();
        let peer_id = Uuid::new_v4();

        // Stale non-reload catch-up signal: ignored entirely (no de-hydration,
        // no client reload, not forwarded).
        let stale = branch_updated_frame(branch_id, 5, false);
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &stale).unwrap(),
            RemoteFrameOutcome::Ignored
        );
        assert_eq!(room.applied_sequence(), 5);
        assert_eq!(room.epoch(), epoch_before);
        assert!(room.is_rehydrated());
        let stale_wire = encode_frame(&stale).unwrap();
        let stale_env = wrap_pubsub_envelope(peer_id, &stale_wire);
        assert!(matches!(
            route_pubsub_payload(&room, branch_id, self_id, &stale_env, false).unwrap(),
            PubSubRoute::Ignored
        ));

        // Ahead non-reload catch-up signal: requests clean DB catch-up without
        // marking the room for full rehydration.
        let behind = branch_updated_frame(branch_id, 7, false);
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &behind).unwrap(),
            RemoteFrameOutcome::CatchUpNeeded { target_sequence: 7 }
        );
        assert!(room.is_rehydrated());
        assert_eq!(room.epoch(), epoch_before);
        let behind_wire = encode_frame(&behind).unwrap();
        let behind_env = wrap_pubsub_envelope(peer_id, &behind_wire);
        assert!(matches!(
            route_pubsub_payload(&room, branch_id, self_id, &behind_env, false).unwrap(),
            PubSubRoute::CatchUpNeeded {
                target_sequence: 7
            }
        ));

        // Epoch-reset BranchUpdated (merge/release) still marks for rehydration
        // and is forwarded.
        let reload = branch_updated_frame(branch_id, 9, true);
        assert_eq!(
            handle_remote_pubsub_frame(&room, branch_id, &reload).unwrap(),
            RemoteFrameOutcome::Forward
        );
        assert!(!room.is_rehydrated());
    }
}
