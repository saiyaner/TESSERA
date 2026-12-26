//! Deterministic seeded property/fuzz tests for the WASM mesh kernel.
//!
//! Covers randomized primitive parameters (including NaN/Inf/negative/oversized
//! values and unknown primitive names) plus randomized op chains across all
//! MeshOp variants and adversarial inputs. Every successful evaluation must
//! satisfy finite-buffer, budget, index-bounds, and closed-manifold invariants.

use std::collections::BTreeMap;
use wasm_mesh_kernel::{
    encode_mesh_buffers_packed, evaluate_primitive_with_ops, EditableMesh, EvaluatedMeshBuffers,
    MeshKernelError, MeshOp, PrimitiveInput, MAX_DIMENSION, MAX_FACES, MAX_OPS, MAX_VERTS,
};

const FUZZ_SEED: u64 = 0x5EED_7E55_E4A0_1234;
const KNOWN_PRIMITIVES: [&str; 7] = [
    "box", "sphere", "cylinder", "cone", "torus", "plane", "capsule",
];
const CLOSED_PRIMITIVES: [&str; 6] = ["box", "sphere", "cylinder", "cone", "torus", "capsule"];
const UNKNOWN_PRIMITIVES: [&str; 9] = [
    "",
    "BOX",
    "cube",
    "dodecahedron",
    "torus_knot",
    "mobius",
    "capsulee",
    "box ",
    "plane2",
];
const ALL_PARAM_KEYS: [&str; 16] = [
    "width",
    "height",
    "depth",
    "radius",
    "radiusTop",
    "radiusBottom",
    "tube",
    "length",
    "widthSegments",
    "heightSegments",
    "depthSegments",
    "radialSegments",
    "tubularSegments",
    "capSegments",
    "segments",
    "unknownParam",
];

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() % bound as u64) as usize
    }

    fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 0
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * self.unit()
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next_usize(items.len())]
    }
}

fn is_closed_primitive(kind: &str) -> bool {
    CLOSED_PRIMITIVES.contains(&kind)
}

fn make_spec(kind: &str, params: &[(&str, f64)]) -> PrimitiveInput {
    PrimitiveInput {
        kind: kind.to_string(),
        params: params
            .iter()
            .map(|&(key, value)| (key.to_string(), value))
            .collect(),
    }
}

fn random_segment_value(rng: &mut SplitMix64) -> f64 {
    const NORMAL: [f64; 18] = [
        0.0, -0.0, -1.0, -1000.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 16.0, 24.0, 0.4,
        2.5, -0.5,
    ];
    const EXTREME: [f64; 8] = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e12,
        4_294_967_296.0,
        1e300,
        -1e300,
        255.6,
    ];
    if rng.next_usize(20) != 0 {
        *rng.pick(&NORMAL)
    } else {
        *rng.pick(&EXTREME)
    }
}

fn random_dimension_value(rng: &mut SplitMix64) -> f64 {
    const COMMON: [f64; 12] = [
        0.01, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, -1.0, -10.0, 0.0, 0.001,
    ];
    const EXTREME: [f64; 12] = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        MAX_DIMENSION,
        -MAX_DIMENSION,
        MAX_DIMENSION + 1.0,
        -MAX_DIMENSION - 1.0,
        1e12,
        -1e12,
        1e300,
        -1e300,
        f64::MIN_POSITIVE,
    ];
    if rng.next_usize(10) < 7 {
        *rng.pick(&COMMON)
    } else {
        *rng.pick(&EXTREME)
    }
}

fn assert_finite_slice(name: &str, values: &[f32], label: &str) {
    for (index, value) in values.iter().enumerate() {
        assert!(
            value.is_finite(),
            "{label}: {name}[{index}] is non-finite ({value})"
        );
    }
}

