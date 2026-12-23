//! 3-Way Semantic Branch Merge Engine (`AC-07`, `WORKFLOW §3`).
//!
//! Performs off-transaction 3-way semantic diff across `base_snapshot_id`,
//! `source_snapshot_id`, and `target_snapshot_id` decoded from `Yrs` snapshots,
//! detecting Transform, Material, Lighting, Delete-Modify, Hierarchy DAG Cycle,
//! and Asset Version Drift conflicts, followed by a short optimistic `FOR UPDATE`
//! commit transaction enforcing `409 ERR_MERGE_HEAD_DRIFT`.

use crate::auth::AuthenticatedUser;
use crate::db::begin_tenant_tx;
use crate::error::AppError;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ConflictResolutionEntry, ConflictResolutionStrategy, CreateMergeRequest, MergeConflictDto,
    MergeRequestDto, MergeStatus, ResolveMergeRequest,
};
use sqlx::PgPool;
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
    pub nodes: BTreeMap<String, SemanticNode>,
}

/// Output of the off-transaction 3-way semantic diff engine.
#[derive(Debug, Clone)]
pub struct SemanticMergeEvaluation {
    pub merged_scene: SemanticScene,
    pub conflicts: Vec<MergeConflictDto>,
}

/// Converts a [`serde_json::Value`] into a [`yrs::Any`] (embedded, deep).
fn json_to_any(value: &serde_json::Value) -> Any {
    match value {
        serde_json::Value::Null => Any::Null,
        serde_json::Value::Bool(b) => Any::Bool(*b),
        serde_json::Value::Number(n) => Any::Number(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => Any::String(s.as_str().into()),
        serde_json::Value::Array(items) => {
            Any::Array(items.iter().map(json_to_any).collect::<Vec<_>>().into())
        }
        serde_json::Value::Object(map) => Any::Map(
            map.iter()
                .map(|(k, v)| (k.clone(), json_to_any(v)))
                .collect::<HashMap<_, _>>()
                .into(),
        ),
    }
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
/// Legacy root `Y.Text` name used by pre-v3.2 snapshots (whole-scene JSON blob).
const LEGACY_TEXT_KEY: &str = "semantic_scene";

/// Encodes a [`SemanticScene`] as a **granular** `Yrs::Doc` (root `Y.Map "scene"` +
/// per-node nested `Y.Map`s) so concurrent edits to different nodes merge cleanly
/// at the CRDT level, not as opaque text characters.
///
/// Returns (`state_vector`, `snapshot_payload`, `sha256`) — the on-disk
/// `crdt_snapshots` column layout is unchanged.
pub fn encode_scene_snapshot_yrs(scene: &SemanticScene) -> Result<(Vec<u8>, Vec<u8>, String), AppError> {
    let doc = Doc::new();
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
            match &node.parent_id {
                Some(p) => entry.insert(&mut txn, "parent_id", p.clone()),
                None => entry.insert(&mut txn, "parent_id", Any::Null),
            };
            entry.insert(&mut txn, "name", node.name.clone());
            entry.insert(&mut txn, "kind", node.kind.clone());
            entry.insert(&mut txn, "transform", json_to_any(&serde_json::json!(node.transform)));
            entry.insert(&mut txn, "material", json_to_any(&node.material));
            entry.insert(&mut txn, "lighting", json_to_any(&node.lighting));
            entry.insert(&mut txn, "deleted", node.deleted);
            entry.insert(&mut txn, "visible", node.visible);
            match &node.primitive {
                Some(p) => entry.insert(&mut txn, "primitive", json_to_any(p)),
                None => entry.insert(&mut txn, "primitive", Any::Null),
            };
            match &node.glb_node_path {
                Some(p) => entry.insert(&mut txn, "glb_node_path", p.clone()),
                None => entry.insert(&mut txn, "glb_node_path", Any::Null),
            };
            match &node.csg {
                Some(c) => entry.insert(&mut txn, "csg", json_to_any(c)),
                None => entry.insert(&mut txn, "csg", Any::Null),
            };
            match &node.mesh_ops {
                Some(ops) => entry.insert(&mut txn, "mesh_ops", json_to_any(ops)),
                None => entry.insert(&mut txn, "mesh_ops", Any::Null),
            };
        }
    }
    let txn = doc.transact();
    let sv = txn.state_vector().encode_v1();
    let payload = txn.encode_state_as_update_v1(&StateVector::default());
    let sha256 = hex::encode(Sha256::digest(&payload));
    Ok((sv, payload, sha256))
}

