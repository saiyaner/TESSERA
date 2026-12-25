//! 3-Way Semantic Branch Merge Engine (`AC-07`, `WORKFLOW §3`).
//!
//! Performs off-transaction 3-way semantic diff across `base_snapshot_id`,
//! `source_snapshot_id`, and `target_snapshot_id` decoded from `Yrs` snapshots,
//! detecting Transform, Material, Lighting, Delete-Modify, Hierarchy DAG Cycle,
//! and Asset Version Drift conflicts, followed by a short optimistic `FOR UPDATE`
//! commit transaction enforcing `409 ERR_MERGE_HEAD_DRIFT`.

use crate::auth::{rbac, AuthenticatedUser};
use crate::collab::ws_hub::{materialize_branch_doc_in_tx, WsHub};
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ConflictResolutionEntry, ConflictResolutionStrategy, CreateMergeRequest, MergeConflictDto,
    MergeRequestDto, MergeStatus, ResolveMergeRequest, ReviewStatus, WorkspaceRole,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Any, Doc, GetString, Map, MapPrelim, Out, ReadTxn, StateVector, Transact, Update};

/// Canonical semantic node representation extracted from a `Yrs` scene snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticNode {
    pub parent_id: Option<String>,
    /// Position (3), Rotation Euler (3), Scale (3)
    pub transform: [f64; 9],
    pub material: serde_json::Value,
    pub lighting: serde_json::Value,
    pub deleted: bool,
    /// Human-readable node label shown in the outliner.
    #[serde(default)]
    pub name: String,
    /// Node kind: `primitive` | `glb_part` | `group` | `light`.
    #[serde(default = "default_node_kind")]
    pub kind: String,
    /// Primitive generator params (`{"type": "box", "params": {...}}`) for `kind = primitive`.
    #[serde(default)]
    pub primitive: Option<serde_json::Value>,
    /// Path of the node inside the active GLB asset for `kind = glb_part`.
    #[serde(default)]
    pub glb_node_path: Option<String>,
    /// Viewport visibility flag.
    #[serde(default = "default_visible")]
    pub visible: bool,
    /// Boolean/CSG operation spec (`{"op": "union"|"subtract"|"intersect", "childOrder": [...]}`).
    #[serde(default)]
    pub csg: Option<serde_json::Value>,
    /// Compact deterministic edit-mode operation log (Phase 2).
    #[serde(default)]
    pub mesh_ops: Option<serde_json::Value>,
}

impl Default for SemanticNode {
    fn default() -> Self {
        Self {
            parent_id: None,
            transform: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            material: serde_json::Value::Null,
            lighting: serde_json::Value::Null,
            deleted: false,
            name: String::new(),
            kind: default_node_kind(),
            primitive: None,
            glb_node_path: None,
            visible: true,
            csg: None,
            mesh_ops: None,
        }
    }
}

fn default_node_kind() -> String {
    "group".to_string()
}

fn default_visible() -> bool {
    true
}

/// Canonical semantic scene graph used by the 3-way merge engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SemanticScene {
    pub active_asset_version_id: Option<Uuid>,
    /// Studio environment settings (`preset`, `exposure`, `gridVisible`, ...)
    /// stored under the granular root key `"environment"` (`AUDIT-P1-12`).
    #[serde(default)]
    pub environment: Option<serde_json::Value>,
    pub nodes: BTreeMap<String, SemanticNode>,
}

/// Output of the off-transaction 3-way semantic diff engine.
#[derive(Debug, Clone)]
pub struct SemanticMergeEvaluation {
    pub merged_scene: SemanticScene,
    pub conflicts: Vec<MergeConflictDto>,
}

/// Converts a [`serde_json::Value`] into a [`yrs::Any`] (embedded, deep).
///
/// Object keys are sorted via a `BTreeMap` before conversion so repeated
/// conversions traverse keys in a canonical order (`SA4-21`).
fn json_to_any(value: &serde_json::Value) -> Any {
    match value {
        serde_json::Value::Null => Any::Null,
        serde_json::Value::Bool(b) => Any::Bool(*b),
        serde_json::Value::Number(n) => Any::Number(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => Any::String(s.as_str().into()),
        serde_json::Value::Array(items) => {
            Any::Array(items.iter().map(json_to_any).collect::<Vec<_>>().into())
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&str, Any> = map
                .iter()
                .map(|(k, v)| (k.as_str(), json_to_any(v)))
                .collect();
            Any::Map(
                sorted
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect::<HashMap<_, _>>()
                    .into(),
            )
        }
    }
}

/// Fixed server-side `Yrs` client id used for deterministic snapshot encoding
/// and causal merge mutations. Unlike `Doc::new()` (random per-process client
/// id), this keeps identical snapshots byte-for-byte deterministic (`SA4-21`).
const SERVER_SCENE_CLIENT_ID: u64 = 0x7F5E_55A1;

fn put_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(((value & 0x7F) as u8) | 0x80);
        value >>= 7;
    }
    out.push((value & 0x7F) as u8);
}

struct CanonicalCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> CanonicalCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, AppError> {
        let byte = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| AppError::Internal("truncated Yrs update".into()))?;
        self.pos += 1;
        Ok(byte)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], AppError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| AppError::Internal("Yrs update length overflow".into()))?;
        if end > self.buf.len() {
            return Err(AppError::Internal("truncated Yrs update".into()));
        }
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| AppError::Internal("truncated Yrs update".into()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_uvarint(&mut self) -> Result<u64, AppError> {
        let mut value: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_u8()?;
            value |= ((byte & 0x7F) as u64) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err(AppError::Internal("invalid Yrs varint".into()));
            }
        }
    }

}

fn copy_varint(cur: &mut CanonicalCursor<'_>, out: &mut Vec<u8>) -> Result<(), AppError> {
    let mut byte = cur.read_u8()?;
    out.push(byte);
    while byte >= 0x80 {
        byte = cur.read_u8()?;
        out.push(byte);
    }
    Ok(())
}

fn copy_string_bytes(cur: &mut CanonicalCursor<'_>, out: &mut Vec<u8>) -> Result<(), AppError> {
    let len = cur.read_uvarint()?;
    put_uvarint(out, len);
    let len_usize = usize::try_from(len)
        .map_err(|_| AppError::Internal("Yrs string length exceeds usize".into()))?;
    let bytes = cur.take(len_usize)?;
    out.extend_from_slice(bytes);
    Ok(())
}

/// Recursively canonicalizes one `lib0::Any` value: plain JSON object entries
/// (`Any::Map(HashMap)` in Rust) are sorted by key so `Yrs` update bytes do not
/// depend on `HashMap`'s randomized iteration order (`SA4-21`).
fn canonicalize_any_value(
    cur: &mut CanonicalCursor<'_>,
    out: &mut Vec<u8>,
) -> Result<(), AppError> {
    let tag = cur.read_u8()?;
    match tag {
        127 | 126 | 121 | 120 => out.push(tag),
        125 => {
            out.push(tag);
            copy_varint(cur, out)?;
        }
        124 => {
            out.push(tag);
            out.extend_from_slice(cur.take(4)?);
        }
        123 | 122 => {
            out.push(tag);
            out.extend_from_slice(cur.take(8)?);
        }
        119 | 116 => {
            out.push(tag);
            copy_string_bytes(cur, out)?;
        }
        117 => {
            let len = cur.read_uvarint()?;
            out.push(117);
            put_uvarint(out, len);
            for _ in 0..len {
                canonicalize_any_value(cur, out)?;
            }
        }
        118 => {
            let len = cur.read_uvarint()?;
            let entry_count = usize::try_from(len)
                .map_err(|_| AppError::Internal("Yrs map entry count exceeds usize".into()))?;
            if entry_count > cur.remaining() {
                return Err(AppError::Internal(
                    "truncated Yrs map entries in update".into(),
                ));
            }
            let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(entry_count);
            for _ in 0..entry_count {
                let key_len = usize::try_from(cur.read_uvarint()?)
                    .map_err(|_| AppError::Internal("Yrs map key length exceeds usize".into()))?;
                let key_bytes = cur.take(key_len)?;
                let mut encoded = Vec::new();
                put_uvarint(&mut encoded, key_len as u64);
                encoded.extend_from_slice(key_bytes);
                canonicalize_any_value(cur, &mut encoded)?;
                entries.push((key_bytes.to_vec(), encoded));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            out.push(118);
            put_uvarint(out, len);
            for (_, encoded) in entries {
                out.extend_from_slice(&encoded);
            }
        }
        other => {
            return Err(AppError::Internal(format!(
                "unsupported Yrs Any type tag {other}"
            )));
        }
    }
    Ok(())
}

/// Canonicalizes a `Yrs` v1 update so all `Any::Map` values are emitted in
/// sorted key order. All other bytes/framing are preserved.
fn canonicalize_update_v1(input: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut cur = CanonicalCursor::new(input);
    let mut out = Vec::with_capacity(input.len());

    let clients_len = cur.read_uvarint()?;
    put_uvarint(&mut out, clients_len);
    for _ in 0..clients_len {
        let blocks_len = cur.read_uvarint()?;
        put_uvarint(&mut out, blocks_len);
        copy_varint(&mut cur, &mut out)?; // client id
        copy_varint(&mut cur, &mut out)?; // start clock
        for _ in 0..blocks_len {
            let info = cur.read_u8()?;
            out.push(info);
            if info == 10 || info == 0 {
                // Skip / GC block: single length varint.
                copy_varint(&mut cur, &mut out)?;
                continue;
            }
            let has_origin = info & 0x80 != 0;
            let has_right_origin = info & 0x40 != 0;
            if has_origin {
                copy_varint(&mut cur, &mut out)?;
                copy_varint(&mut cur, &mut out)?;
            }
            if has_right_origin {
                copy_varint(&mut cur, &mut out)?;
                copy_varint(&mut cur, &mut out)?;
            }
            if !has_origin && !has_right_origin {
                let parent_is_named = cur.read_uvarint()?;
                put_uvarint(&mut out, parent_is_named);
                if parent_is_named == 1 {
                    copy_string_bytes(&mut cur, &mut out)?;
                } else {
                    copy_varint(&mut cur, &mut out)?;
                    copy_varint(&mut cur, &mut out)?;
                }
                if info & 0x20 != 0 {
                    copy_string_bytes(&mut cur, &mut out)?;
                }
            }
            match info & 0x0F {
                1 => copy_varint(&mut cur, &mut out)?, // Deleted(len)
                2 => {
                    let n = cur.read_uvarint()?;
                    put_uvarint(&mut out, n);
                    for _ in 0..n {
                        copy_string_bytes(&mut cur, &mut out)?;
                    }
                }
                3..=5 => copy_string_bytes(&mut cur, &mut out)?, // Binary/String/Embed
                6 => {
                    // Format(key, json)
                    copy_string_bytes(&mut cur, &mut out)?;
                    copy_string_bytes(&mut cur, &mut out)?;
                }
                7 => {
                    let type_ref = cur.read_u8()?;
                    out.push(type_ref);
                    match type_ref {
                        3 => copy_string_bytes(&mut cur, &mut out)?,
                        7 => {
                            return Err(AppError::Internal(
                                "weak links are unsupported in canonical Yrs updates".into(),
                            ));
                        }
                        _ => {}
                    }
                }
                8 => {
                    let len = cur.read_uvarint()?;
                    put_uvarint(&mut out, len);
                    for _ in 0..len {
                        canonicalize_any_value(&mut cur, &mut out)?;
                    }
                }
                9 => {
                    // Sub-document options: guid string + Any map.
                    copy_string_bytes(&mut cur, &mut out)?;
                    canonicalize_any_value(&mut cur, &mut out)?;
                }
                11 => {
                    let flags = cur.read_uvarint()?;
                    put_uvarint(&mut out, flags);
                    copy_varint(&mut cur, &mut out)?;
                    copy_varint(&mut cur, &mut out)?;
                    if flags & 1 == 0 {
                        copy_varint(&mut cur, &mut out)?;
                        copy_varint(&mut cur, &mut out)?;
                    }
                }
                other => {
                    return Err(AppError::Internal(format!(
                        "unsupported Yrs item content type {other}"
                    )));
                }
            }
        }
    }

    // DeleteSet: clients, then per-client client_id + IdRange.
    let ds_clients = cur.read_uvarint()?;
    put_uvarint(&mut out, ds_clients);
    for _ in 0..ds_clients {
        copy_varint(&mut cur, &mut out)?;
        let range_tag = cur.read_uvarint()?;
        put_uvarint(&mut out, range_tag);
        let ranges = if range_tag == 1 { 1 } else { range_tag };
        for _ in 0..ranges {
            copy_varint(&mut cur, &mut out)?;
            copy_varint(&mut cur, &mut out)?;
        }
    }
    if cur.remaining() != 0 {
        return Err(AppError::Internal(
            "trailing bytes after canonicalizing Yrs update".into(),
        ));
    }
    Ok(out)
}

fn canonical_payload_and_hash(raw_payload: &[u8]) -> Result<(Vec<u8>, String), AppError> {
    let canonical = canonicalize_update_v1(raw_payload)?;
    let sha256 = hex::encode(Sha256::digest(&canonical));
    Ok((canonical, sha256))
}

/// Converts a [`yrs::Any`] back into a [`serde_json::Value`] (deep).
fn any_to_json(value: &Any) -> serde_json::Value {
    match value {
        Any::Null | Any::Undefined => serde_json::Value::Null,
        Any::Bool(b) => serde_json::Value::Bool(*b),
        Any::Number(n) => {
            if n.is_finite()
                && n.fract() == 0.0
                && *n >= -9_007_199_254_740_991.0
                && *n <= 9_007_199_254_740_991.0
            {
                serde_json::json!(*n as i64)
            } else {
                serde_json::json!(n)
            }
        }
        Any::BigInt(i) => serde_json::json!(i),
        Any::String(s) => serde_json::Value::String(s.to_string()),
        Any::Array(items) => {
            serde_json::Value::Array(items.iter().map(any_to_json).collect())
        }
        Any::Map(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.to_string(), any_to_json(v)))
                .collect(),
        ),
        _ => serde_json::Value::Null,
    }
}

