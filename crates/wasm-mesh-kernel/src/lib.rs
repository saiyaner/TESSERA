#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
//! TESSERA Phase 2 Rust WASM Mesh Editing Kernel.
//!
//! Supports deterministic replay of `MeshOp` stacks (`extrude_faces`, `inset_faces`,
//! `bevel_edges`, Catmull-Clark `subdivide`, `move_vertices`) on all 7 studio primitives.

pub mod mesh;

pub use mesh::{
    EditableMesh, EvaluatedMeshBuffers, MeshOp, PrimitiveInput, AUTO_SMOOTH_COS,
    MAX_DIMENSION, MAX_FACES, MAX_OPS, MAX_SEGMENTS, MAX_VERTS,
};

use thiserror::Error;
use wasm_bindgen::prelude::*;

#[derive(Debug, Error)]
pub enum MeshKernelError {
    #[error("failed to parse primitive JSON: {0}")]
    InvalidPrimitiveJson(String),
    #[error("failed to parse mesh ops JSON: {0}")]
    InvalidOpsJson(String),
    #[error("unsupported primitive type: {0}")]
    UnknownPrimitiveType(String),
    #[error("too many mesh ops: {count} exceeds maximum {max}")]
    TooManyOps { count: usize, max: usize },
    #[error("mesh budget exceeded: {detail}")]
    BudgetExceeded { detail: String },
    #[error("invalid mesh op parameter: {detail}")]
    InvalidOp { detail: String },
}

/// Evaluates a base primitive and deterministic `MeshOp` history natively in Rust.
pub fn evaluate_primitive_with_ops(
    primitive_json: &str,
    ops_json: &str,
) -> Result<EvaluatedMeshBuffers, MeshKernelError> {
    let spec: PrimitiveInput = serde_json::from_str(primitive_json)
        .map_err(|e| MeshKernelError::InvalidPrimitiveJson(e.to_string()))?;
    let ops: Vec<MeshOp> = if ops_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(ops_json)
            .map_err(|e| MeshKernelError::InvalidOpsJson(e.to_string()))?
    };
    if ops.len() > MAX_OPS {
        return Err(MeshKernelError::TooManyOps {
            count: ops.len(),
            max: MAX_OPS,
        });
    }

    let mut mesh = EditableMesh::from_primitive(&spec)?;
    mesh.apply_ops(&ops)?;
    Ok(mesh.triangulate_to_buffers())
}

/// Magic header for the packed binary mesh buffer format (`"TMEB"`).
pub const PACKED_MESH_MAGIC: &[u8; 4] = b"TMEB";
/// Version tag for the packed binary mesh buffer format.
pub const PACKED_MESH_VERSION: u32 = 1;

