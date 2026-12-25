//! Wave 5 non-DB stress tests for the 3-way Semantic Branch Merge Engine,
//! determinism guarantees, hierarchy cycle detection, and lock-bypass (`SA4-*`).
//!
//! Zero database / Redis access: every test exercises `sync_server::merge::*` and
//! `sync_server::collab::*` directly in-process.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{ConflictResolutionEntry, ConflictResolutionStrategy};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use sync_server::collab::ws_hub::extract_touched_node_paths;
use sync_server::merge::engine::{
    apply_semantic_scene_to_doc, compute_three_way_diff, decode_scene_snapshot_yrs,
    detect_hierarchy_cycles, encode_scene_snapshot_yrs, SemanticMergeEvaluation, SemanticNode,
    SemanticScene, SCENE_ACTIVE_ASSET_KEY, SCENE_ENV_KEY, SCENE_NODES_KEY, SCENE_ROOT_KEY,
};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::{Any, Doc, Map, MapPrelim, Out, ReadTxn, StateVector, Text, Transact, Update};

// =============================================================================
// Deterministic PRNG + test helpers
// =============================================================================

/// Small deterministic SplitMix64 PRNG: no OS entropy, identical on every platform.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, upper: usize) -> usize {
        debug_assert!(upper > 0);
        (self.next_u64() % upper as u64) as usize
    }

    fn bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    fn signed_index(&mut self, upper: i64) -> i64 {
        (self.next_u64() % upper as u64) as i64
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn random_transform(rng: &mut Rng) -> [f64; 9] {
    let mut t = [0.0_f64; 9];
    for slot in &mut t[..6] {
        *slot = (rng.signed_index(20_001) - 10_000) as f64 / 100.0;
    }
    for slot in &mut t[6..] {
        *slot = 0.25 + rng.below(400) as f64 / 100.0;
    }
    t
}

fn random_material(rng: &mut Rng) -> Value {
    json!({
        "color": format!("#{:06X}", (rng.next_u64() & 0xFF_FFFF) as u32),
        "metalness": rng.below(101) as i64,
        "roughness": rng.below(101) as i64,
        "name": format!("mat-{}", rng.below(97)),
    })
}

fn random_lighting(rng: &mut Rng) -> Value {
    json!({
        "intensity": rng.below(8) as i64,
        "castShadow": rng.bool(),
    })
}

fn random_primitive(rng: &mut Rng) -> Value {
    let kind = *rng.pick(&["box", "sphere", "cylinder", "cone", "torus"]);
    json!({
        "type": kind,
        "params": {
            "w": rng.below(50) as i64,
            "h": rng.below(50) as i64,
            "d": rng.below(50) as i64,
        }
    })
}

fn random_csg(rng: &mut Rng) -> Option<Value> {
    if rng.below(3) == 0 {
        let op = *rng.pick(&["union", "subtract", "intersect"]);
        Some(json!({
            "op": op,
            "childOrder": [format!("c{}", rng.below(9)), format!("c{}", rng.below(9))],
        }))
    } else {
        None
    }
}

fn random_mesh_ops(rng: &mut Rng) -> Option<Value> {
    if rng.below(2) == 0 {
        Some(json!([{
            "op": *rng.pick(&["extrude", "inset", "bevel"]),
            "face_ids": [rng.below(6) as i64],
            "distance": rng.below(9) as i64,
        }]))
    } else {
        None
    }
}

fn random_node(rng: &mut Rng, idx: usize, parent: Option<String>) -> SemanticNode {
    let kind = *rng.pick(&["primitive", "glb_part", "group", "light"]);
    SemanticNode {
        parent_id: parent,
        transform: random_transform(rng),
        material: random_material(rng),
        lighting: random_lighting(rng),
        deleted: false,
        name: format!("Node {idx}"),
        kind: kind.to_string(),
        primitive: if kind == "primitive" {
            Some(random_primitive(rng))
        } else {
            None
        },
        glb_node_path: if kind == "glb_part" {
            Some(format!("Scene/Part_{}", rng.below(97)))
        } else {
            None
        },
        visible: rng.bool(),
        csg: random_csg(rng),
        mesh_ops: random_mesh_ops(rng),
    }
}

fn random_environment(rng: &mut Rng) -> Value {
    json!({
        "preset": *rng.pick(&["studio_softbox", "dark_clay", "automotive_rim", "daylight"]),
        "exposure": rng.signed_index(50) - 10,
        "gridVisible": rng.bool(),
        "snapSize": rng.below(9) as i64,
        "angleSnapDeg": (rng.below(13) * 5) as i64,
    })
}

fn build_scene(seed: u64, node_count: usize, allow_deleted: bool, flat_parents: bool) -> SemanticScene {
    let mut rng = Rng::new(seed ^ 0xA5A5_5A5A_1357_9BDF);
    let mut scene = SemanticScene {
        active_asset_version_id: if seed.is_multiple_of(3) {
            Some(Uuid::from_u128(seed as u128 + 1))
        } else {
            None
        },
        environment: Some(random_environment(&mut rng)),
        nodes: BTreeMap::new(),
    };
    for i in 0..node_count {
        let path = format!("node_{i:04}");
        let parent = if flat_parents || i == 0 || rng.below(4) == 0 {
            None
        } else {
            Some(format!("node_{:04}", rng.below(i)))
        };
        let mut node = random_node(&mut rng, i, parent);
        if allow_deleted && i > 0 && rng.below(9) == 0 {
            node.deleted = true;
        }
        scene.nodes.insert(path, node);
    }
    scene
}

fn mutate_node_fields(rng: &mut Rng, node: &mut SemanticNode) {
    let edits = 1 + rng.below(3);
    for _ in 0..edits {
        match rng.below(10) {
            0 => {
                node.transform[0] += 1.0 + rng.below(9) as f64;
            }
            1 => {
                node.material = random_material(rng);
            }
            2 => {
                node.lighting = json!({
                    "intensity": 20 + rng.below(20) as i64,
                    "castShadow": rng.bool(),
                });
            }
            3 => {
                node.name = format!("Edited {}", rng.below(10_000));
            }
            4 => {
                node.kind = (*rng.pick(&["primitive", "glb_part", "group", "light"])).to_string();
            }
            5 => {
                node.visible = !node.visible;
            }
            6 => {
                node.csg = random_csg(rng);
            }
            7 => {
                node.mesh_ops = random_mesh_ops(rng);
            }
            8 => {
                node.primitive = Some(random_primitive(rng));
            }
            _ => {
                node.glb_node_path = Some(format!("Scene/Edited_{}", rng.below(99)));
            }
        }
    }
}

fn encode_roundtrip_deterministic(scene: &SemanticScene) {
    let (sv1, payload1, hash1) = encode_scene_snapshot_yrs(scene).expect("encode snapshot");
    let (sv2, payload2, hash2) = encode_scene_snapshot_yrs(scene).expect("repeat encode snapshot");
    assert_eq!(sv1, sv2, "state_vector must be byte-identical across repeats");
    assert_eq!(payload1, payload2, "payload must be byte-identical across repeats");
    assert_eq!(hash1, hash2, "payload_sha256 must be identical across repeats");
    assert_eq!(hash1, sha256_hex(&payload1), "payload_sha256 must hash payload bytes");

    let decoded = decode_scene_snapshot_yrs(&payload1).expect("decode snapshot");
    assert_eq!(&decoded, scene, "snapshot round-trip must preserve semantic scene");

    let (_sv3, payload3, hash3) =
        encode_scene_snapshot_yrs(&decoded).expect("re-encode decoded snapshot");
    assert_eq!(payload3, payload1, "decode->encode must be byte-stable");
    assert_eq!(hash3, hash1, "decode->encode sha must be stable");
}

fn hydrate_doc(payload: &[u8]) -> Doc {
    let doc = Doc::new();
    let update = Update::decode_v1(payload).expect("valid snapshot update");
    let mut txn = doc.transact_mut();
    txn.apply_update(update).expect("apply snapshot update");
    drop(txn);
    doc
}

fn eval_json(eval: &SemanticMergeEvaluation) -> (String, String) {
    (
        serde_json::to_string(&eval.merged_scene).expect("serialize scene"),
        serde_json::to_string(&eval.conflicts).expect("serialize conflicts"),
    )
}

// =============================================================================
// 1. Randomized clean multi-branch 3-way merge graphs (200+ seeded scenarios)
// =============================================================================

#[test]
fn randomized_clean_3way_merge_graphs_match_oracle_and_are_deterministic() {
    for seed in 0..=209_u64 {
        let large = seed.is_multiple_of(15);
        let node_count = if large {
            50 + (seed as usize * 7) % 51
        } else {
            4 + (seed as usize) % 23
        };
        let base = build_scene(seed, node_count, true, false);
        let mut source = base.clone();
        let mut target = base.clone();
        let mut expected = base.clone();
        let mut rng = Rng::new(seed ^ 0xC1EA_5EED_D00D_1234);

        assert!(
            detect_hierarchy_cycles(&base.nodes).is_empty(),
            "seed {seed}: generated base must be acyclic"
        );

        let base_paths: Vec<String> = base.nodes.keys().cloned().collect();
        for path in &base_paths {
            let base_node = &base.nodes[path];
            if base_node.deleted {
                if rng.below(4) == 0 {
                    let mut restored = base_node.clone();
                    restored.deleted = false;
                    mutate_node_fields(&mut rng, &mut restored);
                    source.nodes.insert(path.clone(), restored.clone());
                    target.nodes.insert(path.clone(), restored.clone());
                    expected.nodes.insert(path.clone(), restored);
                }
                continue;
            }
            match rng.below(11) {
                0..=1 => {
                    let mut node = base_node.clone();
                    mutate_node_fields(&mut rng, &mut node);
                    source.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path.clone(), node);
                }
                2..=3 => {
                    let mut node = base_node.clone();
                    mutate_node_fields(&mut rng, &mut node);
                    target.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path.clone(), node);
                }
                4 => {
                    let mut node = base_node.clone();
                    mutate_node_fields(&mut rng, &mut node);
                    source.nodes.insert(path.clone(), node.clone());
                    target.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path.clone(), node);
                }
                5 => {
                    source.nodes.get_mut(path).expect("node").deleted = true;
                    let mut deleted = base_node.clone();
                    deleted.deleted = true;
                    expected.nodes.insert(path.clone(), deleted);
                }
                6 => {
                    target.nodes.remove(path);
                    let mut deleted = base_node.clone();
                    deleted.deleted = true;
                    expected.nodes.insert(path.clone(), deleted);
                }
                7 => {
                    source.nodes.get_mut(path).expect("node").deleted = true;
                    target.nodes.get_mut(path).expect("node").deleted = true;
                    let mut deleted = base_node.clone();
                    deleted.deleted = true;
                    expected.nodes.insert(path.clone(), deleted);
                }
                _ => {}
            }
        }

        // Concurrent additions: source-only, target-only, both-identical.
        let additions = 1 + rng.below(3);
        for k in 0..additions {
            let path = format!("added_{seed}_{k}");
            let node = random_node(&mut rng, 10_000 + k, None);
            match rng.below(3) {
                0 => {
                    source.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path, node);
                }
                1 => {
                    target.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path, node);
                }
                _ => {
                    source.nodes.insert(path.clone(), node.clone());
                    target.nodes.insert(path.clone(), node.clone());
                    expected.nodes.insert(path, node);
                }
            }
        }

        // Environment-only disjoint edits.
        match rng.below(6) {
            0 => {}
            1 => {
                let env = random_environment(&mut rng);
                source.environment = Some(env.clone());
                expected.environment = Some(env);
            }
            2 => {
                let env = random_environment(&mut rng);
                target.environment = Some(env.clone());
                expected.environment = Some(env);
            }
            3 => {
                let env = random_environment(&mut rng);
                source.environment = Some(env.clone());
                target.environment = Some(env.clone());
                expected.environment = Some(env);
            }
            4 => {
                source.environment = None;
                expected.environment = None;
            }
            _ => {
                target.environment = None;
                expected.environment = None;
            }
        }

        // Active asset version disjoint edits.
        match rng.below(7) {
            0 => {}
            1 => {
                let v = Some(Uuid::from_u128(1_000_000 + seed as u128 * 37 + 1));
                source.active_asset_version_id = v;
                expected.active_asset_version_id = v;
            }
            2 => {
                let v = Some(Uuid::from_u128(1_000_000 + seed as u128 * 37 + 2));
                target.active_asset_version_id = v;
                expected.active_asset_version_id = v;
            }
            3 => {
                let v = Some(Uuid::from_u128(1_000_000 + seed as u128 * 37 + 3));
                source.active_asset_version_id = v;
                target.active_asset_version_id = v;
                expected.active_asset_version_id = v;
            }
            4 => {
                source.active_asset_version_id = None;
                expected.active_asset_version_id = None;
            }
            5 => {
                target.active_asset_version_id = None;
                expected.active_asset_version_id = None;
            }
            _ => {
                source.active_asset_version_id = None;
                target.active_asset_version_id = None;
                expected.active_asset_version_id = None;
            }
        }

        let eval = compute_three_way_diff(&base, &source, &target, &[])
            .unwrap_or_else(|err| panic!("seed {seed}: clean diff must not error: {err}"));
        assert!(
            eval.conflicts.is_empty(),
            "seed {seed}: clean edits must not conflict: {:?}",
            eval.conflicts
        );
        assert_eq!(
            eval.merged_scene, expected,
            "seed {seed}: merged scene diverged from clean 3-way oracle"
        );
        assert!(
            detect_hierarchy_cycles(&eval.merged_scene.nodes).is_empty(),
            "seed {seed}: clean merged scene must remain acyclic"
        );

        // Repeated merge must be byte-for-byte deterministic.
        let again = compute_three_way_diff(&base, &source, &target, &[])
            .expect("repeat clean diff");
        assert_eq!(eval_json(&eval), eval_json(&again), "seed {seed}: non-deterministic diff");

        // Snapshot encoding/decoding determinism + round-trip.
        if seed.is_multiple_of(2) || large {
            encode_roundtrip_deterministic(&base);
            encode_roundtrip_deterministic(&source);
            encode_roundtrip_deterministic(&target);
        }
        encode_roundtrip_deterministic(&eval.merged_scene);

        // Causal in-place apply determinism (including large 50-100 node graphs).
        if seed.is_multiple_of(8) || large {
            let (_sv, target_payload, _hash) =
                encode_scene_snapshot_yrs(&target).expect("encode target snapshot");
            let merged = &eval.merged_scene;

            let doc_a = hydrate_doc(&target_payload);
            let (sv_a, payload_a, hash_a) =
                apply_semantic_scene_to_doc(&doc_a, merged).expect("apply merge A");
            let doc_b = hydrate_doc(&target_payload);
            let (sv_b, payload_b, hash_b) =
                apply_semantic_scene_to_doc(&doc_b, merged).expect("apply merge B");
            assert_eq!(sv_a, sv_b, "seed {seed}: applied state_vector non-deterministic");
            assert_eq!(payload_a, payload_b, "seed {seed}: applied payload non-deterministic");
            assert_eq!(hash_a, hash_b, "seed {seed}: applied payload_sha256 non-deterministic");
            assert_eq!(hash_a, sha256_hex(&payload_a), "seed {seed}: applied sha mismatch");
            assert_eq!(
                decode_scene_snapshot_yrs(&payload_a).expect("decode applied merge"),
                *merged,
                "seed {seed}: applied causal merge must decode to merged scene"
            );

            // Repeating on the same already-merged doc must stay byte-identical.
            let (_, payload_repeat, hash_repeat) =
                apply_semantic_scene_to_doc(&doc_a, merged).expect("repeat in-place apply");
            assert_eq!(payload_repeat, payload_a, "seed {seed}: repeat apply payload drift");
            assert_eq!(hash_repeat, hash_a, "seed {seed}: repeat apply sha drift");
        }
    }
}

