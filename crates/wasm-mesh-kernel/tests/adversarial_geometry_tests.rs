//! Wave 11 M11-C adversarial geometry & Rust<->TS parity torture suite.
//!
//! Mirrors `apps/web/src/sync/meshKernelAdversarial.test.ts`. Every golden
//! topological invariant asserted here is asserted with the same exact numbers
//! in the TypeScript suite.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use wasm_mesh_kernel::{
    encode_mesh_buffers_packed, evaluate_primitive_with_ops, EditableMesh, EvaluatedMeshBuffers,
    MeshKernelError, MeshOp, MAX_FACES, MAX_OPS, MAX_VERTS, PACKED_MESH_MAGIC,
};

#[derive(Clone, Copy, Debug)]
struct Golden {
    label: &'static str,
    v: u32,
    e: u32,
    f: u32,
    t: u32,
    min: [f64; 3],
    max: [f64; 3],
    closed: bool,
    tol: f64,
}

macro_rules! golden {
    ($label:expr, $v:expr, $e:expr, $f:expr, $t:expr, $min:expr, $max:expr, $closed:expr, $tol:expr) => {
        Golden {
            label: $label,
            v: $v,
            e: $e,
            f: $f,
            t: $t,
            min: $min,
            max: $max,
            closed: $closed,
            tol: $tol,
        }
    };
}

// ---------------------------------------------------------------------------
// Primitive / op builders (JSON matches the TS op objects byte-for-value)
// ---------------------------------------------------------------------------

fn box_json(width: f64, height: f64, depth: f64) -> Value {
    json!({
        "type": "box",
        "params": {"width": width, "height": height, "depth": depth}
    })
}

fn unit_box() -> Value {
    box_json(1.0, 1.0, 1.0)
}

fn huge_box() -> Value {
    box_json(1e6, 1e6, 1e6)
}

fn box2() -> Value {
    json!({
        "type": "box",
        "params": {"widthSegments": 2, "heightSegments": 2, "depthSegments": 2}
    })
}

fn plane_json(width: f64, height: f64, width_segments: u32, height_segments: u32) -> Value {
    json!({
        "type": "plane",
        "params": {
            "width": width,
            "height": height,
            "widthSegments": width_segments,
            "heightSegments": height_segments
        }
    })
}

fn sphere_json(radius: f64, width_segments: u32, height_segments: u32) -> Value {
    json!({
        "type": "sphere",
        "params": {
            "radius": radius,
            "widthSegments": width_segments,
            "heightSegments": height_segments
        }
    })
}

fn torus_6x8_json() -> Value {
    json!({
        "type": "torus",
        "params": {
            "radius": 0.55,
            "tube": 0.18,
            "radialSegments": 6,
            "tubularSegments": 8
        }
    })
}

fn ids(count: usize) -> Value {
    Value::Array((0..count).map(|i| Value::from(i as u32)).collect())
}

fn collapse_ops(extra: &[Value]) -> Value {
    let mut ops = vec![
        json!({"op": "move_vertices", "vertex_ids": [4], "delta": [0.5, 0.0, -0.5]}),
        json!({"op": "move_vertices", "vertex_ids": [5], "delta": [-0.5, 0.0, -0.5]}),
        json!({"op": "move_vertices", "vertex_ids": [6], "delta": [-0.5, 0.0, 0.5]}),
        json!({"op": "move_vertices", "vertex_ids": [7], "delta": [0.5, 0.0, 0.5]}),
    ];
    ops.extend_from_slice(extra);
    Value::Array(ops)
}

fn chain64_ops() -> Vec<Value> {
    let mut ops = vec![
        json!({"op": "extrude_faces", "face_ids": [0], "distance": 0.25}),
        json!({"op": "inset_faces", "face_ids": [0], "amount": 0.25, "depth": 0.05}),
        json!({"op": "bevel_edges", "edge_ids": [0, 1], "offset": 0.1}),
        json!({"op": "subdivide", "levels": 1, "smooth": true}),
    ];
    for i in 4..MAX_OPS {
        let id_a = (i % 8) as u32;
        let id_b = ((i * 7) % 16) as u32;
        let dx = ((i % 3) as f64 - 1.0) * 0.01;
        let dz = ((i % 5) as f64 - 2.0) * 0.002;
        ops.push(json!({
            "op": "move_vertices",
            "vertex_ids": [id_a, id_b],
            "delta": [dx, 0.005, dz]
        }));
    }
    ops
}