fn any_to_string(value: &Any) -> Option<String> {
    match value {
        Any::String(s) => Some(s.to_string()),
        _ => None,
    }
}

fn any_to_f64_array<const N: usize>(value: &Any) -> Option<[f64; N]> {
    if let Any::Array(items) = value {
        if items.len() == N {
            let mut out = [0.0_f64; N];
            for (i, item) in items.iter().enumerate() {
                match item {
                    Any::Number(n) => out[i] = *n,
                    _ => return None,
                }
            }
            return Some(out);
        }
    }
    None
}

fn any_to_bool(value: &Any, default: bool) -> bool {
    match value {
        Any::Bool(b) => *b,
        _ => default,
    }
}

/// Root `Y.Map` name of the granular scene document (mirrored by the Yjs client).
pub const SCENE_ROOT_KEY: &str = "scene";
/// `Y.Map` (inside the root) holding every scene node keyed by `node_uuid_path`.
pub const SCENE_NODES_KEY: &str = "nodes";
/// Key (inside the root) holding the optional active asset version UUID string.
pub const SCENE_ACTIVE_ASSET_KEY: &str = "active_asset_version_id";
/// Key (inside the root) holding the studio environment settings object (`AUDIT-P1-12`).
pub const SCENE_ENV_KEY: &str = "environment";
/// Legacy root `Y.Text` name used by pre-v3.2 snapshots (whole-scene JSON blob).
const LEGACY_TEXT_KEY: &str = "semantic_scene";

/// Encodes a [`SemanticScene`] as a **granular** `Yrs::Doc` (root `Y.Map "scene"` +
/// per-node nested `Y.Map`s) so concurrent edits to different nodes merge cleanly
/// at the CRDT level, not as opaque text characters.
///
/// Returns (`state_vector`, `snapshot_payload`, `sha256`) — the on-disk
/// `crdt_snapshots` column layout is unchanged.
pub fn encode_scene_snapshot_yrs(scene: &SemanticScene) -> Result<(Vec<u8>, Vec<u8>, String), AppError> {
    let doc = Doc::with_client_id(SERVER_SCENE_CLIENT_ID);
    {
        let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc.transact_mut();
        match scene.active_asset_version_id {
            Some(id) => root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, id.to_string()),
            None => root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, Any::Null),
        };
        let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        for (path, node) in &scene.nodes {
            let entry = nodes.insert(&mut txn, path.as_str(), MapPrelim::default());
            write_node_entry(&entry, &mut txn, node);
        }
        match &scene.environment {
            Some(env) => root.insert(&mut txn, SCENE_ENV_KEY, json_to_any(env)),
            None => root.insert(&mut txn, SCENE_ENV_KEY, Any::Null),
        };
    }
    let txn = doc.transact();
    let sv = txn.state_vector().encode_v1();
    let raw_payload = txn.encode_state_as_update_v1(&StateVector::default());
    drop(txn);
    let (payload, sha256) = canonical_payload_and_hash(&raw_payload)?;
    Ok((sv, payload, sha256))
}

fn set_any_if_changed(
    entry: &yrs::MapRef,
    txn: &mut yrs::TransactionMut<'_>,
    key: &str,
    desired: Any,
) {
    let unchanged = matches!(
        entry.get(&*txn, key),
        Some(Out::Any(existing)) if existing == desired
    );
    if !unchanged {
        entry.insert(txn, key, desired);
    }
}

/// Writes every field of a [`SemanticNode`] into an existing node `Y.Map` entry
/// in a fixed, deterministic key order, skipping unchanged values so repeated
/// causal merges of the same scene are idempotent.
fn write_node_entry(entry: &yrs::MapRef, txn: &mut yrs::TransactionMut<'_>, node: &SemanticNode) {
    set_any_if_changed(
        entry,
        txn,
        "parent_id",
        node.parent_id
            .as_deref()
            .map(|p| Any::String(p.into()))
            .unwrap_or(Any::Null),
    );
    set_any_if_changed(entry, txn, "name", Any::String(node.name.as_str().into()));
    set_any_if_changed(entry, txn, "kind", Any::String(node.kind.as_str().into()));
    set_any_if_changed(
        entry,
        txn,
        "transform",
        json_to_any(&serde_json::json!(node.transform)),
    );
    set_any_if_changed(entry, txn, "material", json_to_any(&node.material));
    set_any_if_changed(entry, txn, "lighting", json_to_any(&node.lighting));
    set_any_if_changed(entry, txn, "deleted", Any::Bool(node.deleted));
    set_any_if_changed(entry, txn, "visible", Any::Bool(node.visible));
    set_any_if_changed(
        entry,
        txn,
        "primitive",
        node.primitive
            .as_ref()
            .map(json_to_any)
            .unwrap_or(Any::Null),
    );
    set_any_if_changed(
        entry,
        txn,
        "glb_node_path",
        node.glb_node_path
            .as_deref()
            .map(|p| Any::String(p.into()))
            .unwrap_or(Any::Null),
    );
    set_any_if_changed(
        entry,
        txn,
        "csg",
        node.csg.as_ref().map(json_to_any).unwrap_or(Any::Null),
    );
    set_any_if_changed(
        entry,
        txn,
        "mesh_ops",
        node.mesh_ops
            .as_ref()
            .map(json_to_any)
            .unwrap_or(Any::Null),
    );
}

fn sync_scene_doc(doc: &Doc, scene: &SemanticScene) {
    let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
    let mut txn = doc.transact_mut();

    set_any_if_changed(
        &root,
        &mut txn,
        SCENE_ACTIVE_ASSET_KEY,
        scene
            .active_asset_version_id
            .map(|id| Any::String(id.to_string().into()))
            .unwrap_or(Any::Null),
    );

    let existing_nodes = match root.get(&txn, SCENE_NODES_KEY) {
        Some(Out::YMap(existing)) => Some(existing),
        _ => None,
    };
    let nodes = match existing_nodes {
        Some(existing) => existing,
        None => root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default()),
    };

    // Remove node keys no longer present in the merged scene.
    let existing_keys: Vec<String> = nodes.keys(&txn).map(|k| k.to_string()).collect();
    for key in existing_keys {
        if !scene.nodes.contains_key(&key) {
            nodes.remove(&mut txn, &key);
        }
    }

    for (path, node) in &scene.nodes {
        let existing_entry = match nodes.get(&txn, path.as_str()) {
            Some(Out::YMap(existing)) => Some(existing),
            _ => None,
        };
        let entry = match existing_entry {
            Some(existing) => existing,
            None => nodes.insert(&mut txn, path.as_str(), MapPrelim::default()),
        };
        write_node_entry(&entry, &mut txn, node);
    }

    set_any_if_changed(
        &root,
        &mut txn,
        SCENE_ENV_KEY,
        scene
            .environment
            .as_ref()
            .map(json_to_any)
            .unwrap_or(Any::Null),
    );
}

/// Applies a merged [`SemanticScene`] onto an already-hydrated `Yrs::Doc` **in place**
/// and encodes `(state_vector, full_state_v1, deterministic_sha256)` (`AUDIT-P0-06`).
///
/// The scene mutations are materialized under a fixed server client id on a doc
/// hydrated from `doc`'s full state, then only the causal delta is applied to
/// `doc` in place. This preserves existing client CRDT ancestry while keeping
/// identical merged scenes byte-for-byte deterministic across processes (`SA4-21`).
pub fn apply_semantic_scene_to_doc(
    doc: &Doc,
    scene: &SemanticScene,
) -> Result<(Vec<u8>, Vec<u8>, String), AppError> {
    let (before_state, before_state_vector) = {
        let txn = doc.transact();
        (
            txn.encode_state_as_update_v1(&StateVector::default()),
            txn.state_vector(),
        )
    };

    let server_doc = Doc::with_client_id(SERVER_SCENE_CLIENT_ID);
    if !before_state.is_empty() {
        let update = Update::decode_v1(&before_state)
            .map_err(|e| AppError::Internal(format!("decode hydrated branch state: {e}")))?;
        let mut txn = server_doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| AppError::Internal(format!("apply hydrated branch state: {e}")))?;
    }

    sync_scene_doc(&server_doc, scene);

    // Apply only the causal delta generated under the fixed server client id
    // onto the caller's hydrated target doc (preserves in-place mutation contract).
    let delta = server_doc
        .transact()
        .encode_state_as_update_v1(&before_state_vector);
    if !delta.is_empty() {
        let update = Update::decode_v1(&delta)
            .map_err(|e| AppError::Internal(format!("decode causal merge delta: {e}")))?;
        let mut txn = doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| AppError::Internal(format!("apply causal merge delta: {e}")))?;
    }

    let txn = server_doc.transact();
    let sv = txn.state_vector().encode_v1();
    let raw_payload = txn.encode_state_as_update_v1(&StateVector::default());
    drop(txn);
    let (payload, sha256) = canonical_payload_and_hash(&raw_payload)?;
    Ok((sv, payload, sha256))
}

fn decode_update_v1_strict(payload: &[u8]) -> Result<Update, AppError> {
    use yrs::updates::decoder::{Decoder, DecoderV1};

    let mut decoder = DecoderV1::from(payload);
    let update = Update::decode(&mut decoder)
        .map_err(|e| AppError::Internal(format!("decode Yrs snapshot: {e}")))?;
    let trailing_len = decoder
        .read_to_end()
        .map_err(|e| AppError::Internal(format!("decode Yrs snapshot: {e}")))?
        .len();
    if trailing_len != 0 {
        return Err(AppError::Internal(format!(
            "trailing {trailing_len} byte(s) after Yrs snapshot update"
        )));
    }
    Ok(update)
}

/// Verifies a stored `crdt_snapshots` payload against its declared `payload_sha256`
/// before decoding untrusted Yrs bytes (`SA3-21`).
fn verify_snapshot_payload_sha256(
    snapshot_id: Uuid,
    payload: &[u8],
    declared_sha256: &str,
) -> Result<(), AppError> {
    let computed = hex::encode(Sha256::digest(payload));
    if !declared_sha256.trim().eq_ignore_ascii_case(&computed) {
        return Err(AppError::Internal(format!(
            "crdt snapshot {snapshot_id} payload_sha256 mismatch (declared '{}', computed '{computed}')",
            declared_sha256.trim()
        )));
    }
    Ok(())
}