// =============================================================================
// 2. Randomized conflict scenarios + resolution permutations + determinism
// =============================================================================

const CONFLICT_FIELDS: [&str; 10] = [
    "transform",
    "material",
    "lighting",
    "name",
    "kind",
    "csg",
    "mesh_ops",
    "primitive",
    "glb_node_path",
    "parent_id",
];

fn apply_divergent_field(
    field: &str,
    path: &str,
    path_index: usize,
    seed: u64,
    base: &SemanticScene,
    source: &mut SemanticScene,
    target: &mut SemanticScene,
) {
    let bn = &base.nodes[path];
    let sn = source.nodes.get_mut(path).expect("source node");
    let tn = target.nodes.get_mut(path).expect("target node");
    match field {
        "transform" => {
            let mut sv = bn.transform;
            let mut tv = bn.transform;
            sv[0] += 11.25;
            tv[0] += 22.5;
            sn.transform = sv;
            tn.transform = tv;
        }
        "material" => {
            sn.material = json!({"color": "#111111", "source": true, "seed": seed as i64});
            tn.material = json!({"color": "#222222", "target": true, "seed": seed as i64});
        }
        "lighting" => {
            sn.lighting = json!({"intensity": 101, "source": true});
            tn.lighting = json!({"intensity": 202, "target": true});
        }
        "name" => {
            sn.name = format!("Source Name {path}");
            tn.name = format!("Target Name {path}");
        }
        "kind" => {
            let others: Vec<&str> = ["primitive", "glb_part", "group", "light"]
                .into_iter()
                .filter(|k| *k != bn.kind)
                .collect();
            let first = others[path_index % others.len()];
            let second = others[(path_index + 1) % others.len()];
            sn.kind = first.to_string();
            tn.kind = second.to_string();
        }
        "csg" => {
            sn.csg = Some(json!({"op": "union", "source": true}));
            tn.csg = Some(json!({"op": "subtract", "target": true}));
        }
        "mesh_ops" => {
            sn.mesh_ops = Some(json!([{"op": "source_op", "face_ids": [0]}]));
            tn.mesh_ops = Some(json!([{"op": "target_op", "face_ids": [1]}]));
        }
        "primitive" => {
            sn.primitive = Some(json!({"type": "source_primitive", "params": {"w": 1}}));
            tn.primitive = Some(json!({"type": "target_primitive", "params": {"w": 2}}));
        }
        "glb_node_path" => {
            sn.glb_node_path = Some("Source/Path".into());
            tn.glb_node_path = Some("Target/Path".into());
        }
        "parent_id" => {
            let n = base.nodes.len();
            let p1 = format!("node_{:04}", (path_index + 1) % n);
            let p2 = format!("node_{:04}", (path_index + 2) % n);
            assert_ne!(p1, p2, "parent conflict needs distinct parent candidates");
            assert_ne!(p1.as_str(), path);
            assert_ne!(p2.as_str(), path);
            sn.parent_id = Some(p1);
            tn.parent_id = Some(p2);
        }
        other => panic!("unhandled conflict field {other}"),
    }
}