fn torus_checker_ids() -> Value {
    let mut result: Vec<u32> = Vec::new();
    for i in 0..8u32 {
        for j in 0..6u32 {
            if (i + j).is_multiple_of(2) {
                result.push(i * 6 + j);
            }
        }
    }
    Value::Array(result.into_iter().map(Value::from).collect())
}

// ---------------------------------------------------------------------------
// Buffer / manifold / golden invariant assertions
// ---------------------------------------------------------------------------

fn bounds(buf: &EvaluatedMeshBuffers) -> ([f64; 3], [f64; 3]) {
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for chunk in buf.control_vertices.as_chunks::<3>().0 {
        for (axis, &value) in chunk.iter().enumerate() {
            let value = value as f64;
            if value < min[axis] {
                min[axis] = value;
            }
            if value > max[axis] {
                max[axis] = value;
            }
        }
    }
    (min, max)
}

fn assert_close(actual: f64, expected: f64, tolerance: f64, label: &str, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: {what} expected {expected} got {actual} (tolerance {tolerance})"
    );
}

fn assert_buffer_invariants(buf: &EvaluatedMeshBuffers, label: &str) {
    let vertex_count = buf.vertex_count as usize;
    let edge_count = buf.edge_count as usize;
    let face_count = buf.face_count as usize;
    let triangle_count = buf.triangle_count as usize;

    assert!(
        vertex_count <= MAX_VERTS,
        "{label}: vertex budget exceeded ({vertex_count})"
    );
    assert!(
        face_count <= MAX_FACES,
        "{label}: face budget exceeded ({face_count})"
    );
    assert!(
        buf.positions.len().is_multiple_of(3),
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
        buf.face_vert_indices.len(),
        buf.face_vert_offsets.last().copied().unwrap_or(0) as usize,
        "{label}: face_vert_indices length"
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

    let finite_slices: [(&str, &[f32]); 7] = [
        ("positions", buf.positions.as_slice()),
        ("normals", buf.normals.as_slice()),
        ("uvs", buf.uvs.as_slice()),
        ("control_vertices", buf.control_vertices.as_slice()),
        ("edge_segments", buf.edge_segments.as_slice()),
        ("face_centers", buf.face_centers.as_slice()),
        ("face_normals", buf.face_normals.as_slice()),
    ];
    for (name, values) in finite_slices {
        for (index, &value) in values.iter().enumerate() {
            assert!(
                value.is_finite(),
                "{label}: non-finite {name}[{index}] = {value}"
            );
        }
    }
    for (index, &idx) in buf.indices.iter().enumerate() {
        assert!(
            (idx as usize) < corner_count,
            "{label}: indices[{index}] = {idx} out of bounds ({corner_count})"
        );
    }
    for (index, &idx) in buf.edge_vertex_pairs.iter().enumerate() {
        assert!(
            (idx as usize) < vertex_count,
            "{label}: edge_vertex_pairs[{index}] out of bounds"
        );
    }
    for (index, &idx) in buf.face_vert_indices.iter().enumerate() {
        assert!(
            (idx as usize) < vertex_count,
            "{label}: face_vert_indices[{index}] out of bounds"
        );
    }
    for (index, &face_id) in buf.tri_face_ids.iter().enumerate() {
        assert!(
            (face_id as usize) < face_count,
            "{label}: tri_face_ids[{index}] out of bounds"
        );
    }
    let mut previous = 0u32;
    for (index, &offset) in buf.face_vert_offsets.iter().enumerate() {
        assert!(
            offset >= previous,
            "{label}: face_vert_offsets[{index}] decreases"
        );
        assert!(
            offset as usize <= buf.face_vert_indices.len(),
            "{label}: face_vert_offsets[{index}] exceeds corner count"
        );
        previous = offset;
    }
    assert_eq!(
        previous as usize,
        buf.face_vert_indices.len(),
        "{label}: final face_vert_offsets"
    );
}

fn edge_incidence(buf: &EvaluatedMeshBuffers) -> BTreeMap<u64, usize> {
    let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
    for fi in 0..buf.face_count as usize {
        let start = buf.face_vert_offsets[fi] as usize;
        let end = buf.face_vert_offsets[fi + 1] as usize;
        if end <= start {
            continue;
        }
        let k = end - start;
        for i in 0..k {
            let a = buf.face_vert_indices[start + i];
            let b = buf.face_vert_indices[start + (i + 1) % k];
            let key = if a <= b {
                ((a as u64) << 32) | (b as u64)
            } else {
                ((b as u64) << 32) | (a as u64)
            };
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

fn assert_golden(buf: &EvaluatedMeshBuffers, golden: &Golden) {
    let label = golden.label;
    assert_buffer_invariants(buf, label);
    assert_eq!(buf.vertex_count, golden.v, "{label}: vertex_count");
    assert_eq!(buf.edge_count, golden.e, "{label}: edge_count");
    assert_eq!(buf.face_count, golden.f, "{label}: face_count");
    assert_eq!(buf.triangle_count, golden.t, "{label}: triangle_count");
    let (min, max) = bounds(buf);
    assert_close(min[0], golden.min[0], golden.tol, label, "min[0]");
    assert_close(min[1], golden.min[1], golden.tol, label, "min[1]");
    assert_close(min[2], golden.min[2], golden.tol, label, "min[2]");
    assert_close(max[0], golden.max[0], golden.tol, label, "max[0]");
    assert_close(max[1], golden.max[1], golden.tol, label, "max[1]");
    assert_close(max[2], golden.max[2], golden.tol, label, "max[2]");
    let counts = edge_incidence(buf);
    assert!(!counts.is_empty(), "{label}: expected edges");
    if golden.closed {
        for (&key, &count) in &counts {
            assert_eq!(count, 2, "{label}: edge key {key} incidence {count}");
        }
    } else {
        for (&key, &count) in &counts {
            assert!(
                count <= 2,
                "{label}: edge key {key} incidence {count} exceeds 2"
            );
        }
    }
}

fn eval_custom(vertices: &[[f64; 3]], faces: &[Vec<u32>], ops: &[MeshOp]) -> EvaluatedMeshBuffers {
    let mut mesh = EditableMesh {
        vertices: vertices.to_vec(),
        faces: faces.to_vec(),
    };
    mesh.apply_ops(ops).expect("custom mesh ops should succeed");
    mesh.triangulate_to_buffers()
}

fn check_custom(vertices: &[[f64; 3]], faces: &[Vec<u32>], ops: &[MeshOp], golden: Golden) {
    let buf = eval_custom(vertices, faces, ops);
    assert_golden(&buf, &golden);
}

fn box_vertices() -> Vec<[f64; 3]> {
    vec![
        [-0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5],
        [0.5, -0.5, -0.5],
        [-0.5, -0.5, -0.5],
        [-0.5, 0.5, 0.5],
        [0.5, 0.5, 0.5],
        [0.5, 0.5, -0.5],
        [-0.5, 0.5, -0.5],
    ]
}

fn box_faces() -> Vec<Vec<u32>> {
    vec![
        vec![4, 5, 6, 7],
        vec![3, 2, 1, 0],
        vec![0, 1, 5, 4],
        vec![2, 3, 7, 6],
        vec![1, 2, 6, 5],
        vec![3, 0, 4, 7],
    ]
}

// ---------------------------------------------------------------------------
// Golden table (identical labels/numbers to TS GOLDEN_CASES)
// ---------------------------------------------------------------------------

fn golden_cases() -> Vec<(Value, Value, Golden)> {
    let sphere12 = sphere_json(0.6, 12, 8);
    let sphere32 = sphere_json(0.6, 32, 4);
    let plane11 = plane_json(2.0, 2.0, 1, 1);
    let plane22 = plane_json(2.0, 2.0, 2, 2);
    let plane4 = plane_json(2.0, 2.0, 4, 4);
    let torus = torus_6x8_json();
    let s3 = json!({"op": "subdivide", "levels": 3, "smooth": true});

    vec![
        // --- Degenerate faces & collapsed geometry ---
        (
            unit_box(),
            collapse_ops(&[]),
            golden!(
                "collapse-only",
                8,
                12,
                6,
                12,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[json!({"op": "extrude_faces", "face_ids": [0], "distance": 0.5})]),
            golden!(
                "collapse-extrude",
                12,
                20,
                10,
                20,
                [-0.5, -0.5, -0.5],
                [0.5, 1.0, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[
                json!({"op": "inset_faces", "face_ids": [0], "amount": 0.25, "depth": 0.1}),
            ]),
            golden!(
                "collapse-inset",
                12,
                20,
                10,
                20,
                [-0.5, -0.5, -0.5],
                [0.5, 0.6000000238418579, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[json!({"op": "bevel_edges", "edge_ids": [0], "offset": 0.12})]),
            golden!(
                "collapse-bevel0",
                10,
                15,
                7,
                16,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.4399999976158142],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[json!({"op": "bevel_edges", "edge_ids": ids(12), "offset": 0.12})]),
            golden!(
                "collapse-bevel-all",
                24,
                48,
                26,
                44,
                [-0.4399999976158142, -0.5, -0.4399999976158142],
                [0.4399999976158142, 0.5, 0.4399999976158142],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[json!({"op": "subdivide", "levels": 1, "smooth": false})]),
            golden!(
                "collapse-subdiv-flat",
                26,
                48,
                24,
                48,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            collapse_ops(&[json!({"op": "subdivide", "levels": 1, "smooth": true})]),
            golden!(
                "collapse-subdiv-smooth",
                26,
                48,
                24,
                48,
                [-0.3125, -0.5, -0.3125],
                [0.3125, 0.5, 0.3125],
                true,
                1e-4
            ),
        ),
        // --- Extreme 1e6 coordinates followed by ops ---
        (
            huge_box(),
            json!([{"op": "extrude_faces", "face_ids": [0], "distance": 100000.0}]),
            golden!(
                "huge-extrude",
                12,
                20,
                10,
                20,
                [-500000.0, -500000.0, -500000.0],
                [500000.0, 600000.0, 500000.0],
                true,
                1.0
            ),
        ),
        (
            huge_box(),
            json!([{"op": "inset_faces", "face_ids": [0], "amount": 0.25, "depth": 100000.0}]),
            golden!(
                "huge-inset",
                12,
                20,
                10,
                20,
                [-500000.0, -500000.0, -500000.0],
                [500000.0, 600000.0, 500000.0],
                true,
                1.0
            ),
        ),
        (
            huge_box(),
            json!([{"op": "bevel_edges", "edge_ids": [0], "offset": 0.45}]),
            golden!(
                "huge-bevel0",
                10,
                15,
                7,
                16,
                [-500000.0, -500000.0, -500000.0],
                [500000.0, 500000.0, 500000.0],
                true,
                1.0
            ),
        ),
        (
            huge_box(),
            json!([{"op": "subdivide", "levels": 1, "smooth": false}]),
            golden!(
                "huge-subdiv-flat",
                26,
                48,
                24,
                48,
                [-500000.0, -500000.0, -500000.0],
                [500000.0, 500000.0, 500000.0],
                true,
                1.0
            ),
        ),
        (
            huge_box(),
            json!([{"op": "subdivide", "levels": 1, "smooth": true}]),
            golden!(
                "huge-subdiv-smooth",
                26,
                48,
                24,
                48,
                [-500000.0, -500000.0, -500000.0],
                [500000.0, 500000.0, 500000.0],
                true,
                1.0
            ),
        ),
        // --- Non-manifold, corner-touch, checkerboard, folded bevels, open boundaries ---
        (
            plane22.clone(),
            json!([
                {"op": "subdivide", "levels": 1, "smooth": false},
                {"op": "extrude_faces", "face_ids": [0, 2, 4, 6, 8, 10, 12, 14], "distance": 0.5}
            ]),
            golden!(
                "subdivided-plane-checker-extrude",
                57,
                104,
                48,
                96,
                [-1.0, 0.0, -1.0],
                [1.0, 0.5, 1.0],
                false,
                1e-4
            ),
        ),
        (
            plane4.clone(),
            json!([{"op": "extrude_faces", "face_ids": [0, 2, 5, 7, 8, 10, 13, 15], "distance": 0.5}]),
            golden!(
                "plane4-checker-extrude",
                57,
                104,
                48,
                96,
                [-1.0, 0.0, -1.0],
                [1.0, 0.5, 1.0],
                false,
                1e-4
            ),
        ),
        (
            plane4.clone(),
            json!([
                {"op": "inset_faces", "face_ids": [0, 2, 5, 7, 8, 10, 13, 15], "amount": 0.25, "depth": 0.1}
            ]),
            golden!(
                "plane4-checker-inset",
                57,
                104,
                48,
                96,
                [-1.0, 0.0, -1.0],
                [1.0, 0.10000000149011612, 1.0],
                false,
                1e-4
            ),
        ),
        (
            torus.clone(),
            Value::Array(vec![json!({
                "op": "extrude_faces",
                "face_ids": torus_checker_ids(),
                "distance": 0.2
            })]),
            golden!(
                "torus6x8-checker-extrude",
                144,
                288,
                144,
                288,
                [
                    -0.7300000190734863,
                    -0.15588457882404327,
                    -0.7300000190734863
                ],
                [0.7300000190734863, 0.3558845818042755, 0.7300000190734863],
                true,
                1e-4
            ),
        ),
        (
            torus.clone(),
            Value::Array(vec![json!({
                "op": "inset_faces",
                "face_ids": torus_checker_ids(),
                "amount": 0.25,
                "depth": 0.05
            })]),
            golden!(
                "torus6x8-checker-inset",
                144,
                288,
                144,
                288,
                [
                    -0.7344292402267456,
                    -0.20588457584381104,
                    -0.7344292402267456
                ],
                [0.7344292402267456, 0.20588457584381104, 0.7344292402267456],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            json!([
                {"op": "move_vertices", "vertex_ids": [4], "delta": [1.0, -1.0, 0.0]},
                {"op": "bevel_edges", "edge_ids": [8], "offset": 0.12}
            ]),
            golden!(
                "fold-v3-bevel-single",
                10,
                15,
                7,
                16,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            Value::Array(vec![
                json!({"op": "move_vertices", "vertex_ids": [4], "delta": [1.0, -1.0, 0.0]}),
                json!({"op": "bevel_edges", "edge_ids": ids(12), "offset": 0.12}),
            ]),
            golden!(
                "fold-v3-bevel-all",
                24,
                48,
                26,
                44,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            box2(),
            Value::Array(vec![
                json!({"op": "move_vertices", "vertex_ids": [0], "delta": [0.4, -0.4, 0.4]}),
                json!({"op": "bevel_edges", "edge_ids": ids(48), "offset": 0.12}),
            ]),
            golden!(
                "fold-v4-bevel-all",
                96,
                192,
                98,
                188,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.8040000200271606],
                true,
                1e-4
            ),
        ),
        (
            box2(),
            json!([
                {"op": "move_vertices", "vertex_ids": [0], "delta": [0.4, -0.4, 0.4]},
                {"op": "bevel_edges", "edge_ids": [0, 5, 13], "offset": 0.12}
            ]),
            golden!(
                "fold-v4-bevel-partial",
                34,
                62,
                30,
                64,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.8519999980926514],
                true,
                1e-4
            ),
        ),
        (
            sphere12.clone(),
            Value::Array(vec![
                json!({"op": "move_vertices", "vertex_ids": [0], "delta": [0.3, -0.4, 0.2]}),
                json!({"op": "bevel_edges", "edge_ids": ids(12), "offset": 0.12}),
            ]),
            golden!(
                "fold-v12-bevel-pole",
                121,
                240,
                121,
                238,
                [
                    -0.6000000238418579,
                    -0.6000000238418579,
                    -0.6000000238418579
                ],
                [0.6000000238418579, 0.5543277263641357, 0.6000000238418579],
                true,
                1e-4
            ),
        ),
        (
            sphere32.clone(),
            Value::Array(vec![
                json!({"op": "move_vertices", "vertex_ids": [0], "delta": [0.1, -0.6, -0.1]}),
                json!({"op": "bevel_edges", "edge_ids": ids(32), "offset": 0.08}),
            ]),
            golden!(
                "fold-v32-bevel-pole",
                193,
                384,
                193,
                382,
                [
                    -0.6000000238418579,
                    -0.6000000238418579,
                    -0.6000000238418579
                ],
                [0.6000000238418579, 0.4242640733718872, 0.6000000238418579],
                true,
                1e-4
            ),
        ),
        (
            sphere32.clone(),
            Value::Array(vec![
                json!({"op": "move_vertices", "vertex_ids": [0], "delta": [0.1, -0.6, -0.1]}),
                json!({"op": "bevel_edges", "edge_ids": ids(224), "offset": 0.08}),
            ]),
            golden!(
                "fold-v32-bevel-all",
                448,
                896,
                450,
                892,
                [
                    -0.5850188136100769,
                    -0.5718822479248047,
                    -0.5850188136100769
                ],
                [0.5850188136100769, 0.3903229534626007, 0.5850188136100769],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            json!([{"op": "bevel_edges", "edge_ids": [8, 10, 11], "offset": 0.12}]),
            golden!(
                "box-partial-ring3",
                12,
                19,
                9,
                20,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            box2(),
            Value::Array(vec![
                json!({"op": "bevel_edges", "edge_ids": ids(24), "offset": 0.12}),
            ]),
            golden!(
                "box2-partial-24",
                70,
                134,
                66,
                136,
                [-0.5, -0.5, -0.5],
                [0.5, 0.5, 0.5],
                true,
                1e-4
            ),
        ),
        (
            plane22.clone(),
            Value::Array(vec![
                json!({"op": "bevel_edges", "edge_ids": ids(12), "offset": 0.12}),
            ]),
            golden!(
                "plane22-bevel-all",
                16,
                24,
                9,
                18,
                [-0.8799999952316284, 0.0, -0.8799999952316284],
                [0.8799999952316284, 0.0, 0.8799999952316284],
                false,
                1e-4
            ),
        ),
        (
            plane22.clone(),
            Value::Array(vec![
                json!({"op": "bevel_edges", "edge_ids": ids(12), "offset": 0.12}),
                json!({"op": "subdivide", "levels": 1, "smooth": true}),
            ]),
            golden!(
                "plane22-bevel-subdiv-smooth",
                49,
                84,
                36,
                72,
                [-0.8799999952316284, 0.0, -0.8799999952316284],
                [0.8799999952316284, 0.0, 0.8799999952316284],
                false,
                1e-4
            ),
        ),
        (
            plane11.clone(),
            Value::Array(vec![
                json!({"op": "bevel_edges", "edge_ids": ids(4), "offset": 0.12}),
            ]),
            golden!(
                "plane11-bevel-all",
                4,
                4,
                1,
                2,
                [-0.7599999904632568, 0.0, -0.7599999904632568],
                [0.7599999904632568, 0.0, 0.7599999904632568],
                false,
                1e-4
            ),
        ),
        (
            plane11,
            Value::Array(vec![
                json!({"op": "bevel_edges", "edge_ids": ids(4), "offset": 0.12}),
                json!({"op": "subdivide", "levels": 1, "smooth": true}),
            ]),
            golden!(
                "plane11-bevel-subdiv-smooth",
                9,
                12,
                4,
                8,
                [-0.7599999904632568, 0.0, -0.7599999904632568],
                [0.7599999904632568, 0.0, 0.7599999904632568],
                false,
                1e-4
            ),
        ),
        // --- 64-op chain & near-ceiling subdivision ---
        (
            unit_box(),
            Value::Array(chain64_ops()),
            golden!(
                "chain64",
                68,
                132,
                66,
                132,
                [-0.5, -0.5, -0.5],
                [0.5, 0.8438888788223267, 0.5],
                true,
                1e-4
            ),
        ),
        (
            unit_box(),
            Value::Array(vec![
                s3.clone(),
                s3.clone(),
                json!({"op": "subdivide", "levels": 1, "smooth": true}),
            ]),
            golden!(
                "budget-near-7levels",
                98306,
                196608,
                98304,
                196608,
                [
                    -0.4197719097137451,
                    -0.4197719097137451,
                    -0.4197719097137451
                ],
                [0.4197719097137451, 0.4197719097137451, 0.4197719097137451],
                true,
                1e-4
            ),
        ),
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn degenerate_faces_and_collapsed_geometry() {
    let zero_vertices = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [3.0, 0.0, 0.0],
    ];
    let zero_faces = vec![vec![0, 1, 2, 3]];
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[],
        golden!(
            "zeroquad-base",
            4,
            4,
            1,
            2,
            [0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            false,
            1e-4
        ),
    );
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: 0.5,
        }],
        golden!(
            "zeroquad-extrude",
            8,
            12,
            5,
            10,
            [0.0, 0.0, 0.0],
            [3.0, 0.5, 0.0],
            false,
            1e-4
        ),
    );
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[MeshOp::InsetFaces {
            face_ids: vec![0],
            amount: 0.25,
            depth: 0.1,
        }],
        golden!(
            "zeroquad-inset",
            8,
            12,
            5,
            10,
            [0.0, 0.0, 0.0],
            [3.0, 0.10000000149011612, 0.0],
            false,
            1e-4
        ),
    );
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[MeshOp::BevelEdges {
            edge_ids: vec![0, 1, 2, 3],
            offset: 0.12,
        }],
        golden!(
            "zeroquad-bevel",
            4,
            4,
            1,
            2,
            [0.47999998927116394, 0.0, 0.0],
            [2.5199999809265137, 0.0, 0.0],
            false,
            1e-4
        ),
    );
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: false,
        }],
        golden!(
            "zeroquad-subdiv-flat",
            9,
            12,
            4,
            8,
            [0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            false,
            1e-4
        ),
    );
    check_custom(
        &zero_vertices,
        &zero_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: true,
        }],
        golden!(
            "zeroquad-subdiv-smooth",
            9,
            12,
            4,
            8,
            [0.5, 0.0, 0.0],
            [2.5, 0.0, 0.0],
            false,
            1e-4
        ),
    );

    let inv_vertices = box_vertices();
    let mut inv_faces = box_faces();
    for face in &mut inv_faces {
        face.reverse();
    }
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[],
        golden!(
            "invbox-base",
            8,
            12,
            6,
            12,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: 0.5,
        }],
        golden!(
            "invbox-extrude",
            12,
            20,
            10,
            20,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::InsetFaces {
            face_ids: vec![0],
            amount: 0.25,
            depth: 0.05,
        }],
        golden!(
            "invbox-inset",
            12,
            20,
            10,
            20,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::BevelEdges {
            edge_ids: vec![0],
            offset: 0.12,
        }],
        golden!(
            "invbox-bevel0",
            10,
            15,
            7,
            16,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::BevelEdges {
            edge_ids: (0..12u32).collect(),
            offset: 0.12,
        }],
        golden!(
            "invbox-bevel-all",
            24,
            48,
            26,
            44,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: false,
        }],
        golden!(
            "invbox-subdiv-flat",
            26,
            48,
            24,
            48,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &inv_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: true,
        }],
        golden!(
            "invbox-subdiv-smooth",
            26,
            48,
            24,
            48,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );

    let mut flip_faces = box_faces();
    flip_faces[0].reverse();
    check_custom(
        &inv_vertices,
        &flip_faces,
        &[MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: 0.5,
        }],
        golden!(
            "flipface-extrude",
            12,
            20,
            10,
            20,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            true,
            1e-4
        ),
    );
    check_custom(
        &inv_vertices,
        &flip_faces,
        &[MeshOp::BevelEdges {
            edge_ids: (0..12u32).collect(),
            offset: 0.12,
        }],
        golden!(
            "flipface-bevel-all",
            24,
            48,
            22,
            36,
            [-0.5, -0.5, -0.5],
            [0.5, 0.5, 0.5],
            false,
            1e-4
        ),
    );

    let tiny_vertices: Vec<[f64; 3]> = box_vertices()
        .into_iter()
        .map(|v| [v[0] * 1e-12, v[1] * 1e-12, v[2] * 1e-12])
        .collect();
    let tiny_faces = box_faces();
    let tiny_min = [-4.999999980020986e-13; 3];
    let tiny_max = [4.999999980020986e-13; 3];
    let tiny_extrude_max = [
        4.999999980020986e-13,
        1.4999999940062958e-12,
        4.999999980020986e-13,
    ];
    let tiny_tol = 1e-24;
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[],
        golden!(
            "tiny-base",
            8,
            12,
            6,
            12,
            tiny_min,
            tiny_max,
            true,
            tiny_tol
        ),
    );
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[MeshOp::ExtrudeFaces {
            face_ids: vec![0],
            distance: 1e-12,
        }],
        golden!(
            "tiny-extrude",
            12,
            20,
            10,
            20,
            tiny_min,
            tiny_extrude_max,
            true,
            tiny_tol
        ),
    );
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[MeshOp::InsetFaces {
            face_ids: vec![0],
            amount: 0.25,
            depth: 1e-12,
        }],
        golden!(
            "tiny-inset",
            12,
            20,
            10,
            20,
            tiny_min,
            tiny_extrude_max,
            true,
            tiny_tol
        ),
    );
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[MeshOp::BevelEdges {
            edge_ids: vec![0],
            offset: 0.12,
        }],
        golden!(
            "tiny-bevel0",
            10,
            15,
            7,
            16,
            tiny_min,
            tiny_max,
            true,
            tiny_tol
        ),
    );
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: false,
        }],
        golden!(
            "tiny-subdiv-flat",
            26,
            48,
            24,
            48,
            tiny_min,
            tiny_max,
            true,
            tiny_tol
        ),
    );
    check_custom(
        &tiny_vertices,
        &tiny_faces,
        &[MeshOp::Subdivide {
            levels: 1,
            smooth: true,
        }],
        golden!(
            "tiny-subdiv-smooth",
            26,
            48,
            24,
            48,
            tiny_min,
            tiny_max,
            true,
            tiny_tol
        ),
    );
}

