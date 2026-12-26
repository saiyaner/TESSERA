//! Wave 9 non-DB large-document benchmark: Yrs CRDT mutation throughput,
//! periodic snapshot compaction, restart rehydration, and 3-way semantic merge
//! latency on 100+ node scene graphs.
//!
//! Zero database / Redis access: every operation runs in-process against
//! `sync_server::merge::engine` public entrypoints.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;
use sync_server::merge::engine::{
    apply_semantic_scene_to_doc, compute_three_way_diff, decode_scene_snapshot_yrs,
    encode_scene_snapshot_yrs, SemanticNode, SemanticScene, SCENE_NODES_KEY, SCENE_ROOT_KEY,
};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::{Any, Doc, Map, MapRef, Out, ReadTxn, StateVector, Transact, Update};

const NODE_COUNT: usize = 128;
const TOTAL_MUTATIONS: usize = 1_000;
const COMPACT_EVERY: usize = 50;
const COMPACT_AT: usize = 900;
const ADDED_NODES_PER_BRANCH: usize = 6;
const MERGE_ITERATIONS: usize = 25;
const CODEC_ITERATIONS: usize = 12;
const APPLY_ITERATIONS: usize = 4;
const LATENCY_P95_BUDGET_MS: f64 = 50.0;
const TOTAL_RUNTIME_BUDGET_MS: f64 = 5_000.0;

/// Fixed Yrs client ids keep every encoded snapshot deterministic across runs.
const DOC_CLIENT_ID: u64 = 0x7F5E_55A1;
const RESTART_CLIENT_ID: u64 = 0x7F5E_55A2;
const BASE_CLIENT_ID: u64 = 0x7F5E_55A3;

/// Deterministic SplitMix64 PRNG: identical across platforms, no OS entropy.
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

    fn signed_index(&mut self, upper: i64) -> i64 {
        (self.next_u64() % upper as u64) as i64
    }
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