fn conflict_field_value(scene: &SemanticScene, conflict: &shared_protocol::rest::MergeConflictDto) -> Value {
    match conflict.property_kind.as_str() {
        "ENVIRONMENT" => serde_json::to_value(&scene.environment).expect("env value"),
        "ASSET_VERSION_DRIFT" => {
            serde_json::to_value(scene.active_asset_version_id).expect("asset version value")
        }
        kind => {
            let node = scene
                .nodes
                .get(&conflict.node_uuid_path)
                .unwrap_or_else(|| panic!("missing node {} for {kind}", conflict.node_uuid_path));
            match kind {
                "TRANSFORM" => serde_json::to_value(node.transform).expect("transform value"),
                "MATERIAL" => node.material.clone(),
                "LIGHTING" => node.lighting.clone(),
                "NAME" => serde_json::to_value(&node.name).expect("name value"),
                "KIND" => serde_json::to_value(&node.kind).expect("kind value"),
                "PRIMITIVE" => serde_json::to_value(&node.primitive).expect("primitive value"),
                "GLB_NODE_PATH" => {
                    serde_json::to_value(&node.glb_node_path).expect("glb node path value")
                }
                "VISIBILITY" => serde_json::to_value(node.visible).expect("visible value"),
                "CSG" => serde_json::to_value(&node.csg).expect("csg value"),
                "MESH_OPS" => serde_json::to_value(&node.mesh_ops).expect("mesh ops value"),
                "HIERARCHY_PARENT" => serde_json::to_value(&node.parent_id).expect("parent value"),
                "ADD_ADD" | "DELETE_MODIFY" => serde_json::to_value(node).expect("node value"),
                "HIERARCHY_DAG_CYCLE" => {
                    serde_json::to_value(&node.parent_id).expect("cycle parent value")
                }
                other => panic!("unexpected conflict property kind {other}"),
            }
        }
    }
}

