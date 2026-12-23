//! TESSERA Phase 2 Rust WASM Mesh Editing Kernel.
//!
//! Supports deterministic replay of `MeshOp` stacks (`extrude_faces`, `inset_faces`,
//! `bevel_edges`, Catmull-Clark `subdivide`, `move_vertices`) on all 7 studio primitives.

pub mod mesh;

pub use mesh::{EditableMesh, EvaluatedMeshBuffers, MeshOp, PrimitiveInput, AUTO_SMOOTH_COS};

use thiserror::Error;
use wasm_bindgen::prelude::*;

#[derive(Debug, Error)]
pub enum MeshKernelError {
    #[error("failed to parse primitive JSON: {0}")]
    InvalidPrimitiveJson(String),
    #[error("failed to parse mesh ops JSON: {0}")]
    InvalidOpsJson(String),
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

    let mut mesh = EditableMesh::from_primitive(&spec);
    mesh.apply_ops(&ops);
    Ok(mesh.triangulate_to_buffers())
}

/// Browser WASM entrypoint (`wasm-pack build --target web`).
#[wasm_bindgen]
pub fn evaluate_mesh_ops_wasm(primitive_json: &str, ops_json: &str) -> Result<JsValue, JsValue> {
    let buffers = evaluate_primitive_with_ops(primitive_json, ops_json)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_wasm_bindgen::to_value(&buffers).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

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
        for chunk in buf.control_vertices.chunks_exact(3) {
            for i in 0..3 {
                min_v[i] = min_v[i].min(chunk[i]);
                max_v[i] = max_v[i].max(chunk[i]);
            }
        }
        (min_v, max_v)
    }

    #[test]
    fn builds_all_seven_primitives_with_valid_buffers() {
        for kind in [
            "box", "sphere", "cylinder", "cone", "torus", "plane", "capsule",
        ] {
            let spec = PrimitiveInput {
                kind: kind.to_string(),
                params: BTreeMap::new(),
            };
            let buf = EditableMesh::from_primitive(&spec).triangulate_to_buffers();
            assert!(buf.vertex_count > 0, "{kind} vertex_count");
            assert!(buf.edge_count > 0, "{kind} edge_count");
            assert!(buf.face_count > 0, "{kind} face_count");
            assert!(buf.triangle_count > 0, "{kind} triangle_count");
            assert_eq!(buf.positions.len(), buf.normals.len());
            assert_eq!(buf.tri_face_ids.len(), buf.triangle_count as usize);
        }
    }

    #[test]
    fn extrude_single_and_multiple_faces() {
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec());
        m1.extrude_faces(&[0], 0.5);
        assert_eq!(m1.vertices.len(), 12);
        assert_eq!(m1.faces.len(), 10);

        let mut m2 = EditableMesh::from_primitive(&unit_box_spec());
        m2.extrude_faces(&[0, 2], 0.3);
        assert_eq!(m2.vertices.len(), 14); // 6 unique verts duplicated
        assert_eq!(m2.faces.len(), 12); // 6 original + 6 boundary quads
    }

    #[test]
    fn inset_face_creates_border_quads() {
        let mut m = EditableMesh::from_primitive(&unit_box_spec());
        m.inset_faces(&[0], 0.25, 0.05);
        assert_eq!(m.vertices.len(), 12);
        assert_eq!(m.faces.len(), 10);
    }

    #[test]
    fn bevel_edges_one_four_and_twelve_cube_edges() {
        // 1 edge (top-front edge of box)
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec());
        let edges = m1.extract_edges();
        let top_front_id = edges.iter().position(|&e| e == (4, 5)).unwrap() as u32;
        m1.bevel_edges(&[top_front_id], 0.12);
        assert_eq!(m1.vertices.len(), 10);
        assert_eq!(m1.faces.len(), 7);

        // 4-edge top face loop
        let mut m4 = EditableMesh::from_primitive(&unit_box_spec());
        let top_loop: Vec<u32> = [(4, 5), (5, 6), (6, 7), (4, 7)]
            .iter()
            .map(|target| edges.iter().position(|e| e == target).unwrap() as u32)
            .collect();
        m4.bevel_edges(&top_loop, 0.12);
        assert_eq!(m4.vertices.len(), 12);
        assert_eq!(m4.faces.len(), 10);

        // All 12 cube edges
        let mut m12 = EditableMesh::from_primitive(&unit_box_spec());
        let all_ids: Vec<u32> = (0..12).collect();
        m12.bevel_edges(&all_ids, 0.12);
        assert_eq!(m12.vertices.len(), 24);
        assert_eq!(m12.faces.len(), 26);
    }

    #[test]
    fn subdivide_levels_one_and_two() {
        let mut m1 = EditableMesh::from_primitive(&unit_box_spec());
        m1.subdivide(1, true);
        assert_eq!(m1.faces.len(), 24);
        assert_eq!(m1.vertices.len(), 26);

        let mut m2 = EditableMesh::from_primitive(&unit_box_spec());
        m2.subdivide(2, true);
        assert_eq!(m2.faces.len(), 96);
        assert_eq!(m2.vertices.len(), 98);
    }

    #[test]
    fn move_vertices_translates_selected_vertices() {
        let mut m = EditableMesh::from_primitive(&unit_box_spec());
        let before = m.vertices[4];
        m.move_vertices(&[4, 5], [0.0, 0.25, 0.0]);
        assert!((m.vertices[4][1] - (before[1] + 0.25)).abs() < 1e-6);
        assert!((m.vertices[0][1] + 0.5).abs() < 1e-6);
    }

    #[test]
    fn canonical_chained_parity_sequence() {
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
        // Print canonical parity numbers for cross-check against TS test
        println!(
            "PARITY v={} e={} f={} t={} min={:?} max={:?}",
            buf.vertex_count, buf.edge_count, buf.face_count, buf.triangle_count, min_v, max_v
        );
    }
}