#[test]
fn non_manifold_corner_touch_and_folded_bevel_corners() {
    let mut bp_vertices: Vec<[f64; 3]> = vec![[0.0, 1.0, 0.0]];
    for i in 0..5 {
        let angle = (i as f64 / 5.0) * (std::f64::consts::PI * 2.0);
        bp_vertices.push([angle.cos(), 0.0, angle.sin()]);
    }
    bp_vertices.push([0.0, -1.0, 0.0]);
    let mut bp_faces: Vec<Vec<u32>> = Vec::new();
    for i in 0..5u32 {
        let a = 1 + i;
        let b = 1 + ((i + 1) % 5);
        bp_faces.push(vec![0, b, a]);
        bp_faces.push(vec![6, a, b]);
    }
    check_custom(
        &bp_vertices,
        &bp_faces,
        &[
            MeshOp::MoveVertices {
                vertex_ids: vec![0],
                delta: [0.3, -0.5, 0.2],
            },
            MeshOp::BevelEdges {
                edge_ids: (0..15u32).collect(),
                offset: 0.15,
            },
        ],
        golden!(
            "fold-v5-bevel-all",
            30,
            60,
            32,
            56,
            [-0.6876644492149353, -0.699999988079071, -0.753907322883606],
            [0.7913525700569153, 0.3499999940395355, 0.7839073538780212],
            true,
            1e-3
        ),
    );
    check_custom(
        &bp_vertices,
        &bp_faces,
        &[
            MeshOp::MoveVertices {
                vertex_ids: vec![0],
                delta: [0.3, -0.5, 0.2],
            },
            MeshOp::BevelEdges {
                edge_ids: vec![0],
                offset: 0.15,
            },
        ],
        golden!(
            "fold-v5-bevel-single",
            12,
            23,
            13,
            20,
            [-0.80901700258255, -1.0, -0.9510565400123596],
            [0.8963525295257568, 0.42500001192092896, 0.9510565400123596],
            true,
            1e-3
        ),
    );
}