fn build_custom_resolution(
    conflict: &shared_protocol::rest::MergeConflictDto,
    seed: u64,
) -> ConflictResolutionEntry {
    let custom_value = match conflict.property_kind.as_str() {
        "ADD_ADD" | "DELETE_MODIFY" => {
            let node = SemanticNode {
                parent_id: None,
                transform: [3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                material: json!({"custom": seed as i64}),
                lighting: json!({"intensity": 77}),
                deleted: false,
                name: format!("Custom Node {seed}"),
                kind: "group".into(),
                primitive: None,
                glb_node_path: None,
                visible: true,
                csg: None,
                mesh_ops: None,
            };
            serde_json::to_value(node).expect("custom node value")
        }
        "HIERARCHY_DAG_CYCLE" | "HIERARCHY_PARENT" => Value::Null,
        "ASSET_VERSION_DRIFT" => {
            json!(Uuid::from_u128(0xC0DE_0000 + seed as u128).to_string())
        }
        "TRANSFORM" => json!([9.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0]),
        "NAME" => json!(format!("Custom Name {seed}")),
        "KIND" => json!("group"),
        "GLB_NODE_PATH" => json!("Custom/Path"),
        "VISIBILITY" => json!(true),
        "PRIMITIVE" | "CSG" | "MESH_OPS" | "MATERIAL" | "LIGHTING" | "ENVIRONMENT" => {
            json!({"custom": seed as i64})
        }
        other => panic!("unhandled custom conflict kind {other}"),
    };
    ConflictResolutionEntry {
        conflict_id: conflict.conflict_id.clone(),
        strategy: ConflictResolutionStrategy::Custom,
        custom_value: Some(custom_value),
    }
}

#[test]
fn randomized_conflict_resolutions_are_valid_and_order_independent() {
    for seed in 0..=119_u64 {
        let node_count = 6 + (seed as usize) % 11;
        let mut base = build_scene(seed ^ 0x55AA_1234, node_count, false, true);
        let mut source = base.clone();
        let mut target = base.clone();
        let mut expected_conflicts: BTreeSet<String> = BTreeSet::new();
        let mut rng = Rng::new(seed ^ 0xDEAD_BEEF_CAFE_0001);
        let paths: Vec<String> = base.nodes.keys().cloned().collect();

        // Divergent property edits on 2..=5 distinct (path, field) pairs.
        let wanted = 2 + rng.below(4);
        let mut chosen: BTreeSet<(usize, &'static str)> = BTreeSet::new();
        let mut parent_conflict_used = false;
        while chosen.len() < wanted {
            let path_index = rng.below(paths.len());
            let field = CONFLICT_FIELDS[rng.below(CONFLICT_FIELDS.len())];
            if field == "parent_id" {
                if parent_conflict_used {
                    continue;
                }
                parent_conflict_used = true;
            }
            if chosen.insert((path_index, field)) {
                let path = &paths[path_index];
                apply_divergent_field(
                    field, path, path_index, seed, &base, &mut source, &mut target,
                );
                expected_conflicts.insert(format!("{path}::{field}"));
            }
        }

        // Delete-vs-modify conflict on an untouched node.
        let delete_path = paths
            .iter()
            .find(|p| !chosen.iter().any(|(idx, _)| &paths[*idx] == *p))
            .cloned()
            .expect("node available for delete-modify");
        source.nodes.get_mut(&delete_path).expect("node").deleted = true;
        target.nodes.get_mut(&delete_path).expect("node").name =
            format!("Target Modified Before Delete {delete_path}");
        expected_conflicts.insert(format!("{delete_path}::delete_modify"));

        // Add-add conflict on a brand-new path.
        let added_path = format!("add_conflict_{seed}");
        let mut source_added = random_node(&mut rng, 90_000 + seed as usize, None);
        source_added.name = format!("Source Added {seed}");
        let mut target_added = random_node(&mut rng, 91_000 + seed as usize, None);
        target_added.name = format!("Target Added {seed}");
        source.nodes.insert(added_path.clone(), source_added);
        target.nodes.insert(added_path.clone(), target_added);
        expected_conflicts.insert(format!("{added_path}::add_add"));

        // Environment conflict.
        source.environment = Some(json!({
            "preset": format!("source_env_{seed}"),
            "exposure": 1,
            "gridVisible": true,
        }));
        target.environment = Some(json!({
            "preset": format!("target_env_{seed}"),
            "exposure": 2,
            "gridVisible": false,
        }));
        expected_conflicts.insert("scene::environment".into());

        // Active asset version drift conflict.
        base.active_asset_version_id = Some(Uuid::from_u128(0xBACE_0000 + seed as u128));
        source.active_asset_version_id = Some(Uuid::from_u128(0xBACE_1000 + seed as u128));
        target.active_asset_version_id = Some(Uuid::from_u128(0xBACE_2000 + seed as u128));
        expected_conflicts.insert("scene::active_asset_version_id".into());

        // Re-run compute with the mutated base? Base asset version was changed
        // above for clarity, so update source/target divergent values remain valid.
        let eval = compute_three_way_diff(&base, &source, &target, &[])
            .unwrap_or_else(|err| panic!("seed {seed}: conflict diff must return Ok: {err}"));
        assert!(
            detect_hierarchy_cycles(&eval.merged_scene.nodes).is_empty(),
            "seed {seed}: conflict scenario must not introduce cycles"
        );
        let got_ids: BTreeSet<String> = eval
            .conflicts
            .iter()
            .map(|c| c.conflict_id.clone())
            .collect();
        assert_eq!(
            got_ids, expected_conflicts,
            "seed {seed}: conflict id set mismatch: {:?}",
            eval.conflicts
        );
        assert_eq!(got_ids.len(), eval.conflicts.len(), "duplicate conflict ids");

        // Default merged value is target's value for every conflict.
        for conflict in &eval.conflicts {
            assert_eq!(
                conflict_field_value(&eval.merged_scene, conflict),
                conflict_field_value(&target, conflict),
                "seed {seed}: default conflict resolution must keep target for {}",
                conflict.conflict_id
            );
        }

        let repeat = compute_three_way_diff(&base, &source, &target, &[]).expect("repeat diff");
        assert_eq!(eval_json(&eval), eval_json(&repeat), "seed {seed}: conflict diff non-deterministic");

        // Resolve every conflict with Ours / Theirs / Custom (valid custom payloads).
        let mut resolutions: Vec<ConflictResolutionEntry> = Vec::new();
        for (i, conflict) in eval.conflicts.iter().enumerate() {
            let strategy = match (i + seed as usize) % 3 {
                0 => ConflictResolutionStrategy::Ours,
                1 => ConflictResolutionStrategy::Theirs,
                _ => ConflictResolutionStrategy::Custom,
            };
            let entry = if strategy == ConflictResolutionStrategy::Custom {
                build_custom_resolution(conflict, seed)
            } else {
                ConflictResolutionEntry {
                    conflict_id: conflict.conflict_id.clone(),
                    strategy,
                    custom_value: None,
                }
            };
            resolutions.push(entry);
        }

        let resolved = compute_three_way_diff(&base, &source, &target, &resolutions)
            .unwrap_or_else(|err| panic!("seed {seed}: valid resolutions must succeed: {err}"));
        assert!(
            resolved.conflicts.is_empty(),
            "seed {seed}: resolved merge still reports conflicts: {:?}",
            resolved.conflicts
        );
        assert!(
            detect_hierarchy_cycles(&resolved.merged_scene.nodes).is_empty(),
            "seed {seed}: resolved merge must remain acyclic"
        );

        for (conflict, res) in eval.conflicts.iter().zip(&resolutions) {
            let expected_value = match res.strategy {
                ConflictResolutionStrategy::Ours => conflict_field_value(&target, conflict),
                ConflictResolutionStrategy::Theirs => conflict_field_value(&source, conflict),
                ConflictResolutionStrategy::Custom => res
                    .custom_value
                    .clone()
                    .expect("custom resolution carries value"),
            };
            assert_eq!(
                conflict_field_value(&resolved.merged_scene, conflict),
                expected_value,
                "seed {seed}: {:?} resolution for {} not applied",
                res.strategy,
                conflict.conflict_id
            );
        }

        // Permuting resolution input order must produce byte-identical merged scene.
        let resolved_json = serde_json::to_string(&resolved.merged_scene).expect("scene json");
        let permutations: Vec<Vec<ConflictResolutionEntry>> = vec![
            resolutions.iter().cloned().rev().collect(),
            resolutions
                .iter()
                .cloned()
                .cycle()
                .skip(seed as usize % resolutions.len())
                .take(resolutions.len())
                .collect(),
            resolutions.clone(),
        ];
        for permuted in permutations {
            let again = compute_three_way_diff(&base, &source, &target, &permuted)
                .unwrap_or_else(|err| panic!("seed {seed}: permuted resolutions failed: {err}"));
            assert!(again.conflicts.is_empty(), "seed {seed}: permuted resolution conflicts");
            assert_eq!(
                serde_json::to_string(&again.merged_scene).expect("scene json"),
                resolved_json,
                "seed {seed}: resolution order changed merged scene"
            );
        }

        // Encoding + causal apply determinism of the fully resolved scene.
        if seed.is_multiple_of(4) {
            encode_roundtrip_deterministic(&resolved.merged_scene);

            let (_sv, target_payload, _hash) =
                encode_scene_snapshot_yrs(&target).expect("encode target snapshot");
            let doc_a = hydrate_doc(&target_payload);
            let (sv_a, payload_a, hash_a) =
                apply_semantic_scene_to_doc(&doc_a, &resolved.merged_scene)
                    .expect("apply resolved merge");
            let doc_b = hydrate_doc(&target_payload);
            let (sv_b, payload_b, hash_b) =
                apply_semantic_scene_to_doc(&doc_b, &resolved.merged_scene)
                    .expect("apply resolved merge repeat");
            assert_eq!(sv_a, sv_b, "seed {seed}: resolved apply state_vector drift");
            assert_eq!(payload_a, payload_b, "seed {seed}: resolved apply payload drift");
            assert_eq!(hash_a, hash_b, "seed {seed}: resolved apply sha drift");
            assert_eq!(hash_a, sha256_hex(&payload_a), "seed {seed}: resolved apply sha mismatch");
            assert_eq!(
                decode_scene_snapshot_yrs(&payload_a).expect("decode applied resolved"),
                resolved.merged_scene,
                "seed {seed}: resolved causal apply decode mismatch"
            );
        }
    }
}

// =============================================================================
// 3. Cross-branch reparent cycle detection (2 / 3 / 5 nodes + additions)
// =============================================================================

fn flat_nodes(ids: &[String]) -> SemanticScene {
    let mut scene = SemanticScene::default();
    for (i, id) in ids.iter().enumerate() {
        scene.nodes.insert(
            id.clone(),
            SemanticNode {
                parent_id: None,
                transform: [i as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                material: json!({"color": "#ABCDEF"}),
                name: format!("Cycle Node {i}"),
                kind: "group".into(),
                ..Default::default()
            },
        );
    }
    scene
}

#[test]
fn every_cross_branch_reparent_cycle_is_detected_and_rejected() {
    for cycle_len in [2_usize, 3, 5] {
        let ids: Vec<String> = (0..cycle_len).map(|i| format!("cycle_{i:02}")).collect();
        let mut extra_ids = ids.clone();
        extra_ids.push("zz_extra".into());
        let base = flat_nodes(&extra_ids);

        let mut source = base.clone();
        let mut target = base.clone();
        // Source owns edge cycle_0 -> cycle_1.
        source.nodes.get_mut(&ids[0]).expect("node").parent_id = Some(ids[1].clone());
        // Target owns the remaining chain edges cycle_i -> cycle_{i+1 mod n}.
        for i in 1..cycle_len {
            target.nodes.get_mut(&ids[i]).expect("node").parent_id =
                Some(ids[(i + 1) % cycle_len].clone());
        }
        // Unrelated field edit on extra node must still merge cleanly.
        source.nodes.get_mut("zz_extra").expect("extra").transform[0] = 77.0;

        assert!(
            detect_hierarchy_cycles(&source.nodes).is_empty(),
            "source branch alone must be acyclic for {cycle_len}-cycle"
        );
        assert!(
            detect_hierarchy_cycles(&target.nodes).is_empty(),
            "target branch alone must be acyclic for {cycle_len}-cycle"
        );

        let eval = compute_three_way_diff(&base, &source, &target, &[])
            .expect("cyclic merge must return conflict report");
        let cycles = detect_hierarchy_cycles(&eval.merged_scene.nodes);
        assert_eq!(
            cycles,
            vec!["cycle_00".to_string()],
            "cycle detection must find the {cycle_len}-node cycle"
        );
        let cycle_conflicts: Vec<_> = eval
            .conflicts
            .iter()
            .filter(|c| c.property_kind == "HIERARCHY_DAG_CYCLE")
            .collect();
        assert_eq!(
            cycle_conflicts.len(),
            1,
            "exactly one cycle conflict for {cycle_len}-cycle: {:?}",
            eval.conflicts
        );
        assert_eq!(cycle_conflicts[0].conflict_id, "cycle_00::hierarchy_dag_cycle");
        assert_eq!(cycle_conflicts[0].node_uuid_path, "cycle_00");
        assert_eq!(
            eval.merged_scene.nodes["zz_extra"].transform[0], 77.0,
            "non-conflicting edits must still merge alongside cycle conflicts"
        );

        // Resolution that keeps the cycle (`Theirs` re-applies source edge into the cycle) is rejected.
        let rejected_theirs = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Theirs,
                custom_value: None,
            }],
        )
        .expect_err("resolution keeping cycle must be rejected");
        assert_eq!(rejected_theirs.code(), "ERR_INVALID_RESOLUTION");

        // Self-parent custom resolution is rejected.
        let rejected_self = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(json!("cycle_00")),
            }],
        )
        .expect_err("self-parent resolution must be rejected");
        assert_eq!(rejected_self.code(), "ERR_INVALID_RESOLUTION");

        // Custom parent closing a 2-cycle back through the last cycle node is rejected.
        let rejected_backedge = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(json!(ids[cycle_len - 1])),
            }],
        )
        .expect_err("back-edge custom parent must be rejected");
        assert_eq!(rejected_backedge.code(), "ERR_INVALID_RESOLUTION");

        // Malformed custom parent type is rejected.
        let rejected_type = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(json!(42)),
            }],
        )
        .expect_err("non-string custom parent must be rejected");
        assert_eq!(rejected_type.code(), "ERR_INVALID_RESOLUTION");

        // `Ours` takes target's parent for cycle_00 (None) and cleanly breaks the cycle.
        let resolved_ours = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Ours,
                custom_value: None,
            }],
        )
        .expect("Ours must break the cycle");
        assert!(resolved_ours.conflicts.is_empty());
        assert!(detect_hierarchy_cycles(&resolved_ours.merged_scene.nodes).is_empty());
        assert_eq!(resolved_ours.merged_scene.nodes["cycle_00"].parent_id, None);
        assert_eq!(resolved_ours.merged_scene.nodes["zz_extra"].transform[0], 77.0);

        // Custom null detaches cycle_00 and yields zero cycles.
        let resolved_custom = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "cycle_00::hierarchy_dag_cycle".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(Value::Null),
            }],
        )
        .expect("Custom null must break the cycle");
        assert!(resolved_custom.conflicts.is_empty());
        assert!(detect_hierarchy_cycles(&resolved_custom.merged_scene.nodes).is_empty());
        assert_eq!(resolved_custom.merged_scene.nodes["cycle_00"].parent_id, None);
    }
}