fn percentile_ms(samples: &[f64], percentile: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let last = sorted.len() - 1;
    let index = (((last as f64) * percentile).round() as usize).min(last);
    sorted[index]
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn any_map<const N: usize>(pairs: [(&str, Any); N]) -> Any {
    let map: HashMap<String, Any> = pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    Any::Map(map.into())
}

fn any_transform(transform: &[f64; 9]) -> Any {
    Any::Array(
        transform
            .iter()
            .map(|value| Any::Number(*value))
            .collect::<Vec<_>>()
            .into(),
    )
}

fn random_transform(rng: &mut Rng) -> [f64; 9] {
    let mut transform = [0.0_f64; 9];
    for slot in &mut transform[..6] {
        *slot = (rng.signed_index(20_001) - 10_000) as f64 / 100.0;
    }
    for slot in &mut transform[6..] {
        *slot = 0.25 + rng.below(400) as f64 / 100.0;
    }
    transform
}

fn random_material(rng: &mut Rng) -> Value {
    json!({
        "color": format!("#{:06X}", (rng.next_u64() & 0xFF_FFFF) as u32),
        "metalness": rng.below(101) as i64,
        "roughness": rng.below(101) as i64,
    })
}

fn random_lighting(rng: &mut Rng) -> Value {
    json!({
        "lightType": if rng.bool() { "spot" } else { "point" },
        "color": "#FFFFFF",
        "intensity": 10 + rng.below(40) as i64,
        "castShadow": rng.bool(),
    })
}

fn random_primitive(rng: &mut Rng) -> Value {
    const TYPES: [&str; 7] = [
        "box", "sphere", "cylinder", "cone", "torus", "plane", "capsule",
    ];
    let kind = TYPES
        .get(rng.below(TYPES.len()))
        .copied()
        .unwrap_or("box");
    json!({
        "type": kind,
        "params": {
            "width": rng.below(20) as i64,
            "height": rng.below(20) as i64,
            "depth": rng.below(20) as i64,
        }
    })
}

fn build_large_scene(seed: u64, node_count: usize) -> SemanticScene {
    let mut rng = Rng::new(seed ^ 0xA5A5_5A5A_1357_9BDF);
    let mut nodes: BTreeMap<String, SemanticNode> = BTreeMap::new();
    for index in 0..node_count {
        let path = format!("node_{index:04}");
        let parent = if index > 0 && rng.below(4) != 0 {
            let parent_index = rng.below(index);
            Some(format!("node_{parent_index:04}"))
        } else {
            None
        };
        let kind = match rng.below(5) {
            0 => "group",
            1 => "light",
            2 => "glb_part",
            _ => "primitive",
        };
        let glb_path = if kind == "glb_part" {
            let part = rng.below(37);
            Some(format!("Scene/Part_{part}"))
        } else {
            None
        };
        let csg = if rng.below(4) == 0 {
            let a = rng.below(node_count);
            let b = rng.below(node_count);
            Some(json!({
                "op": "union",
                "childOrder": [format!("node_{a:04}"), format!("node_{b:04}")],
            }))
        } else {
            None
        };
        let mesh_ops = if kind == "primitive" && rng.below(2) == 0 {
            let distance = 0.25 + rng.below(10) as f64 * 0.1;
            Some(json!([{ "op": "extrude", "distance": distance }]))
        } else {
            None
        };
        let node = SemanticNode {
            parent_id: parent,
            transform: random_transform(&mut rng),
            material: if kind == "group" {
                Value::Null
            } else {
                random_material(&mut rng)
            },
            lighting: if kind == "light" {
                random_lighting(&mut rng)
            } else {
                Value::Null
            },
            deleted: false,
            name: format!("Node {index}"),
            kind: kind.to_string(),
            primitive: if kind == "primitive" {
                Some(random_primitive(&mut rng))
            } else {
                None
            },
            glb_node_path: glb_path,
            visible: rng.bool(),
            csg,
            mesh_ops,
        };
        nodes.insert(path, node);
    }
    SemanticScene {
        active_asset_version_id: Some(Uuid::from_u128(seed as u128 + 1)),
        environment: Some(json!({
            "preset": "studio_softbox",
            "exposure": 1.25,
            "gridVisible": true,
            "snapSize": 0.5,
            "angleSnapDeg": 15,
        })),
        nodes,
    }
}

fn hydrate_doc(payload: &[u8], client_id: u64) -> Doc {
    let doc = Doc::with_client_id(client_id);
    let update = Update::decode_v1(payload).expect("valid Yrs update");
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update).expect("apply Yrs update");
    }
    doc
}

fn encode_full_state(doc: &Doc) -> Vec<u8> {
    let txn = doc.transact();
    txn.encode_state_as_update_v1(&StateVector::default())
}

fn rehydrate_from_snapshot_and_tail(
    snapshot: &[u8],
    tail_deltas: &[Vec<u8>],
    client_id: u64,
) -> Vec<u8> {
    let doc = hydrate_doc(snapshot, client_id);
    {
        let mut txn = doc.transact_mut();
        for delta in tail_deltas {
            let update = Update::decode_v1(delta).expect("valid tail delta");
            txn.apply_update(update).expect("apply tail delta");
        }
    }
    encode_full_state(&doc)
}