/// Decodes a granular `Yrs::Doc` scene snapshot into a [`SemanticScene`].
///
/// Tolerant of legacy snapshots (whole scene JSON inside a single `Y.Text
/// "semantic_scene"`): when the granular root map is absent, the legacy text
/// blob is parsed instead, so pre-upgrade `crdt_snapshots` rows keep working.
pub fn decode_scene_snapshot_yrs(payload: &[u8]) -> Result<SemanticScene, AppError> {
    let update = Update::decode_v1(payload)
        .map_err(|e| AppError::Internal(format!("decode Yrs snapshot: {e}")))?;
    let doc = Doc::new();
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| AppError::Internal(format!("apply Yrs snapshot update: {e}")))?;
    }
    let txn = doc.transact();
    if let Some(root) = txn.get_map(SCENE_ROOT_KEY) {
        if let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) {
        let mut scene = SemanticScene::default();
        if let Some(Out::Any(any)) = root.get(&txn, SCENE_ACTIVE_ASSET_KEY) {
            scene.active_asset_version_id = any_to_string(&any)
                .and_then(|s| Uuid::parse_str(&s).ok());
        }
        for (path, value) in nodes.iter(&txn) {
            let Out::YMap(entry) = value else { continue };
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

/// Detects whether a parent-pointer map contains any directed cycle (`A -> B -> ... -> A`).
pub fn detect_hierarchy_cycle(nodes: &BTreeMap<String, SemanticNode>) -> Option<String> {
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: HashMap<&str, u8> = HashMap::new();
    for (node_id, node) in nodes {
        if node.deleted {
            continue;
        }
        let mut cur = Some(node_id.as_str());
        let mut chain: HashSet<&str> = HashSet::new();
        while let Some(id) = cur {
            if !chain.insert(id) {
                return Some(id.to_string());
            }
            if state.get(id).copied() == Some(2) {
                break;
            }
            cur = nodes
                .get(id)
                .filter(|n| !n.deleted)
                .and_then(|n| n.parent_id.as_deref());
        }
        for visited in chain {
            state.insert(visited, 2);
        }
    }
    None
}

fn node_modified_from(base: &SemanticNode, candidate: &SemanticNode) -> bool {
    base.parent_id != candidate.parent_id
        || base.transform != candidate.transform
        || base.material != candidate.material
        || base.lighting != candidate.lighting
        || base.name != candidate.name
        || base.kind != candidate.kind
        || base.primitive != candidate.primitive
        || base.glb_node_path != candidate.glb_node_path
        || base.visible != candidate.visible
        || base.csg != candidate.csg
        || base.mesh_ops != candidate.mesh_ops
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
) -> T
where
    T: PartialEq + Clone + Serialize + for<'de> Deserialize<'de>,
{
    if source_val == target_val || source_val == base_val {
        return target_val.clone();
    }
    if target_val == base_val {
        return source_val.clone();
    }
    let cid = format!("{path}::{field_key}");
    if let Some(res) = resolution_map.get(cid.as_str()) {
        return match res.strategy {
            ConflictResolutionStrategy::Ours => target_val.clone(),
            ConflictResolutionStrategy::Theirs => source_val.clone(),
            ConflictResolutionStrategy::Custom => res
                .custom_value
                .as_ref()
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_else(|| target_val.clone()),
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
    target_val.clone()
}

/// Executes a pure, off-transaction 3-way semantic diff across `base`, `source`,
/// and `target`, optionally applying user-supplied resolutions (`OURS`, `THEIRS`, `CUSTOM`).
pub fn compute_three_way_diff(
    base: &SemanticScene,
    source: &SemanticScene,
    target: &SemanticScene,
    resolutions: &[ConflictResolutionEntry],
) -> SemanticMergeEvaluation {
    let resolution_map: HashMap<&str, &ConflictResolutionEntry> = resolutions
        .iter()
        .map(|r| (r.conflict_id.as_str(), r))
        .collect();

    let mut conflicts: Vec<MergeConflictDto> = Vec::new();
    let mut merged = SemanticScene::default();

    // 1. Active Asset Version Drift check
    if source.active_asset_version_id == target.active_asset_version_id {
        merged.active_asset_version_id = target.active_asset_version_id;
    } else if source.active_asset_version_id == base.active_asset_version_id {
        merged.active_asset_version_id = target.active_asset_version_id;
    } else if target.active_asset_version_id == base.active_asset_version_id {
        merged.active_asset_version_id = source.active_asset_version_id;
    } else {
        let cid = "scene::active_asset_version_id".to_string();
        if let Some(res) = resolution_map.get(cid.as_str()) {
            merged.active_asset_version_id = match res.strategy {
                ConflictResolutionStrategy::Ours => target.active_asset_version_id,
                ConflictResolutionStrategy::Theirs => source.active_asset_version_id,
                ConflictResolutionStrategy::Custom => res
                    .custom_value
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok()),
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
                            ConflictResolutionStrategy::Custom => res
                                .custom_value
                                .as_ref()
                                .and_then(|v| serde_json::from_value(v.clone()).ok())
                                .unwrap_or_else(|| tn.clone()),
                        };
                        merged.nodes.insert(path, chosen);
                    } else {
                        merged.nodes.insert(path.clone(), tn.clone());
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path,
                            property_kind: "TRANSFORM".into(),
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
                    let tn = t_opt.expect("target exists");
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
                                    let custom = res
                                        .custom_value
                                        .as_ref()
                                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                                        .unwrap_or_else(|| tn.clone());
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
                    let sn = s_opt.expect("source exists");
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
                                    let custom = res
                                        .custom_value
                                        .as_ref()
                                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                                        .unwrap_or_else(|| sn.clone());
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
                let sn = s_opt.expect("source exists");
                let tn = t_opt.expect("target exists");
                let mut out = bn.clone();
                out.deleted = false;

                // Parent hierarchy merge
                if sn.parent_id == tn.parent_id {
                    out.parent_id = tn.parent_id.clone();
                } else if sn.parent_id == bn.parent_id {
                    out.parent_id = tn.parent_id.clone();
                } else if tn.parent_id == bn.parent_id {
                    out.parent_id = sn.parent_id.clone();
                } else {
                    let cid = format!("{path}::parent_id");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.parent_id = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.parent_id.clone(),
                            ConflictResolutionStrategy::Theirs => sn.parent_id.clone(),
                            ConflictResolutionStrategy::Custom => res
                                .custom_value
                                .as_ref()
                                .and_then(|v| v.as_str().map(str::to_string)),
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
                if sn.transform == tn.transform {
                    out.transform = tn.transform;
                } else if sn.transform == bn.transform {
                    out.transform = tn.transform;
                } else if tn.transform == bn.transform {
                    out.transform = sn.transform;
                } else {
                    let cid = format!("{path}::transform");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.transform = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.transform,
                            ConflictResolutionStrategy::Theirs => sn.transform,
                            ConflictResolutionStrategy::Custom => res
                                .custom_value
                                .as_ref()
                                .and_then(|v| serde_json::from_value(v.clone()).ok())
                                .unwrap_or(tn.transform),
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
                if sn.material == tn.material {
                    out.material = tn.material.clone();
                } else if sn.material == bn.material {
                    out.material = tn.material.clone();
                } else if tn.material == bn.material {
                    out.material = sn.material.clone();
                } else {
                    let cid = format!("{path}::material");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.material = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.material.clone(),
                            ConflictResolutionStrategy::Theirs => sn.material.clone(),
                            ConflictResolutionStrategy::Custom => {
                                res.custom_value.clone().unwrap_or_else(|| tn.material.clone())
                            }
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
                );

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
                );
                out.kind = merge_node_field(
                    &path,
                    "kind",
                    "KIND",
                    &bn.kind,
                    &sn.kind,
                    &tn.kind,
                    &resolution_map,
                    &mut conflicts,
                );
                out.primitive = merge_node_field(
                    &path,
                    "primitive",
                    "PRIMITIVE",
                    &bn.primitive,
                    &sn.primitive,
                    &tn.primitive,
                    &resolution_map,
                    &mut conflicts,
                );
                out.glb_node_path = merge_node_field(
                    &path,
                    "glb_node_path",
                    "GLB_NODE_PATH",
                    &bn.glb_node_path,
                    &sn.glb_node_path,
                    &tn.glb_node_path,
                    &resolution_map,
                    &mut conflicts,
                );
                out.visible = merge_node_field(
                    &path,
                    "visible",
                    "VISIBILITY",
                    &bn.visible,
                    &sn.visible,
                    &tn.visible,
                    &resolution_map,
                    &mut conflicts,
                );
                out.csg = merge_node_field(
                    &path,
                    "csg",
                    "CSG",
                    &bn.csg,
                    &sn.csg,
                    &tn.csg,
                    &resolution_map,
                    &mut conflicts,
                );
                out.mesh_ops = merge_node_field(
                    &path,
                    "mesh_ops",
                    "MESH_OPS",
                    &bn.mesh_ops,
                    &sn.mesh_ops,
                    &tn.mesh_ops,
                    &resolution_map,
                    &mut conflicts,
                );

                merged.nodes.insert(path, out);
            }
            (None, None, None) => {}
        }
    }

    // 2. Post-merge Hierarchy DAG Cycle check (e.g. source sets A.parent=B while target sets B.parent=A)
    if let Some(cycle_node) = detect_hierarchy_cycle(&merged.nodes) {
        let cid = format!("{cycle_node}::hierarchy_dag_cycle");
        if let Some(res) = resolution_map.get(cid.as_str()) {
            if let Some(node) = merged.nodes.get_mut(&cycle_node) {
                node.parent_id = match res.strategy {
                    ConflictResolutionStrategy::Ours => {
                        target.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())
                    }
                    ConflictResolutionStrategy::Theirs => {
                        source.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())
                    }
                    ConflictResolutionStrategy::Custom => res
                        .custom_value
                        .as_ref()
                        .and_then(|v| v.as_str().map(str::to_string)),
                };
            }
        } else {
            conflicts.push(MergeConflictDto {
                conflict_id: cid,
                node_uuid_path: cycle_node.clone(),
                property_kind: "HIERARCHY_DAG_CYCLE".into(),
                base_value: serde_json::json!(base.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())),
                source_value: serde_json::json!(source.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())),
                target_value: serde_json::json!(target.nodes.get(&cycle_node).and_then(|n| n.parent_id.clone())),
            });
        }
    }

    SemanticMergeEvaluation {
        merged_scene: merged,
        conflicts,
    }
}