#[test]
fn multiple_disjoint_cycles_and_cross_branch_added_cycles_are_all_handled() {
    let ids: Vec<String> = (0..10).map(|i| format!("n_{i:02}")).collect();
    let base = flat_nodes(&ids);
    let mut source = base.clone();
    let mut target = base.clone();

    // Cycle 1 (2 nodes): source owns n_00 -> n_01; target owns n_01 -> n_00.
    source.nodes.get_mut("n_00").expect("node").parent_id = Some("n_01".into());
    target.nodes.get_mut("n_01").expect("node").parent_id = Some("n_00".into());
    // Cycle 2 (3 nodes): source owns n_02 -> n_03; target owns n_03 -> n_04, n_04 -> n_02.
    source.nodes.get_mut("n_02").expect("node").parent_id = Some("n_03".into());
    target.nodes.get_mut("n_03").expect("node").parent_id = Some("n_04".into());
    target.nodes.get_mut("n_04").expect("node").parent_id = Some("n_02".into());
    // Cycle 3 (5 nodes): source owns n_05 -> n_06; target owns n_06..n_09 -> n_05.
    source.nodes.get_mut("n_05").expect("node").parent_id = Some("n_06".into());
    for i in 6..10 {
        target
            .nodes
            .get_mut(&format!("n_{i:02}"))
            .expect("node")
            .parent_id = Some(format!("n_{:02}", if i == 9 { 5 } else { i + 1 }));
    }

    // Cross-branch added cycle: neither branch alone contains both new nodes.
    let mut src_added = SemanticNode {
        parent_id: Some("added_b".into()),
        name: "Added A".into(),
        ..Default::default()
    };
    src_added.transform[0] = 1.0;
    let mut tgt_added = SemanticNode {
        parent_id: Some("added_a".into()),
        name: "Added B".into(),
        ..Default::default()
    };
    tgt_added.transform[0] = 2.0;
    source.nodes.insert("added_a".into(), src_added);
    target.nodes.insert("added_b".into(), tgt_added);

    // Additional non-cyclic cross-branch additions must merge cleanly.
    source.nodes.insert(
        "solo_source".into(),
        SemanticNode {
            name: "Solo Source".into(),
            parent_id: None,
            ..Default::default()
        },
    );
    target.nodes.insert(
        "solo_target".into(),
        SemanticNode {
            name: "Solo Target".into(),
            parent_id: None,
            ..Default::default()
        },
    );

    let eval = compute_three_way_diff(&base, &source, &target, &[])
        .expect("multi-cycle diff report");
    let cycles = detect_hierarchy_cycles(&eval.merged_scene.nodes);
    assert_eq!(
        cycles,
        vec![
            "added_a".to_string(),
            "n_00".to_string(),
            "n_02".to_string(),
            "n_05".to_string()
        ],
        "all disjoint cycles must be detected including added-node cycle"
    );
    let cycle_ids: BTreeSet<String> = eval
        .conflicts
        .iter()
        .filter(|c| c.property_kind == "HIERARCHY_DAG_CYCLE")
        .map(|c| c.conflict_id.clone())
        .collect();
    assert_eq!(
        cycle_ids,
        BTreeSet::from([
            "added_a::hierarchy_dag_cycle".to_string(),
            "n_00::hierarchy_dag_cycle".to_string(),
            "n_02::hierarchy_dag_cycle".to_string(),
            "n_05::hierarchy_dag_cycle".to_string(),
        ])
    );
    assert_eq!(eval.merged_scene.nodes["solo_source"].name, "Solo Source");
    assert_eq!(eval.merged_scene.nodes["solo_target"].name, "Solo Target");

    // Partial resolution leaves remaining cycles reported.
    let partial = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[ConflictResolutionEntry {
            conflict_id: "n_00::hierarchy_dag_cycle".into(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: Some(Value::Null),
        }],
    )
    .expect("partial cycle resolution");
    let remaining: BTreeSet<String> = partial
        .conflicts
        .iter()
        .filter(|c| c.property_kind == "HIERARCHY_DAG_CYCLE")
        .map(|c| c.conflict_id.clone())
        .collect();
    assert_eq!(
        remaining,
        BTreeSet::from([
            "added_a::hierarchy_dag_cycle".to_string(),
            "n_02::hierarchy_dag_cycle".to_string(),
            "n_05::hierarchy_dag_cycle".to_string(),
        ])
    );
    assert!(!detect_hierarchy_cycles(&partial.merged_scene.nodes).contains(&"n_00".to_string()));

    // Detaching all 4 cycles with Custom null yields zero cycles and no conflicts.
    let all_resolutions: Vec<ConflictResolutionEntry> = cycle_ids
        .iter()
        .map(|id| ConflictResolutionEntry {
            conflict_id: id.clone(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: Some(Value::Null),
        })
        .collect();
    let resolved = compute_three_way_diff(&base, &source, &target, &all_resolutions)
        .expect("all cycles resolved");
    assert!(resolved.conflicts.is_empty());
    assert!(detect_hierarchy_cycles(&resolved.merged_scene.nodes).is_empty());
    for id in &cycle_ids {
        let node_path = id.trim_end_matches("::hierarchy_dag_cycle");
        assert_eq!(resolved.merged_scene.nodes[node_path].parent_id, None);
    }

    // Permuted resolution order gives identical resolved scene.
    let reversed: Vec<_> = all_resolutions.iter().cloned().rev().collect();
    let resolved_rev = compute_three_way_diff(&base, &source, &target, &reversed)
        .expect("reversed resolutions");
    assert_eq!(
        serde_json::to_string(&resolved.merged_scene).expect("json"),
        serde_json::to_string(&resolved_rev.merged_scene).expect("json")
    );
}

#[test]
fn deleted_nodes_do_not_produce_false_hierarchy_cycles() {
    let mut base = flat_nodes(&["a".into(), "b".into()]);
    base.nodes.get_mut("b").expect("node").deleted = true;
    let mut source = base.clone();
    let mut target = base.clone();
    // Source reparents deleted node b under a; target reparents live node a under deleted b.
    source.nodes.get_mut("b").expect("node").parent_id = Some("a".into());
    target.nodes.get_mut("a").expect("node").parent_id = Some("b".into());
    let eval = compute_three_way_diff(&base, &source, &target, &[]).expect("diff");
    assert!(
        eval.conflicts.is_empty(),
        "cycle traversing a deleted node must not be treated as an active hierarchy cycle: {:?}",
        eval.conflicts
    );
    assert!(detect_hierarchy_cycles(&eval.merged_scene.nodes).is_empty());
}

// =============================================================================
// 4. Delete-modify / restore matrix + environment & asset drift edge cases
// =============================================================================

fn node_named(name: &str) -> SemanticNode {
    let mut n = SemanticNode {
        name: name.into(),
        ..Default::default()
    };
    n.transform[0] = 1.0;
    n
}

#[test]
fn delete_modify_and_restore_conflict_matrix() {
    let mut base = SemanticScene::default();
    base.nodes.insert("clean_delete".into(), node_named("Clean Delete"));
    base.nodes.insert("target_mod_src_del".into(), node_named("Base TMSD"));
    base.nodes.insert("source_mod_tgt_del".into(), node_named("Base SMTD"));
    base.nodes.insert("hard_delete_vs_mod".into(), node_named("Base HDM"));
    base.nodes.insert("hard_delete_both".into(), node_named("Base HDB"));
    base.nodes.insert("both_soft_delete".into(), node_named("Base BSD"));
    let mut deleted_base = node_named("Deleted Base");
    deleted_base.deleted = true;
    base.nodes.insert("restore_conflict".into(), deleted_base.clone());
    base.nodes.insert("both_restore_same".into(), deleted_base.clone());
    base.nodes.insert("both_restore_diff".into(), deleted_base);

    let mut source = base.clone();
    let mut target = base.clone();

    source.nodes.get_mut("clean_delete").expect("node").deleted = true;

    source.nodes.get_mut("target_mod_src_del").expect("node").deleted = true;
    target.nodes.get_mut("target_mod_src_del").expect("node").name = "Target Modified".into();
    target.nodes.get_mut("target_mod_src_del").expect("node").transform[0] = 9.0;

    source.nodes.get_mut("source_mod_tgt_del").expect("node").name = "Source Modified".into();
    target.nodes.get_mut("source_mod_tgt_del").expect("node").deleted = true;

    source.nodes.remove("hard_delete_vs_mod");
    target.nodes.get_mut("hard_delete_vs_mod").expect("node").material = json!({"changed": true});

    source.nodes.remove("hard_delete_both");
    target.nodes.remove("hard_delete_both");

    source.nodes.get_mut("both_soft_delete").expect("node").deleted = true;
    target.nodes.get_mut("both_soft_delete").expect("node").deleted = true;

    source.nodes.get_mut("restore_conflict").expect("node").deleted = false;
    // target keeps restore_conflict deleted=true.

    source.nodes.get_mut("both_restore_same").expect("node").deleted = false;
    source.nodes.get_mut("both_restore_same").expect("node").transform[0] = 5.0;
    source.nodes.get_mut("both_restore_same").expect("node").name = "Restored Same".into();
    target.nodes.get_mut("both_restore_same").expect("node").deleted = false;
    target.nodes.get_mut("both_restore_same").expect("node").transform[0] = 5.0;
    target.nodes.get_mut("both_restore_same").expect("node").name = "Restored Same".into();

    source.nodes.get_mut("both_restore_diff").expect("node").deleted = false;
    source.nodes.get_mut("both_restore_diff").expect("node").transform[0] = 11.0;
    target.nodes.get_mut("both_restore_diff").expect("node").deleted = false;
    target.nodes.get_mut("both_restore_diff").expect("node").transform[0] = 22.0;

    let eval = compute_three_way_diff(&base, &source, &target, &[]).expect("delete matrix diff");
    let conflict_ids: BTreeSet<&str> = eval
        .conflicts
        .iter()
        .map(|c| c.conflict_id.as_str())
        .collect();
    assert_eq!(
        conflict_ids,
        BTreeSet::from([
            "target_mod_src_del::delete_modify",
            "source_mod_tgt_del::delete_modify",
            "hard_delete_vs_mod::delete_modify",
            "restore_conflict::delete_modify",
            "both_restore_diff::transform",
        ]),
        "unexpected delete/restore conflict set: {:?}",
        eval.conflicts
    );

    // Defaults and clean cases.
    assert!(eval.merged_scene.nodes["clean_delete"].deleted);
    assert_eq!(eval.merged_scene.nodes["target_mod_src_del"].name, "Target Modified");
    assert!(!eval.merged_scene.nodes["target_mod_src_del"].deleted);
    assert_eq!(eval.merged_scene.nodes["target_mod_src_del"].transform[0], 9.0);
    assert!(eval.merged_scene.nodes["source_mod_tgt_del"].deleted);
    assert!(!eval.merged_scene.nodes["source_mod_tgt_del"].name.starts_with("Source"));
    assert_eq!(eval.merged_scene.nodes["hard_delete_vs_mod"].name, "Base HDM");
    assert!(!eval.merged_scene.nodes["hard_delete_vs_mod"].deleted);
    assert!(eval.merged_scene.nodes["hard_delete_both"].deleted);
    assert!(eval.merged_scene.nodes["both_soft_delete"].deleted);
    assert!(eval.merged_scene.nodes["restore_conflict"].deleted);
    assert!(!eval.merged_scene.nodes["both_restore_same"].deleted);
    assert_eq!(eval.merged_scene.nodes["both_restore_same"].name, "Restored Same");
    assert_eq!(eval.merged_scene.nodes["both_restore_diff"].transform[0], 22.0);
    assert!(!eval.merged_scene.nodes["both_restore_diff"].deleted);

    // SemanticNode custom resolution for delete-modify / restore conflicts.
    let custom_node = SemanticNode {
        parent_id: None,
        transform: [4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 2.0, 2.0],
        material: json!({"custom": "delete"}),
        lighting: json!({"intensity": 3}),
        deleted: false,
        name: "Custom Restored".into(),
        kind: "group".into(),
        primitive: None,
        glb_node_path: None,
        visible: true,
        csg: None,
        mesh_ops: None,
    };
    let custom_value = serde_json::to_value(custom_node).expect("custom node value");
    let resolved = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[
            ConflictResolutionEntry {
                conflict_id: "target_mod_src_del::delete_modify".into(),
                strategy: ConflictResolutionStrategy::Theirs,
                custom_value: None,
            },
            ConflictResolutionEntry {
                conflict_id: "source_mod_tgt_del::delete_modify".into(),
                strategy: ConflictResolutionStrategy::Ours,
                custom_value: None,
            },
            ConflictResolutionEntry {
                conflict_id: "hard_delete_vs_mod::delete_modify".into(),
                strategy: ConflictResolutionStrategy::Ours,
                custom_value: None,
            },
            ConflictResolutionEntry {
                conflict_id: "restore_conflict::delete_modify".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(custom_value.clone()),
            },
            ConflictResolutionEntry {
                conflict_id: "both_restore_diff::transform".into(),
                strategy: ConflictResolutionStrategy::Theirs,
                custom_value: None,
            },
        ],
    )
    .expect("delete matrix resolutions");
    assert!(resolved.conflicts.is_empty());
    assert!(resolved.merged_scene.nodes["target_mod_src_del"].deleted);
    assert!(resolved.merged_scene.nodes["source_mod_tgt_del"].deleted);
    assert_eq!(
        resolved.merged_scene.nodes["hard_delete_vs_mod"].material,
        target.nodes["hard_delete_vs_mod"].material
    );
    assert!(!resolved.merged_scene.nodes["hard_delete_vs_mod"].deleted);
    assert_eq!(
        serde_json::to_value(&resolved.merged_scene.nodes["restore_conflict"]).expect("node json"),
        custom_value
    );
    assert_eq!(resolved.merged_scene.nodes["both_restore_diff"].transform[0], 11.0);
}