/// Applies one deterministic granular scene mutation inside a transaction.
fn mutate_doc(root: &MapRef, doc: &Doc, step: usize, node_paths: &[String], rng: &mut Rng) {
    let Some(path) = node_paths.get(rng.below(node_paths.len())) else {
        panic!("node paths must be non-empty");
    };
    let mut txn = doc.transact_mut();
    let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
        panic!("scene nodes map missing");
    };
    let Some(Out::YMap(entry)) = nodes.get(&txn, path.as_str()) else {
        panic!("scene node entry missing for {path}");
    };
    match step % 8 {
        0 => {
            entry.insert(&mut txn, "name", Any::String(format!("Edited {step}").into()));
        }
        1 => {
            let transform = [
                (step % 31) as f64 * 0.25,
                ((step * 3) % 17) as f64 * 0.5,
                -(((step * 7) % 23) as f64) * 0.1,
                0.0,
                0.0,
                0.0,
                1.0,
                1.0,
                1.0,
            ];
            entry.insert(&mut txn, "transform", any_transform(&transform));
        }
        2 => {
            let color = format!("#{:06X}", (step * 0x9E37) & 0xFF_FFFF);
            entry.insert(
                &mut txn,
                "material",
                any_map([
                    ("preset", Any::String("matte_clay".into())),
                    ("color", Any::String(color.into())),
                    ("metalness", Any::Number((step % 10) as f64 / 10.0)),
                    (
                        "roughness",
                        Any::Number(((step * 3) % 10) as f64 / 10.0 + 0.05),
                    ),
                ]),
            );
        }
        3 => {
            entry.insert(&mut txn, "visible", Any::Bool(step.is_multiple_of(2)));
        }
        4 => {
            let light_type = if step.is_multiple_of(2) { "spot" } else { "point" };
            entry.insert(
                &mut txn,
                "lighting",
                any_map([
                    ("lightType", Any::String(light_type.into())),
                    ("intensity", Any::Number(10.0 + (step % 40) as f64)),
                    ("castShadow", Any::Bool(step.is_multiple_of(3))),
                ]),
            );
        }
        5 => {
            let parent = if step.is_multiple_of(5) || path.as_str() == "node_0000" {
                Any::Null
            } else {
                Any::String("node_0000".into())
            };
            entry.insert(&mut txn, "parent_id", parent);
        }
        6 => {
            entry.insert(
                &mut txn,
                "primitive",
                any_map([
                    ("type", Any::String("box".into())),
                    (
                        "params",
                        any_map([
                            ("width", Any::Number(1.0 + (step % 9) as f64 * 0.125)),
                            ("height", Any::Number(0.5 + (step % 5) as f64 * 0.25)),
                        ]),
                    ),
                ]),
            );
        }
        _ => {
            entry.insert(
                &mut txn,
                "mesh_ops",
                Any::Array(
                    vec![any_map([
                        ("op", Any::String("extrude".into())),
                        ("distance", Any::Number(0.1 + (step % 10) as f64 * 0.05)),
                    ])]
                    .into(),
                ),
            );
        }
    }
}

fn build_merge_inputs() -> (SemanticScene, SemanticScene, SemanticScene, SemanticScene) {
    let base = build_large_scene(0x51, NODE_COUNT);
    let mut source = base.clone();
    let mut target = base.clone();
    let mut expected = base.clone();
    let template = base
        .nodes
        .get("node_0000")
        .expect("node_0000 must exist in base scene")
        .clone();
    let base_paths: Vec<String> = base.nodes.keys().cloned().collect();

    for (index, path) in base_paths.iter().enumerate() {
        if index % 2 == 0 {
            if let Some(node) = source.nodes.get_mut(path) {
                node.transform[0] += 1.0 + (index % 7) as f64;
                node.name = format!("Source Edit {index}");
                if let Some(material) = node.material.as_object_mut() {
                    material.insert(
                        "roughness".to_string(),
                        json!(0.35 + (index % 5) as f64 * 0.01),
                    );
                }
                expected.nodes.insert(path.clone(), node.clone());
            }
        } else if let Some(node) = target.nodes.get_mut(path) {
            node.visible = !node.visible;
            node.lighting = json!({
                "lightType": "spot",
                "intensity": 25 + (index % 5) as i64,
                "castShadow": true,
            });
            node.name = format!("Target Edit {index}");
            expected.nodes.insert(path.clone(), node.clone());
        }
    }

    for added in 0..ADDED_NODES_PER_BRANCH {
        let mut source_node = template.clone();
        source_node.parent_id = None;
        source_node.deleted = false;
        source_node.name = format!("Added Source {added}");
        source_node.transform[0] = 100.0 + added as f64 * 0.5;
        let source_path = format!("added_src_{added}");
        source.nodes.insert(source_path.clone(), source_node.clone());
        expected.nodes.insert(source_path, source_node);

        let mut target_node = template.clone();
        target_node.parent_id = None;
        target_node.deleted = false;
        target_node.name = format!("Added Target {added}");
        target_node.transform[0] = 200.0 + added as f64 * 0.5;
        let target_path = format!("added_tgt_{added}");
        target.nodes.insert(target_path.clone(), target_node.clone());
        expected.nodes.insert(target_path, target_node);
    }

    (base, source, target, expected)
}