#[test]
fn op_boundary_chains_and_budget_ceilings() {
    let ops64 = chain64_ops();
    assert_eq!(ops64.len(), 64);
    assert_eq!(ops64.len(), MAX_OPS);
    let prim_json = unit_box().to_string();
    let buf = evaluate_primitive_with_ops(&prim_json, &Value::Array(ops64.clone()).to_string())
        .expect("64-op valid chain must succeed");
    assert_buffer_invariants(&buf, "chain64");
    assert_eq!(
        (
            buf.vertex_count,
            buf.edge_count,
            buf.face_count,
            buf.triangle_count
        ),
        (68, 132, 66, 132)
    );

    let mut ops65 = ops64;
    ops65.push(json!({
        "op": "move_vertices",
        "vertex_ids": [0],
        "delta": [0.0, 0.0, 0.0]
    }));
    let err = evaluate_primitive_with_ops(&prim_json, &Value::Array(ops65).to_string())
        .expect_err("65-op chain must be rejected deterministically");
    match err {
        MeshKernelError::TooManyOps { count, max } => {
            assert_eq!(count, 65);
            assert_eq!(max, MAX_OPS);
        }
        other => panic!("expected TooManyOps, got {other:?}"),
    }

    let s3 = json!({"op": "subdivide", "levels": 3, "smooth": true});
    let over_ops = Value::Array(vec![s3.clone(), s3.clone(), s3]);
    let err = evaluate_primitive_with_ops(&prim_json, &over_ops.to_string())
        .expect_err("subdivide past MAX_VERTS/MAX_FACES must fail cleanly");
    let message = err.to_string();
    assert!(message.contains("mesh budget exceeded"));
    match err {
        MeshKernelError::BudgetExceeded { detail } => {
            assert!(
                detail.contains("393218"),
                "unexpected budget detail: {detail}"
            );
            assert!(
                detail.contains("393216"),
                "unexpected budget detail: {detail}"
            );
            assert!(
                detail.contains("limits: 100000 vertices, 100000 faces"),
                "unexpected budget detail: {detail}"
            );
        }
        other => panic!("expected BudgetExceeded, got {other:?}"),
    }
}