/// Decodes a granular `Yrs::Doc` scene snapshot into a [`SemanticScene`].
///
/// Tolerant of legacy snapshots (whole scene JSON inside a single `Y.Text
/// "semantic_scene"`): when the granular root map is absent, the legacy text
/// blob is parsed instead, so pre-upgrade `crdt_snapshots` rows keep working.
pub fn decode_scene_snapshot_yrs(payload: &[u8]) -> Result<SemanticScene, AppError> {
    let update = decode_update_v1_strict(payload)?;
    let doc = Doc::new();
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| AppError::Internal(format!("apply Yrs snapshot update: {e}")))?;
    }
    let txn = doc.transact();
    if let Some(root) = txn.get_map(SCENE_ROOT_KEY) {
        // A non-empty granular `"scene"` root MUST contain a `Y.Map("nodes")`.
        // Silently falling back to an empty scene on a corrupt snapshot would
        // discard every node during merge/release (`SA4-14`).
        if root.len(&txn) == 0 && txn.get_text(LEGACY_TEXT_KEY).is_none() {
            return Err(AppError::Internal(
                "invalid granular scene snapshot: root 'scene' is not a Y.Map".into(),
            ));
        }
        if root.len(&txn) > 0 {
            let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
                return Err(AppError::Internal(
                    "invalid granular scene snapshot: missing or wrong-type nodes map".into(),
                ));
            };
            let mut scene = SemanticScene::default();
            if let Some(Out::Any(any)) = root.get(&txn, SCENE_ACTIVE_ASSET_KEY) {
                scene.active_asset_version_id = any_to_string(&any)
                    .and_then(|s| Uuid::parse_str(&s).ok());
            }
            if let Some(env_out) = root.get(&txn, SCENE_ENV_KEY) {
                scene.environment = match env_out {
                    Out::Any(Any::Null) | Out::Any(Any::Undefined) => None,
                    Out::Any(any) => Some(any_to_json(&any)),
                    Out::YMap(env_map) => {
                        let mut map = serde_json::Map::new();
                        for (key, value) in env_map.iter(&txn) {
                            if let Out::Any(any) = value {
                                map.insert(key.to_string(), any_to_json(&any));
                            }
                        }
                        Some(serde_json::Value::Object(map))
                    }
                    _ => None,
                };
            }
            for (path, value) in nodes.iter(&txn) {
                let Out::YMap(entry) = value else {
                    return Err(AppError::Internal(format!(
                        "invalid granular scene snapshot: node '{path}' is not a Y.Map"
                    )));
                };
                let get_any = |key: &str| -> Option<Any> {
                    match entry.get(&txn, key) {
                        Some(Out::Any(a)) => Some(a),
                        _ => None,
                    }
                };
                let parent_id = get_any("parent_id").and_then(|a| any_to_string(&a));
                let name = get_any("name").and_then(|a| any_to_string(&a)).unwrap_or_default();
                let kind = get_any("kind")
                    .and_then(|a| any_to_string(&a))
                    .unwrap_or_else(default_node_kind);
                let transform = get_any("transform")
                    .and_then(|a| any_to_f64_array::<9>(&a))
                    .unwrap_or([0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
                let material = get_any("material")
                    .map(|a| any_to_json(&a))
                    .unwrap_or(serde_json::Value::Null);
                let lighting = get_any("lighting")
                    .map(|a| any_to_json(&a))
                    .unwrap_or(serde_json::Value::Null);
                let deleted = get_any("deleted").map(|a| any_to_bool(&a, false)).unwrap_or(false);
                let visible = get_any("visible").map(|a| any_to_bool(&a, true)).unwrap_or(true);
                let primitive = get_any("primitive").and_then(|a| match a {
                    Any::Null | Any::Undefined => None,
                    other => Some(any_to_json(&other)),
                });
                let glb_node_path = get_any("glb_node_path").and_then(|a| any_to_string(&a));
                let csg = get_any("csg").and_then(|a| match a {
                    Any::Null | Any::Undefined => None,
                    other => Some(any_to_json(&other)),
                });
                let mesh_ops = get_any("mesh_ops").and_then(|a| match a {
                    Any::Null | Any::Undefined => None,
                    other => Some(any_to_json(&other)),
                });

                scene.nodes.insert(
                    path.to_string(),
                    SemanticNode {
                        parent_id,
                        transform,
                        material,
                        lighting,
                        deleted,
                        name,
                        kind,
                        primitive,
                        glb_node_path,
                        visible,
                        csg,
                        mesh_ops,
                    },
                );
            }
            return Ok(scene);
        }
    }

    // Legacy fallback: whole-scene JSON inside a single Y.Text.
    let Some(text) = txn.get_text(LEGACY_TEXT_KEY) else {
        return Ok(SemanticScene::default());
    };
    let json_str = text.get_string(&txn);
    if json_str.trim().is_empty() {
        return Ok(SemanticScene::default());
    }
    serde_json::from_str(&json_str)
        .map_err(|e| AppError::Internal(format!("deserialize semantic scene from Yrs: {e}")))
}

/// Detects every disjoint directed cycle (`A -> B -> ... -> A`) in a parent-pointer
/// map, returning one deterministic representative node id per cycle (`SA4-04`).
pub fn detect_hierarchy_cycles(nodes: &BTreeMap<String, SemanticNode>) -> Vec<String> {
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: HashMap<&str, u8> = HashMap::new();
    let mut cycles: Vec<String> = Vec::new();
    for (node_id, node) in nodes {
        if node.deleted {
            continue;
        }
        let mut cur = Some(node_id.as_str());
        let mut chain: Vec<&str> = Vec::new();
        let mut chain_pos: HashMap<&str, usize> = HashMap::new();
        while let Some(id) = cur {
            if let Some(&pos) = chain_pos.get(id) {
                let representative = chain
                    .get(pos..)
                    .unwrap_or(&[])
                    .iter()
                    .min()
                    .copied()
                    .unwrap_or(id)
                    .to_string();
                if !cycles.contains(&representative) {
                    cycles.push(representative);
                }
                break;
            }
            if state.get(id).copied() == Some(2) {
                break;
            }
            chain_pos.insert(id, chain.len());
            chain.push(id);
            cur = nodes
                .get(id)
                .filter(|n| !n.deleted)
                .and_then(|n| n.parent_id.as_deref());
        }
        for visited in chain {
            state.insert(visited, 2);
        }
    }
    cycles.sort();
    cycles
}

/// Detects whether a parent-pointer map contains any directed cycle (`A -> B -> ... -> A`).
pub fn detect_hierarchy_cycle(nodes: &BTreeMap<String, SemanticNode>) -> Option<String> {
    detect_hierarchy_cycles(nodes).into_iter().next()
}

fn node_in_hierarchy_cycle(nodes: &BTreeMap<String, SemanticNode>, node_id: &str) -> bool {
    let Some(start) = nodes.get(node_id).filter(|n| !n.deleted) else {
        return false;
    };
    let mut cur = start.parent_id.as_deref();
    let mut seen: HashSet<&str> = HashSet::new();
    while let Some(id) = cur {
        if id == node_id {
            return true;
        }
        if !seen.insert(id) {
            return false;
        }
        cur = nodes
            .get(id)
            .filter(|n| !n.deleted)
            .and_then(|n| n.parent_id.as_deref());
    }
    false
}

fn node_modified_from(base: &SemanticNode, candidate: &SemanticNode) -> bool {
    base.parent_id != candidate.parent_id
        || base.transform != candidate.transform
        || base.material != candidate.material
        || base.lighting != candidate.lighting
        || base.deleted != candidate.deleted
        || base.name != candidate.name
        || base.kind != candidate.kind
        || base.primitive != candidate.primitive
        || base.glb_node_path != candidate.glb_node_path
        || base.visible != candidate.visible
        || base.csg != candidate.csg
        || base.mesh_ops != candidate.mesh_ops
}

fn invalid_resolution(conflict_id: &str, detail: &str) -> AppError {
    AppError::BadRequest {
        code: "ERR_INVALID_RESOLUTION",
        message: format!("conflict '{conflict_id}' has invalid resolution: {detail}"),
    }
}

fn parse_custom_value<T: DeserializeOwned>(
    conflict_id: &str,
    res: &ConflictResolutionEntry,
) -> Result<T, AppError> {
    let raw = res
        .custom_value
        .as_ref()
        .ok_or_else(|| invalid_resolution(conflict_id, "missing custom_value"))?;
    serde_json::from_value(raw.clone())
        .map_err(|e| invalid_resolution(conflict_id, &format!("invalid custom_value: {e}")))
}