#[test]
fn environment_and_active_asset_version_drift_resolutions_stress() {
    let mut base = SemanticScene {
        active_asset_version_id: Some(Uuid::from_u128(0x1001)),
        environment: Some(json!({
            "preset": "studio_softbox",
            "exposure": 1,
            "gridVisible": true,
            "snapSize": 1,
            "angleSnapDeg": 15,
        })),
        nodes: BTreeMap::new(),
    };
    base.nodes.insert("n".into(), node_named("N"));

    let mut source = base.clone();
    let mut target = base.clone();
    source.environment = Some(json!({"preset": "source_env", "nested": {"a": [1, 2, 3]}}));
    target.environment = Some(json!({"preset": "target_env", "nested": {"a": [4, 5]}}));
    source.active_asset_version_id = Some(Uuid::from_u128(0x2002));
    target.active_asset_version_id = Some(Uuid::from_u128(0x3003));

    // Identical environment edits never conflict.
    let same = compute_three_way_diff(&base, &source, &source, &[]).expect("identical env");
    assert!(same.conflicts.is_empty());
    assert_eq!(same.merged_scene, source);

    // Source-only / target-only environment changes apply cleanly.
    let mut only_source = base.clone();
    only_source.environment = Some(json!({"preset": "only_source"}));
    let src_only = compute_three_way_diff(&base, &only_source, &base, &[]).expect("env src only");
    assert!(src_only.conflicts.is_empty());
    assert_eq!(src_only.merged_scene.environment, only_source.environment);
    let tgt_only = compute_three_way_diff(&base, &base, &only_source, &[]).expect("env tgt only");
    assert!(tgt_only.conflicts.is_empty());
    assert_eq!(tgt_only.merged_scene.environment, only_source.environment);

    // Drift conflict reports ENVIRONMENT + ASSET_VERSION_DRIFT.
    let eval = compute_three_way_diff(&base, &source, &target, &[]).expect("drift diff");
    assert_eq!(
        eval.conflicts
            .iter()
            .map(|c| (c.conflict_id.as_str(), c.property_kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("scene::active_asset_version_id", "ASSET_VERSION_DRIFT"),
            ("scene::environment", "ENVIRONMENT"),
        ]
    );
    assert_eq!(eval.merged_scene.environment, target.environment);
    assert_eq!(eval.merged_scene.active_asset_version_id, target.active_asset_version_id);

    // Resolve environment with custom JSON, asset version with valid custom UUID.
    let custom_env = json!({
        "preset": "custom_env",
        "exposure": 3,
        "nested": {"deep": [true, false, {"k": "v"}]},
    });
    let custom_uuid = Uuid::from_u128(0x4004);
    let resolved = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[
            ConflictResolutionEntry {
                conflict_id: "scene::environment".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(custom_env.clone()),
            },
            ConflictResolutionEntry {
                conflict_id: "scene::active_asset_version_id".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: Some(json!(custom_uuid.to_string())),
            },
        ],
    )
    .expect("valid drift resolutions");
    assert!(resolved.conflicts.is_empty());
    assert_eq!(resolved.merged_scene.environment, Some(custom_env));
    assert_eq!(resolved.merged_scene.active_asset_version_id, Some(custom_uuid));

    // Ours/Theirs behavior for both conflicts.
    for (strategy, expected_env, expected_asset) in [
        (
            ConflictResolutionStrategy::Ours,
            target.environment.clone(),
            target.active_asset_version_id,
        ),
        (
            ConflictResolutionStrategy::Theirs,
            source.environment.clone(),
            source.active_asset_version_id,
        ),
    ] {
        let out = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[
                ConflictResolutionEntry {
                    conflict_id: "scene::environment".into(),
                    strategy,
                    custom_value: None,
                },
                ConflictResolutionEntry {
                    conflict_id: "scene::active_asset_version_id".into(),
                    strategy,
                    custom_value: None,
                },
            ],
        )
        .expect("ours/theirs drift");
        assert!(out.conflicts.is_empty());
        assert_eq!(out.merged_scene.environment, expected_env);
        assert_eq!(out.merged_scene.active_asset_version_id, expected_asset);
    }

    // Invalid custom asset version payloads must be rejected with 400 ERR_INVALID_RESOLUTION.
    for bad in [None, Some(json!("not-a-uuid")), Some(json!(123))] {
        let err = compute_three_way_diff(
            &base,
            &source,
            &target,
            &[ConflictResolutionEntry {
                conflict_id: "scene::active_asset_version_id".into(),
                strategy: ConflictResolutionStrategy::Custom,
                custom_value: bad,
            }],
        )
        .expect_err("invalid custom asset version must fail");
        assert_eq!(err.code(), "ERR_INVALID_RESOLUTION");
        assert_eq!(err.status_code(), axum::http::StatusCode::BAD_REQUEST);
    }

    // Invalid custom environment payload (wrong shape cannot normally fail for Value,
    // but malformed custom_value absence must fail closed).
    let err = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[ConflictResolutionEntry {
            conflict_id: "scene::environment".into(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: None,
        }],
    )
    .expect_err("missing custom environment value must fail");
    assert_eq!(err.code(), "ERR_INVALID_RESOLUTION");

    // Environment object key order cannot change encoded payload_sha256.
    let mut reordered_env = serde_json::Map::new();
    reordered_env.insert("nested".into(), json!({"deep": [true, false, {"k": "v"}]}));
    reordered_env.insert("exposure".into(), json!(3));
    reordered_env.insert("preset".into(), json!("custom_env"));
    let mut reordered_scene = resolved.merged_scene.clone();
    reordered_scene.environment = Some(Value::Object(reordered_env));
    let (_sv_a, payload_a, hash_a) =
        encode_scene_snapshot_yrs(&resolved.merged_scene).expect("encode env a");
    let (_sv_b, payload_b, hash_b) =
        encode_scene_snapshot_yrs(&reordered_scene).expect("encode env b");
    assert_eq!(payload_a, payload_b);
    assert_eq!(hash_a, hash_b);
}

// =============================================================================
// 5. Determinism proof for full payload_sha256 with stale-key cleanup
// =============================================================================