fn assert_buffers_valid(buf: &EvaluatedMeshBuffers, label: &str) {
    let vertex_count = buf.vertex_count as usize;
    let face_count = buf.face_count as usize;
    let edge_count = buf.edge_count as usize;
    let triangle_count = buf.triangle_count as usize;

    assert!(
        vertex_count <= MAX_VERTS,
        "{label}: vertex_count {vertex_count} exceeds {MAX_VERTS}"
    );
    assert!(
        face_count <= MAX_FACES,
        "{label}: face_count {face_count} exceeds {MAX_FACES}"
    );
    assert_eq!(
        buf.positions.len() % 3,
        0,
        "{label}: positions length not divisible by 3"
    );
    let corner_count = buf.positions.len() / 3;
    assert_eq!(
        buf.normals.len(),
        buf.positions.len(),
        "{label}: normals length"
    );
    assert_eq!(buf.uvs.len(), corner_count * 2, "{label}: uvs length");
    assert_eq!(
        buf.control_vertices.len(),
        vertex_count * 3,
        "{label}: control_vertices length"
    );
    assert_eq!(
        buf.edge_segments.len(),
        edge_count * 6,
        "{label}: edge_segments length"
    );
    assert_eq!(
        buf.edge_vertex_pairs.len(),
        edge_count * 2,
        "{label}: edge_vertex_pairs length"
    );
    assert_eq!(
        buf.face_centers.len(),
        face_count * 3,
        "{label}: face_centers length"
    );
    assert_eq!(
        buf.face_normals.len(),
        face_count * 3,
        "{label}: face_normals length"
    );
    assert_eq!(
        buf.face_vert_offsets.len(),
        face_count + 1,
        "{label}: face_vert_offsets length"
    );
    assert_eq!(
        buf.indices.len(),
        triangle_count * 3,
        "{label}: indices length"
    );
    assert_eq!(
        buf.tri_face_ids.len(),
        triangle_count,
        "{label}: tri_face_ids length"
    );

    assert_finite_slice("positions", &buf.positions, label);
    assert_finite_slice("normals", &buf.normals, label);
    assert_finite_slice("uvs", &buf.uvs, label);
    assert_finite_slice("control_vertices", &buf.control_vertices, label);
    assert_finite_slice("edge_segments", &buf.edge_segments, label);
    assert_finite_slice("face_centers", &buf.face_centers, label);
    assert_finite_slice("face_normals", &buf.face_normals, label);

    for (index, &idx) in buf.indices.iter().enumerate() {
        assert!(
            (idx as usize) < corner_count,
            "{label}: indices[{index}] = {idx} out of bounds (corners {corner_count})"
        );
    }
    for (index, &idx) in buf.edge_vertex_pairs.iter().enumerate() {
        assert!(
            (idx as usize) < vertex_count,
            "{label}: edge_vertex_pairs[{index}] = {idx} out of bounds (verts {vertex_count})"
        );
    }
    for (index, &idx) in buf.face_vert_indices.iter().enumerate() {
        assert!(
            (idx as usize) < vertex_count,
            "{label}: face_vert_indices[{index}] = {idx} out of bounds (verts {vertex_count})"
        );
    }
    for (index, &face_id) in buf.tri_face_ids.iter().enumerate() {
        assert!(
            (face_id as usize) < face_count,
            "{label}: tri_face_ids[{index}] = {face_id} out of bounds (faces {face_count})"
        );
    }

    assert_eq!(
        buf.face_vert_offsets.first().copied(),
        Some(0),
        "{label}: first face_vert_offsets entry must be 0"
    );
    let mut previous = 0u32;
    for (index, &offset) in buf.face_vert_offsets.iter().enumerate() {
        assert!(
            offset >= previous,
            "{label}: face_vert_offsets[{index}] decreases ({previous} -> {offset})"
        );
        assert!(
            (offset as usize) <= buf.face_vert_indices.len(),
            "{label}: face_vert_offsets[{index}] = {offset} exceeds corner count"
        );
        previous = offset;
    }
    assert_eq!(
        previous as usize,
        buf.face_vert_indices.len(),
        "{label}: final face_vert_offsets entry must equal face_vert_indices length"
    );
}

fn assert_manifold(buf: &EvaluatedMeshBuffers, label: &str) {
    assert!(buf.vertex_count > 0, "{label}: expected vertices");
    assert!(buf.face_count > 0, "{label}: expected faces");
    assert_eq!(
        buf.face_vert_offsets.len(),
        buf.face_count as usize + 1,
        "{label}: face offset table length"
    );

    let mut incidence: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for fi in 0..buf.face_count as usize {
        let start = buf.face_vert_offsets[fi] as usize;
        let end = buf.face_vert_offsets[fi + 1] as usize;
        let k = end - start;
        assert!(k >= 3, "{label}: face {fi} has {k} vertices");
        for i in 0..k {
            let a = buf.face_vert_indices[start + i];
            let b = buf.face_vert_indices[start + (i + 1) % k];
            assert!(
                a < buf.vertex_count && b < buf.vertex_count,
                "{label}: face {fi} references out-of-range vertex ({a}, {b})"
            );
            assert_ne!(
                a, b,
                "{label}: face {fi} has repeated consecutive vertex {a}"
            );
            let key = if a < b { (a, b) } else { (b, a) };
            *incidence.entry(key).or_insert(0) += 1;
        }
    }

    assert!(!incidence.is_empty(), "{label}: expected edges");
    let mut bad = Vec::new();
    for (&edge, &count) in &incidence {
        if count != 2 {
            bad.push((edge, count));
        }
    }
    assert!(
        bad.is_empty(),
        "{label}: {} non-manifold edges out of {} (first: {:?})",
        bad.len(),
        incidence.len(),
        bad.first()
    );
}