/// Serializes evaluated mesh buffers into a compact little-endian binary blob.
///
/// Layout: magic `TMEB` (4 bytes), version `u32`, scalar counts
/// (`vertex_count`, `edge_count`, `face_count`, `triangle_count`), twelve
/// section lengths (`u32`) in payload order (`positions`, `normals`, `uvs`,
/// `indices`, `tri_face_ids`, `control_vertices`, `edge_segments`,
/// `edge_vertex_pairs`, `face_centers`, `face_normals`, `face_vert_offsets`,
/// `face_vert_indices`), then raw little-endian `f32`/`u32` payloads. This
/// avoids the large JS Array serialization overhead of `serde_wasm_bindgen`.
pub fn encode_mesh_buffers_packed(buffers: &EvaluatedMeshBuffers) -> Vec<u8> {
    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn push_f32_slice(out: &mut Vec<u8>, values: &[f32]) {
        for &value in values {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    fn push_u32_slice(out: &mut Vec<u8>, values: &[u32]) {
        for &value in values {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }

    let sections = [
        buffers.positions.len(),
        buffers.normals.len(),
        buffers.uvs.len(),
        buffers.indices.len(),
        buffers.tri_face_ids.len(),
        buffers.control_vertices.len(),
        buffers.edge_segments.len(),
        buffers.edge_vertex_pairs.len(),
        buffers.face_centers.len(),
        buffers.face_normals.len(),
        buffers.face_vert_offsets.len(),
        buffers.face_vert_indices.len(),
    ];
    let payload_bytes = sections
        .iter()
        .fold(0usize, |acc, len| acc.saturating_add(len.saturating_mul(4)));
    let header_bytes: usize = 4 + 4 + 4 * 4 + 12 * 4;
    let mut out = Vec::with_capacity(header_bytes.saturating_add(payload_bytes));

    out.extend_from_slice(PACKED_MESH_MAGIC);
    push_u32(&mut out, PACKED_MESH_VERSION);
    push_u32(&mut out, buffers.vertex_count);
    push_u32(&mut out, buffers.edge_count);
    push_u32(&mut out, buffers.face_count);
    push_u32(&mut out, buffers.triangle_count);
    for len in sections {
        push_u32(&mut out, len as u32);
    }

    push_f32_slice(&mut out, &buffers.positions);
    push_f32_slice(&mut out, &buffers.normals);
    push_f32_slice(&mut out, &buffers.uvs);
    push_u32_slice(&mut out, &buffers.indices);
    push_u32_slice(&mut out, &buffers.tri_face_ids);
    push_f32_slice(&mut out, &buffers.control_vertices);
    push_f32_slice(&mut out, &buffers.edge_segments);
    push_u32_slice(&mut out, &buffers.edge_vertex_pairs);
    push_f32_slice(&mut out, &buffers.face_centers);
    push_f32_slice(&mut out, &buffers.face_normals);
    push_u32_slice(&mut out, &buffers.face_vert_offsets);
    push_u32_slice(&mut out, &buffers.face_vert_indices);
    out
}

/// Browser WASM entrypoint (`wasm-pack build --target web`).
#[wasm_bindgen]
pub fn evaluate_mesh_ops_wasm(primitive_json: &str, ops_json: &str) -> Result<JsValue, JsValue> {
    let buffers = evaluate_primitive_with_ops(primitive_json, ops_json)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_wasm_bindgen::to_value(&buffers).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Low-overhead packed-binary WASM entrypoint returning a single `Uint8Array`.
#[wasm_bindgen]
pub fn evaluate_mesh_ops_wasm_packed(
    primitive_json: &str,
    ops_json: &str,
) -> Result<Vec<u8>, JsValue> {
    let buffers = evaluate_primitive_with_ops(primitive_json, ops_json)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(encode_mesh_buffers_packed(&buffers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn spec(kind: &str, params: &[(&str, f64)]) -> PrimitiveInput {
        PrimitiveInput {
            kind: kind.to_string(),
            params: params
                .iter()
                .map(|(key, value)| ((*key).to_string(), *value))
                .collect(),
        }
    }

    fn unit_box_spec() -> PrimitiveInput {
        let mut params = BTreeMap::new();
        params.insert("width".to_string(), 1.0);
        params.insert("height".to_string(), 1.0);
        params.insert("depth".to_string(), 1.0);
        PrimitiveInput {
            kind: "box".to_string(),
            params,
        }
    }

    fn bbox(buf: &EvaluatedMeshBuffers) -> ([f32; 3], [f32; 3]) {
        let mut min_v = [f32::INFINITY; 3];
        let mut max_v = [f32::NEG_INFINITY; 3];
        for chunk in buf.control_vertices.chunks(3) {
            if chunk.len() != 3 {
                break;
            }
            for i in 0..3 {
                min_v[i] = min_v[i].min(chunk[i]);
                max_v[i] = max_v[i].max(chunk[i]);
            }
        }
        (min_v, max_v)
    }

    fn edge_incidence(mesh: &EditableMesh) -> BTreeMap<(u32, u32), usize> {
        let mut counts: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        for face in &mesh.faces {
            let k = face.len();
            for i in 0..k {
                let a = face[i];
                let b = face[(i + 1) % k];
                if a == b {
                    continue;
                }
                let key = if a <= b { (a, b) } else { (b, a) };
                *counts.entry(key).or_insert(0) += 1;
            }
        }
        counts
    }

    fn assert_manifold(mesh: &EditableMesh, label: &str) {
        let counts = edge_incidence(mesh);
        assert!(!counts.is_empty(), "{label}: expected edges");
        let open = counts.values().filter(|&&c| c == 1).count();
        let bad = counts.values().filter(|&&c| c != 2).count();
        assert_eq!(
            bad, 0,
            "{label}: non-manifold edges={bad} (open incidence-1 edges={open}, total edges={})",
            counts.len()
        );
    }

    fn assert_buffers_finite(buf: &EvaluatedMeshBuffers, label: &str) {
        for (name, values) in [
            ("positions", &buf.positions),
            ("normals", &buf.normals),
            ("uvs", &buf.uvs),
        ] {
            assert!(
                values.iter().all(|v| v.is_finite()),
                "{label}: {name} contains non-finite values"
            );
        }
        for chunk in buf.control_vertices.chunks(3) {
            if chunk.len() == 3 {
                assert!(
                    chunk.iter().all(|v| v.is_finite()),
                    "{label}: control_vertices contains non-finite values"
                );
            }
        }
        assert_eq!(buf.positions.len(), buf.normals.len(), "{label}: normals length");
        assert_eq!(buf.tri_face_ids.len(), buf.triangle_count as usize, "{label}: tri count");
    }

    #[test]
    fn builds_all_seven_primitives_with_valid_buffers() {
        for kind in [
            "box", "sphere", "cylinder", "cone", "torus", "plane", "capsule",
        ] {
            let s = spec(kind, &[]);
            let buf = EditableMesh::from_primitive(&s)
                .expect("primitive")
                .triangulate_to_buffers();
            assert!(buf.vertex_count > 0, "{kind} vertex_count");
            assert!(buf.edge_count > 0, "{kind} edge_count");
            assert!(buf.face_count > 0, "{kind} face_count");
            assert!(buf.triangle_count > 0, "{kind} triangle_count");
            assert_eq!(buf.positions.len(), buf.normals.len());
            assert_eq!(buf.tri_face_ids.len(), buf.triangle_count as usize);
            assert_buffers_finite(&buf, kind);
        }
    }

    #[test]
    fn default_segments_match_scene_registry_contract() {
        let cases: [(&str, u32, u32); 7] = [
            ("box", 8, 6),
            ("sphere", 738, 768),
            ("cylinder", 64, 34),
            ("cone", 33, 33),
            ("torus", 960, 960),
            ("plane", 4, 1),
            ("capsule", 322, 340),
        ];
        for (kind, verts, faces) in cases {
            let mesh = EditableMesh::from_primitive(&spec(kind, &[])).expect(kind);
            assert_eq!(mesh.vertices.len(), verts as usize, "{kind} vertices");
            assert_eq!(mesh.faces.len(), faces as usize, "{kind} faces");
        }
    }

    #[test]
    fn unknown_primitive_returns_explicit_error() {
        let spec = spec("dodecahedron", &[]);
        let err = EditableMesh::from_primitive(&spec).expect_err("unknown type must error");
        assert!(matches!(err, MeshKernelError::UnknownPrimitiveType(ref k) if k == "dodecahedron"));
        let json_err = evaluate_primitive_with_ops(r#"{"type":"unknown","params":{}}"#, "[]")
            .expect_err("unknown JSON type must error");
        assert!(matches!(json_err, MeshKernelError::UnknownPrimitiveType(_)));
    }

    #[test]
    fn enforces_segment_clamp_and_hard_budgets() {
        // 2^32 previously wrapped to 0 on cast; huge values must clamp safely to 256.
        let sphere = EditableMesh::from_primitive(&spec(
            "sphere",
            &[("widthSegments", 1e12), ("heightSegments", 4.0)],
        ))
        .expect("clamped sphere");
        assert_eq!(sphere.vertices.len(), 1 + 3 * 256 + 1);
        assert_eq!(sphere.faces.len(), 256 * 4);

        let torus = EditableMesh::from_primitive(&spec(
            "torus",
            &[("radialSegments", 4_294_967_296.0), ("tubularSegments", 4_294_967_296.0)],
        ))
        .expect("clamped torus");
        assert_eq!(torus.vertices.len(), 256 * 256);
        assert_eq!(torus.faces.len(), 256 * 256);

        // 256^3 box exceeds MAX_FACES -> explicit budget error instead of OOM.
        let err = EditableMesh::from_primitive(&spec(
            "box",
            &[
                ("widthSegments", 1e9),
                ("heightSegments", 1e9),
                ("depthSegments", 1e9),
            ],
        ))
        .expect_err("oversized box must fail budget");
        assert!(matches!(err, MeshKernelError::BudgetExceeded { .. }));

        // Capsule capSegments/radialSegments at 256 -> 131,328 faces > 100k.
        let err = EditableMesh::from_primitive(&spec(
            "capsule",
            &[("capSegments", 1e9), ("radialSegments", 1e9)],
        ))
        .expect_err("oversized capsule must fail budget");
        assert!(matches!(err, MeshKernelError::BudgetExceeded { .. }));
    }

    #[test]
    fn guards_nan_inf_negative_and_degenerate_parameters() {
        for key in ["radius", "tube"] {
            let params = [
                (key, f64::NAN),
                ("widthSegments", f64::INFINITY),
                ("heightSegments", -1e9),
            ];
            let mesh = EditableMesh::from_primitive(&spec("sphere", &params));
            if key == "radius" {
                assert!(mesh.is_ok(), "NaN sphere params fall back safely");
            }
        }
        let huge = EditableMesh::from_primitive(&spec(
            "sphere",
            &[
                ("radius", 1e300),
                ("widthSegments", 1e300),
                ("heightSegments", 1e300),
            ],
        ))
        .expect("huge finite params must be clamped safely");
        let buf = huge.triangulate_to_buffers();
        assert_buffers_finite(&buf, "huge sphere");
        assert!(buf
            .control_vertices
            .iter()
            .all(|v| v.abs() <= MAX_DIMENSION as f32));

        let negative = EditableMesh::from_primitive(&spec(
            "box",
            &[
                ("width", -10.0),
                ("height", 0.0),
                ("depth", f64::NAN),
            ],
        ))
        .expect("negative/zero/NaN dimensions clamp to min/fallback");
        assert_buffers_finite(&negative.triangulate_to_buffers(), "negative box");
    }

    #[test]
    fn enforces_max_ops_and_validates_op_scalars() {
        let mut ops = vec![
            MeshOp::MoveVertices {
                vertex_ids: vec![0],
                delta: [0.0, 0.0, 0.0],
            };
            65
        ];
        let err = evaluate_primitive_with_ops(
            r#"{"type":"box","params":{}}"#,
            r#"[{"op":"subdivide","levels":1}]"#,
        );
        assert!(err.is_ok());
        let ops_json = serde_json::to_string(&ops).unwrap();
        let err = evaluate_primitive_with_ops(r#"{"type":"box","params":{}}"#, &ops_json)
            .expect_err("65 ops must be rejected");
        assert!(matches!(err, MeshKernelError::TooManyOps { count: 65, max: 64 }));
        ops.truncate(64);
        let ops_json = serde_json::to_string(&ops).unwrap();
        assert!(evaluate_primitive_with_ops(r#"{"type":"box","params":{}}"#, &ops_json).is_ok());

        for bad_ops in [
            vec![MeshOp::ExtrudeFaces {
                face_ids: vec![0],
                distance: f64::INFINITY,
            }],
            vec![MeshOp::ExtrudeFaces {
                face_ids: vec![0],
                distance: f64::NAN,
            }],
            vec![MeshOp::ExtrudeFaces {
                face_ids: vec![0],
                distance: 1e300,
            }],
            vec![MeshOp::MoveVertices {
                vertex_ids: vec![0],
                delta: [0.0, f64::NEG_INFINITY, 0.0],
            }],
            vec![MeshOp::MoveVertices {
                vertex_ids: vec![0],
                delta: [0.0, 0.0, 1e300],
            }],
        ] {
            let mut mesh = EditableMesh::from_primitive(&unit_box_spec()).expect("box");
            let err = mesh
                .apply_ops(&bad_ops)
                .expect_err("non-finite/out-of-range scalar must be rejected");
            assert!(matches!(err, MeshKernelError::InvalidOp { .. }));
        }

        let err = evaluate_primitive_with_ops(
            r#"{"type":"box","params":{}}"#,
            r#"[{"op":"extrude_faces","face_ids":[0],"distance":1e300}]"#,
        )
        .expect_err("JSON 1e300 distance must be rejected");
        assert!(matches!(err, MeshKernelError::InvalidOp { .. }));
    }

    #[test]
    fn chained_subdivide_stops_at_hard_mesh_budget() {
        let mut mesh = EditableMesh::from_primitive(&unit_box_spec()).expect("box");
        let ops = vec![
            MeshOp::Subdivide {
                levels: 3,
                smooth: true,
            },
            MeshOp::Subdivide {
                levels: 3,
                smooth: true,
            },
            MeshOp::Subdivide {
                levels: 3,
                smooth: true,
            },
        ];
        let err = mesh.apply_ops(&ops).expect_err("unbounded chain must hit budget");
        assert!(matches!(err, MeshKernelError::BudgetExceeded { .. }));
        assert!(mesh.vertices.len() <= MAX_VERTS);
        assert!(mesh.faces.len() <= MAX_FACES);
    }

    #[test]
    fn extrude_single_and_multiple_faces() {
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        m1.extrude_faces(&[0], 0.5).unwrap();
        assert_eq!(m1.vertices.len(), 12);
        assert_eq!(m1.faces.len(), 10);

        let mut m2 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        m2.extrude_faces(&[0, 2], 0.3).unwrap();
        assert_eq!(m2.vertices.len(), 14); // 6 unique verts duplicated
        assert_eq!(m2.faces.len(), 12); // 6 original + 6 boundary quads
    }

    #[test]
    fn inset_face_creates_border_quads() {
        let mut m = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        m.inset_faces(&[0], 0.25, 0.05).unwrap();
        assert_eq!(m.vertices.len(), 12);
        assert_eq!(m.faces.len(), 10);
    }

    #[test]
    fn bevel_edges_one_four_and_twelve_cube_edges() {
        // 1 edge (top-front edge of box)
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        let edges = m1.extract_edges();
        let top_front_id = edges.iter().position(|&e| e == (4, 5)).unwrap() as u32;
        m1.bevel_edges(&[top_front_id], 0.12).unwrap();
        assert_eq!(m1.vertices.len(), 10);
        assert_eq!(m1.faces.len(), 7);
        assert_manifold(&m1, "box valence-3 single edge");

        // 4-edge top face loop
        let mut m4 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        let top_loop: Vec<u32> = [(4, 5), (5, 6), (6, 7), (4, 7)]
            .iter()
            .map(|target| edges.iter().position(|e| e == target).unwrap() as u32)
            .collect();
        m4.bevel_edges(&top_loop, 0.12).unwrap();
        assert_eq!(m4.vertices.len(), 12);
        assert_eq!(m4.faces.len(), 10);
        assert_manifold(&m4, "box valence-3 top loop");

        // All 12 cube edges
        let mut m12 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        let all_ids: Vec<u32> = (0..12).collect();
        m12.bevel_edges(&all_ids, 0.12).unwrap();
        assert_eq!(m12.vertices.len(), 24);
        assert_eq!(m12.faces.len(), 26);
        assert_manifold(&m12, "box valence-3 all edges");
    }

    #[test]
    fn bevel_edges_is_watertight_for_valence_4_and_5_plus_corners() {
        // Valence-4 corners (2-segment box edge midpoints + face centers)
        let box2 = spec(
            "box",
            &[
                ("widthSegments", 2.0),
                ("heightSegments", 2.0),
                ("depthSegments", 2.0),
            ],
        );
        let mut one = EditableMesh::from_primitive(&box2).unwrap();
        one.bevel_edges(&[0], 0.12).unwrap();
        assert_manifold(&one, "2-seg box single edge (valence 4)");

        let mut half = EditableMesh::from_primitive(&box2).unwrap();
        let half_ids: Vec<u32> = (0..24).collect();
        half.bevel_edges(&half_ids, 0.12).unwrap();
        assert_manifold(&half, "2-seg box partial edges (valence 4)");

        let mut all = EditableMesh::from_primitive(&box2).unwrap();
        let all_ids: Vec<u32> = (0..48).collect();
        all.bevel_edges(&all_ids, 0.12).unwrap();
        assert_manifold(&all, "2-seg box all edges (valence 4)");

        // Valence-5+ corners: sphere poles (32 triangles) and cone apex (32)
        let mut sphere = EditableMesh::from_primitive(&spec("sphere", &[])).unwrap();
        let sphere_edges = sphere.extract_edges();
        sphere
            .bevel_edges(&[0, 1, 2], 0.08)
            .unwrap();
        assert_manifold(&sphere, "default sphere partial edges (valence 32 poles)");

        let mut sphere_all = EditableMesh::from_primitive(&spec("sphere", &[])).unwrap();
        let all_sphere: Vec<u32> = (0..sphere_edges.len() as u32).collect();
        sphere_all.bevel_edges(&all_sphere, 0.08).unwrap();
        assert_manifold(&sphere_all, "default sphere all edges (valence 32 poles)");

        let mut cone = EditableMesh::from_primitive(&spec("cone", &[])).unwrap();
        let cone_edges = cone.extract_edges();
        let all_cone: Vec<u32> = (0..cone_edges.len() as u32).collect();
        cone.bevel_edges(&all_cone, 0.08).unwrap();
        assert_manifold(&cone, "cone all edges (valence 32 apex)");

        let mut cylinder = EditableMesh::from_primitive(&spec("cylinder", &[])).unwrap();
        let cyl_edges = cylinder.extract_edges();
        let all_cyl: Vec<u32> = (0..cyl_edges.len() as u32).collect();
        cylinder.bevel_edges(&all_cyl, 0.08).unwrap();
        assert_manifold(&cylinder, "cylinder all edges");
    }

    #[test]
    fn bevel_then_subdivide_stays_watertight() {
        let mut box_mesh = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        box_mesh.bevel_edges(&[0, 1], 0.12).unwrap();
        box_mesh.subdivide(1, true).unwrap();
        assert_manifold(&box_mesh, "box bevel -> subdivide smooth");

        let box2 = spec(
            "box",
            &[
                ("widthSegments", 2.0),
                ("heightSegments", 2.0),
                ("depthSegments", 2.0),
            ],
        );
        let mut box2_mesh = EditableMesh::from_primitive(&box2).unwrap();
        let edges2: Vec<u32> = (0..box2_mesh.extract_edges().len() as u32).collect();
        box2_mesh.bevel_edges(&edges2, 0.12).unwrap();
        box2_mesh.subdivide(1, true).unwrap();
        assert_manifold(&box2_mesh, "2-seg box bevel all -> subdivide smooth");

        let mut sphere = EditableMesh::from_primitive(&spec(
            "sphere",
            &[("widthSegments", 8.0), ("heightSegments", 6.0)],
        ))
        .unwrap();
        let sphere_edges: Vec<u32> = (0..sphere.extract_edges().len() as u32).collect();
        sphere.bevel_edges(&sphere_edges, 0.08).unwrap();
        sphere.subdivide(1, true).unwrap();
        assert_manifold(&sphere, "sphere bevel all -> subdivide smooth");
    }

    #[test]
    fn subdivide_levels_one_and_two() {
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        m1.subdivide(1, true).unwrap();
        assert_eq!(m1.faces.len(), 24);
        assert_eq!(m1.vertices.len(), 26);

        let mut m2 = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        m2.subdivide(2, true).unwrap();
        assert_eq!(m2.faces.len(), 96);
        assert_eq!(m2.vertices.len(), 98);
    }

    #[test]
    fn move_vertices_translates_selected_vertices() {
        let mut m = EditableMesh::from_primitive(&unit_box_spec()).unwrap();
        let before = m.vertices[4];
        m.move_vertices(&[4, 5], [0.0, 0.25, 0.0]).unwrap();
        assert!((m.vertices[4][1] - (before[1] + 0.25)).abs() < 1e-6);
        assert!((m.vertices[0][1] + 0.5).abs() < 1e-6);
    }

    #[test]
    fn canonical_chained_parity_sequence_is_deterministic_and_packed() {
        let prim_json = r#"{"type":"box","params":{"width":1,"height":1,"depth":1}}"#;
        let ops_json = r#"[
            {"op":"extrude_faces","face_ids":[0],"distance":0.5},
            {"op":"inset_faces","face_ids":[0],"amount":0.25,"depth":0.0},
            {"op":"bevel_edges","edge_ids":[0,1],"offset":0.12},
            {"op":"subdivide","levels":1,"smooth":true},
            {"op":"move_vertices","vertex_ids":[0,1],"delta":[0.0,0.2,0.0]}
        ]"#;
        let buf = evaluate_primitive_with_ops(prim_json, ops_json).expect("parity eval");
        let (min_v, max_v) = bbox(&buf);
        assert!(buf.vertex_count > 20);
        assert!(buf.edge_count > 40);
        assert!(buf.face_count > 20);
        assert!(buf.triangle_count >= buf.face_count * 2);
        assert_buffers_finite(&buf, "canonical chain");

        let buf2 = evaluate_primitive_with_ops(prim_json, ops_json).expect("repeat eval");
        let packed1 = encode_mesh_buffers_packed(&buf);
        let packed2 = encode_mesh_buffers_packed(&buf2);
        assert_eq!(packed1, packed2, "repeated evaluation must be bit-identical");
        assert_eq!(&packed1[0..4], PACKED_MESH_MAGIC);
        assert_eq!(
            u32::from_le_bytes([packed1[4], packed1[5], packed1[6], packed1[7]]),
            PACKED_MESH_VERSION
        );
        // Packed binary avoids JSON-array overhead: size is bounded and exact vs payload.
        let expected_len = 4 + 4 + 4 * 4 + 12 * 4
            + 4 * (buf.positions.len()
                + buf.normals.len()
                + buf.uvs.len()
                + buf.indices.len()
                + buf.tri_face_ids.len()
                + buf.control_vertices.len()
                + buf.edge_segments.len()
                + buf.edge_vertex_pairs.len()
                + buf.face_centers.len()
                + buf.face_normals.len()
                + buf.face_vert_offsets.len()
                + buf.face_vert_indices.len());
        assert_eq!(packed1.len(), expected_len);

        // Print canonical parity numbers for cross-check against TS test
        println!(
            "PARITY v={} e={} f={} t={} min={:?} max={:?}",
            buf.vertex_count, buf.edge_count, buf.face_count, buf.triangle_count, min_v, max_v
        );
    }

    #[test]
    fn malformed_json_inputs_return_errors_instead_of_panicking() {
        assert!(matches!(
            evaluate_primitive_with_ops("{", "[]"),
            Err(MeshKernelError::InvalidPrimitiveJson(_))
        ));
        assert!(matches!(
            evaluate_primitive_with_ops(r#"{"type":"box","params":{}}"#, "{"),
            Err(MeshKernelError::InvalidOpsJson(_))
        ));
        let _unused: BTreeSet<u32> = BTreeSet::new();
    }

    #[test]
    fn out_of_range_op_ids_are_ignored_without_panicking() {
        let mut mesh = EditableMesh::from_primitive(&unit_box_spec()).expect("box");
        let verts_before = mesh.vertices.len();
        let faces_before = mesh.faces.len();
        assert!(mesh.extrude_faces(&[999], 0.5).is_ok());
        assert!(mesh.inset_faces(&[999], 0.25, 0.05).is_ok());
        assert!(mesh.bevel_edges(&[999], 0.12).is_ok());
        assert!(mesh
            .move_vertices(&[999], [0.1, 0.2, 0.3])
            .is_ok());
        assert_eq!(mesh.vertices.len(), verts_before);
        assert_eq!(mesh.faces.len(), faces_before);
    }

    #[test]
    fn malformed_internal_mesh_indices_return_explicit_errors() {
        let malformed = || EditableMesh {
            vertices: vec![[0.0, 0.0, 0.0]; 3],
            faces: vec![vec![0, 1, 2], vec![0, 1, 9]],
        };

        let mut bevel_mesh = malformed();
        assert!(matches!(
            bevel_mesh.bevel_edges(&[0], 0.12),
            Err(MeshKernelError::InvalidOp { .. })
        ));

        let mut inset_mesh = malformed();
        assert!(matches!(
            inset_mesh.inset_faces(&[1], 0.25, 0.05),
            Err(MeshKernelError::InvalidOp { .. })
        ));

        let mut subdivide_mesh = malformed();
        assert!(matches!(
            subdivide_mesh.subdivide(1, true),
            Err(MeshKernelError::InvalidOp { .. })
        ));
    }
}