/// Executes a 3-way semantic branch merge request (`AC-07`):
/// 1. Reads MR & 3 snapshots and computes the 3-way semantic diff **outside** the commit transaction.
/// 2. Opens a short transaction locking both `source_branch_id` and `target_branch_id` (`FOR UPDATE`).
/// 3. Re-verifies BOTH `head_snapshot_id`s match the evaluated snapshots -> if drifted, rolls back
///    and returns `409 ERR_MERGE_HEAD_DRIFT`.
/// 4. Inserts `POST_MERGE` snapshot (`merged_snapshot_id`), updates `target_branch.head_snapshot_id`,
///    marks MR as `MERGED`, and appends `audit_logs` + `outbox_events`.
pub async fn execute_merge(
    pool: &PgPool,
    org_id: Uuid,
    actor_id: Uuid,
    merge_request_id: Uuid,
    resolutions: &[ConflictResolutionEntry],
) -> Result<MergeRequestDto, AppError> {
    // Phase A: Off-transaction read & 3-way semantic diff computation
    let (scene_id, source_branch_id, target_branch_id, base_snap_id, source_snap_id, target_snap_id, base_bytes, source_bytes, target_bytes) = {
        let mut rtx = begin_tenant_tx(pool, org_id, actor_id).await?;
        let mr_row: Option<(Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, String)> = sqlx::query_as(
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

        let (base_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(base_s)
        .fetch_one(&mut *rtx)
        .await?;

        let (src_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(src_s)
        .fetch_one(&mut *rtx)
        .await?;

        let (tgt_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(tgt_s)
        .fetch_one(&mut *rtx)
        .await?;

        rtx.commit().await?;
        (scene_id, src_b, tgt_b, base_s, src_s, tgt_s, base_payload, src_payload, tgt_payload)
    };

    // Pure CPU off-transaction semantic diff
    let base_scene = decode_scene_snapshot_yrs(&base_bytes)?;
    let source_scene = decode_scene_snapshot_yrs(&source_bytes)?;
    let target_scene = decode_scene_snapshot_yrs(&target_bytes)?;

    let eval = compute_three_way_diff(&base_scene, &source_scene, &target_scene, resolutions);
    if !eval.conflicts.is_empty() {
        let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
        sqlx::query(
            "UPDATE branch_merge_requests
             SET status = 'CONFLICT_DETECTED',
                 conflict_report = $1,
                 updated_at = NOW()
             WHERE org_id = $2 AND id = $3",
        )
        .bind(serde_json::to_value(&eval.conflicts).unwrap_or_default())
        .bind(org_id)
        .bind(merge_request_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        return Err(AppError::Conflict {
            code: "ERR_MERGE_CONFLICTS_UNRESOLVED",
            message: format!(
                "{} semantic merge conflict(s) require resolution",
                eval.conflicts.len()
            ),
        });
    }

    let (merged_sv, merged_payload, merged_sha256) = encode_scene_snapshot_yrs(&eval.merged_scene)?;

    // Phase B: Short optimistic commit transaction locking both branches FOR UPDATE
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

    // Lock both branches in deterministic UUID order to prevent deadlock
    let (first_b, second_b) = if source_branch_id < target_branch_id {
        (source_branch_id, target_branch_id)
    } else {
        (target_branch_id, source_branch_id)
    };

    let locked_rows: Vec<(Uuid, Option<Uuid>, bool, i64)> = sqlx::query_as(
        "SELECT id, head_snapshot_id, is_release_locked, last_crdt_sequence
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

    // Optimistic head-drift guard: BOTH source and target heads MUST match evaluated snapshots
    if src_row.1 != Some(source_snap_id) || tgt_row.1 != Some(target_snap_id) {
        return Err(AppError::Conflict {
            code: "ERR_MERGE_HEAD_DRIFT",
            message: format!(
                "branch head drifted since merge evaluation (source expected {:?} got {:?}; target expected {:?} got {:?})",
                Some(source_snap_id),
                src_row.1,
                Some(target_snap_id),
                tgt_row.1
            ),
        });
    }

    // Insert POST_MERGE snapshot on target branch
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
    .bind(target_snap_id)
    .bind(tgt_row.3)
    .bind(&merged_sv)
    .bind(&merged_payload)
    .bind(&merged_sha256)
    .bind(actor_id)
    .execute(&mut *tx)
    .await?;

    // Advance target branch head_snapshot_id
    sqlx::query(
        "UPDATE scene_branches
         SET head_snapshot_id = $1,
             updated_at = NOW()
         WHERE org_id = $2 AND scene_id = $3 AND id = $4",
    )
    .bind(merged_snapshot_id)
    .bind(org_id)
    .bind(scene_id)
    .bind(target_branch_id)
    .execute(&mut *tx)
    .await?;

    // Mark merge request MERGED
    sqlx::query(
        "UPDATE branch_merge_requests
         SET status = 'MERGED',
             result_snapshot_id = $1,
             conflict_resolutions = $2,
             merged_by = $3,
             merged_at = NOW(),
             updated_at = NOW()
         WHERE org_id = $4 AND id = $5",
    )
    .bind(merged_snapshot_id)
    .bind(serde_json::to_value(resolutions).unwrap_or_default())
    .bind(actor_id)
    .bind(org_id)
    .bind(merge_request_id)
    .execute(&mut *tx)
    .await?;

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
        "target_snapshot_id": target_snap_id
    }))
    .bind(serde_json::json!({
        "merged_snapshot_id": merged_snapshot_id,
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
    }))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(MergeRequestDto {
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
    let rows: Vec<(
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
    )> = sqlx::query_as(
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
        let ancestor_snap_id = src_base.or(tgt_base).unwrap_or(target_snap_id);

        let (base_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(ancestor_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
        let (src_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(source_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
        let (tgt_payload,): (Vec<u8>,) = sqlx::query_as(
            "SELECT snapshot_payload FROM crdt_snapshots WHERE org_id = $1 AND id = $2",
        )
        .bind(claims.org_id)
        .bind(target_snap_id)
        .fetch_one(&mut *rtx)
        .await?;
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
    let eval = compute_three_way_diff(&base_scene, &source_scene, &target_scene, &[]);

    let (status, status_sql) = if eval.conflicts.is_empty() {
        (MergeStatus::ReadyToMerge, "READY_TO_MERGE")
    } else {
        (MergeStatus::ConflictDetected, "CONFLICT_DETECTED")
    };
    let conflict_json = serde_json::to_value(&eval.conflicts).unwrap_or_default();
    let mr_id = Uuid::new_v4();

    let mut tx = begin_tenant_tx(&state.db, claims.org_id, claims.sub).await?;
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
    let dto = execute_merge(
        &state.db,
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

        let clean = compute_three_way_diff(&base, &source, &target, &[]);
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

        let conflicted = compute_three_way_diff(&base, &src_c, &tgt_c, &[]);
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
        );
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
    }
}