fn small_primitive_spec(kind: &str, rng: &mut SplitMix64) -> PrimitiveInput {
    let mut params = BTreeMap::new();
    match kind {
        "box" => {
            params.insert("width".to_string(), rng.range(0.5, 2.0));
            params.insert("height".to_string(), rng.range(0.5, 2.0));
            params.insert("depth".to_string(), rng.range(0.5, 2.0));
            params.insert("widthSegments".to_string(), (1 + rng.next_usize(3)) as f64);
            params.insert("heightSegments".to_string(), (1 + rng.next_usize(3)) as f64);
            params.insert("depthSegments".to_string(), (1 + rng.next_usize(3)) as f64);
        }
        "sphere" => {
            params.insert("radius".to_string(), rng.range(0.2, 1.0));
            params.insert("widthSegments".to_string(), (6 + rng.next_usize(7)) as f64);
            params.insert("heightSegments".to_string(), (4 + rng.next_usize(5)) as f64);
        }
        "cylinder" => {
            let apex = rng.next_usize(4) == 0;
            params.insert(
                "radiusTop".to_string(),
                if apex { 0.001 } else { rng.range(0.2, 1.0) },
            );
            params.insert("radiusBottom".to_string(), rng.range(0.2, 1.0));
            params.insert("height".to_string(), rng.range(0.5, 2.0));
            params.insert("radialSegments".to_string(), (6 + rng.next_usize(7)) as f64);
        }
        "cone" => {
            params.insert("radius".to_string(), rng.range(0.2, 1.0));
            params.insert("height".to_string(), rng.range(0.5, 2.0));
            params.insert("radialSegments".to_string(), (6 + rng.next_usize(7)) as f64);
        }
        "torus" => {
            params.insert("radius".to_string(), rng.range(0.4, 1.0));
            params.insert("tube".to_string(), rng.range(0.05, 0.3));
            params.insert("radialSegments".to_string(), (6 + rng.next_usize(5)) as f64);
            params.insert(
                "tubularSegments".to_string(),
                (8 + rng.next_usize(7)) as f64,
            );
        }
        "plane" => {
            params.insert("width".to_string(), rng.range(0.5, 2.0));
            params.insert("height".to_string(), rng.range(0.5, 2.0));
            params.insert("widthSegments".to_string(), (1 + rng.next_usize(3)) as f64);
            params.insert("heightSegments".to_string(), (1 + rng.next_usize(3)) as f64);
        }
        "capsule" => {
            params.insert("radius".to_string(), rng.range(0.1, 0.5));
            params.insert("length".to_string(), rng.range(0.2, 1.0));
            params.insert("capSegments".to_string(), (2 + rng.next_usize(3)) as f64);
            params.insert("radialSegments".to_string(), (6 + rng.next_usize(5)) as f64);
        }
        _ => unreachable!("small_primitive_spec called with unknown kind"),
    }
    PrimitiveInput {
        kind: kind.to_string(),
        params,
    }
}

fn random_id_list(
    rng: &mut SplitMix64,
    valid_exclusive: usize,
    allow_out_of_range: bool,
) -> Vec<u32> {
    let count = 1 + rng.next_usize(3);
    let mut ids = Vec::with_capacity(count + 1);
    let bound = valid_exclusive.max(1) as u32;
    for _ in 0..count {
        let mut id = rng.next_usize(bound as usize) as u32;
        if allow_out_of_range && rng.next_usize(5) == 0 {
            id = match rng.next_usize(3) {
                0 => bound.saturating_add(7),
                1 => u32::MAX,
                _ => bound.saturating_add(1000),
            };
        }
        ids.push(id);
    }
    if rng.next_usize(4) == 0 {
        if let Some(first) = ids.first().copied() {
            ids.push(first);
        }
    }
    ids
}