#[test]
fn determinism_proof_repeated_apply_with_removed_nodes_is_byte_identical() {
    let base = build_scene(0xD37E_2211, 64, false, false);
    let mut target = base.clone();
    let mut rng = Rng::new(0x1111_2222_3333_4444);
    for i in 0..target.nodes.len() {
        let path = format!("node_{i:04}");
        if i.is_multiple_of(5) {
            mutate_node_fields(&mut rng, target.nodes.get_mut(&path).expect("node"));
        }
    }

    // Merged scene deliberately drops most target nodes (stale-key cleanup path).
    let mut merged = SemanticScene::default();
    for i in (0..64).step_by(7) {
        let path = format!("node_{i:04}");
        let mut node = base.nodes[&path].clone();
        node.name = format!("Merged {}", i);
        node.transform[0] += 100.0;
        merged.nodes.insert(path, node);
    }
    merged.active_asset_version_id = Some(Uuid::from_u128(0xDEAD_BEEF));
    merged.environment = Some(json!({"preset": "merged_env", "exposure": 2}));

    let (_sv_target, target_payload, _hash) =
        encode_scene_snapshot_yrs(&target).expect("encode target");
    let mut baseline: Option<(Vec<u8>, Vec<u8>, String)> = None;
    for attempt in 0..24 {
        let doc = hydrate_doc(&target_payload);
        let result = apply_semantic_scene_to_doc(&doc, &merged).expect("apply deterministic merge");
        if let Some((sv, payload, hash)) = &baseline {
            assert_eq!(&result.0, sv, "attempt {attempt}: state_vector drifted");
            assert_eq!(&result.1, payload, "attempt {attempt}: payload drifted");
            assert_eq!(&result.2, hash, "attempt {attempt}: payload_sha256 drifted");
        } else {
            baseline = Some(result);
        }
    }
    let (sv, payload, hash) = baseline.expect("baseline produced");
    assert_eq!(hash, sha256_hex(&payload));
    assert!(!sv.is_empty());
    assert_eq!(
        decode_scene_snapshot_yrs(&payload).expect("decode deterministic merged payload"),
        merged
    );

    // Re-encoding merged directly must also be stable and round-trip.
    encode_roundtrip_deterministic(&merged);
}

// =============================================================================
// 6. Adversarial `extract_touched_node_paths` & lock-bypass stress tests
// =============================================================================

fn build_lockable_base_doc() -> Doc {
    let doc = Doc::new();
    {
        let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, Any::Null);
        let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        for path in [
            "root/chassis/wheel_fl",
            "root/chassis/wheel_fr",
            "root/body",
            "root/body/panel",
        ] {
            let entry = nodes.insert(&mut txn, path, MapPrelim::default());
            entry.insert(&mut txn, "name", format!("Node {path}"));
            entry.insert(&mut txn, "parent_id", Any::Null);
            entry.insert(
                &mut txn,
                "transform",
                Any::from(vec![
                    0.5_f64, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0,
                ]),
            );
            let material = entry.insert(&mut txn, "material", MapPrelim::default());
            material.insert(&mut txn, "color", "#F2542D");
            let params = material.insert(&mut txn, "params", MapPrelim::default());
            let finish = params.insert(&mut txn, "finish", MapPrelim::default());
            let coat = finish.insert(&mut txn, "coat", MapPrelim::default());
            coat.insert(&mut txn, "roughness", 0.35);
            coat.insert(&mut txn, "clearcoat", true);
            entry.insert(&mut txn, "visible", true);
        }
        let env = root.insert(&mut txn, SCENE_ENV_KEY, MapPrelim::default());
        env.insert(&mut txn, "preset", "studio_softbox");
        env.insert(&mut txn, "exposure", 1.0);
    }
    doc
}

fn clone_yrs_doc(base: &Doc) -> Doc {
    let state = base
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let doc = Doc::new();
    let update = Update::decode_v1(&state).expect("decode base state");
    let mut txn = doc.transact_mut();
    txn.apply_update(update).expect("apply base state");
    drop(txn);
    doc
}

fn delta_since(base: &Doc, next: &Doc) -> Vec<u8> {
    let sv = base.transact().state_vector();
    next.transact().encode_state_as_update_v1(&sv)
}

fn touched_for_delta(base: &Doc, delta: &[u8]) -> BTreeSet<String> {
    extract_touched_node_paths(base, delta).expect("valid update must extract cleanly")
}

fn expected_paths(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|p| (*p).to_string()).collect()
}

#[test]
fn extract_touched_node_paths_tracks_every_deep_batch_and_reparent_mutation() {
    let base = build_lockable_base_doc();

    // 1. Deep nested Y.Map mutation (6 levels deep inside a node entry).
    let deep = clone_yrs_doc(&base);
    {
        let root = deep.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = deep.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/chassis/wheel_fl") else {
            panic!("node entry missing");
        };
        let Some(Out::YMap(material)) = entry.get(&txn, "material") else {
            panic!("material map missing");
        };
        let Some(Out::YMap(params)) = material.get(&txn, "params") else {
            panic!("params map missing");
        };
        let Some(Out::YMap(finish)) = params.get(&txn, "finish") else {
            panic!("finish map missing");
        };
        let Some(Out::YMap(coat)) = finish.get(&txn, "coat") else {
            panic!("coat map missing");
        };
        coat.insert(&mut txn, "roughness", 0.91);
    }
    let delta = delta_since(&base, &deep);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&["root/chassis/wheel_fl"])
    );

    // 2. Deep nested addition and nested deletion.
    let nested_add = clone_yrs_doc(&base);
    {
        let root = nested_add.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = nested_add.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/body") else {
            panic!("node entry missing");
        };
        let Some(Out::YMap(material)) = entry.get(&txn, "material") else {
            panic!("material map missing");
        };
        let extra = material.insert(&mut txn, "nested_added", MapPrelim::default());
        extra.insert(&mut txn, "k", "v");
    }
    let delta = delta_since(&base, &nested_add);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&["root/body"])
    );

    let nested_del = clone_yrs_doc(&base);
    {
        let root = nested_del.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = nested_del.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/body/panel") else {
            panic!("node entry missing");
        };
        let Some(Out::YMap(material)) = entry.get(&txn, "material") else {
            panic!("material map missing");
        };
        material.remove(&mut txn, "params");
    }
    let delta = delta_since(&base, &nested_del);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&["root/body/panel"])
    );

    // 3. Reparenting a node.
    let reparented = clone_yrs_doc(&base);
    {
        let root = reparented.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = reparented.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/body/panel") else {
            panic!("node entry missing");
        };
        entry.insert(&mut txn, "parent_id", "root/chassis");
    }
    let delta = delta_since(&base, &reparented);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&["root/body/panel"])
    );

    // 4. Multi-node batch transaction: modify, delete, add, reparent + environment-only edits.
    let batch = clone_yrs_doc(&base);
    {
        let root = batch.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = batch.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, "asset-version-batch");
        let Some(Out::YMap(env)) = root.get(&txn, SCENE_ENV_KEY) else {
            panic!("env map missing");
        };
        env.insert(&mut txn, "preset", "batch_env");
        env.insert(&mut txn, "exposure", 2.5);
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(n_fl)) = nodes.get(&txn, "root/chassis/wheel_fl") else {
            panic!("wheel_fl missing");
        };
        n_fl.insert(&mut txn, "name", "FL Updated");
        let Some(Out::YMap(n_fr)) = nodes.get(&txn, "root/chassis/wheel_fr") else {
            panic!("wheel_fr missing");
        };
        n_fr.insert(&mut txn, "parent_id", "root/body");
        nodes.remove(&mut txn, "root/body/panel");
        let added = nodes.insert(&mut txn, "root/added_batch", MapPrelim::default());
        added.insert(&mut txn, "name", "Batch Added");
        let Some(Out::YMap(n_body)) = nodes.get(&txn, "root/body") else {
            panic!("body missing");
        };
        n_body.insert(&mut txn, "visible", false);
    }
    let delta = delta_since(&base, &batch);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&[
            "root/chassis/wheel_fl",
            "root/chassis/wheel_fr",
            "root/body",
            "root/body/panel",
            "root/added_batch",
        ])
    );

    // 5. Environment-only + active asset version edits touch zero node paths.
    let env_only = clone_yrs_doc(&base);
    {
        let root = env_only.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = env_only.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, "asset-only");
        let Some(Out::YMap(env)) = root.get(&txn, SCENE_ENV_KEY) else {
            panic!("env map missing");
        };
        env.insert(&mut txn, "preset", "only_env");
        let nested = env.insert(&mut txn, "color", MapPrelim::default());
        nested.insert(&mut txn, "tint", "#000000");
    }
    let delta = delta_since(&base, &env_only);
    assert!(touched_for_delta(&base, &delta).is_empty());

    // 6. Entire `nodes` map removal touches every prior node path.
    let removed_nodes = clone_yrs_doc(&base);
    {
        let root = removed_nodes.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = removed_nodes.transact_mut();
        root.remove(&mut txn, SCENE_NODES_KEY);
    }
    let delta = delta_since(&base, &removed_nodes);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&[
            "root/chassis/wheel_fl",
            "root/chassis/wheel_fr",
            "root/body",
            "root/body/panel",
        ])
    );

    // 7. Replacing the whole `nodes` map with a new map: removed + added keys all flagged.
    let replaced_nodes = clone_yrs_doc(&base);
    {
        let root = replaced_nodes.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = replaced_nodes.transact_mut();
        let fresh = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        let only = fresh.insert(&mut txn, "root/body", MapPrelim::default());
        only.insert(&mut txn, "name", "Node root/body");
    }
    let delta = delta_since(&base, &replaced_nodes);
    assert_eq!(
        touched_for_delta(&base, &delta),
        expected_paths(&[
            "root/chassis/wheel_fl",
            "root/chassis/wheel_fr",
            "root/body",
            "root/body/panel",
        ])
    );

    // 8. Empty valid update touches nothing.
    let noop = clone_yrs_doc(&base);
    let empty_delta = delta_since(&base, &noop);
    assert!(
        touched_for_delta(&base, &empty_delta).is_empty(),
        "no-op delta must touch no node paths"
    );
}