fn parse_custom_parent(
    conflict_id: &str,
    res: &ConflictResolutionEntry,
) -> Result<Option<String>, AppError> {
    let raw = res
        .custom_value
        .as_ref()
        .ok_or_else(|| invalid_resolution(conflict_id, "missing custom_value"))?;
    match raw {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(parent) => Ok(Some(parent.clone())),
        _ => Err(invalid_resolution(
            conflict_id,
            "custom_value must be a parent_id string or null",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn merge_node_field<T>(
    path: &str,
    field_key: &str,
    property_kind: &str,
    base_val: &T,
    source_val: &T,
    target_val: &T,
    resolution_map: &HashMap<&str, &ConflictResolutionEntry>,
    conflicts: &mut Vec<MergeConflictDto>,
) -> Result<T, AppError>
where
    T: PartialEq + Clone + Serialize + DeserializeOwned,
{
    if source_val == target_val || source_val == base_val {
        return Ok(target_val.clone());
    }
    if target_val == base_val {
        return Ok(source_val.clone());
    }
    let cid = format!("{path}::{field_key}");
    if let Some(res) = resolution_map.get(cid.as_str()) {
        return match res.strategy {
            ConflictResolutionStrategy::Ours => Ok(target_val.clone()),
            ConflictResolutionStrategy::Theirs => Ok(source_val.clone()),
            ConflictResolutionStrategy::Custom => parse_custom_value(&cid, res),
        };
    }
    conflicts.push(MergeConflictDto {
        conflict_id: cid,
        node_uuid_path: path.to_string(),
        property_kind: property_kind.to_string(),
        base_value: serde_json::to_value(base_val).unwrap_or_default(),
        source_value: serde_json::to_value(source_val).unwrap_or_default(),
        target_value: serde_json::to_value(target_val).unwrap_or_default(),
    });
    Ok(target_val.clone())
}

/// Executes a pure, off-transaction 3-way semantic diff across `base`, `source`,
/// and `target`, optionally applying user-supplied resolutions (`OURS`, `THEIRS`, `CUSTOM`).
pub fn compute_three_way_diff(
    base: &SemanticScene,
    source: &SemanticScene,
    target: &SemanticScene,
    resolutions: &[ConflictResolutionEntry],
) -> Result<SemanticMergeEvaluation, AppError> {
    let resolution_map: HashMap<&str, &ConflictResolutionEntry> = resolutions
        .iter()
        .map(|r| (r.conflict_id.as_str(), r))
        .collect();

    let mut conflicts: Vec<MergeConflictDto> = Vec::new();
    let mut merged = SemanticScene::default();

    // 1. Active Asset Version Drift check
    if source.active_asset_version_id == target.active_asset_version_id
        || source.active_asset_version_id == base.active_asset_version_id
    {
        merged.active_asset_version_id = target.active_asset_version_id;
    } else if target.active_asset_version_id == base.active_asset_version_id {
        merged.active_asset_version_id = source.active_asset_version_id;
    } else {
        let cid = "scene::active_asset_version_id".to_string();
        if let Some(res) = resolution_map.get(cid.as_str()) {
            merged.active_asset_version_id = match res.strategy {
                ConflictResolutionStrategy::Ours => target.active_asset_version_id,
                ConflictResolutionStrategy::Theirs => source.active_asset_version_id,
                ConflictResolutionStrategy::Custom => {
                    let raw = res.custom_value.as_ref().ok_or_else(|| {
                        invalid_resolution(&cid, "missing custom_value UUID")
                    })?;
                    let code = raw.as_str().ok_or_else(|| {
                        invalid_resolution(&cid, "custom_value must be a UUID string")
                    })?;
                    Some(Uuid::parse_str(code).map_err(|e| {
                        invalid_resolution(&cid, &format!("custom_value is not a valid UUID: {e}"))
                    })?)
                }
            };
        } else {
            merged.active_asset_version_id = target.active_asset_version_id;
            conflicts.push(MergeConflictDto {
                conflict_id: cid,
                node_uuid_path: "scene".into(),
                property_kind: "ASSET_VERSION_DRIFT".into(),
                base_value: serde_json::json!(base.active_asset_version_id),
                source_value: serde_json::json!(source.active_asset_version_id),
                target_value: serde_json::json!(target.active_asset_version_id),
            });
        }
    }

    // 1b. Scene environment 3-way merge (`AUDIT-P1-12`)
    merged.environment = merge_node_field(
        "scene",
        "environment",
        "ENVIRONMENT",
        &base.environment,
        &source.environment,
        &target.environment,
        &resolution_map,
        &mut conflicts,
    )?;

    // Collect union of all node paths
    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    all_paths.extend(base.nodes.keys().cloned());
    all_paths.extend(source.nodes.keys().cloned());
    all_paths.extend(target.nodes.keys().cloned());

    for path in all_paths {
        let b = base.nodes.get(&path);
        let s = source.nodes.get(&path);
        let t = target.nodes.get(&path);

        match (b, s, t) {
            (None, Some(sn), None) => {
                merged.nodes.insert(path, sn.clone());
            }
            (None, None, Some(tn)) => {
                merged.nodes.insert(path, tn.clone());
            }
            (None, Some(sn), Some(tn)) => {
                if sn == tn {
                    merged.nodes.insert(path, tn.clone());
                } else {
                    let cid = format!("{path}::add_add");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        let chosen = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.clone(),
                            ConflictResolutionStrategy::Theirs => sn.clone(),
                            ConflictResolutionStrategy::Custom => {
                                parse_custom_value::<SemanticNode>(&cid, res)?
                            }
                        };
                        merged.nodes.insert(path, chosen);
                    } else {
                        merged.nodes.insert(path.clone(), tn.clone());
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path,
                            property_kind: "ADD_ADD".into(),
                            base_value: serde_json::Value::Null,
                            source_value: serde_json::to_value(sn).unwrap_or_default(),
                            target_value: serde_json::to_value(tn).unwrap_or_default(),
                        });
                    }
                }
            }
            (Some(bn), s_opt, t_opt) => {
                let s_deleted = s_opt.map(|n| n.deleted).unwrap_or(true);
                let t_deleted = t_opt.map(|n| n.deleted).unwrap_or(true);

                // Delete-Modify conflict check
                if s_deleted && !t_deleted {
                    let tn = t_opt.ok_or_else(|| {
                        AppError::Internal(
                            "merge invariant violated: target node missing after deletion check"
                                .into(),
                        )
                    })?;
                    if node_modified_from(bn, tn) {
                        let cid = format!("{path}::delete_modify");
                        if let Some(res) = resolution_map.get(cid.as_str()) {
                            match res.strategy {
                                ConflictResolutionStrategy::Ours => {
                                    merged.nodes.insert(path, tn.clone());
                                }
                                ConflictResolutionStrategy::Theirs => {
                                    let mut del = bn.clone();
                                    del.deleted = true;
                                    merged.nodes.insert(path, del);
                                }
                                ConflictResolutionStrategy::Custom => {
                                    let custom = parse_custom_value::<SemanticNode>(&cid, res)?;
                                    merged.nodes.insert(path, custom);
                                }
                            }
                        } else {
                            merged.nodes.insert(path.clone(), tn.clone());
                            conflicts.push(MergeConflictDto {
                                conflict_id: cid,
                                node_uuid_path: path,
                                property_kind: "DELETE_MODIFY".into(),
                                base_value: serde_json::to_value(bn).unwrap_or_default(),
                                source_value: serde_json::json!({ "deleted": true }),
                                target_value: serde_json::to_value(tn).unwrap_or_default(),
                            });
                        }
                    } else {
                        let mut del = bn.clone();
                        del.deleted = true;
                        merged.nodes.insert(path, del);
                    }
                    continue;
                }

                if t_deleted && !s_deleted {
                    let sn = s_opt.ok_or_else(|| {
                        AppError::Internal(
                            "merge invariant violated: source node missing after deletion check"
                                .into(),
                        )
                    })?;
                    if node_modified_from(bn, sn) {
                        let cid = format!("{path}::delete_modify");
                        if let Some(res) = resolution_map.get(cid.as_str()) {
                            match res.strategy {
                                ConflictResolutionStrategy::Ours => {
                                    let mut del = bn.clone();
                                    del.deleted = true;
                                    merged.nodes.insert(path, del);
                                }
                                ConflictResolutionStrategy::Theirs => {
                                    merged.nodes.insert(path, sn.clone());
                                }
                                ConflictResolutionStrategy::Custom => {
                                    let custom = parse_custom_value::<SemanticNode>(&cid, res)?;
                                    merged.nodes.insert(path, custom);
                                }
                            }
                        } else {
                            let mut del = bn.clone();
                            del.deleted = true;
                            merged.nodes.insert(path.clone(), del);
                            conflicts.push(MergeConflictDto {
                                conflict_id: cid,
                                node_uuid_path: path,
                                property_kind: "DELETE_MODIFY".into(),
                                base_value: serde_json::to_value(bn).unwrap_or_default(),
                                source_value: serde_json::to_value(sn).unwrap_or_default(),
                                target_value: serde_json::json!({ "deleted": true }),
                            });
                        }
                    } else {
                        let mut del = bn.clone();
                        del.deleted = true;
                        merged.nodes.insert(path, del);
                    }
                    continue;
                }

                if s_deleted && t_deleted {
                    let mut del = bn.clone();
                    del.deleted = true;
                    merged.nodes.insert(path, del);
                    continue;
                }

                // Both source & target exist and are not deleted -> property-by-property 3-way merge
                let sn = s_opt.ok_or_else(|| {
                    AppError::Internal(
                        "merge invariant violated: source node missing for live-node merge".into(),
                    )
                })?;
                let tn = t_opt.ok_or_else(|| {
                    AppError::Internal(
                        "merge invariant violated: target node missing for live-node merge".into(),
                    )
                })?;
                let mut out = bn.clone();
                out.deleted = false;

                // Parent hierarchy merge
                if sn.parent_id == tn.parent_id || sn.parent_id == bn.parent_id {
                    out.parent_id = tn.parent_id.clone();
                } else if tn.parent_id == bn.parent_id {
                    out.parent_id = sn.parent_id.clone();
                } else {
                    let cid = format!("{path}::parent_id");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.parent_id = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.parent_id.clone(),
                            ConflictResolutionStrategy::Theirs => sn.parent_id.clone(),
                            ConflictResolutionStrategy::Custom => parse_custom_parent(&cid, res)?,
                        };
                    } else {
                        out.parent_id = tn.parent_id.clone();
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path.clone(),
                            property_kind: "HIERARCHY_PARENT".into(),
                            base_value: serde_json::json!(bn.parent_id),
                            source_value: serde_json::json!(sn.parent_id),
                            target_value: serde_json::json!(tn.parent_id),
                        });
                    }
                }

                // Transform merge
                if sn.transform == tn.transform || sn.transform == bn.transform {
                    out.transform = tn.transform;
                } else if tn.transform == bn.transform {
                    out.transform = sn.transform;
                } else {
                    let cid = format!("{path}::transform");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.transform = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.transform,
                            ConflictResolutionStrategy::Theirs => sn.transform,
                            ConflictResolutionStrategy::Custom => {
                                parse_custom_value::<[f64; 9]>(&cid, res)?
                            }
                        };
                    } else {
                        out.transform = tn.transform;
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path.clone(),
                            property_kind: "TRANSFORM".into(),
                            base_value: serde_json::json!(bn.transform),
                            source_value: serde_json::json!(sn.transform),
                            target_value: serde_json::json!(tn.transform),
                        });
                    }
                }

                // Material merge
                if sn.material == tn.material || sn.material == bn.material {
                    out.material = tn.material.clone();
                } else if tn.material == bn.material {
                    out.material = sn.material.clone();
                } else {
                    let cid = format!("{path}::material");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.material = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.material.clone(),
                            ConflictResolutionStrategy::Theirs => sn.material.clone(),
                            ConflictResolutionStrategy::Custom => res
                                .custom_value
                                .clone()
                                .ok_or_else(|| {
                                    invalid_resolution(&cid, "missing custom_value")
                                })?,
                        };
                    } else {
                        out.material = tn.material.clone();
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path.clone(),
                            property_kind: "MATERIAL".into(),
                            base_value: bn.material.clone(),
                            source_value: sn.material.clone(),
                            target_value: tn.material.clone(),
                        });
                    }
                }

                // Lighting merge
                out.lighting = merge_node_field(
                    &path,
                    "lighting",
                    "LIGHTING",
                    &bn.lighting,
                    &sn.lighting,
                    &tn.lighting,
                    &resolution_map,
                    &mut conflicts,
                )?;

                // Granular metadata & modeling field merges
                out.name = merge_node_field(
                    &path,
                    "name",
                    "NAME",
                    &bn.name,
                    &sn.name,
                    &tn.name,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.kind = merge_node_field(
                    &path,
                    "kind",
                    "KIND",
                    &bn.kind,
                    &sn.kind,
                    &tn.kind,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.primitive = merge_node_field(
                    &path,
                    "primitive",
                    "PRIMITIVE",
                    &bn.primitive,
                    &sn.primitive,
                    &tn.primitive,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.glb_node_path = merge_node_field(
                    &path,
                    "glb_node_path",
                    "GLB_NODE_PATH",
                    &bn.glb_node_path,
                    &sn.glb_node_path,
                    &tn.glb_node_path,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.visible = merge_node_field(
                    &path,
                    "visible",
                    "VISIBILITY",
                    &bn.visible,
                    &sn.visible,
                    &tn.visible,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.csg = merge_node_field(
                    &path,
                    "csg",
                    "CSG",
                    &bn.csg,
                    &sn.csg,
                    &tn.csg,
                    &resolution_map,
                    &mut conflicts,
                )?;
                out.mesh_ops = merge_node_field(
                    &path,
                    "mesh_ops",
                    "MESH_OPS",
                    &bn.mesh_ops,
                    &sn.mesh_ops,
                    &tn.mesh_ops,
                    &resolution_map,
                    &mut conflicts,
                )?;

                merged.nodes.insert(path, out);
            }
            (None, None, None) => {}
        }
    }

    // 2. Post-merge Hierarchy DAG Cycle check (e.g. source sets A.parent=B while target sets B.parent=A).
    //    Re-run detection after applying resolutions so ALL disjoint cycles are emitted
    //    and any resolution that reintroduces a cycle is rejected (`SA4-04`).
    let mut emitted_cycle_conflicts: HashSet<String> = HashSet::new();
    loop {
        let cycles = detect_hierarchy_cycles(&merged.nodes);
        if cycles.is_empty() {
            break;
        }
        let mut applied_any = false;
        for cycle_node in cycles {
            let cid = format!("{cycle_node}::hierarchy_dag_cycle");
            if let Some(res) = resolution_map.get(cid.as_str()) {
                let new_parent = match res.strategy {
                    ConflictResolutionStrategy::Ours => target
                        .nodes
                        .get(&cycle_node)
                        .and_then(|n| n.parent_id.clone()),
                    ConflictResolutionStrategy::Theirs => source
                        .nodes
                        .get(&cycle_node)
                        .and_then(|n| n.parent_id.clone()),
                    ConflictResolutionStrategy::Custom => parse_custom_parent(&cid, res)?,
                };
                // Validate the replacement parent does not keep/reintroduce a cycle.
                let mut candidate = merged.nodes.clone();
                if let Some(node) = candidate.get_mut(&cycle_node) {
                    node.parent_id = new_parent.clone();
                }
                if node_in_hierarchy_cycle(&candidate, &cycle_node) {
                    return Err(invalid_resolution(
                        &cid,
                        &format!(
                            "resolved parent for '{cycle_node}' reintroduces a hierarchy cycle"
                        ),
                    ));
                }
                if let Some(node) = merged.nodes.get_mut(&cycle_node) {
                    node.parent_id = new_parent;
                }
                applied_any = true;
            } else if emitted_cycle_conflicts.insert(cid.clone()) {
                conflicts.push(MergeConflictDto {
                    conflict_id: cid,
                    node_uuid_path: cycle_node.clone(),
                    property_kind: "HIERARCHY_DAG_CYCLE".into(),
                    base_value: serde_json::json!(
                        base.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())
                    ),
                    source_value: serde_json::json!(
                        source
                            .nodes
                            .get(&cycle_node)
                            .and_then(|n| n.parent_id.clone())
                    ),
                    target_value: serde_json::json!(
                        target
                            .nodes
                            .get(&cycle_node)
                            .and_then(|n| n.parent_id.clone())
                    ),
                });
            }
        }
        if !applied_any {
            break;
        }
    }

    Ok(SemanticMergeEvaluation {
        merged_scene: merged,
        conflicts,
    })
}

type MergeRequestStateRow = (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, String);
type MergeBranchSnapshotRow = (Uuid, Option<Uuid>, i64);
type MergeBranchLockRow = (Uuid, Option<Uuid>, bool, i64, Option<Uuid>, String);
type MergeRequestRow = (
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Option<Uuid>,
    String,
    serde_json::Value,
);