fn random_scalar(rng: &mut SplitMix64, inject_invalid: bool, allow_extreme: bool) -> f64 {
    if inject_invalid {
        const INVALID: [f64; 5] = [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            MAX_DIMENSION * 2.0,
            -MAX_DIMENSION * 2.0,
        ];
        return *rng.pick(&INVALID);
    }
    match rng.next_usize(10) {
        0 => 0.0,
        1 => -0.0,
        2 => -rng.range(0.01, 2.0),
        3 => rng.range(0.01, 2.0),
        4 if allow_extreme => MAX_DIMENSION,
        5 if allow_extreme => -MAX_DIMENSION,
        _ => rng.range(0.01, 1.0),
    }
}

fn random_op(rng: &mut SplitMix64, scratch: &EditableMesh, inject_invalid: bool) -> MeshOp {
    let face_count = scratch.faces.len();
    let vertex_count = scratch.vertices.len();
    match rng.next_usize(100) {
        0..=24 => {
            let allow_bad_ids = rng.next_usize(5) == 0;
            let face_ids = random_id_list(rng, face_count, allow_bad_ids);
            let distance = random_scalar(rng, inject_invalid, true);
            MeshOp::ExtrudeFaces { face_ids, distance }
        }
        25..=44 => {
            let allow_bad_ids = rng.next_usize(5) == 0;
            let face_ids = random_id_list(rng, face_count, allow_bad_ids);
            let amount = random_scalar(rng, inject_invalid, true);
            let bad_depth = inject_invalid && rng.next_bool();
            let depth = random_scalar(rng, bad_depth, true);
            MeshOp::InsetFaces {
                face_ids,
                amount,
                depth,
            }
        }
        45..=64 => {
            let edge_count = scratch.extract_edges().len();
            let select_all =
                !inject_invalid && edge_count > 0 && face_count < 800 && rng.next_usize(100) < 15;
            let edge_ids = if select_all {
                (0..edge_count as u32).collect()
            } else {
                let allow_bad_ids = rng.next_usize(4) == 0;
                random_id_list(rng, edge_count, allow_bad_ids)
            };
            let offset = random_scalar(rng, inject_invalid, true);
            MeshOp::BevelEdges { edge_ids, offset }
        }
        65..=84 => {
            let levels = match rng.next_usize(20) {
                0 => 0,
                1..=14 => 1,
                15..=18 => 2,
                _ => 3,
            };
            let smooth = rng.next_bool();
            MeshOp::Subdivide { levels, smooth }
        }
        _ => {
            let allow_bad_ids = rng.next_usize(5) == 0;
            let vertex_ids = random_id_list(rng, vertex_count, allow_bad_ids);
            let delta0 = random_scalar(rng, inject_invalid, true);
            let bad_delta1 = inject_invalid && rng.next_bool();
            let delta1 = random_scalar(rng, bad_delta1, true);
            let bad_delta2 = inject_invalid && rng.next_bool();
            let delta2 = random_scalar(rng, bad_delta2, true);
            MeshOp::MoveVertices {
                vertex_ids,
                delta: [delta0, delta1, delta2],
            }
        }
    }
}