#[test]
fn yrs_large_doc_mutation_compaction_rehydration_and_merge_bench() {
    let total_start = Instant::now();

    // -------------------------------------------------------------------------
    // 1. Sequential Yrs mutations + periodic full-state compaction
    // -------------------------------------------------------------------------
    let scene = build_large_scene(0x91, NODE_COUNT);
    let (base_sv, payload, payload_sha) =
        encode_scene_snapshot_yrs(&scene).expect("encode base scene snapshot");
    assert!(!base_sv.is_empty(), "base state vector must be non-empty");
    assert_eq!(
        payload_sha,
        sha256_hex(&payload),
        "base payload sha256 must hash canonical payload bytes"
    );

    let doc = hydrate_doc(&payload, DOC_CLIENT_ID);
    let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
    let initial_snapshot = encode_full_state(&doc);
    let initial_snapshot_bytes = initial_snapshot.len();
    let node_paths: Vec<String> = scene.nodes.keys().cloned().collect();
    let mut rng = Rng::new(0xB3C4_D5E6_F708_192A);

    let mut mutation_ms: Vec<f64> = Vec::with_capacity(TOTAL_MUTATIONS);
    let mut compaction_ms: Vec<f64> = Vec::with_capacity(TOTAL_MUTATIONS / COMPACT_EVERY);
    let mut deltas: Vec<Vec<u8>> = Vec::with_capacity(TOTAL_MUTATIONS);
    let mut raw_delta_bytes = 0_usize;
    let mut mid_snapshot: Option<Vec<u8>> = None;
    let mut tail_start = 0_usize;
    let mut final_snapshot: Vec<u8> = Vec::new();

    for step in 0..TOTAL_MUTATIONS {
        let mutation_start = Instant::now();
        let state_vector_before = {
            let txn = doc.transact();
            txn.state_vector()
        };
        mutate_doc(&root, &doc, step, &node_paths, &mut rng);
        let delta = {
            let txn = doc.transact();
            txn.encode_state_as_update_v1(&state_vector_before)
        };
        mutation_ms.push(elapsed_ms(mutation_start));
        raw_delta_bytes += delta.len();
        deltas.push(delta);

        let completed = step + 1;
        if completed.is_multiple_of(COMPACT_EVERY) {
            let compaction_start = Instant::now();
            let snapshot = encode_full_state(&doc);
            compaction_ms.push(elapsed_ms(compaction_start));
            if completed == COMPACT_AT {
                tail_start = deltas.len();
                mid_snapshot = Some(snapshot.clone());
            }
            final_snapshot = snapshot;
        }
    }

    let mid_snapshot = mid_snapshot.expect("mid-run compaction snapshot must be captured");
    let tail_deltas = &deltas[tail_start..];
    assert_eq!(
        tail_deltas.len(),
        TOTAL_MUTATIONS - COMPACT_AT,
        "tail delta log must cover mutations after the mid-run compaction"
    );

    // -------------------------------------------------------------------------
    // 2. Restart rehydration from compacted snapshot + tail deltas
    // -------------------------------------------------------------------------
    let rehydrate_start = Instant::now();
    let rehydrated_snapshot =
        rehydrate_from_snapshot_and_tail(&mid_snapshot, tail_deltas, RESTART_CLIENT_ID);
    let rehydrate_ms = elapsed_ms(rehydrate_start);

    let live_scene = decode_scene_snapshot_yrs(&final_snapshot).expect("decode live final state");
    let rehydrated_scene =
        decode_scene_snapshot_yrs(&rehydrated_snapshot).expect("decode rehydrated state");
    assert_eq!(
        rehydrated_scene, live_scene,
        "restart rehydration must reconstruct the live semantic scene"
    );
    assert_eq!(
        live_scene.nodes.len(),
        NODE_COUNT,
        "mutations must preserve the full node set"
    );

    // Determinism: repeating the same restart must reconstruct the exact same
    // semantic scene and yield byte-identical canonical snapshot bytes (raw
    // yrs Any::Map uses randomized HashMap iteration order per Doc).
    let rehydrated_repeat =
        rehydrate_from_snapshot_and_tail(&mid_snapshot, tail_deltas, RESTART_CLIENT_ID);
    let rehydrated_repeat_scene =
        decode_scene_snapshot_yrs(&rehydrated_repeat).expect("decode repeat rehydrated state");
    assert_eq!(
        rehydrated_repeat_scene, rehydrated_scene,
        "rehydration from identical snapshot + tail deltas must be semantically identical"
    );
    let canonical_a =
        encode_scene_snapshot_yrs(&rehydrated_scene).expect("canonical encode rehydrated a");
    let canonical_b =
        encode_scene_snapshot_yrs(&rehydrated_repeat_scene).expect("canonical encode rehydrated b");
    assert_eq!(
        canonical_a, canonical_b,
        "canonical snapshot bytes after rehydration must be byte-identical"
    );

    let uncompacted_payload_bytes = initial_snapshot_bytes + raw_delta_bytes;
    let compacted_payload_bytes = final_snapshot.len();
    let compaction_ratio = if uncompacted_payload_bytes == 0 {
        0.0
    } else {
        compacted_payload_bytes as f64 / uncompacted_payload_bytes as f64
    };

    // -------------------------------------------------------------------------
    // 3. 3-way semantic merge + snapshot codec on 100+ node graphs
    // -------------------------------------------------------------------------
    let (base_scene, source_scene, target_scene, expected_scene) = build_merge_inputs();
    let expected_node_count = NODE_COUNT + ADDED_NODES_PER_BRANCH * 2;

    let mut merge_ms: Vec<f64> = Vec::with_capacity(MERGE_ITERATIONS);
    let mut merged_scene: Option<SemanticScene> = None;
    let mut first_merge_json: Option<String> = None;
    for _ in 0..MERGE_ITERATIONS {
        let merge_start = Instant::now();
        let eval = compute_three_way_diff(&base_scene, &source_scene, &target_scene, &[])
            .expect("3-way semantic merge");
        merge_ms.push(elapsed_ms(merge_start));
        let merged_json =
            serde_json::to_string(&eval.merged_scene).expect("serialize merged scene");
        let is_first = first_merge_json.is_none();
        if let Some(previous) = first_merge_json.as_ref() {
            assert_eq!(
                &merged_json, previous,
                "repeated 3-way merges must be byte-deterministic"
            );
        } else {
            assert!(
                eval.conflicts.is_empty(),
                "disjoint source/target edits must merge without conflicts"
            );
            assert_eq!(
                eval.merged_scene.nodes.len(),
                expected_node_count,
                "merged scene must contain all base and added nodes"
            );
            assert_eq!(
                eval.merged_scene, expected_scene,
                "merged scene must equal the semantic oracle"
            );
            merged_scene = Some(eval.merged_scene);
        }
        if is_first {
            first_merge_json = Some(merged_json);
        }
    }
    let merged_scene = merged_scene.expect("3-way merge must evaluate");

    let mut encode_ms: Vec<f64> = Vec::with_capacity(CODEC_ITERATIONS);
    let mut decode_ms: Vec<f64> = Vec::with_capacity(CODEC_ITERATIONS);
    let mut first_encoded: Option<(Vec<u8>, Vec<u8>, String)> = None;
    for _ in 0..CODEC_ITERATIONS {
        let encode_start = Instant::now();
        let encoded = encode_scene_snapshot_yrs(&merged_scene).expect("encode merged snapshot");
        encode_ms.push(elapsed_ms(encode_start));

        let decode_start = Instant::now();
        let decoded = decode_scene_snapshot_yrs(&encoded.1).expect("decode merged snapshot");
        decode_ms.push(elapsed_ms(decode_start));
        assert_eq!(
            decoded, merged_scene,
            "merged scene snapshot round-trip must preserve every field"
        );

        let is_first = first_encoded.is_none();
        if let Some((sv, payload, sha256)) = first_encoded.as_ref() {
            assert_eq!(&encoded.0, sv, "merged state vector must be byte-identical");
            assert_eq!(&encoded.1, payload, "merged payload must be byte-identical");
            assert_eq!(&encoded.2, sha256, "merged payload sha256 must be identical");
        } else {
            assert_eq!(
                encoded.2,
                sha256_hex(&encoded.1),
                "merged payload sha256 must hash payload bytes"
            );
        }
        if is_first {
            first_encoded = Some(encoded);
        }
    }
    let (encoded_sv, encoded_payload, encoded_sha) =
        first_encoded.expect("encoded snapshot must exist");
    assert!(!encoded_sv.is_empty(), "encoded state vector must be non-empty");
    assert!(!encoded_payload.is_empty(), "encoded payload must be non-empty");
    assert_eq!(encoded_sha.len(), 64, "sha256 hex digest must be 64 chars");

    let mut apply_ms: Vec<f64> = Vec::with_capacity(APPLY_ITERATIONS);
    let mut first_applied: Option<(Vec<u8>, Vec<u8>, String)> = None;
    for _ in 0..APPLY_ITERATIONS {
        let branch_doc = hydrate_doc(&payload, BASE_CLIENT_ID);
        let apply_start = Instant::now();
        let applied = apply_semantic_scene_to_doc(&branch_doc, &merged_scene)
            .expect("apply merged scene to hydrated branch doc");
        apply_ms.push(elapsed_ms(apply_start));
        let is_first = first_applied.is_none();
        if let Some((sv, applied_payload, sha256)) = first_applied.as_ref() {
            assert_eq!(&applied.0, sv, "applied state vector must be byte-identical");
            assert_eq!(&applied.1, applied_payload, "applied payload must be byte-identical");
            assert_eq!(&applied.2, sha256, "applied sha256 must be byte-identical");
        }
        if is_first {
            first_applied = Some(applied);
        }
    }
    let (applied_sv, applied_payload, applied_sha) =
        first_applied.expect("applied snapshot must exist");
    assert!(!applied_sv.is_empty(), "applied state vector must be non-empty");
    assert_eq!(
        applied_sha,
        sha256_hex(&applied_payload),
        "applied payload sha256 must hash payload bytes"
    );
    let decoded_applied =
        decode_scene_snapshot_yrs(&applied_payload).expect("decode applied merged snapshot");
    assert_eq!(
        decoded_applied, merged_scene,
        "causal apply must materialize the merged semantic scene"
    );

    // -------------------------------------------------------------------------
    // 4. Latency percentile assertions + benchmark report
    // -------------------------------------------------------------------------
    let mutation_p50 = percentile_ms(&mutation_ms, 0.5);
    let mutation_p95 = percentile_ms(&mutation_ms, 0.95);
    let compaction_p50 = percentile_ms(&compaction_ms, 0.5);
    let compaction_p95 = percentile_ms(&compaction_ms, 0.95);
    let merge_p50 = percentile_ms(&merge_ms, 0.5);
    let merge_p95 = percentile_ms(&merge_ms, 0.95);
    let encode_p50 = percentile_ms(&encode_ms, 0.5);
    let encode_p95 = percentile_ms(&encode_ms, 0.95);
    let decode_p50 = percentile_ms(&decode_ms, 0.5);
    let decode_p95 = percentile_ms(&decode_ms, 0.95);
    let apply_p50 = percentile_ms(&apply_ms, 0.5);
    let apply_p95 = percentile_ms(&apply_ms, 0.95);

    let mutation_n = mutation_ms.len();
    let compaction_n = compaction_ms.len();
    let merge_n = merge_ms.len();
    let encode_n = encode_ms.len();
    let decode_n = decode_ms.len();
    let apply_n = apply_ms.len();
    let tail_delta_count = tail_deltas.len();
    let rehydrated_bytes = rehydrated_snapshot.len();

    println!(
        "[bench][rust][yrs] mutations n={mutation_n} nodes={NODE_COUNT} p50={mutation_p50:.3}ms p95={mutation_p95:.3}ms"
    );
    println!(
        "[bench][rust][yrs] compaction n={compaction_n} interval={COMPACT_EVERY} p50={compaction_p50:.3}ms p95={compaction_p95:.3}ms"
    );
    println!(
        "[bench][rust][yrs] bytes initialSnapshot={initial_snapshot_bytes} rawDeltaLog={raw_delta_bytes} uncompactedTotal={uncompacted_payload_bytes} compactedSnapshot={compacted_payload_bytes} ratio={compaction_ratio:.4}"
    );
    println!(
        "[bench][rust][yrs] rehydrate snapshot+{tail_delta_count} tailDeltas={rehydrate_ms:.3}ms rehydratedBytes={rehydrated_bytes}"
    );
    println!(
        "[bench][rust][merge] three_way_diff n={merge_n} nodes={expected_node_count} p50={merge_p50:.3}ms p95={merge_p95:.3}ms"
    );
    println!(
        "[bench][rust][merge] encode_snapshot n={encode_n} p50={encode_p50:.3}ms p95={encode_p95:.3}ms; decode_snapshot n={decode_n} p50={decode_p50:.3}ms p95={decode_p95:.3}ms"
    );
    println!(
        "[bench][rust][merge] apply_scene_to_doc n={apply_n} p50={apply_p50:.3}ms p95={apply_p95:.3}ms"
    );

    assert!(
        mutation_p95 < LATENCY_P95_BUDGET_MS,
        "Yrs mutation p95 {mutation_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        compaction_p95 < LATENCY_P95_BUDGET_MS,
        "Yrs compaction p95 {compaction_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        rehydrate_ms < LATENCY_P95_BUDGET_MS,
        "Yrs restart rehydration {rehydrate_ms:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        merge_p95 < LATENCY_P95_BUDGET_MS,
        "3-way merge p95 {merge_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        encode_p95 < LATENCY_P95_BUDGET_MS,
        "snapshot encode p95 {encode_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        decode_p95 < LATENCY_P95_BUDGET_MS,
        "snapshot decode p95 {decode_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );
    assert!(
        apply_p95 < LATENCY_P95_BUDGET_MS,
        "causal apply p95 {apply_p95:.3}ms exceeded {LATENCY_P95_BUDGET_MS}ms budget"
    );

    let total_ms = elapsed_ms(total_start);
    println!("[bench][rust] totalRuntime={total_ms:.1}ms");
    assert!(
        total_ms < TOTAL_RUNTIME_BUDGET_MS,
        "Rust benchmark runtime {total_ms:.1}ms exceeded {TOTAL_RUNTIME_BUDGET_MS}ms budget"
    );
}