struct MergeCommitOutcome {
    dto: MergeRequestDto,
    target_branch_id: Uuid,
    merged_snapshot_id: Uuid,
    new_sequence: u64,
    merged_payload: Vec<u8>,
    target_review_status: ReviewStatus,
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

/// Executes a 3-way semantic branch merge request (`AC-07`):
/// 1. Materializes authoritative source & target branch docs (latest snapshot + live
///    `crdt_update_log` deltas) and computes the 3-way semantic diff **outside** the
///    commit transaction.
/// 2. Opens a short transaction locking both `source_branch_id` and `target_branch_id` (`FOR UPDATE`).
/// 3. Re-verifies BOTH `head_snapshot_id` AND `last_crdt_sequence` match Phase A -> if drifted,
///    rolls back and returns `409 ERR_MERGE_HEAD_DRIFT`.
/// 4. Applies merged scene causally onto the hydrated target doc, inserts `POST_MERGE` snapshot at
///    `last_crdt_sequence + 1`, advances `target_branch` head/sequence/active asset, marks MR
///    `MERGED`, and appends `audit_logs` + `outbox_events`.
pub async fn execute_merge(
    pool: &PgPool,
    org_id: Uuid,
    actor_id: Uuid,
    merge_request_id: Uuid,
    resolutions: &[ConflictResolutionEntry],
) -> Result<MergeRequestDto, AppError> {
    let outcome = execute_merge_inner(pool, org_id, actor_id, merge_request_id, resolutions).await?;
    Ok(outcome.dto)
}

/// Executes a merge and reloads/broadcasts the authoritative branch epoch to live WS rooms
/// after the commit succeeds (`AUDIT-P0-06`).
pub async fn execute_merge_and_broadcast(
    pool: &PgPool,
    ws_hub: &WsHub,
    org_id: Uuid,
    actor_id: Uuid,
    merge_request_id: Uuid,
    resolutions: &[ConflictResolutionEntry],
) -> Result<MergeRequestDto, AppError> {
    let outcome = execute_merge_inner(pool, org_id, actor_id, merge_request_id, resolutions).await?;
    if let Err(err) = ws_hub
        .reload_and_broadcast_branch_epoch(
            outcome.target_branch_id,
            Some(outcome.merged_snapshot_id),
            outcome.new_sequence,
            &outcome.merged_payload,
            outcome.target_review_status,
            false,
        )
        .await
    {
        tracing::error!(
            branch_id = %outcome.target_branch_id,
            merge_request_id = %merge_request_id,
            error = %err,
            "merge committed but branch epoch reload/broadcast failed"
        );
    }
    Ok(outcome.dto)
}

async fn execute_merge_inner(
    pool: &PgPool,
    org_id: Uuid,
    actor_id: Uuid,
    merge_request_id: Uuid,
    resolutions: &[ConflictResolutionEntry],
) -> Result<MergeCommitOutcome, AppError> {
    // Phase A: Off-transaction read, authoritative materialization, and 3-way semantic diff
    let (
        scene_id,
        source_branch_id,
        target_branch_id,
        base_snap_id,
        source_snap_id,
        target_snap_id,
        source_head_id,
        source_seq,
        target_head_id,
        target_seq,
        base_bytes,
        source_mat,
        target_mat,
    ) = {
        let mut rtx = begin_tenant_tx(pool, org_id, actor_id).await?;
        let mr_row: Option<MergeRequestStateRow> = sqlx::query_as(
            "SELECT scene_id, source_branch_id, target_branch_id,
                    common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id,
                    status::text
             FROM branch_merge_requests
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(merge_request_id)
        .fetch_optional(&mut *rtx)
        .await?;

        let Some((scene_id, src_b, tgt_b, base_s, src_s, tgt_s, status_str)) = mr_row else {
            return Err(AppError::NotFound(format!(
                "merge request {merge_request_id} not found"
            )));
        };

        if status_str == "MERGED" || status_str == "CLOSED" {
            return Err(AppError::Conflict {
                code: "ERR_MERGE_ALREADY_FINALIZED",
                message: format!("merge request {merge_request_id} is already {status_str}"),
            });
        }

        // Capture branch heads + CRDT sequences BEFORE materialization so a live WS
        // update committing concurrently produces a detectable drift in Phase B.
        let branch_rows: Vec<MergeBranchSnapshotRow> = sqlx::query_as(
            "SELECT id, head_snapshot_id, last_crdt_sequence
             FROM scene_branches
             WHERE org_id = $1 AND scene_id = $2 AND id IN ($3, $4)",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(src_b)
        .bind(tgt_b)
        .fetch_all(&mut *rtx)
        .await?;

        let src_row = branch_rows
            .iter()
            .find(|r| r.0 == src_b)
            .ok_or_else(|| AppError::NotFound("source branch missing".into()))?;
        let tgt_row = branch_rows
            .iter()
            .find(|r| r.0 == tgt_b)
            .ok_or_else(|| AppError::NotFound("target branch missing".into()))?;

        let source_head_id = src_row.1;
        let source_seq = src_row.2 as u64;
        let target_head_id = tgt_row.1;
        let target_seq = tgt_row.2 as u64;

        // The MR pins the branch heads evaluated at creation time; if a new
        // snapshot advanced either head, the MR is stale -> 409 drift.
        if source_head_id != Some(src_s) || target_head_id != Some(tgt_s) {
            return Err(AppError::Conflict {
                code: "ERR_MERGE_HEAD_DRIFT",
                message: format!(
                    "branch head drifted since merge evaluation (source expected {:?} got {:?}; target expected {:?} got {:?})",
                    Some(src_s),
                    source_head_id,
                    Some(tgt_s),
                    target_head_id
                ),
            });
        }

        let (base_payload, base_payload_sha256): (Vec<u8>, String) = sqlx::query_as(
            "SELECT snapshot_payload, payload_sha256
             FROM crdt_snapshots
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(base_s)
        .fetch_one(&mut *rtx)
        .await?;
        verify_snapshot_payload_sha256(base_s, &base_payload, &base_payload_sha256)?;

        // Materialize the authoritative branch docs from latest snapshot + all
        // durable `crdt_update_log` deltas (`AUDIT-P0-04`).
        let source_mat =
            materialize_branch_doc_in_tx(&mut rtx, org_id, scene_id, src_b).await?;
        let target_mat =
            materialize_branch_doc_in_tx(&mut rtx, org_id, scene_id, tgt_b).await?;

        rtx.commit().await?;
        (
            scene_id,
            src_b,
            tgt_b,
            base_s,
            src_s,
            tgt_s,
            source_head_id,
            source_seq,
            target_head_id,
            target_seq,
            base_payload,
            source_mat,
            target_mat,
        )
    };

    // Pure CPU off-transaction semantic diff
    let base_scene = decode_scene_snapshot_yrs(&base_bytes)?;
    let source_scene = decode_scene_snapshot_yrs(&source_mat.full_state_v1)?;
    let target_scene = decode_scene_snapshot_yrs(&target_mat.full_state_v1)?;

    let eval = compute_three_way_diff(&base_scene, &source_scene, &target_scene, resolutions)?;
    if !eval.conflicts.is_empty() {
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
        let status_row: Option<(String,)> = sqlx::query_as(
            "SELECT status::text
             FROM branch_merge_requests
             WHERE org_id = $1 AND id = $2
             FOR UPDATE",
        )
        .bind(org_id)
        .bind(merge_request_id)
        .fetch_optional(&mut *tx)
        .await?;
        match status_row {
            None => {
                return Err(AppError::NotFound(format!(
                    "merge request {merge_request_id} not found"
                )));
            }
            Some((status_str,)) if status_str == "MERGED" || status_str == "CLOSED" => {
                return Err(AppError::Conflict {
                    code: "ERR_MERGE_ALREADY_FINALIZED",
                    message: format!(
                        "merge request {merge_request_id} is already {status_str}"
                    ),
                });
            }
            Some(_) => {}
        }
        let updated = sqlx::query(
            "UPDATE branch_merge_requests
             SET status = 'CONFLICT_DETECTED',
                 conflict_report = $1,
                 updated_at = NOW()
             WHERE org_id = $2 AND id = $3
               AND status NOT IN ('MERGED', 'CLOSED')",
        )
        .bind(serde_json::to_value(&eval.conflicts).unwrap_or_default())
        .bind(org_id)
        .bind(merge_request_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(AppError::Conflict {
                code: "ERR_MERGE_ALREADY_FINALIZED",
                message: format!(
                    "merge request {merge_request_id} was finalized concurrently"
                ),
            });
        }
        tx.commit().await?;

        return Err(AppError::Conflict {
            code: "ERR_MERGE_CONFLICTS_UNRESOLVED",
            message: format!(
                "{} semantic merge conflict(s) require resolution",
                eval.conflicts.len()
            ),
        });
    }

    // Final safety assertion: never persist a cyclic hierarchy DAG (`SA4-04`).
    if let Some(cycle_node) = detect_hierarchy_cycle(&eval.merged_scene.nodes) {
        return Err(AppError::BadRequest {
            code: "ERR_INVALID_RESOLUTION",
            message: format!(
                "merged scene retains a hierarchy cycle involving '{cycle_node}'"
            ),
        });
    }

    // Causal Yrs merge: mutate the hydrated target doc in place so ancestry survives.
    let (merged_sv, merged_payload, merged_sha256) =
        apply_semantic_scene_to_doc(&target_mat.doc, &eval.merged_scene)?;

    // Phase B: Short optimistic commit transaction locking both branches FOR UPDATE
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

    // Lock both branches in deterministic UUID order to prevent deadlock
    let (first_b, second_b) = if source_branch_id < target_branch_id {
        (source_branch_id, target_branch_id)
    } else {
        (target_branch_id, source_branch_id)
    };

    let locked_rows: Vec<MergeBranchLockRow> = sqlx::query_as(
        "SELECT id, head_snapshot_id, is_release_locked, last_crdt_sequence,
                active_asset_version_id, review_status::text
         FROM scene_branches
         WHERE org_id = $1 AND scene_id = $2 AND id IN ($3, $4)
         ORDER BY id ASC
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(first_b)
    .bind(second_b)
    .fetch_all(&mut *tx)
    .await?;

    let src_row = locked_rows
        .iter()
        .find(|r| r.0 == source_branch_id)
        .ok_or_else(|| AppError::NotFound("source branch missing".into()))?;
    let tgt_row = locked_rows
        .iter()
        .find(|r| r.0 == target_branch_id)
        .ok_or_else(|| AppError::NotFound("target branch missing".into()))?;

    if tgt_row.2 {
        return Err(AppError::Conflict {
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "target branch is release-locked".into(),
        });
    }

    // Optimistic drift guard: BOTH head_snapshot_id AND last_crdt_sequence
    // for BOTH source and target MUST match Phase A materialization.
    if src_row.1 != source_head_id
        || src_row.3 as u64 != source_seq
        || tgt_row.1 != target_head_id
        || tgt_row.3 as u64 != target_seq
    {
        return Err(AppError::Conflict {
            code: "ERR_MERGE_HEAD_DRIFT",
            message: format!(
                "branch drifted since merge evaluation (source head expected {:?} got {:?}, seq expected {} got {}; target head expected {:?} got {:?}, seq expected {} got {})",
                source_head_id,
                src_row.1,
                source_seq,
                src_row.3,
                target_head_id,
                tgt_row.1,
                target_seq,
                tgt_row.3
            ),
        });
    }

    // Re-check MR status under FOR UPDATE to prevent concurrent double-merge.
    let mr_status: Option<(String,)> = sqlx::query_as(
        "SELECT status::text
         FROM branch_merge_requests
         WHERE org_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(merge_request_id)
    .fetch_optional(&mut *tx)
    .await?;
    match mr_status {
        None => {
            return Err(AppError::NotFound(format!(
                "merge request {merge_request_id} not found"
            )));
        }
        Some((status_str,)) if status_str == "MERGED" || status_str == "CLOSED" => {
            return Err(AppError::Conflict {
                code: "ERR_MERGE_ALREADY_FINALIZED",
                message: format!("merge request {merge_request_id} is already {status_str}"),
            });
        }
        Some(_) => {}
    }

    let new_seq = tgt_row.3 + 1;

    // Validate + sync active asset version when the merged scene changes it (`SA4-06`).
    if let Some(av_id) = eval.merged_scene.active_asset_version_id {
        if Some(av_id) != tgt_row.4 {
            let exists: Option<i32> = sqlx::query_scalar(
                "SELECT 1
                 FROM asset_versions
                 WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND id = $4
                 LIMIT 1",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(target_branch_id)
            .bind(av_id)
            .fetch_optional(&mut *tx)
            .await?;
            if exists.is_none() {
                return Err(AppError::BadRequest {
                    code: "ERR_INVALID_RESOLUTION",
                    message: format!(
                        "merged active_asset_version_id {av_id} does not exist for target branch {target_branch_id}"
                    ),
                });
            }
        }
    }

    // Insert POST_MERGE snapshot on target branch at monotonic branch_sequence.
    let merged_snapshot_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO crdt_snapshots (
            id, org_id, scene_id, branch_id, parent_snapshot_id,
            branch_sequence, state_vector, snapshot_payload, payload_sha256,
            reason, created_by
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'POST_MERGE', $10)",
    )
    .bind(merged_snapshot_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(target_branch_id)
    .bind(target_head_id)
    .bind(new_seq)
    .bind(&merged_sv)
    .bind(&merged_payload)
    .bind(&merged_sha256)
    .bind(actor_id)
    .execute(&mut *tx)
    .await?;

    // Advance target branch head, sequence, and active asset version atomically.
    sqlx::query(
        "UPDATE scene_branches
         SET head_snapshot_id = $1,
             last_crdt_sequence = $2,
             active_asset_version_id = COALESCE($3, active_asset_version_id),
             updated_at = NOW()
         WHERE org_id = $4 AND scene_id = $5 AND id = $6",
    )
    .bind(merged_snapshot_id)
    .bind(new_seq)
    .bind(eval.merged_scene.active_asset_version_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(target_branch_id)
    .execute(&mut *tx)
    .await?;

    // Mark merge request MERGED (guarded against concurrent finalization).
    let updated_mr = sqlx::query(
        "UPDATE branch_merge_requests
         SET status = 'MERGED',
             result_snapshot_id = $1,
             conflict_resolutions = $2,
             merged_by = $3,
             merged_at = NOW(),
             updated_at = NOW()
         WHERE org_id = $4 AND id = $5
           AND status NOT IN ('MERGED', 'CLOSED')",
    )
    .bind(merged_snapshot_id)
    .bind(serde_json::to_value(resolutions).unwrap_or_default())
    .bind(actor_id)
    .bind(org_id)
    .bind(merge_request_id)
    .execute(&mut *tx)
    .await?;
    if updated_mr.rows_affected() == 0 {
        return Err(AppError::Conflict {
            code: "ERR_MERGE_ALREADY_FINALIZED",
            message: format!("merge request {merge_request_id} was finalized concurrently"),
        });
    }

    // Append cryptographic audit log + outbox event
    sqlx::query(
        "INSERT INTO audit_logs (
            org_id, actor_type, actor_user_id, action,
            resource_type, resource_id, branch_id, before_state, after_state
        ) VALUES ($1, 'USER', $2, 'BRANCH_MERGED', 'branch_merge_request', $3, $4, $5, $6)",
    )
    .bind(org_id)
    .bind(actor_id)
    .bind(merge_request_id)
    .bind(target_branch_id)
    .bind(serde_json::json!({
        "source_snapshot_id": source_snap_id,
        "target_snapshot_id": target_snap_id,
        "source_sequence": source_seq,
        "target_sequence": target_seq,
    }))
    .bind(serde_json::json!({
        "merged_snapshot_id": merged_snapshot_id,
        "branch_sequence": new_seq,
        "active_asset_version_id": eval.merged_scene.active_asset_version_id,
        "status": "MERGED"
    }))
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO outbox_events (org_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, 'branch_merge_request', $2, 'BranchMerged', $3)",
    )
    .bind(org_id)
    .bind(merge_request_id)
    .bind(serde_json::json!({
        "merge_request_id": merge_request_id,
        "target_branch_id": target_branch_id,
        "merged_snapshot_id": merged_snapshot_id,
        "branch_sequence": new_seq,
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(MergeCommitOutcome {
        dto: MergeRequestDto {
            id: merge_request_id,
            scene_id,
            source_branch_id,
            target_branch_id,
            common_ancestor_snapshot_id: base_snap_id,
            source_snapshot_id: source_snap_id,
            target_snapshot_id: target_snap_id,
            result_snapshot_id: Some(merged_snapshot_id),
            status: MergeStatus::Merged,
            conflicts: vec![],
        },
        target_branch_id,
        merged_snapshot_id,
        new_sequence: new_seq as u64,
        merged_payload,
        target_review_status: parse_review_status_db(&tgt_row.5),
    })
}

fn parse_merge_status(s: &str) -> MergeStatus {
    match s {
        "CONFLICT_DETECTED" => MergeStatus::ConflictDetected,
        "READY_TO_MERGE" => MergeStatus::ReadyToMerge,
        "MERGED" => MergeStatus::Merged,
        "CLOSED" => MergeStatus::Closed,
        _ => MergeStatus::Open,
    }
}

#[derive(Debug, Deserialize)]
pub struct ListMergeRequestsQuery {
    pub scene_id: Option<Uuid>,
}

/// `GET /api/v1/merge-requests?scene_id=...`
pub async fn list_merge_requests_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Query(q): Query<ListMergeRequestsQuery>,
) -> Result<Json<Vec<MergeRequestDto>>, AppError> {
    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let rows: Vec<MergeRequestRow> = sqlx::query_as(
        "SELECT id, scene_id, source_branch_id, target_branch_id,
                common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id,
                result_snapshot_id, status::text, conflict_report
         FROM branch_merge_requests
         WHERE org_id = $1 AND ($2::uuid IS NULL OR scene_id = $2)
         ORDER BY created_at DESC",
    )
    .bind(claims.org_id)
    .bind(q.scene_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let items = rows
        .into_iter()
        .map(|r| {
            let conflicts: Vec<MergeConflictDto> =
                serde_json::from_value(r.9).unwrap_or_default();
            MergeRequestDto {
                id: r.0,
                scene_id: r.1,
                source_branch_id: r.2,
                target_branch_id: r.3,
                common_ancestor_snapshot_id: r.4,
                source_snapshot_id: r.5,
                target_snapshot_id: r.6,
                result_snapshot_id: r.7,
                status: parse_merge_status(&r.8),
                conflicts,
            }
        })
        .collect();
    Ok(Json(items))
}

/// Walks `crdt_snapshots.parent_snapshot_id` from `head_snapshot_id` to the root,
/// returning the snapshot lineage ordered newest -> oldest (`SA4-15`).
async fn load_snapshot_lineage(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    scene_id: Uuid,
    head_snapshot_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let mut lineage = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut cur = Some(head_snapshot_id);
    while let Some(snapshot_id) = cur {
        if !seen.insert(snapshot_id) {
            break;
        }
        lineage.push(snapshot_id);
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT parent_snapshot_id
             FROM crdt_snapshots
             WHERE org_id = $1 AND scene_id = $2 AND id = $3",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(snapshot_id)
        .fetch_optional(&mut **tx)
        .await?;
        cur = row.and_then(|r| r.0);
    }
    Ok(lineage)
}

/// `POST /api/v1/merge-requests` — opens a 3-way semantic merge request and computes its initial diff.
pub async fn create_merge_request_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Json(req): Json<CreateMergeRequest>,
) -> Result<(StatusCode, Json<MergeRequestDto>), AppError> {
    if req.source_branch_id == req.target_branch_id {
        return Err(AppError::BadRequest {
            code: "ERR_SAME_BRANCH_MERGE",
            message: "source_branch_id and target_branch_id must be distinct".into(),
        });
    }

    let (
        scene_id,
        ancestor_snap_id,
        source_snap_id,
        target_snap_id,
        base_bytes,
        source_bytes,
        target_bytes,
    ) = {
        let mut rtx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

        // Merge RBAC (`AUDIT-P1-08`): only ADMIN / TECH_ARTIST may open merges.
        rbac::require_branch_workspace_role(
            &mut rtx,
            &claims,
            req.target_branch_id,
            &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        )
        .await?;

        let src: Option<(Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
            "SELECT scene_id, base_snapshot_id, head_snapshot_id
             FROM scene_branches WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(req.source_branch_id)
        .fetch_optional(&mut *rtx)
        .await?;
        let Some((src_scene, src_base, src_head)) = src else {
            return Err(AppError::NotFound("source branch not found".into()));
        };

        let tgt: Option<(Uuid, Option<Uuid>, Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT scene_id, base_snapshot_id, head_snapshot_id, is_release_locked
             FROM scene_branches WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(req.target_branch_id)
        .fetch_optional(&mut *rtx)
        .await?;
        let Some((tgt_scene, tgt_base, tgt_head, tgt_locked)) = tgt else {
            return Err(AppError::NotFound("target branch not found".into()));
        };

        if src_scene != tgt_scene {
            return Err(AppError::BadRequest {
                code: "ERR_SCENE_MISMATCH",
                message: "source and target branches must belong to the same scene".into(),
            });
        }
        if tgt_locked {
            return Err(AppError::Conflict {
                code: "ERR_BRANCH_RELEASE_LOCKED",
                message: "target branch is release-locked".into(),
            });
        }

        let source_snap_id = src_head.ok_or_else(|| AppError::Conflict {
            code: "ERR_MISSING_BRANCH_SNAPSHOT",
            message: "source branch does not have a head snapshot".into(),
        })?;
        let target_snap_id = tgt_head.ok_or_else(|| AppError::Conflict {
            code: "ERR_MISSING_BRANCH_SNAPSHOT",
            message: "target branch does not have a head snapshot".into(),
        })?;

        // True lowest common ancestor via `parent_snapshot_id` walk (`SA4-15`):
        // never arbitrarily treat target edits as the base.
        let src_lineage = load_snapshot_lineage(
            &mut rtx,
            claims.org_id,
            src_scene,
            source_snap_id,
        )
        .await?;
        let tgt_lineage = load_snapshot_lineage(
            &mut rtx,
            claims.org_id,
            tgt_scene,
            target_snap_id,
        )
        .await?;
        let src_ancestors: HashSet<Uuid> = src_lineage.iter().copied().collect();
        let ancestor_snap_id = if let Some(lca) = tgt_lineage
            .iter()
            .copied()
            .find(|id| src_ancestors.contains(id))
        {
            lca
        } else if let Some(shared_base) = src_base
            .filter(|b| tgt_lineage.contains(b) || Some(*b) == tgt_base)
            .or_else(|| tgt_base.filter(|b| src_lineage.contains(b)))
        {
            shared_base
        } else {
            return Err(AppError::Conflict {
                code: "ERR_MISSING_COMMON_ANCESTOR",
                message: "source and target branches share no common ancestor snapshot".into(),
            });
        };

        let (base_payload, base_payload_sha256): (Vec<u8>, String) = sqlx::query_as(
            "SELECT snapshot_payload, payload_sha256
             FROM crdt_snapshots
             WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(ancestor_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
        verify_snapshot_payload_sha256(ancestor_snap_id, &base_payload, &base_payload_sha256)?;
        let (src_payload, src_payload_sha256): (Vec<u8>, String) = sqlx::query_as(
            "SELECT snapshot_payload, payload_sha256
             FROM crdt_snapshots
             WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(source_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
        verify_snapshot_payload_sha256(source_snap_id, &src_payload, &src_payload_sha256)?;
        let (tgt_payload, tgt_payload_sha256): (Vec<u8>, String) = sqlx::query_as(
            "SELECT snapshot_payload, payload_sha256
             FROM crdt_snapshots
             WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(target_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
        verify_snapshot_payload_sha256(target_snap_id, &tgt_payload, &tgt_payload_sha256)?;
        rtx.commit().await?;

        (
            src_scene,
            ancestor_snap_id,
            source_snap_id,
            target_snap_id,
            base_payload,
            src_payload,
            tgt_payload,
        )
    };

    let base_scene = decode_scene_snapshot_yrs(&base_bytes)?;
    let source_scene = decode_scene_snapshot_yrs(&source_bytes)?;
    let target_scene = decode_scene_snapshot_yrs(&target_bytes)?;
    let eval = compute_three_way_diff(&base_scene, &source_scene, &target_scene, &[])?;

    let (status, status_sql) = if eval.conflicts.is_empty() {
        (MergeStatus::ReadyToMerge, "READY_TO_MERGE")
    } else {
        (MergeStatus::ConflictDetected, "CONFLICT_DETECTED")
    };
    let conflict_json = serde_json::to_value(&eval.conflicts).unwrap_or_default();
    let mr_id = Uuid::new_v4();

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;

    // Re-enforce merge RBAC inside the write transaction (`AUDIT-P1-08`).
    rbac::require_branch_workspace_role(
        &mut tx,
        &claims,
        req.target_branch_id,
        &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
    )
    .await?;

    // Lock target branch FOR SHARE before inserting the MR (`SA4-16`).
    let target_locked: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id
         FROM scene_branches
         WHERE org_id = $1 AND id = $2
         FOR SHARE",
    )
    .bind(claims.org_id)
    .bind(req.target_branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    if target_locked.is_none() {
        return Err(AppError::NotFound("target branch not found".into()));
    }

    sqlx::query(
        "INSERT INTO branch_merge_requests (
            id, org_id, scene_id, source_branch_id, target_branch_id,
            common_ancestor_snapshot_id, source_snapshot_id, target_snapshot_id,
            status, conflict_report, created_by
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::merge_status_enum, $10, $11)",
    )
    .bind(mr_id)
    .bind(claims.org_id)
    .bind(scene_id)
    .bind(req.source_branch_id)
    .bind(req.target_branch_id)
    .bind(ancestor_snap_id)
    .bind(source_snap_id)
    .bind(target_snap_id)
    .bind(status_sql)
    .bind(&conflict_json)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(MergeRequestDto {
            id: mr_id,
            scene_id,
            source_branch_id: req.source_branch_id,
            target_branch_id: req.target_branch_id,
            common_ancestor_snapshot_id: ancestor_snap_id,
            source_snapshot_id: source_snap_id,
            target_snapshot_id: target_snap_id,
            result_snapshot_id: None,
            status,
            conflicts: eval.conflicts,
        }),
    ))
}

/// `POST /api/v1/merge-requests/{id}/merge`
pub async fn merge_branch_handler(
    State(state): State<AppState>,
    AuthenticatedUser(claims): AuthenticatedUser,
    Path(merge_request_id): Path<Uuid>,
    Json(req): Json<ResolveMergeRequest>,
) -> Result<Json<MergeRequestDto>, AppError> {
    // Merge RBAC (`AUDIT-P1-08`): only ADMIN / TECH_ARTIST may execute merges.
    let mut rtx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
    let target_branch_row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT target_branch_id
         FROM branch_merge_requests
         WHERE org_id = $1 AND id = $2",
    )
    .bind(claims.org_id)
    .bind(merge_request_id)
    .fetch_optional(&mut *rtx)
    .await?;
    let Some((target_branch_id,)) = target_branch_row else {
        return Err(AppError::NotFound(format!(
            "merge request {merge_request_id} not found"
        )));
    };
    rbac::require_branch_workspace_role(
        &mut rtx,
        &claims,
        target_branch_id,
        &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
    )
    .await?;
    rtx.commit().await?;

    let dto = execute_merge_and_broadcast(
        &state.db,
        &state.ws_hub,
        claims.org_id,
        claims.sub,
        merge_request_id,
        &req.resolutions,
    )
    .await?;
    Ok(Json(dto))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::Text;

    #[test]
    fn granular_snapshot_round_trips_all_semantic_node_fields() {
        let mut scene = SemanticScene {
            active_asset_version_id: Some(Uuid::new_v4()),
            environment: Some(serde_json::json!({
                "preset": "studio_softbox",
                "exposure": 1.25,
                "gridVisible": true,
                "snapSize": 0.5,
                "angleSnapDeg": 15
            })),
            nodes: BTreeMap::new(),
        };
        scene.nodes.insert(
            "root/hero_box".into(),
            SemanticNode {
                parent_id: Some("root".into()),
                transform: [1.0, 2.0, 3.0, 0.1, 0.2, 0.3, 1.5, 1.5, 1.5],
                material: serde_json::json!({ "color": "#F2542D", "roughness": 0.35 }),
                lighting: serde_json::json!({ "intensity": 1.2 }),
                deleted: false,
                name: "Hero Box".into(),
                kind: "primitive".into(),
                primitive: Some(serde_json::json!({ "type": "box", "params": { "w": 2, "h": 1, "d": 1 } })),
                glb_node_path: Some("Scene/HeroBox".into()),
                visible: false,
                csg: Some(serde_json::json!({ "op": "subtract", "childOrder": ["a", "b"] })),
                mesh_ops: Some(serde_json::json!([{ "op": "extrude", "face_ids": [0], "distance": 0.4 }])),
            },
        );

        let (_sv, payload, sha) = encode_scene_snapshot_yrs(&scene).expect("encode granular yrs");
        assert_eq!(sha.len(), 64);

        let decoded = decode_scene_snapshot_yrs(&payload).expect("decode granular yrs");
        assert_eq!(decoded, scene);
    }

    #[test]
    fn legacy_ytext_snapshot_decodes_cleanly() {
        let mut scene = SemanticScene::default();
        scene.nodes.insert(
            "legacy_node".into(),
            SemanticNode {
                name: "Legacy".into(),
                ..Default::default()
            },
        );
        let json = serde_json::to_string(&scene).unwrap();
        let doc = Doc::new();
        {
            let text = doc.get_or_insert_text(LEGACY_TEXT_KEY);
            let mut txn = doc.transact_mut();
            text.push(&mut txn, &json);
        }
        let payload = doc.transact().encode_state_as_update_v1(&StateVector::default());

        let decoded = decode_scene_snapshot_yrs(&payload).expect("decode legacy Y.Text");
        assert_eq!(decoded.nodes["legacy_node"].name, "Legacy");
    }

    #[test]
    fn three_way_diff_preserves_and_conflicts_on_new_semantic_fields() {
        let mut base = SemanticScene::default();
        base.nodes.insert(
            "node_1".into(),
            SemanticNode {
                name: "Cube".into(),
                kind: "primitive".into(),
                primitive: Some(serde_json::json!({ "type": "box", "params": { "w": 1.0 } })),
                glb_node_path: None,
                visible: true,
                csg: Some(serde_json::json!({ "op": "union", "childOrder": ["a", "b"] })),
                mesh_ops: Some(serde_json::json!([])),
                ..Default::default()
            },
        );

        // Non-conflicting edits spread across source and target
        let mut source = base.clone();
        let s_node = source.nodes.get_mut("node_1").unwrap();
        s_node.name = "Renamed Cube".into();
        s_node.primitive = Some(serde_json::json!({ "type": "box", "params": { "w": 2.5 } }));
        s_node.mesh_ops = Some(serde_json::json!([{ "op": "inset", "thickness": 0.1 }]));

        let mut target = base.clone();
        let t_node = target.nodes.get_mut("node_1").unwrap();
        t_node.visible = false;
        t_node.csg = Some(serde_json::json!({ "op": "subtract", "childOrder": ["a", "b"] }));

        let clean = compute_three_way_diff(&base, &source, &target, &[])
            .expect("diff must succeed without invalid custom resolutions");
        assert!(clean.conflicts.is_empty(), "expected no conflicts: {:?}", clean.conflicts);
        let merged = &clean.merged_scene.nodes["node_1"];
        assert_eq!(merged.name, "Renamed Cube");
        assert_eq!(merged.primitive, source.nodes["node_1"].primitive);
        assert_eq!(merged.mesh_ops, source.nodes["node_1"].mesh_ops);
        assert!(!merged.visible);
        assert_eq!(merged.csg, target.nodes["node_1"].csg);

        // Conflicting edits on name, kind, visible, primitive, glb_node_path, csg, mesh_ops
        let mut src_c = base.clone();
        let sc = src_c.nodes.get_mut("node_1").unwrap();
        sc.name = "Source Name".into();
        sc.kind = "editable_mesh".into();
        sc.visible = false;
        sc.primitive = Some(serde_json::json!({ "type": "sphere" }));
        sc.glb_node_path = Some("src/part".into());
        sc.csg = Some(serde_json::json!({ "op": "intersect" }));
        sc.mesh_ops = Some(serde_json::json!([{ "op": "extrude", "distance": 1.0 }]));

        let mut tgt_c = base.clone();
        let tc = tgt_c.nodes.get_mut("node_1").unwrap();
        tc.name = "Target Name".into();
        tc.kind = "csg".into();
        tc.visible = false; // identical edit -> no conflict
        tc.primitive = Some(serde_json::json!({ "type": "cylinder" }));
        tc.glb_node_path = Some("tgt/part".into());
        tc.csg = Some(serde_json::json!({ "op": "subtract" }));
        tc.mesh_ops = Some(serde_json::json!([{ "op": "bevel", "width": 0.2 }]));

        let conflicted = compute_three_way_diff(&base, &src_c, &tgt_c, &[])
            .expect("diff without resolutions must succeed (conflicts reported in DTO)");
        let kinds: HashSet<&str> = conflicted
            .conflicts
            .iter()
            .map(|c| c.property_kind.as_str())
            .collect();
        for expected in [
            "NAME",
            "KIND",
            "PRIMITIVE",
            "GLB_NODE_PATH",
            "CSG",
            "MESH_OPS",
        ] {
            assert!(kinds.contains(expected), "missing conflict {expected} in {kinds:?}");
        }
        assert!(!kinds.contains("VISIBILITY"), "identical visibility change should not conflict");
        assert!(!conflicted.merged_scene.nodes["node_1"].visible);

        // Resolving `node_1::name` with THEIRS applies source value
        let resolved = compute_three_way_diff(
            &base,
            &src_c,
            &tgt_c,
            &[ConflictResolutionEntry {
                conflict_id: "node_1::name".into(),
                strategy: ConflictResolutionStrategy::Theirs,
                custom_value: None,
            }],
        )
        .expect("valid resolution");
        assert_eq!(resolved.merged_scene.nodes["node_1"].name, "Source Name");
    }

    #[test]
    fn decodes_real_js_yjs_granular_update() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;

        // Real Y.encodeStateAsUpdate(doc) bytes emitted by `apps/web/src/sync/yjsSceneBinding.ts`
        const REAL_JS_YJS_UPDATE_B64: &str = "ARD6tJXqAwAnAQVzY2VuZQVub2RlcwEoAQVzY2VuZRdhY3RpdmVfYXNzZXRfdmVyc2lvbl9pZAF3JDExMTExMTExLTExMTEtNDExMS04MTExLTExMTExMTExMTExMScA+rSV6gMADG5vZGUveWpzX2JveAEoAPq0leoDAglwYXJlbnRfaWQBfigA+rSV6gMCBG5hbWUBdw9ZanMgSW50ZXJvcCBCb3goAPq0leoDAgRraW5kAXcJcHJpbWl0aXZlKAD6tJXqAwIJdHJhbnNmb3JtAXUJfQF9An0DfQB8PwAAAH0AfQJ9An0CKAD6tJXqAwIIbWF0ZXJpYWwBdgMFY29sb3J3ByNGMjU0MkQJbWV0YWxuZXNzfD9AAAAJcm91Z2huZXNzfD6AAAAoAPq0leoDAghsaWdodGluZwF+KAD6tJXqAwIJcHJpbWl0aXZlAXYCBHR5cGV3A2JveAZwYXJhbXN2AwV3aWR0aH0CBmhlaWdodH0BBWRlcHRofQEoAPq0leoDAgNjc2cBfigA+rSV6gMCDWdsYl9ub2RlX3BhdGgBfigA+rSV6gMCCG1lc2hfb3BzAXUBdgMCb3B3B2V4dHJ1ZGUIZmFjZV9pZHN1An0AfQEIZGlzdGFuY2V7P9mZmZmZmZooAPq0leoDAgd2aXNpYmxlAXgoAPq0leoDAgdkZWxldGVkAXkoAQVzY2VuZQtlbnZpcm9ubWVudAF2BQZwcmVzZXR3DnN0dWRpb19zb2Z0Ym94CGV4cG9zdXJlfQELZ3JpZFZpc2libGV4CHNuYXBTaXplfD6AAAAMYW5nbGVTbmFwRGVnfQ8A";

        let raw = STANDARD
            .decode(REAL_JS_YJS_UPDATE_B64)
            .expect("valid base64 from JS yjs");
        let decoded = decode_scene_snapshot_yrs(&raw)
            .expect("Rust yrs 0.21 must decode real JS yjs granular update");

        assert_eq!(
            decoded.active_asset_version_id,
            Some(Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap())
        );
        let node = decoded
            .nodes
            .get("node/yjs_box")
            .expect("node/yjs_box must exist");
        assert_eq!(node.name, "Yjs Interop Box");
        assert_eq!(node.kind, "primitive");
        assert_eq!(node.transform, [1.0, 2.0, 3.0, 0.0, 0.5, 0.0, 2.0, 2.0, 2.0]);
        assert_eq!(
            node.material,
            serde_json::json!({ "color": "#F2542D", "metalness": 0.75, "roughness": 0.25 })
        );
        assert_eq!(
            node.primitive,
            Some(serde_json::json!({ "type": "box", "params": { "width": 2, "height": 1, "depth": 1 } }))
        );
        assert_eq!(
            node.mesh_ops,
            Some(serde_json::json!([{ "op": "extrude", "face_ids": [0, 1], "distance": 0.4 }]))
        );
        assert!(node.visible);
        assert!(!node.deleted);
        assert_eq!(
            decoded.environment,
            Some(serde_json::json!({
                "preset": "studio_softbox",
                "exposure": 1,
                "gridVisible": true,
                "snapSize": 0.25,
                "angleSnapDeg": 15
            }))
        );
    }

    #[test]
    fn scene_environment_round_trips_and_conflicts_three_way() {
        let base = SemanticScene {
            environment: Some(serde_json::json!({
                "preset": "studio_softbox",
                "exposure": 1,
                "gridVisible": true,
                "snapSize": 0.25,
                "angleSnapDeg": 15
            })),
            ..Default::default()
        };

        let (_sv, payload, _sha) = encode_scene_snapshot_yrs(&base).expect("encode env scene");
        let decoded = decode_scene_snapshot_yrs(&payload).expect("decode env scene");
        assert_eq!(decoded.environment, base.environment);

        // Non-conflicting change: only source edits environment -> taken cleanly.
        let mut source = base.clone();
        source.environment = Some(serde_json::json!({
            "preset": "automotive_rim",
            "exposure": 1.0,
            "gridVisible": true,
            "snapSize": 0.25,
            "angleSnapDeg": 15
        }));
        let clean = compute_three_way_diff(&base, &source, &base, &[]).expect("clean env diff");
        assert!(clean.conflicts.is_empty());
        assert_eq!(clean.merged_scene.environment, source.environment);

        // Both source and target edit environment differently -> conflict ENVIRONMENT.
        let mut target = base.clone();
        target.environment = Some(serde_json::json!({
            "preset": "dark_clay",
            "exposure": 0.6,
            "gridVisible": false,
            "snapSize": 0.25,
            "angleSnapDeg": 15
        }));
        let conflicted = compute_three_way_diff(&base, &source, &target, &[])
            .expect("env conflict must be reportable");
        assert!(conflicted.conflicts.iter().any(|c| {
            c.conflict_id == "scene::environment" && c.property_kind == "ENVIRONMENT"
        }));

        let resolved = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "scene::environment".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(serde_json::json!({
                    "preset": "daylight",
                    "exposure": 1.1,
                    "gridVisible": true,
                    "snapSize": 0.5,
                    "angleSnapDeg": 5
                })),
            }],
        )
        .expect("valid environment custom resolution");
        assert_eq!(
            resolved.merged_scene.environment.unwrap()["preset"],
            serde_json::json!("daylight")
        );
    }

    #[test]
    fn restore_vs_delete_detects_base_deleted_state_change() {
        // Base node is already soft-deleted; source restores it while target keeps it deleted.
        // Because `deleted` now participates in `node_modified_from`, this is a conflict.
        let mut base = SemanticScene::default();
        let mut deleted_node = SemanticNode {
            name: "Restored".into(),
            deleted: true,
            ..Default::default()
        };
        deleted_node.transform[0] = 1.0;
        base.nodes.insert("n_restore".into(), deleted_node.clone());

        let mut source = base.clone();
        source.nodes.get_mut("n_restore").unwrap().deleted = false;

        let mut target = base.clone();
        target.nodes.get_mut("n_restore").unwrap().deleted = true;

        let eval = compute_three_way_diff(&base, &source, &target, &[]).expect("diff");
        assert!(eval
            .conflicts
            .iter()
            .any(|c| c.conflict_id == "n_restore::delete_modify"
                && c.property_kind == "DELETE_MODIFY"));
    }

    #[test]
    fn multiple_disjoint_dag_cycles_are_all_reported_and_revalidated() {
        fn node(parent: Option<&str>) -> SemanticNode {
            SemanticNode {
                parent_id: parent.map(str::to_string),
                ..Default::default()
            }
        }
        let mut base = SemanticScene::default();
        for id in ["node_a", "node_b", "node_c", "node_d"] {
            base.nodes.insert(id.into(), node(None));
        }

        let mut source = base.clone();
        source.nodes.get_mut("node_a").unwrap().parent_id = Some("node_b".into());
        source.nodes.get_mut("node_c").unwrap().parent_id = Some("node_d".into());

        let mut target = base.clone();
        target.nodes.get_mut("node_b").unwrap().parent_id = Some("node_a".into());
        target.nodes.get_mut("node_d").unwrap().parent_id = Some("node_c".into());

        let conflicted = compute_three_way_diff(&base, &source, &target, &[]).expect("diff");
        let cycle_conflicts: Vec<&MergeConflictDto> = conflicted
            .conflicts
            .iter()
            .filter(|c| c.property_kind == "HIERARCHY_DAG_CYCLE")
            .collect();
        assert_eq!(
            cycle_conflicts.len(),
            2,
            "both disjoint cycles must be reported: {:?}",
            conflicted.conflicts
        );

        // Resolving only one cycle still leaves the other conflict reported.
        let one_resolved = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "node_a::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(serde_json::Value::Null),
            }],
        )
        .expect("partial cycle resolution");
        assert_eq!(
            one_resolved
                .conflicts
                .iter()
                .filter(|c| c.property_kind == "HIERARCHY_DAG_CYCLE")
                .count(),
            1
        );
        assert!(!node_in_hierarchy_cycle(&one_resolved.merged_scene.nodes, "node_a"));

        // A resolution that reintroduces a cycle is rejected with 400 ERR_INVALID_RESOLUTION.
        let bad = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "node_a::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(serde_json::json!("node_b")),
            }],
        )
        .expect_err("reintroduced cycle must be rejected");
        assert_eq!(bad.code(), "ERR_INVALID_RESOLUTION");

        let resolved_both = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[
                ConflictResolutionEntry {
                    conflict_id: "node_a::hierarchy_dag_cycle".into(),
                    strategy: ConflictResolutionStrategy::Custom,
                    custom_value: Some(serde_json::Value::Null),
                },
                ConflictResolutionEntry {
                    conflict_id: "node_c::hierarchy_dag_cycle".into(),
                    strategy: ConflictResolutionStrategy::Custom,
                    custom_value: Some(serde_json::Value::Null),
                },
            ],
        )
        .expect("both cycles resolvable");
        assert!(resolved_both.conflicts.is_empty());
        assert!(detect_hierarchy_cycles(&resolved_both.merged_scene.nodes).is_empty());
    }

    #[test]
    fn malformed_granular_snapshot_is_rejected_instead_of_empty_scene() {
        // Non-empty granular "scene" root without "nodes" -> hard error.
        let doc = Doc::new();
        {
            let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
            let mut txn = doc.transact_mut();
            root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, "stale");
        }
        let payload = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let err = decode_scene_snapshot_yrs(&payload).expect_err("missing nodes must fail");
        assert_eq!(err.code(), "ERR_INTERNAL");
        assert!(err.to_string().contains("missing or wrong-type nodes map"));

        // Wrong-type "nodes" (plain string instead of Y.Map) -> hard error.
        let doc2 = Doc::new();
        {
            let root = doc2.get_or_insert_map(SCENE_ROOT_KEY);
            let mut txn = doc2.transact_mut();
            root.insert(&mut txn, SCENE_NODES_KEY, "not-a-map");
        }
        let payload2 = doc2
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let err2 = decode_scene_snapshot_yrs(&payload2).expect_err("wrong-type nodes must fail");
        assert_eq!(err2.code(), "ERR_INTERNAL");
        assert!(err2.to_string().contains("missing or wrong-type nodes map"));
    }