#[test]
fn primitive_param_fuzz_never_panics_and_holds_invariants() {
    let mut rng = SplitMix64::new(FUZZ_SEED);
    let mut evaluated = 0usize;
    let mut rejected = 0usize;

    for case in 0..250 {
        let kind = if rng.next_usize(10) < 8 {
            (*rng.pick(&KNOWN_PRIMITIVES)).to_string()
        } else {
            (*rng.pick(&UNKNOWN_PRIMITIVES)).to_string()
        };
        let mut params = BTreeMap::new();
        let param_count = rng.next_usize(6);
        for _ in 0..param_count {
            let key = (*rng.pick(&ALL_PARAM_KEYS)).to_string();
            let value = if key.ends_with("Segments") || key == "segments" {
                random_segment_value(&mut rng)
            } else {
                random_dimension_value(&mut rng)
            };
            params.insert(key, value);
        }
        let spec = PrimitiveInput {
            kind: kind.clone(),
            params,
        };
        let label = format!(
            "primitive case {case} kind {kind:?} params {:?}",
            spec.params
        );

        match EditableMesh::from_primitive(&spec) {
            Ok(mesh) => {
                evaluated += 1;
                assert!(mesh.vertices.len() <= MAX_VERTS, "{label}: raw vertices");
                assert!(mesh.faces.len() <= MAX_FACES, "{label}: raw faces");
                let buf = mesh.triangulate_to_buffers();
                assert_buffers_valid(&buf, &label);
                if is_closed_primitive(&kind) {
                    assert_manifold(&buf, &label);
                }
            }
            Err(err) => {
                rejected += 1;
                assert!(
                    matches!(
                        err,
                        MeshKernelError::UnknownPrimitiveType(_)
                            | MeshKernelError::BudgetExceeded { .. }
                    ),
                    "{label}: unexpected primitive error {err}"
                );
                if !KNOWN_PRIMITIVES.contains(&kind.as_str()) {
                    assert!(
                        matches!(err, MeshKernelError::UnknownPrimitiveType(_)),
                        "{label}: unknown primitive must return UnknownPrimitiveType"
                    );
                }
            }
        }

        let all_finite = spec.params.values().all(|value| value.is_finite());
        if all_finite {
            let primitive_json = serde_json::to_string(&spec).expect("finite spec serializes");
            let json_result = evaluate_primitive_with_ops(&primitive_json, "[]");
            match (EditableMesh::from_primitive(&spec), json_result) {
                (Ok(mesh), Ok(json_buf)) => {
                    let direct_buf = mesh.triangulate_to_buffers();
                    let json_label = format!("{label} json parity");
                    assert_buffers_valid(&direct_buf, &json_label);
                    assert_buffers_valid(&json_buf, &json_label);
                    assert_eq!(
                        direct_buf.vertex_count, json_buf.vertex_count,
                        "{json_label}: vertex_count mismatch"
                    );
                    assert_eq!(
                        direct_buf.face_count, json_buf.face_count,
                        "{json_label}: face_count mismatch"
                    );
                    if is_closed_primitive(&kind) {
                        assert_manifold(&json_buf, &json_label);
                    }
                }
                (Err(_), Err(_)) => {}
                (direct, json) => panic!(
                    "{label}: direct vs JSON result mismatch: direct_ok={}, json_ok={}",
                    direct.is_ok(),
                    json.is_ok()
                ),
            }
        }
    }

    assert!(
        evaluated >= 100,
        "expected meaningful evaluated primitive coverage, got {evaluated}"
    );
    assert!(
        rejected >= 20,
        "expected meaningful rejected primitive coverage, got {rejected}"
    );
}