#[test]
fn golden_topology_invariants_match_ts_suite() {
    let cases = golden_cases();
    assert_eq!(cases.len(), 32);
    for (primitive, ops, golden) in cases {
        let label = golden.label;
        let buf = evaluate_primitive_with_ops(&primitive.to_string(), &ops.to_string())
            .unwrap_or_else(|err| panic!("{label}: eval failed: {err}"));
        assert_golden(&buf, &golden);
    }
}

#[test]
fn determinism_and_packed_buffer_stability() {
    let prim = unit_box().to_string();
    let ops = Value::Array(chain64_ops()).to_string();
    let first = evaluate_primitive_with_ops(&prim, &ops).expect("chain64 first eval");
    let second = evaluate_primitive_with_ops(&prim, &ops).expect("chain64 second eval");
    let packed_first = encode_mesh_buffers_packed(&first);
    let packed_second = encode_mesh_buffers_packed(&second);
    assert_eq!(
        packed_first, packed_second,
        "chain64 must be bit-identical across repeated evaluation"
    );
    assert_eq!(&packed_first[0..4], PACKED_MESH_MAGIC);

    let collapse = collapse_ops(&[]).to_string();
    let first = evaluate_primitive_with_ops(&prim, &collapse).expect("collapse first eval");
    let second = evaluate_primitive_with_ops(&prim, &collapse).expect("collapse second eval");
    assert_eq!(
        encode_mesh_buffers_packed(&first),
        encode_mesh_buffers_packed(&second),
        "collapsed geometry must be bit-identical across repeated evaluation"
    );
}