#[test]
fn extract_touched_node_paths_detects_non_json_any_type_mutations() {
    // Adversarial base doc: a locked node holds raw Yrs `Any` values that are not
    // representable as plain JSON (Buffer / Undefined / NaN / BigInt). Mutating
    // between values that all used to collapse to `null` must NEVER be missed.
    let doc = Doc::new();
    {
        let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc.transact_mut();
        let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        let entry = nodes.insert(&mut txn, "locked/node", MapPrelim::default());
        entry.insert(
            &mut txn,
            "buffer_field",
            Any::Buffer(Arc::from(vec![1_u8, 2, 3, 4])),
        );
        entry.insert(&mut txn, "undefined_field", Any::Undefined);
        entry.insert(&mut txn, "nan_field", Any::Number(f64::NAN));
        entry.insert(&mut txn, "bigint_field", Any::BigInt(9_007_199_254_740_993_i64));
        entry.insert(&mut txn, "null_field", Any::Null);
    }

    // Buffer -> different Buffer.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(
            &mut txn,
            "buffer_field",
            Any::Buffer(Arc::from(vec![1_u8, 2, 3, 5])),
        );
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "Buffer value mutation must not be masked by JSON-null collapsing"
    );

    // Undefined -> Null.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(&mut txn, "undefined_field", Any::Null);
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "Undefined -> Null mutation must not be masked"
    );

    // NaN -> Null.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(&mut txn, "nan_field", Any::Null);
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "NaN -> Null mutation must not be masked"
    );

    // NaN bit-pattern -> different NaN bit-pattern.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(
            &mut txn,
            "nan_field",
            Any::Number(f64::from_bits(0x7FF8_0000_0000_0001)),
        );
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "NaN payload mutation must not be masked"
    );

    // BigInt -> different BigInt.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(&mut txn, "bigint_field", Any::BigInt(9_007_199_254_740_995_i64));
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "BigInt mutation must not be masked"
    );

    // Null -> Undefined is also a real mutation.
    let mutated = clone_yrs_doc(&doc);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "locked/node") else {
            panic!("locked node missing");
        };
        entry.insert(&mut txn, "null_field", Any::Undefined);
    }
    let delta = delta_since(&doc, &mutated);
    assert_eq!(
        touched_for_delta(&doc, &delta),
        expected_paths(&["locked/node"]),
        "Null -> Undefined mutation must not be masked"
    );
}

#[test]
fn extract_touched_node_paths_fails_closed_on_corrupt_and_truncated_updates() {
    let base = build_lockable_base_doc();
    let mutated = clone_yrs_doc(&base);
    {
        let root = mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/body/panel") else {
            panic!("node entry missing");
        };
        entry.insert(&mut txn, "name", "Mutated Before Truncation");
    }
    let valid_delta = delta_since(&base, &mutated);
    assert!(!valid_delta.is_empty());

    // Every strict prefix of a valid mutation update must fail closed.
    for cut in 1..valid_delta.len() {
        let truncated = &valid_delta[..cut];
        let err = extract_touched_node_paths(&base, truncated)
            .expect_err(&format!("cut {cut}: truncated update must fail closed"));
        assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE", "cut {cut}");
    }

    // Completely empty raw bytes are not a decodable Yrs v1 update.
    let err = extract_touched_node_paths(&base, &[]).expect_err("empty slice must fail");
    assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE");
    assert_eq!(err.status_code(), axum::http::StatusCode::BAD_REQUEST);

    // Garbage / overlong varint / random bytes fail closed with ERR_INVALID_YRS_UPDATE.
    let garbage_cases: Vec<Vec<u8>> = vec![
        vec![0xFF],
        vec![0xFF, 0xFF, 0xFF, 0xFF],
        vec![0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80],
        vec![0x01, 0xFF, 0x00, 0x00],
        vec![0x00, 0xFF],
        (0..64u8)
            .map(|i| i.wrapping_mul(37).wrapping_add(0x7F))
            .collect(),
    ];
    for (idx, garbage) in garbage_cases.iter().enumerate() {
        let err = extract_touched_node_paths(&base, garbage)
            .expect_err(&format!("garbage case {idx} must be rejected"));
        assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE", "garbage case {idx}");
    }

    // Appending garbage to a valid mutation update must fail closed.
    let mut trailing = valid_delta.clone();
    trailing.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    let err = extract_touched_node_paths(&base, &trailing)
        .expect_err("trailing garbage after valid update must fail closed");
    assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE");
}

#[test]
fn invalid_custom_resolutions_and_corrupt_snapshots_fail_closed() {
    // Invalid granular scene root (wrong root type / missing nodes map) must fail closed.
    let doc = Doc::new();
    {
        let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, "missing-nodes-map");
    }
    let payload = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let err = decode_scene_snapshot_yrs(&payload).expect_err("missing nodes map must fail");
    assert_eq!(err.code(), "ERR_INTERNAL");

    // Non-map root key under "scene" must not silently degrade to an empty scene.
    let doc_wrong_type = Doc::new();
    {
        let root = doc_wrong_type.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc_wrong_type.transact_mut();
        root.insert(&mut txn, SCENE_NODES_KEY, "not-a-map");
    }
    let payload = doc_wrong_type
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let err = decode_scene_snapshot_yrs(&payload).expect_err("wrong-type nodes must fail");
    assert_eq!(err.code(), "ERR_INTERNAL");

    // Wrong-type root under "scene" (Y.Text instead of Y.Map) must fail closed.
    let doc_wrong_root = Doc::new();
    {
        let root = doc_wrong_root.get_or_insert_text(SCENE_ROOT_KEY);
        let mut txn = doc_wrong_root.transact_mut();
        root.push(&mut txn, "corrupt root");
    }
    let payload = doc_wrong_root
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let err = decode_scene_snapshot_yrs(&payload).expect_err("wrong-type root must fail");
    assert_eq!(err.code(), "ERR_INTERNAL");

    // Node entry that is not a Y.Map must fail closed instead of being skipped.
    let doc_bad_node = Doc::new();
    {
        let root = doc_bad_node.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = doc_bad_node.transact_mut();
        let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        nodes.insert(&mut txn, "corrupt/node", "not-a-map");
    }
    let payload = doc_bad_node
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let err = decode_scene_snapshot_yrs(&payload).expect_err("wrong-type node entry must fail");
    assert_eq!(err.code(), "ERR_INTERNAL");

    // Corrupt / truncated snapshot bytes must error rather than decode as empty.
    for corrupt in [
        &[][..],
        &[0xFF, 0xFF, 0xFF][..],
        &[0x01, 0x80, 0x80][..],
    ] {
        assert!(
            decode_scene_snapshot_yrs(corrupt).is_err(),
            "corrupt snapshot bytes must not decode"
        );
    }

    // Snapshot truncated mid-update or with trailing garbage must fail to decode.
    let scene = build_scene(0xABCD, 5, false, false);
    let (_sv, payload, _hash) = encode_scene_snapshot_yrs(&scene).expect("encode");
    let truncated = &payload[..payload.len() - 1];
    assert!(decode_scene_snapshot_yrs(truncated).is_err());
    let mut trailing_snapshot = payload.clone();
    trailing_snapshot.extend_from_slice(&[0x00, 0xFF]);
    assert!(decode_scene_snapshot_yrs(&trailing_snapshot).is_err());

    // Invalid custom resolutions across property fields return 400 ERR_INVALID_RESOLUTION.
    let mut base = SemanticScene::default();
    base.nodes.insert("n".into(), node_named("N"));
    let mut source = base.clone();
    let mut target = base.clone();
    source.nodes.get_mut("n").expect("node").transform[0] = 2.0;
    target.nodes.get_mut("n").expect("node").transform[0] = 3.0;
    source.nodes.get_mut("n").expect("node").parent_id = Some("p_src".into());
    target.nodes.get_mut("n").expect("node").parent_id = Some("p_tgt".into());

    let bad_transform = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[ConflictResolutionEntry {
            conflict_id: "n::transform".into(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: Some(json!([1.0, 2.0])),
        }],
    )
    .expect_err("malformed transform custom value must fail");
    assert_eq!(bad_transform.code(), "ERR_INVALID_RESOLUTION");

    let bad_parent = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[ConflictResolutionEntry {
            conflict_id: "n::parent_id".into(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: Some(json!({"not": "a parent"})),
        }],
    )
    .expect_err("malformed parent custom value must fail");
    assert_eq!(bad_parent.code(), "ERR_INVALID_RESOLUTION");

    let missing_custom = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[ConflictResolutionEntry {
            conflict_id: "n::transform".into(),
            strategy: ConflictResolutionStrategy::Custom,
            custom_value: None,
        }],
    )
    .expect_err("missing custom value must fail");
    assert_eq!(missing_custom.code(), "ERR_INVALID_RESOLUTION");
}