#[test]
fn randomized_op_chains_hold_invariants_and_manifoldness() {
    let mut rng = SplitMix64::new(FUZZ_SEED ^ 0x0BAD_F00D_CAFE_BABE);
    let chain_count = 600usize;
    let mut successful_chains = 0usize;
    let mut manifold_chains = 0usize;
    let mut bevel_subdivide_chains = 0usize;

    for case in 0..chain_count {
        let kind = if rng.next_usize(100) < 85 {
            *rng.pick(&CLOSED_PRIMITIVES)
        } else {
            "plane"
        };
        let closed = is_closed_primitive(kind);
        let spec = small_primitive_spec(kind, &mut rng);
        let mut scratch = EditableMesh::from_primitive(&spec).expect("small primitive builds");
        let op_count = 1 + rng.next_usize(6);
        let mut ops: Vec<MeshOp> = Vec::with_capacity(op_count);

        for _ in 0..op_count {
            let inject_invalid = rng.next_usize(100) < 8;
            let op = random_op(&mut rng, &scratch, inject_invalid);
            let step = scratch.apply_ops(std::slice::from_ref(&op));
            ops.push(op);
            if step.is_err() {
                break;
            }
            if scratch.vertices.len() > 4_000 || scratch.faces.len() > 2_000 {
                break;
            }
        }

        let label = format!("chain case {case} kind {kind} ops {}", ops.len());
        let mut fresh = EditableMesh::from_primitive(&spec).expect("primitive rebuilds");
        let direct = fresh.apply_ops(&ops);
        assert!(
            fresh.vertices.len() <= MAX_VERTS,
            "{label}: post-apply vertices exceed {MAX_VERTS}"
        );
        assert!(
            fresh.faces.len() <= MAX_FACES,
            "{label}: post-apply faces exceed {MAX_FACES}"
        );

        // Exercise the JSON entrypoint on every fourth chain (covers all op
        // serialization shapes while keeping the fuzz loop fast).
        let json_result = if case % 4 == 0 {
            let primitive_json = serde_json::to_string(&spec).expect("primitive json");
            serde_json::to_string(&ops)
                .ok()
                .map(|json| evaluate_primitive_with_ops(&primitive_json, &json))
        } else {
            None
        };

        match direct {
            Ok(()) => {
                successful_chains += 1;
                let buf = fresh.triangulate_to_buffers();
                assert_buffers_valid(&buf, &label);
                if closed {
                    let detail = format!("{label} spec={spec:?} ops={ops:?}");
                    assert_manifold(&buf, &detail);
                    manifold_chains += 1;
                }
                if ops
                    .iter()
                    .any(|op| matches!(op, MeshOp::BevelEdges { .. } | MeshOp::Subdivide { .. }))
                {
                    bevel_subdivide_chains += 1;
                }
                if let Some(result) = json_result {
                    match result {
                        Ok(json_buf) => {
                            let json_label = format!("{label} json path");
                            assert_buffers_valid(&json_buf, &json_label);
                            assert_eq!(
                                buf.vertex_count, json_buf.vertex_count,
                                "{json_label}: vertex_count mismatch"
                            );
                            assert_eq!(
                                buf.edge_count, json_buf.edge_count,
                                "{json_label}: edge_count mismatch"
                            );
                            assert_eq!(
                                buf.face_count, json_buf.face_count,
                                "{json_label}: face_count mismatch"
                            );
                            assert_eq!(
                                buf.triangle_count, json_buf.triangle_count,
                                "{json_label}: triangle_count mismatch"
                            );
                            if closed {
                                assert_manifold(&json_buf, &json_label);
                            }
                        }
                        Err(err) => panic!("{label}: JSON rejected valid typed chain: {err}"),
                    }
                }
            }
            Err(err) => {
                assert!(
                    matches!(
                        err,
                        MeshKernelError::InvalidOp { .. }
                            | MeshKernelError::BudgetExceeded { .. }
                            | MeshKernelError::TooManyOps { .. }
                    ),
                    "{label}: unexpected error variant {err}"
                );
                if let Some(Ok(_)) = json_result {
                    panic!("{label}: JSON accepted chain rejected by apply_ops: {err}");
                }
            }
        }
    }

    assert!(
        successful_chains >= 300,
        "expected >= 300 successful random chains, got {successful_chains}"
    );
    assert!(
        manifold_chains >= 200,
        "expected >= 200 closed-manifold chain checks, got {manifold_chains}"
    );
    assert!(
        bevel_subdivide_chains >= 100,
        "expected >= 100 bevel/subdivide chain checks, got {bevel_subdivide_chains}"
    );
}