    #[test]
    fn invalid_custom_resolutions_return_400_and_add_add_reports_correct_kind() {
        let base = SemanticScene::default();
        let mut source = base.clone();
        source.nodes.insert(
            "n1".into(),
            SemanticNode {
                transform: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                ..Default::default()
            },
        );
        let mut target = base.clone();
        target.nodes.insert(
            "n1".into(),
            SemanticNode {
                transform: [2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                ..Default::default()
            },
        );

        // add_add conflict must be labelled ADD_ADD (not TRANSFORM) (`SA4-19`).
        let eval = compute_three_way_diff(&base, &source, &target, &[]).expect("diff");
        let add_add = eval
            .conflicts
            .iter()
            .find(|c| c.conflict_id == "n1::add_add")
            .expect("add_add conflict");
        assert_eq!(add_add.property_kind, "ADD_ADD");

        // Invalid transform custom payload -> 400 ERR_INVALID_RESOLUTION.
        let err = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "n1::add_add".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(serde_json::json!({ "not": "a node" })),
            }],
        )
        .expect_err("invalid custom SemanticNode must be rejected");
        assert_eq!(err.code(), "ERR_INVALID_RESOLUTION");
        assert_eq!(err.status_code(), axum::http::StatusCode::BAD_REQUEST);

        // Invalid/missing asset-version custom UUID -> 400 ERR_INVALID_RESOLUTION.
        let mut drift_base = SemanticScene {
            active_asset_version_id: Some(Uuid::from_u128(1)),
            ..Default::default()
        };
        drift_base.nodes.clear();
        let mut drift_src = drift_base.clone();
        drift_src.active_asset_version_id = Some(Uuid::from_u128(2));
        let mut drift_tgt = drift_base.clone();
        drift_tgt.active_asset_version_id = Some(Uuid::from_u128(3));

        let missing = compute_three_way_diff(
            &drift_base,
            &drift_src,
            &drift_tgt,
            &[ConflictResolutionEntry {
                conflict_id: "scene::active_asset_version_id".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: None,
            }],
        )
        .expect_err("missing asset uuid custom must fail");
        assert_eq!(missing.code(), "ERR_INVALID_RESOLUTION");

        let invalid = compute_three_way_diff(
            &drift_base,
            &drift_src,
            &drift_tgt,
            &[ConflictResolutionEntry {
                conflict_id: "scene::active_asset_version_id".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(serde_json::json!("not-a-uuid")),
            }],
        )
        .expect_err("invalid asset uuid custom must fail");
        assert_eq!(invalid.code(), "ERR_INVALID_RESOLUTION");
    }

    #[test]
    fn causal_apply_preserves_client_history_and_hashes_deterministically() {
        // Hydrated target doc containing existing client CRDT history.
        let target_doc = Doc::new();
        {
            let root = target_doc.get_or_insert_map(SCENE_ROOT_KEY);
            let mut txn = target_doc.transact_mut();
            let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
            let entry = nodes.insert(&mut txn, "node/legacy", MapPrelim::default());
            entry.insert(&mut txn, "name", "Before Merge");
            entry.insert(&mut txn, "deleted", false);
        }
        let before_payload = target_doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let before_sv = target_doc.transact().state_vector();
        let before_client_ids: Vec<_> = before_sv.iter().map(|(id, _)| *id).collect();

        let mut merged = SemanticScene {
            active_asset_version_id: Some(Uuid::from_u128(99)),
            environment: Some(serde_json::json!({"preset": "studio_softbox", "exposure": 1})),
            nodes: BTreeMap::new(),
        };
        merged.nodes.insert(
            "node/legacy".into(),
            SemanticNode {
                name: "After Merge".into(),
                kind: "primitive".into(),
                ..Default::default()
            },
        );

        let (_sv1, payload1, sha1) =
            apply_semantic_scene_to_doc(&target_doc, &merged).expect("causal apply");
        let (_sv2, payload2, sha2) =
            apply_semantic_scene_to_doc(&target_doc, &merged).expect("repeat causal apply");

        // Deterministic canonical hash across repeated causal applies and fresh encodes.
        assert_eq!(sha1, sha2);
        assert_eq!(payload1, payload2);
        let (_sv_fresh, _payload_fresh, sha_fresh) =
            encode_scene_snapshot_yrs(&merged).expect("fresh encode");
        let (_sv_fresh2, _payload_fresh2, sha_fresh2) =
            encode_scene_snapshot_yrs(&merged).expect("repeat fresh encode");
        assert_eq!(sha_fresh, sha_fresh2);

        // Existing client lineage is preserved in the state vector.
        let after_sv = target_doc.transact().state_vector();
        for client_id in &before_client_ids {
            assert!(after_sv.iter().any(|(id, _)| *id == *client_id));
        }

        // Applying the causal update to a live client doc yields the merged scene.
        let client_doc = Doc::new();
        {
            let upd = Update::decode_v1(&before_payload).expect("decode before");
            let mut txn = client_doc.transact_mut();
            txn.apply_update(upd).expect("client hydrate");
        }
        {
            let upd = Update::decode_v1(&payload1).expect("decode causal merge");
            let mut txn = client_doc.transact_mut();
            txn.apply_update(upd).expect("client apply merge");
        }
        let client_payload = client_doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let decoded_client = decode_scene_snapshot_yrs(&client_payload).expect("decode client");
        assert_eq!(decoded_client, merged);

        // Canonical hash ignores JSON object key insertion order.
        let mut reordered_env = serde_json::Map::new();
        reordered_env.insert("exposure".into(), serde_json::json!(1));
        reordered_env.insert("preset".into(), serde_json::json!("studio_softbox"));
        let mut reordered = merged.clone();
        reordered.environment = Some(serde_json::Value::Object(reordered_env));
        let (_sv3, _payload3, sha3) =
            encode_scene_snapshot_yrs(&reordered).expect("reordered encode");
        assert_eq!(sha_fresh, sha3);
    }
}
