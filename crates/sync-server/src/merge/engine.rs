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
use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ConflictResolutionEntry, ConflictResolutionStrategy, MergeConflictDto, MergeRequestDto,
    MergeStatus, ResolveMergeRequest,
};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, StateVector, Text, Transact, Update};

/// Canonical semantic node representation extracted from a `Yrs` scene snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticNode {
    pub parent_id: Option<String>,
    /// Position (3), Rotation Euler (3), Scale (3)
    pub transform: [f64; 9],
    pub material: serde_json::Value,
    pub lighting: serde_json::Value,
    pub deleted: bool,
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

/// Encodes a [`SemanticScene`] inside a `Yrs::Doc` v1 binary snapshot (`state_vector`, `snapshot_payload`, `sha256`).
pub fn encode_scene_snapshot_yrs(scene: &SemanticScene) -> Result<(Vec<u8>, Vec<u8>, String), AppError> {
    let json = serde_json::to_string(scene)
        .map_err(|e| AppError::Internal(format!("serialize semantic scene: {e}")))?;
    let doc = Doc::new();
    {
        let text = doc.get_or_insert_text("semantic_scene");
        let mut txn = doc.transact_mut();
        text.insert(&mut txn, 0, &json);
    }
    let txn = doc.transact();
    let sv = txn.state_vector().encode_v1();
    let payload = txn.encode_state_as_update_v1(&StateVector::default());
    let sha256 = hex::encode(Sha256::digest(&payload));
    Ok((sv, payload, sha256))
}

/// Decodes a [`SemanticScene`] from a `Yrs::Doc` v1 binary snapshot payload.
pub fn decode_scene_snapshot_yrs(payload: &[u8]) -> Result<SemanticScene, AppError> {
    let update = Update::decode_v1(payload)
        .map_err(|e| AppError::Internal(format!("decode Yrs snapshot: {e}")))?;
    let doc = Doc::new();
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| AppError::Internal(format!("apply Yrs snapshot update: {e}")))?;
    }
    let text = doc.get_or_insert_text("semantic_scene");
    let txn = doc.transact();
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
                if sn.lighting == tn.lighting {
                    out.lighting = tn.lighting.clone();
                } else if sn.lighting == bn.lighting {
                    out.lighting = tn.lighting.clone();
                } else if tn.lighting == bn.lighting {
                    out.lighting = sn.lighting.clone();
                } else {
                    let cid = format!("{path}::lighting");
                    if let Some(res) = resolution_map.get(cid.as_str()) {
                        out.lighting = match res.strategy {
                            ConflictResolutionStrategy::Ours => tn.lighting.clone(),
                            ConflictResolutionStrategy::Theirs => sn.lighting.clone(),
                            ConflictResolutionStrategy::Custom => {
                                res.custom_value.clone().unwrap_or_else(|| tn.lighting.clone())
                            }
                        };
                    } else {
                        out.lighting = tn.lighting.clone();
                        conflicts.push(MergeConflictDto {
                            conflict_id: cid,
                            node_uuid_path: path.clone(),
                            property_kind: "LIGHTING".into(),
                            base_value: bn.lighting.clone(),
                            source_value: sn.lighting.clone(),
                            target_value: tn.lighting.clone(),
                        });
                    }
                }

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