#[test]
fn max_op_limits_and_invalid_ops_are_rejected_without_panicking() {
    let box_spec = make_spec("box", &[("width", 1.0), ("height", 1.0), ("depth", 1.0)]);
    let box_json = r#"{"type":"box","params":{"width":1,"height":1,"depth":1}}"#;

    let valid_ops: Vec<MeshOp> = (0..MAX_OPS)
        .map(|i| MeshOp::MoveVertices {
            vertex_ids: vec![(i % 8) as u32],
            delta: [0.0, 0.0, 0.0],
        })
        .collect();
    let mut mesh = EditableMesh::from_primitive(&box_spec).expect("box");
    mesh.apply_ops(&valid_ops).expect("64 ops accepted");

    let mut too_many = valid_ops.clone();
    too_many.push(MeshOp::MoveVertices {
        vertex_ids: vec![0],
        delta: [0.0, 0.0, 0.0],
    });
    let err = mesh.apply_ops(&too_many).expect_err("65 ops rejected");
    assert!(matches!(
        err,
        MeshKernelError::TooManyOps { count: 65, max: 64 }
    ));
    let too_many_json = serde_json::to_string(&too_many).expect("ops json");
    assert!(matches!(
        evaluate_primitive_with_ops(box_json, &too_many_json),
        Err(MeshKernelError::TooManyOps { count: 65, max: 64 })
    ));

    let invalid_typed_ops = vec![
        MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: f64::NAN,
        },
        MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: f64::INFINITY,
        },
        MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: -1e300,
        },
        MeshOp::InsetFaces {
            face_ids: vec![0],
            amount: f64::INFINITY,
            depth: 0.0,
        },
        MeshOp::InsetFaces {
            face_ids: vec![0],
            amount: 0.25,
            depth: f64::NEG_INFINITY,
        },
        MeshOp::BevelEdges {
            edge_ids: vec![0],
            offset: MAX_DIMENSION + 1.0,
        },
        MeshOp::BevelEdges {
            edge_ids: vec![0],
            offset: f64::NAN,
        },
        MeshOp::MoveVertices {
            vertex_ids: vec![0],
            delta: [0.0, -1e300, 0.0],
        },
        MeshOp::MoveVertices {
            vertex_ids: vec![0],
            delta: [f64::NAN, 0.0, 0.0],
        },
    ];
    for op in invalid_typed_ops {
        let mut candidate = EditableMesh::from_primitive(&box_spec).expect("box");
        let err = candidate
            .apply_ops(std::slice::from_ref(&op))
            .expect_err("invalid scalar must be rejected");
        assert!(
            matches!(err, MeshKernelError::InvalidOp { .. }),
            "unexpected error for {op:?}: {err}"
        );
    }

    let oversized_ids = vec![0u32; MAX_VERTS * 4 + 1];
    let mut oversized_mesh = EditableMesh::from_primitive(&box_spec).expect("box");
    let err = oversized_mesh
        .apply_ops(&[MeshOp::MoveVertices {
            vertex_ids: oversized_ids,
            delta: [0.0, 0.0, 0.0],
        }])
        .expect_err("oversized id list must be rejected");
    assert!(matches!(err, MeshKernelError::InvalidOp { .. }));

    // Valid negative/degenerate-but-finite scalars are accepted and stay finite.
    let mut signed = EditableMesh::from_primitive(&box_spec).expect("box");
    signed
        .apply_ops(&[
            MeshOp::ExtrudeFaces {
                face_ids: vec![0, 99, u32::MAX],
                distance: -0.5,
            },
            MeshOp::InsetFaces {
                face_ids: vec![0],
                amount: -5.0,
                depth: -2.0,
            },
            MeshOp::BevelEdges {
                edge_ids: vec![0, 999],
                offset: -3.0,
            },
            MeshOp::Subdivide {
                levels: u32::MAX,
                smooth: true,
            },
            MeshOp::MoveVertices {
                vertex_ids: vec![0, 1000],
                delta: [-0.1, 0.2, -0.3],
            },
        ])
        .expect("finite adversarial values accepted");
    let signed_buf = signed.triangulate_to_buffers();
    assert_buffers_valid(&signed_buf, "signed adversarial chain");
    assert_manifold(&signed_buf, "signed adversarial chain");

    let malformed_ops = [
        (r#"[{"op":"loop_cut","edge_ids":[0,1],"cuts":1}]"#, false),
        (
            r#"[{"op":"bevel_edges","edge_ids":[0],"offset":0.1},{"op":"loop_cut"}]"#,
            false,
        ),
        (
            r#"[{"op":"extrude_faces","face_ids":[0],"distance":1e300}]"#,
            false,
        ),
        (
            r#"[{"op":"extrude_faces","face_ids":[0],"distance":1e999}]"#,
            false,
        ),
        (
            r#"[{"op":"bevel_edges","edge_ids":[-1],"offset":0.1}]"#,
            false,
        ),
        (r#"[{"op":"subdivide","levels":-1}]"#, false),
        (r#"[{"op":"subdivide","levels":1.5}]"#, false),
        (r#"[{"op":"subdivide","levels":4294967296}]"#, false),
        (
            r#"[{"op":"move_vertices","vertex_ids":[0],"delta":[0,1]}]"#,
            false,
        ),
        (
            r#"[{"op":"move_vertices","vertex_ids":["x"],"delta":[0,0,0]}]"#,
            false,
        ),
        (
            r#"[{"op":"inset_faces","face_ids":[0],"amount":0.25}]"#,
            true,
        ),
        (r#"[{"op":"subdivide"}]"#, true),
        ("", true),
        ("[]", true),
        ("{}", false),
        ("not json", false),
    ];
    for (ops_json, expect_ok) in malformed_ops {
        match evaluate_primitive_with_ops(box_json, ops_json) {
            Ok(buf) => {
                assert!(expect_ok, "expected error for ops JSON: {ops_json}");
                assert_buffers_valid(&buf, &format!("raw ops {ops_json}"));
                assert_manifold(&buf, &format!("raw ops {ops_json}"));
            }
            Err(_) => {
                assert!(!expect_ok, "expected success for ops JSON: {ops_json}");
            }
        }
    }

    let bad_primitives = [
        ("{", false),
        ("[]", false),
        (r#"{"type":123}"#, false),
        (r#"{"type":"box","params":{"width":"wide"}}"#, false),
        (r#"{"type":"box","params":{"width":1e999}}"#, false),
        (r#"{"type":"loop_cut_kernel","params":{}}"#, false),
        (r#"{"type":"box"}"#, true),
    ];
    for (primitive_json, expect_ok) in bad_primitives {
        match evaluate_primitive_with_ops(primitive_json, "[]") {
            Ok(buf) => {
                assert!(
                    expect_ok,
                    "expected primitive error for JSON: {primitive_json}"
                );
                assert_buffers_valid(&buf, &format!("raw primitive {primitive_json}"));
            }
            Err(_) => {
                assert!(
                    !expect_ok,
                    "expected primitive success for JSON: {primitive_json}"
                );
            }
        }
    }
}

#[test]
fn regression_folded_bevel_and_vertex_touching_extrude_stay_manifold() {
    let cylinder = make_spec(
        "cylinder",
        &[
            ("height", 1.776_106_632_438_714_7),
            ("radialSegments", 6.0),
            ("radiusBottom", 0.801_940_048_288_562_8),
            ("radiusTop", 0.001),
        ],
    );
    let mut cylinder_mesh = EditableMesh::from_primitive(&cylinder).expect("cylinder");
    cylinder_mesh
        .apply_ops(&[
            MeshOp::BevelEdges {
                edge_ids: (0..12).collect(),
                offset: -0.0,
            },
            MeshOp::ExtrudeFaces {
                face_ids: vec![10, u32::MAX, 13],
                distance: 0.0,
            },
            MeshOp::Subdivide {
                levels: 1,
                smooth: true,
            },
        ])
        .expect("bevel+extrude chain");
    let cylinder_buf = cylinder_mesh.triangulate_to_buffers();
    assert_buffers_valid(&cylinder_buf, "regression bevel+extrude");
    assert_manifold(&cylinder_buf, "regression bevel+extrude");

    let cone = make_spec(
        "cone",
        &[
            ("height", 1.645_777_593_175_759_4),
            ("radialSegments", 12.0),
            ("radius", 0.507_319_596_772_437_3),
        ],
    );
    let mut cone_mesh = EditableMesh::from_primitive(&cone).expect("cone");
    cone_mesh
        .apply_ops(&[
            MeshOp::ExtrudeFaces {
                face_ids: vec![12, 12],
                distance: -0.061_049_334_091_246_47,
            },
            MeshOp::MoveVertices {
                vertex_ids: vec![5, 5, 12],
                delta: [
                    0.690_760_326_811_854,
                    0.813_197_956_245_303_1,
                    -0.324_585_847_523_144_95,
                ],
            },
            MeshOp::BevelEdges {
                edge_ids: (0..48).collect(),
                offset: -1.194_558_923_534_564,
            },
        ])
        .expect("folded bevel chain");
    let cone_buf = cone_mesh.triangulate_to_buffers();
    assert_buffers_valid(&cone_buf, "regression folded bevel");
    assert_manifold(&cone_buf, "regression folded bevel");
}

#[test]
fn seeded_fuzz_is_deterministic_across_repeated_evaluations() {
    let mut rng = SplitMix64::new(FUZZ_SEED ^ 0xD37E_2A17_ED5E_ED01);
    for case in 0..40 {
        let kind = *rng.pick(&KNOWN_PRIMITIVES);
        let spec = small_primitive_spec(kind, &mut rng);
        let mut scratch = EditableMesh::from_primitive(&spec).expect("small primitive");
        let op_count = 1 + rng.next_usize(4);
        let mut ops = Vec::with_capacity(op_count);
        for _ in 0..op_count {
            let op = random_op(&mut rng, &scratch, false);
            let step = scratch.apply_ops(std::slice::from_ref(&op));
            ops.push(op);
            if step.is_err() {
                break;
            }
        }
        let primitive_json = serde_json::to_string(&spec).expect("primitive json");
        let ops_json = serde_json::to_string(&ops).expect("ops json");
        let first = evaluate_primitive_with_ops(&primitive_json, &ops_json);
        let second = evaluate_primitive_with_ops(&primitive_json, &ops_json);
        match (first, second) {
            (Ok(a), Ok(b)) => {
                let label = format!("determinism case {case} kind {kind}");
                assert_buffers_valid(&a, &label);
                assert_eq!(
                    encode_mesh_buffers_packed(&a),
                    encode_mesh_buffers_packed(&b),
                    "{label}: repeated evaluation must be bit-identical"
                );
            }
            (Err(_), Err(_)) => {}
            (a, b) => panic!(
                "determinism case {case}: mismatched results ok={} vs {}",
                a.is_ok(),
                b.is_ok()
            ),
        }
    }
}
