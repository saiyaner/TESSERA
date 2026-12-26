//! Deterministic polygon/quad mesh topology engine for Phase 2 Edit Mode.
//!
//! Designed for exact 1:1 parity with `apps/web/src/sync/meshKernelTs.ts`.
//! Geometry math is performed in `f64` internally (matching JavaScript numbers
//! and avoiding `f32` rounding drift) and converted to `f32` buffers only at
//! triangulation/export time.

use crate::MeshKernelError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f64::consts::PI;

/// Cosine of 42° used for crease-angle auto-smooth vertex normals.
pub const AUTO_SMOOTH_COS: f32 = 0.743_144_8;
const AUTO_SMOOTH_COS_F64: f64 = 0.743_144_8;

/// Tolerance for dominant box-projection axis selection in UV output,
/// matching `UV_AXIS_EPS` in `apps/web/src/sync/meshKernelTs.ts`.
const UV_AXIS_EPS: f64 = 1e-9;

/// Shared safety bounds enforced by both the Rust WASM kernel and TS fallback.
pub const MAX_SEGMENTS: u32 = 256;
pub const MAX_OPS: usize = 64;
pub const MAX_VERTS: usize = 100_000;
pub const MAX_FACES: usize = 100_000;
/// Maximum primitive dimension / MeshOp scalar magnitude to keep math finite in f32 output.
pub const MAX_DIMENSION: f64 = 1_000_000.0;
const MAX_ID_COUNT: usize = MAX_VERTS * 4;

type Vec3 = [f64; 3];

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrimitiveInput {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MeshOp {
    ExtrudeFaces {
        face_ids: Vec<u32>,
        distance: f64,
    },
    InsetFaces {
        face_ids: Vec<u32>,
        amount: f64,
        #[serde(default)]
        depth: f64,
    },
    BevelEdges {
        edge_ids: Vec<u32>,
        offset: f64,
    },
    Subdivide {
        #[serde(default = "default_one")]
        levels: u32,
        #[serde(default = "default_true")]
        smooth: bool,
    },
    MoveVertices {
        vertex_ids: Vec<u32>,
        delta: [f64; 3],
    },
}

fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluatedMeshBuffers {
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
    pub uvs: Vec<f32>,
    pub indices: Vec<u32>,
    pub tri_face_ids: Vec<u32>,
    pub control_vertices: Vec<f32>,
    pub edge_segments: Vec<f32>,
    pub edge_vertex_pairs: Vec<u32>,
    pub face_centers: Vec<f32>,
    pub face_normals: Vec<f32>,
    pub face_vert_offsets: Vec<u32>,
    pub face_vert_indices: Vec<u32>,
    pub vertex_count: u32,
    pub edge_count: u32,
    pub face_count: u32,
    pub triangle_count: u32,
}

#[derive(Debug, Clone)]
pub struct EditableMesh {
    pub vertices: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
}

/// Packs two 32-bit ids into one `u64` so pair-keyed maps avoid tuple hashing
/// while preserving lexicographic `(a, b)` ordering for sorted collections.
#[inline]
fn pack_pair(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | (b as u64)
}

#[inline]
fn unpack_pair(key: u64) -> (u32, u32) {
    ((key >> 32) as u32, key as u32)
}

#[inline]
fn canon_key(a: u32, b: u32) -> u64 {
    if a <= b {
        pack_pair(a, b)
    } else {
        pack_pair(b, a)
    }
}

#[inline]
fn add3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn lerp3(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn dot3(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3(v: Vec3, fallback: Vec3) -> Vec3 {
    let len_sq = dot3(v, v);
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = 1.0 / len_sq.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

/// JavaScript `Math.round` semantics (ties round toward +∞), matching TS parity.
#[inline]
fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

fn param_num(params: &BTreeMap<String, f64>, key: &str, fallback: f64, min: f64) -> f64 {
    match params.get(key) {
        Some(v) if v.is_finite() => v.clamp(min, MAX_DIMENSION),
        _ => fallback,
    }
}

fn param_u32(params: &BTreeMap<String, f64>, key: &str, fallback: u32, min: u32) -> u32 {
    match params.get(key) {
        Some(v) if v.is_finite() => {
            js_round(*v).clamp(min as f64, MAX_SEGMENTS as f64) as u32
        }
        _ => fallback,
    }
}

fn quantize_pos(p: Vec3) -> (i64, i64, i64) {
    (
        js_round(p[0] * 100_000.0) as i64,
        js_round(p[1] * 100_000.0) as i64,
        js_round(p[2] * 100_000.0) as i64,
    )
}

fn check_counts(verts: u64, faces: u64) -> Result<(), MeshKernelError> {
    if verts > MAX_VERTS as u64 || faces > MAX_FACES as u64 {
        Err(MeshKernelError::BudgetExceeded {
            detail: format!(
                "mesh requires {verts} vertices and {faces} faces (limits: {MAX_VERTS} vertices, {MAX_FACES} faces)"
            ),
        })
    } else {
        Ok(())
    }
}

fn ensure_room(
    cur_verts: usize,
    add_verts: usize,
    cur_faces: usize,
    add_faces: usize,
) -> Result<(), MeshKernelError> {
    let verts = cur_verts.checked_add(add_verts);
    let faces = cur_faces.checked_add(add_faces);
    match (verts, faces) {
        (Some(v), Some(f)) if v <= MAX_VERTS && f <= MAX_FACES => Ok(()),
        _ => Err(MeshKernelError::BudgetExceeded {
            detail: format!(
                "mesh growth exceeds limits ({MAX_VERTS} vertices, {MAX_FACES} faces)"
            ),
        }),
    }
}

fn push_vertex_checked(
    vertices: &mut Vec<Vec3>,
    p: Vec3,
) -> Result<u32, MeshKernelError> {
    if vertices.len() >= MAX_VERTS {
        return Err(MeshKernelError::BudgetExceeded {
            detail: format!("vertex count exceeds limit of {MAX_VERTS}"),
        });
    }
    let idx = vertices.len() as u32;
    vertices.push(p);
    Ok(idx)
}

fn push_face_checked(
    faces: &mut Vec<Vec<u32>>,
    face: Vec<u32>,
) -> Result<(), MeshKernelError> {
    if faces.len() >= MAX_FACES {
        return Err(MeshKernelError::BudgetExceeded {
            detail: format!("face count exceeds limit of {MAX_FACES}"),
        });
    }
    faces.push(face);
    Ok(())
}

fn dsu_find(parent: &mut [usize], mut x: usize) -> usize {
    loop {
        let Some(&px) = parent.get(x) else {
            return x;
        };
        if px == x {
            return x;
        }
        let Some(&ppx) = parent.get(px) else {
            return x;
        };
        let Some(slot) = parent.get_mut(x) else {
            return x;
        };
        *slot = ppx;
        x = ppx;
    }
}

fn get_or_create_slide(
    vertices: &mut Vec<Vec3>,
    slides: &mut HashMap<u64, u32>,
    v: u32,
    neighbor: u32,
    off: f64,
) -> Result<u32, MeshKernelError> {
    let key = pack_pair(v, neighbor);
    if let Some(&idx) = slides.get(&key) {
        return Ok(idx);
    }
    let Some(&pv) = vertices.get(v as usize) else {
        return Err(MeshKernelError::InvalidOp {
            detail: format!("bevel slide vertex id {v} out of bounds"),
        });
    };
    let Some(&pn) = vertices.get(neighbor as usize) else {
        return Err(MeshKernelError::InvalidOp {
            detail: format!("bevel slide neighbor vertex id {neighbor} out of bounds"),
        });
    };
    let p = lerp3(pv, pn, off);
    let idx = push_vertex_checked(vertices, p)?;
    slides.insert(key, idx);
    Ok(idx)
}

fn orthonormal_basis(n: Vec3) -> (Vec3, Vec3) {
    let ax = n[0].abs();
    let ay = n[1].abs();
    let az = n[2].abs();
    let reference = if ax <= ay && ax <= az {
        [1.0, 0.0, 0.0]
    } else if ay <= az {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let u_axis = normalize3(cross3(reference, n), [1.0, 0.0, 0.0]);
    // v_axis = n × u_axis so that u_axis × v_axis = n (right-handed winding).
    let v_axis = normalize3(cross3(n, u_axis), [0.0, 1.0, 0.0]);
    (u_axis, v_axis)
}

fn validate_scalar(value: f64, name: &str) -> Result<(), MeshKernelError> {
    if !value.is_finite() || value.abs() > MAX_DIMENSION {
        Err(MeshKernelError::InvalidOp {
            detail: format!(
                "{name} must be finite and within ±{MAX_DIMENSION}, got {value}"
            ),
        })
    } else {
        Ok(())
    }
}

fn validate_id_list(ids: &[u32], name: &str) -> Result<(), MeshKernelError> {
    if ids.len() > MAX_ID_COUNT {
        Err(MeshKernelError::InvalidOp {
            detail: format!("{name} length {} exceeds maximum {MAX_ID_COUNT}", ids.len()),
        })
    } else {
        Ok(())
    }
}

fn validate_op(op: &MeshOp) -> Result<(), MeshKernelError> {
    match op {
        MeshOp::ExtrudeFaces {
            face_ids, distance, ..
        } => {
            validate_scalar(*distance, "distance")?;
            validate_id_list(face_ids, "face_ids")
        }
        MeshOp::InsetFaces {
            face_ids,
            amount,
            depth,
        } => {
            validate_scalar(*amount, "amount")?;
            validate_scalar(*depth, "depth")?;
            validate_id_list(face_ids, "face_ids")
        }
        MeshOp::BevelEdges { edge_ids, offset } => {
            validate_scalar(*offset, "offset")?;
            validate_id_list(edge_ids, "edge_ids")
        }
        MeshOp::Subdivide { .. } => Ok(()),
        MeshOp::MoveVertices {
            vertex_ids, delta, ..
        } => {
            for &component in delta {
                validate_scalar(component, "delta")?;
            }
            validate_id_list(vertex_ids, "vertex_ids")
        }
    }
}

impl EditableMesh {
    pub fn from_primitive(spec: &PrimitiveInput) -> Result<Self, MeshKernelError> {
        let p = &spec.params;
        match spec.kind.as_str() {
            "box" => Self::build_box(
                param_num(p, "width", 1.0, 0.01),
                param_num(p, "height", 1.0, 0.01),
                param_num(p, "depth", 1.0, 0.01),
                param_u32(p, "widthSegments", 1, 1),
                param_u32(p, "heightSegments", 1, 1),
                param_u32(p, "depthSegments", 1, 1),
            ),
            "sphere" => Self::build_sphere(
                param_num(p, "radius", 0.6, 0.01),
                param_u32(p, "widthSegments", 32, 6),
                param_u32(p, "heightSegments", 24, 4),
            ),
            "cylinder" => Self::build_cylinder(
                param_num(p, "radiusTop", 0.5, 0.001),
                param_num(p, "radiusBottom", 0.5, 0.001),
                param_num(p, "height", 1.2, 0.01),
                param_u32(p, "radialSegments", 32, 6),
            ),
            "cone" => Self::build_cone(
                param_num(p, "radius", 0.55, 0.01),
                param_num(p, "height", 1.2, 0.01),
                param_u32(p, "radialSegments", 32, 6),
            ),
            "torus" => Self::build_torus(
                param_num(p, "radius", 0.55, 0.01),
                param_num(p, "tube", 0.18, 0.01),
                param_u32(p, "radialSegments", 20, 6),
                param_u32(p, "tubularSegments", 48, 8),
            ),
            "plane" => Self::build_plane(
                param_num(p, "width", 2.0, 0.01),
                param_num(p, "height", 2.0, 0.01),
                param_u32(p, "widthSegments", 1, 1),
                param_u32(p, "heightSegments", 1, 1),
            ),
            "capsule" => Self::build_capsule(
                param_num(p, "radius", 0.35, 0.01),
                param_num(p, "length", 0.8, 0.01),
                param_u32(p, "capSegments", 8, 2),
                param_u32(p, "radialSegments", 20, 6),
            ),
            other => Err(MeshKernelError::UnknownPrimitiveType(other.to_string())),
        }
    }

    fn build_box(
        width: f64,
        height: f64,
        depth: f64,
        ws: u32,
        hs: u32,
        ds: u32,
    ) -> Result<Self, MeshKernelError> {
        let w = ws as u64;
        let h = hs as u64;
        let d = ds as u64;
        let face_count = 2 * (w * h + w * d + d * h);
        let raw_sum = 2 * ((w + 1) * (d + 1) + (w + 1) * (h + 1) + (d + 1) * (h + 1));
        let vert_count = raw_sum - 4 * (w + h + d) - 4;
        check_counts(vert_count, face_count)?;

        let hx = width * 0.5;
        let hy = height * 0.5;
        let hz = depth * 0.5;

        if ws == 1 && hs == 1 && ds == 1 {
            // Canonical 8-vertex, 6-quad box matching exact face ordering:
            // 0:+Y top, 1:-Y bottom, 2:+Z front, 3:-Z back, 4:+X right, 5:-X left
            let vertices = vec![
                [-hx, -hy, hz],  // 0
                [hx, -hy, hz],   // 1
                [hx, -hy, -hz],  // 2
                [-hx, -hy, -hz], // 3
                [-hx, hy, hz],   // 4
                [hx, hy, hz],    // 5
                [hx, hy, -hz],   // 6
                [-hx, hy, -hz],  // 7
            ];
            let faces = vec![
                vec![4, 5, 6, 7], // 0: +Y top
                vec![3, 2, 1, 0], // 1: -Y bottom
                vec![0, 1, 5, 4], // 2: +Z front
                vec![2, 3, 7, 6], // 3: -Z back
                vec![1, 2, 6, 5], // 4: +X right
                vec![3, 0, 4, 7], // 5: -X left
            ];
            return Ok(Self { vertices, faces });
        }

        let mut vertices: Vec<Vec3> = Vec::with_capacity(vert_count as usize);
        let mut faces: Vec<Vec<u32>> = Vec::with_capacity(face_count as usize);
        let mut weld: HashMap<(i64, i64, i64), u32> = HashMap::new();

        let mut get_or_add = |p: Vec3| -> u32 {
            let key = quantize_pos(p);
            if let Some(&idx) = weld.get(&key) {
                idx
            } else {
                let idx = vertices.len() as u32;
                vertices.push(p);
                weld.insert(key, idx);
                idx
            }
        };

        let mut add_grid = |origin: Vec3, u_vec: Vec3, v_vec: Vec3, nu: u32, nv: u32| {
            let mut grid: Vec<Vec<u32>> = Vec::with_capacity((nv + 1) as usize);
            for iy in 0..=nv {
                let tv = iy as f64 / nv as f64;
                let mut row = Vec::with_capacity((nu + 1) as usize);
                for ix in 0..=nu {
                    let tu = ix as f64 / nu as f64;
                    let p = add3(origin, add3(scale3(u_vec, tu), scale3(v_vec, tv)));
                    row.push(get_or_add(p));
                }
                grid.push(row);
            }
            for iy in 0..nv {
                for ix in 0..nu {
                    let (Some(row_a), Some(row_b)) =
                        (grid.get(iy as usize), grid.get((iy + 1) as usize))
                    else {
                        continue;
                    };
                    let (Some(&a), Some(&b), Some(&c), Some(&d)) = (
                        row_a.get(ix as usize),
                        row_a.get((ix + 1) as usize),
                        row_b.get((ix + 1) as usize),
                        row_b.get(ix as usize),
                    ) else {
                        continue;
                    };
                    faces.push(vec![a, b, c, d]);
                }
            }
        };

        // 0:+Y top, 1:-Y bottom, 2:+Z front, 3:-Z back, 4:+X right, 5:-X left
        add_grid([-hx, hy, hz], [width, 0.0, 0.0], [0.0, 0.0, -depth], ws, ds);
        add_grid([-hx, -hy, -hz], [width, 0.0, 0.0], [0.0, 0.0, depth], ws, ds);
        add_grid([-hx, -hy, hz], [width, 0.0, 0.0], [0.0, height, 0.0], ws, hs);
        add_grid([hx, -hy, -hz], [-width, 0.0, 0.0], [0.0, height, 0.0], ws, hs);
        add_grid([hx, -hy, hz], [0.0, 0.0, -depth], [0.0, height, 0.0], ds, hs);
        add_grid([-hx, -hy, -hz], [0.0, 0.0, depth], [0.0, height, 0.0], ds, hs);

        Ok(Self { vertices, faces })
    }

    fn build_plane(
        width: f64,
        height: f64,
        ws: u32,
        hs: u32,
    ) -> Result<Self, MeshKernelError> {
        let vert_count = (ws as u64 + 1) * (hs as u64 + 1);
        let face_count = ws as u64 * hs as u64;
        check_counts(vert_count, face_count)?;

        let hx = width * 0.5;
        let hz = height * 0.5;
        let mut vertices = Vec::with_capacity(vert_count as usize);
        let mut faces = Vec::with_capacity(face_count as usize);

        for iz in 0..=hs {
            let tz = iz as f64 / hs as f64;
            let z = hz - tz * height;
            for ix in 0..=ws {
                let tx = ix as f64 / ws as f64;
                let x = -hx + tx * width;
                vertices.push([x, 0.0, z]);
            }
        }
        let stride = ws + 1;
        for iz in 0..hs {
            for ix in 0..ws {
                let a = iz * stride + ix;
                let b = a + 1;
                let c = (iz + 1) * stride + ix + 1;
                let d = (iz + 1) * stride + ix;
                faces.push(vec![a, b, c, d]);
            }
        }
        Ok(Self { vertices, faces })
    }

    fn build_cylinder(
        radius_top: f64,
        radius_bottom: f64,
        height: f64,
        segs: u32,
    ) -> Result<Self, MeshKernelError> {
        let apex_top = radius_top <= 0.001;
        let seg_count = segs as u64;
        let vert_count = seg_count + if apex_top { 1 } else { seg_count };
        let face_count = seg_count + if apex_top { 1 } else { 2 };
        check_counts(vert_count, face_count)?;

        let hy = height * 0.5;
        let mut vertices = Vec::with_capacity(vert_count as usize);
        let mut faces = Vec::with_capacity(face_count as usize);

        for i in 0..segs {
            let a = (i as f64 / segs as f64) * 2.0 * PI;
            let c = a.cos();
            let s = a.sin();
            vertices.push([radius_bottom * c, -hy, radius_bottom * s]);
        }
        let top_start = segs;
        if apex_top {
            vertices.push([0.0, hy, 0.0]);
        } else {
            for i in 0..segs {
                let a = (i as f64 / segs as f64) * 2.0 * PI;
                let c = a.cos();
                let s = a.sin();
                vertices.push([radius_top * c, hy, radius_top * s]);
            }
        }

        // Side faces (outward CCW when viewed from outside)
        for i in 0..segs {
            let next = (i + 1) % segs;
            if apex_top {
                faces.push(vec![next, i, top_start]);
            } else {
                faces.push(vec![next, i, top_start + i, top_start + next]);
            }
        }

        // Caps
        if !apex_top {
            let top_cap: Vec<u32> = (0..segs).rev().map(|i| top_start + i).collect();
            faces.push(top_cap);
        }
        let bot_cap: Vec<u32> = (0..segs).collect();
        faces.push(bot_cap);

        Ok(Self { vertices, faces })
    }

    fn build_cone(radius: f64, height: f64, segs: u32) -> Result<Self, MeshKernelError> {
        Self::build_cylinder(0.0, radius, height, segs)
    }

    fn build_sphere(
        radius: f64,
        width_segs: u32,
        height_segs: u32,
    ) -> Result<Self, MeshKernelError> {
        let vert_count = 1 + (height_segs as u64 - 1) * width_segs as u64 + 1;
        let face_count = width_segs as u64 * height_segs as u64;
        check_counts(vert_count, face_count)?;

        let mut vertices = Vec::with_capacity(vert_count as usize);
        let mut faces = Vec::with_capacity(face_count as usize);

        let top_pole = 0u32;
        vertices.push([0.0, radius, 0.0]);

        let mut rings: Vec<Vec<u32>> = Vec::with_capacity((height_segs - 1) as usize);
        for iy in 1..height_segs {
            let phi = (iy as f64 / height_segs as f64) * PI;
            let y = radius * phi.cos();
            let ring_r = radius * phi.sin();
            let mut ring = Vec::with_capacity(width_segs as usize);
            for ix in 0..width_segs {
                let theta = (ix as f64 / width_segs as f64) * 2.0 * PI;
                let idx = vertices.len() as u32;
                vertices.push([ring_r * theta.cos(), y, ring_r * theta.sin()]);
                ring.push(idx);
            }
            rings.push(ring);
        }

        let bot_pole = vertices.len() as u32;
        vertices.push([0.0, -radius, 0.0]);

        if let Some(first_ring) = rings.first() {
            for ix in 0..width_segs {
                let next = (ix + 1) % width_segs;
                let (Some(&a), Some(&b)) = (first_ring.get(next as usize), first_ring.get(ix as usize)) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "sphere ring index out of bounds".into(),
                    });
                };
                faces.push(vec![top_pole, a, b]);
            }
        }
        for r in 0..rings.len().saturating_sub(1) {
            let (Some(r0), Some(r1)) = (rings.get(r), rings.get(r + 1)) else {
                return Err(MeshKernelError::InvalidOp {
                    detail: "sphere ring adjacency out of bounds".into(),
                });
            };
            for ix in 0..width_segs {
                let next = (ix + 1) % width_segs;
                let (Some(&a), Some(&b), Some(&c), Some(&d)) = (
                    r0.get(ix as usize),
                    r0.get(next as usize),
                    r1.get(next as usize),
                    r1.get(ix as usize),
                ) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "sphere ring index out of bounds".into(),
                    });
                };
                faces.push(vec![a, b, c, d]);
            }
        }
        if let Some(last_ring) = rings.last() {
            for ix in 0..width_segs {
                let next = (ix + 1) % width_segs;
                let (Some(&a), Some(&b)) = (last_ring.get(ix as usize), last_ring.get(next as usize)) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "sphere ring index out of bounds".into(),
                    });
                };
                faces.push(vec![bot_pole, a, b]);
            }
        }

        Ok(Self { vertices, faces })
    }

    fn build_torus(
        radius: f64,
        tube: f64,
        radial_segs: u32,
        tubular_segs: u32,
    ) -> Result<Self, MeshKernelError> {
        let count = radial_segs as u64 * tubular_segs as u64;
        check_counts(count, count)?;

        let mut vertices = Vec::with_capacity(count as usize);
        let mut faces = Vec::with_capacity(count as usize);

        for i in 0..tubular_segs {
            let u = (i as f64 / tubular_segs as f64) * 2.0 * PI;
            let cu = u.cos();
            let su = u.sin();
            for j in 0..radial_segs {
                let v = (j as f64 / radial_segs as f64) * 2.0 * PI;
                let cv = v.cos();
                let sv = v.sin();
                let r = radius + tube * cv;
                vertices.push([r * cu, tube * sv, r * su]);
            }
        }

        for i in 0..tubular_segs {
            let ni = (i + 1) % tubular_segs;
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                let a = i * radial_segs + j;
                let b = i * radial_segs + nj;
                let c = ni * radial_segs + nj;
                let d = ni * radial_segs + j;
                faces.push(vec![a, b, c, d]);
            }
        }

        Ok(Self { vertices, faces })
    }

    fn build_capsule(
        radius: f64,
        length: f64,
        cap_segs: u32,
        radial_segs: u32,
    ) -> Result<Self, MeshKernelError> {
        let half_len = length * 0.5;
        let cap = cap_segs as u64;
        let radial = radial_segs as u64;
        let vert_count = 1 + 2 * cap * radial + 1;
        let face_count = (2 * cap + 1) * radial;
        check_counts(vert_count, face_count)?;

        let mut vertices = Vec::with_capacity(vert_count as usize);
        let mut faces = Vec::with_capacity(face_count as usize);

        let top_pole = 0u32;
        vertices.push([0.0, half_len + radius, 0.0]);

        let mut rings: Vec<Vec<u32>> = Vec::with_capacity((2 * cap_segs) as usize);
        // Top hemisphere (excluding pole, including equator)
        for i in 1..=cap_segs {
            let phi = (i as f64 / cap_segs as f64) * (PI * 0.5);
            let y = half_len + radius * phi.cos();
            let r = radius * phi.sin();
            let mut ring = Vec::with_capacity(radial_segs as usize);
            for j in 0..radial_segs {
                let theta = (j as f64 / radial_segs as f64) * 2.0 * PI;
                let idx = vertices.len() as u32;
                vertices.push([r * theta.cos(), y, r * theta.sin()]);
                ring.push(idx);
            }
            rings.push(ring);
        }
        // Bottom hemisphere (including equator, excluding pole)
        for i in 0..cap_segs {
            let phi = (PI * 0.5) + (i as f64 / cap_segs as f64) * (PI * 0.5);
            let y = -half_len + radius * phi.cos();
            let r = radius * phi.sin();
            let mut ring = Vec::with_capacity(radial_segs as usize);
            for j in 0..radial_segs {
                let theta = (j as f64 / radial_segs as f64) * 2.0 * PI;
                let idx = vertices.len() as u32;
                vertices.push([r * theta.cos(), y, r * theta.sin()]);
                ring.push(idx);
            }
            rings.push(ring);
        }

        let bot_pole = vertices.len() as u32;
        vertices.push([0.0, -half_len - radius, 0.0]);

        if let Some(first_ring) = rings.first() {
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                let (Some(&a), Some(&b)) = (first_ring.get(nj as usize), first_ring.get(j as usize)) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "capsule ring index out of bounds".into(),
                    });
                };
                faces.push(vec![top_pole, a, b]);
            }
        }
        for r in 0..rings.len().saturating_sub(1) {
            let (Some(r0), Some(r1)) = (rings.get(r), rings.get(r + 1)) else {
                return Err(MeshKernelError::InvalidOp {
                    detail: "capsule ring adjacency out of bounds".into(),
                });
            };
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                let (Some(&a), Some(&b), Some(&c), Some(&d)) = (
                    r0.get(j as usize),
                    r0.get(nj as usize),
                    r1.get(nj as usize),
                    r1.get(j as usize),
                ) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "capsule ring index out of bounds".into(),
                    });
                };
                faces.push(vec![a, b, c, d]);
            }
        }
        if let Some(last_ring) = rings.last() {
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                let (Some(&a), Some(&b)) = (last_ring.get(j as usize), last_ring.get(nj as usize)) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: "capsule ring index out of bounds".into(),
                    });
                };
                faces.push(vec![bot_pole, a, b]);
            }
        }

        Ok(Self { vertices, faces })
    }

    /// Computes canonical lexicographically sorted unique undirected edges.
    pub fn extract_edges(&self) -> Vec<(u32, u32)> {
        let mut set: BTreeSet<u64> = BTreeSet::new();
        let vertex_count = self.vertices.len() as u32;
        for face in &self.faces {
            let k = face.len();
            if k < 2 {
                continue;
            }
            for i in 0..k {
                let (Some(&a), Some(&b)) = (face.get(i), face.get((i + 1) % k)) else {
                    continue;
                };
                if a != b && a < vertex_count && b < vertex_count {
                    set.insert(canon_key(a, b));
                }
            }
        }
        set.into_iter().map(unpack_pair).collect()
    }

    fn face_normal(&self, face: &[u32]) -> Vec3 {
        if face.len() < 3 {
            return [0.0, 1.0, 0.0];
        }
        // Newell's method for robust polygon normals
        let mut n = [0.0_f64; 3];
        let k = face.len();
        for i in 0..k {
            let (Some(&vi), Some(&vj)) = (face.get(i), face.get((i + 1) % k)) else {
                return [0.0, 1.0, 0.0];
            };
            let Some(&curr) = self.vertices.get(vi as usize) else {
                return [0.0, 1.0, 0.0];
            };
            let Some(&next) = self.vertices.get(vj as usize) else {
                return [0.0, 1.0, 0.0];
            };
            n[0] += (curr[1] - next[1]) * (curr[2] + next[2]);
            n[1] += (curr[2] - next[2]) * (curr[0] + next[0]);
            n[2] += (curr[0] - next[0]) * (curr[1] + next[1]);
        }
        normalize3(n, [0.0, 1.0, 0.0])
    }

    fn face_centroid(&self, face: &[u32]) -> Vec3 {
        if face.is_empty() {
            return [0.0, 0.0, 0.0];
        }
        let mut c = [0.0_f64; 3];
        for &vi in face {
            let Some(&p) = self.vertices.get(vi as usize) else {
                return [0.0, 0.0, 0.0];
            };
            c = add3(c, p);
        }
        scale3(c, 1.0 / face.len() as f64)
    }

    fn compact_vertices(&mut self) {
        let mut remap: Vec<Option<u32>> = vec![None; self.vertices.len()];
        let mut new_verts: Vec<Vec3> = Vec::with_capacity(self.vertices.len());
        for face in &mut self.faces {
            for vi in face.iter_mut() {
                let old_idx = *vi as usize;
                let Some(slot) = remap.get_mut(old_idx) else {
                    continue;
                };
                if let Some(new_idx) = *slot {
                    *vi = new_idx;
                } else if let Some(&p) = self.vertices.get(old_idx) {
                    let new_idx = new_verts.len() as u32;
                    new_verts.push(p);
                    *slot = Some(new_idx);
                    *vi = new_idx;
                }
            }
        }
        self.vertices = new_verts;
    }

    pub fn extrude_faces(
        &mut self,
        face_ids: &[u32],
        distance: f64,
    ) -> Result<(), MeshKernelError> {
        validate_scalar(distance, "distance")?;
        let selected: Vec<usize> = face_ids
            .iter()
            .copied()
            .map(|i| i as usize)
            .filter(|&i| i < self.faces.len())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if selected.is_empty() {
            return Ok(());
        }

        let mut avg_n = [0.0_f64; 3];
        let mut directed: HashSet<u64> = HashSet::new();
        let mut corner_ids: HashMap<u64, usize> = HashMap::new();
        let mut corner_vertex: Vec<u32> = Vec::new();
        for &fi in &selected {
            let Some(f) = self.faces.get(fi) else {
                continue;
            };
            avg_n = add3(avg_n, self.face_normal(f));
            let k = f.len();
            for i in 0..k {
                let (Some(&a), Some(&b)) = (f.get(i), f.get((i + 1) % k)) else {
                    continue;
                };
                directed.insert(pack_pair(a, b));
                corner_ids.entry(pack_pair(fi as u32, a)).or_insert_with(|| {
                    let id = corner_vertex.len();
                    corner_vertex.push(a);
                    id
                });
            }
        }

        // Group selected-face corners per vertex across shared selected edges.
        // Faces that touch a vertex but not along a selected edge form separate
        // runs (e.g. two non-adjacent extruded faces meeting at one corner) and
        // must receive distinct new vertices so the extruded walls stay manifold.
        let mut parent: Vec<usize> = (0..corner_vertex.len()).collect();
        let mut edge_first_face: HashMap<u64, usize> = HashMap::new();
        for &fi in &selected {
            let Some(f) = self.faces.get(fi) else {
                continue;
            };
            let k = f.len();
            for i in 0..k {
                let (Some(&a), Some(&b)) = (f.get(i), f.get((i + 1) % k)) else {
                    continue;
                };
                let edge = canon_key(a, b);
                if let Some(&first_fi) = edge_first_face.get(&edge) {
                    if first_fi != fi {
                        for v in [a, b] {
                            let (Some(&ca), Some(&cb)) = (
                                corner_ids.get(&pack_pair(first_fi as u32, v)),
                                corner_ids.get(&pack_pair(fi as u32, v)),
                            ) else {
                                continue;
                            };
                            let ra = dsu_find(&mut parent, ca);
                            let rb = dsu_find(&mut parent, cb);
                            if ra != rb {
                                let (old_root, new_root) = if ra < rb { (rb, ra) } else { (ra, rb) };
                                if let Some(slot) = parent.get_mut(old_root) {
                                    *slot = new_root;
                                }
                            }
                        }
                    }
                } else {
                    edge_first_face.insert(edge, fi);
                }
            }
        }

        let mut boundary_edges: Vec<(u32, u32, usize)> = Vec::new();
        for &fi in &selected {
            let Some(f) = self.faces.get(fi) else {
                continue;
            };
            let k = f.len();
            for i in 0..k {
                let (Some(&a), Some(&b)) = (f.get(i), f.get((i + 1) % k)) else {
                    continue;
                };
                if !directed.contains(&pack_pair(b, a)) {
                    boundary_edges.push((a, b, fi));
                }
            }
        }

        let mut vertex_roots: BTreeMap<u32, BTreeSet<usize>> = BTreeMap::new();
        for (id, &v) in corner_vertex.iter().enumerate() {
            let root = dsu_find(&mut parent, id);
            vertex_roots.entry(v).or_default().insert(root);
        }
        let new_vertex_count: usize = vertex_roots.values().map(BTreeSet::len).sum();
        ensure_room(
            self.vertices.len(),
            new_vertex_count,
            self.faces.len(),
            boundary_edges.len(),
        )?;

        let extrude_dir = normalize3(avg_n, [0.0, 1.0, 0.0]);
        let offset_vec = scale3(extrude_dir, distance);

        let mut root_to_new: HashMap<usize, u32> = HashMap::new();
        for (&v, roots) in &vertex_roots {
            let Some(&base) = self.vertices.get(v as usize) else {
                return Err(MeshKernelError::InvalidOp {
                    detail: format!("extrude vertex id {v} out of bounds"),
                });
            };
            for &root in roots {
                let new_idx = self.vertices.len() as u32;
                let p = add3(base, offset_vec);
                self.vertices.push(p);
                root_to_new.insert(root, new_idx);
            }
        }

        let mut corner_new: Vec<u32> = vec![0; corner_vertex.len()];
        for (id, slot) in corner_new.iter_mut().enumerate() {
            let root = dsu_find(&mut parent, id);
            let Some(&new_idx) = root_to_new.get(&root) else {
                return Err(MeshKernelError::InvalidOp {
                    detail: format!("extrude corner root {root} has no mapped vertex"),
                });
            };
            *slot = new_idx;
        }

        for &fi in &selected {
            let Some(f) = self.faces.get_mut(fi) else {
                continue;
            };
            for vi in f.iter_mut() {
                let Some(&id) = corner_ids.get(&pack_pair(fi as u32, *vi)) else {
                    continue;
                };
                let Some(&new_idx) = corner_new.get(id) else {
                    continue;
                };
                *vi = new_idx;
            }
        }

        for (a, b, fi) in boundary_edges {
            let (Some(&ca), Some(&cb)) = (
                corner_ids.get(&pack_pair(fi as u32, a)),
                corner_ids.get(&pack_pair(fi as u32, b)),
            ) else {
                continue;
            };
            let (Some(&ma), Some(&mb)) = (corner_new.get(ca), corner_new.get(cb)) else {
                continue;
            };
            self.faces.push(vec![a, b, mb, ma]);
        }
        Ok(())
    }

    pub fn inset_faces(
        &mut self,
        face_ids: &[u32],
        amount: f64,
        depth: f64,
    ) -> Result<(), MeshKernelError> {
        validate_scalar(amount, "amount")?;
        validate_scalar(depth, "depth")?;
        let amt = amount.clamp(0.02, 0.95);
        let selected: Vec<usize> = face_ids
            .iter()
            .copied()
            .map(|i| i as usize)
            .filter(|&i| i < self.faces.len())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if selected.is_empty() {
            return Ok(());
        }

        let mut add_verts = 0usize;
        let mut add_faces = 0usize;
        for &fi in &selected {
            let Some(face) = self.faces.get(fi) else {
                continue;
            };
            let k = face.len();
            if k >= 3 {
                add_verts = add_verts.checked_add(k).ok_or_else(|| {
                    MeshKernelError::BudgetExceeded {
                        detail: "inset vertex growth overflow".into(),
                    }
                })?;
                add_faces = add_faces.checked_add(k).ok_or_else(|| {
                    MeshKernelError::BudgetExceeded {
                        detail: "inset face growth overflow".into(),
                    }
                })?;
            }
        }
        ensure_room(
            self.vertices.len(),
            add_verts,
            self.faces.len(),
            add_faces,
        )?;

        for fi in selected {
            let Some(orig_face) = self.faces.get(fi).cloned() else {
                continue;
            };
            let k = orig_face.len();
            if k < 3 {
                continue;
            }
            let center = self.face_centroid(&orig_face);
            let normal = self.face_normal(&orig_face);
            let depth_vec = scale3(normal, depth);

            let mut inner_verts = Vec::with_capacity(k);
            for &vi in &orig_face {
                let Some(&base) = self.vertices.get(vi as usize) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: format!("inset vertex id {vi} out of bounds"),
                    });
                };
                let p = add3(lerp3(base, center, amt), depth_vec);
                let new_idx = self.vertices.len() as u32;
                self.vertices.push(p);
                inner_verts.push(new_idx);
            }

            for i in 0..k {
                let next = (i + 1) % k;
                let (Some(&a), Some(&b), Some(&c), Some(&d)) = (
                    orig_face.get(i),
                    orig_face.get(next),
                    inner_verts.get(next),
                    inner_verts.get(i),
                ) else {
                    continue;
                };
                self.faces.push(vec![a, b, c, d]);
            }
            if let Some(slot) = self.faces.get_mut(fi) {
                *slot = inner_verts;
            }
        }
        Ok(())
    }

    pub fn bevel_edges(
        &mut self,
        edge_ids: &[u32],
        offset: f64,
    ) -> Result<(), MeshKernelError> {
        validate_scalar(offset, "offset")?;
        let off = offset.clamp(0.01, 0.45);
        let all_edges = self.extract_edges();
        let selected_edges: BTreeSet<u64> = edge_ids
            .iter()
            .copied()
            .filter_map(|eid| all_edges.get(eid as usize).copied())
            .map(|(a, b)| canon_key(a, b))
            .collect();
        if selected_edges.is_empty() {
            return Ok(());
        }

        let mut touched_verts: BTreeSet<u32> = BTreeSet::new();
        for &ek in &selected_edges {
            let (a, b) = unpack_pair(ek);
            touched_verts.insert(a);
            touched_verts.insert(b);
        }

        let mut directed_to_face: HashMap<u64, usize> = HashMap::new();
        let mut vert_faces: HashMap<u32, Vec<usize>> = HashMap::new();
        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            for i in 0..k {
                let (Some(&a), Some(&b)) = (face.get(i), face.get((i + 1) % k)) else {
                    continue;
                };
                directed_to_face.insert(pack_pair(a, b), fi);
                if touched_verts.contains(&a) {
                    vert_faces.entry(a).or_default().push(fi);
                }
            }
        }

        // Pass 1: create slide vertices along every unselected incident edge of
        // every touched vertex. Having a slide on each unselected edge lets the
        // corner fan stay watertight for arbitrary vertex valence.
        let mut slide_verts: HashMap<u64, u32> = HashMap::new(); // keyed (v, neighbor)
        for face in &self.faces {
            let k = face.len();
            if k < 3 {
                continue;
            }
            for i in 0..k {
                let Some(&v) = face.get(i) else {
                    continue;
                };
                if !touched_verts.contains(&v) {
                    continue;
                }
                let Some(&prev) = face.get((i + k - 1) % k) else {
                    continue;
                };
                let Some(&next) = face.get((i + 1) % k) else {
                    continue;
                };
                let prev_sel = selected_edges.contains(&canon_key(prev, v));
                let next_sel = selected_edges.contains(&canon_key(v, next));
                if !prev_sel && prev != v {
                    let _ = get_or_create_slide(
                        &mut self.vertices,
                        &mut slide_verts,
                        v,
                        prev,
                        off,
                    )?;
                }
                if !next_sel && next != v {
                    let _ = get_or_create_slide(
                        &mut self.vertices,
                        &mut slide_verts,
                        v,
                        next,
                        off,
                    )?;
                }
            }
        }

        // Pass 2: build updated face corner lists and record corner_map[(face_idx, v)].
        let mut corner_map: HashMap<u64, u32> = HashMap::new();
        let mut corner_fan_seq: HashMap<u64, (u32, Option<u32>)> = HashMap::new();
        let mut corner_next: HashMap<u64, u32> = HashMap::new();
        let mut fan_corners: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut new_faces: Vec<Vec<u32>> = Vec::with_capacity(self.faces.len().min(MAX_FACES));

        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            let mut next_ring: Vec<u32> = Vec::with_capacity(k + 2);
            for i in 0..k {
                let Some(&v) = face.get(i) else {
                    continue;
                };
                if !touched_verts.contains(&v) {
                    next_ring.push(v);
                    continue;
                }
                let Some(&prev) = face.get((i + k - 1) % k) else {
                    continue;
                };
                let Some(&next) = face.get((i + 1) % k) else {
                    continue;
                };
                let prev_sel = selected_edges.contains(&canon_key(prev, v));
                let next_sel = selected_edges.contains(&canon_key(v, next));
                let corner_key = pack_pair(fi as u32, v);

                let (seq_first, seq_second) = if prev_sel && next_sel {
                    let (Some(&pv), Some(&p_prev), Some(&p_next)) = (
                        self.vertices.get(v as usize),
                        self.vertices.get(prev as usize),
                        self.vertices.get(next as usize),
                    ) else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: format!("bevel vertex id out of bounds at face corner {v}"),
                        });
                    };
                    let p = add3(
                        pv,
                        scale3(add3(sub3(p_prev, pv), sub3(p_next, pv)), off),
                    );
                    let idx = push_vertex_checked(&mut self.vertices, p)?;
                    corner_map.insert(corner_key, idx);
                    fan_corners.entry(v).or_default().push(idx);
                    next_ring.push(idx);
                    (idx, None)
                } else if prev_sel {
                    let idx = get_or_create_slide(
                        &mut self.vertices,
                        &mut slide_verts,
                        v,
                        next,
                        off,
                    )?;
                    corner_map.insert(corner_key, idx);
                    next_ring.push(idx);
                    (idx, None)
                } else if next_sel {
                    let idx = get_or_create_slide(
                        &mut self.vertices,
                        &mut slide_verts,
                        v,
                        prev,
                        off,
                    )?;
                    corner_map.insert(corner_key, idx);
                    next_ring.push(idx);
                    (idx, None)
                } else {
                    let s_prev = if prev != v {
                        Some(get_or_create_slide(
                            &mut self.vertices,
                            &mut slide_verts,
                            v,
                            prev,
                            off,
                        )?)
                    } else {
                        None
                    };
                    let s_next = if next != v {
                        Some(get_or_create_slide(
                            &mut self.vertices,
                            &mut slide_verts,
                            v,
                            next,
                            off,
                        )?)
                    } else {
                        None
                    };
                    match (s_prev, s_next) {
                        (Some(a), Some(b)) => {
                            next_ring.push(a);
                            if b != a {
                                next_ring.push(b);
                            }
                            corner_map.insert(corner_key, a);
                            (a, if b != a { Some(b) } else { None })
                        }
                        (Some(a), None) => {
                            next_ring.push(a);
                            corner_map.insert(corner_key, a);
                            (a, None)
                        }
                        (None, Some(b)) => {
                            next_ring.push(b);
                            corner_map.insert(corner_key, b);
                            (b, None)
                        }
                        (None, None) => {
                            next_ring.push(v);
                            corner_map.insert(corner_key, v);
                            (v, None)
                        }
                    }
                };
                corner_fan_seq.insert(corner_key, (seq_first, seq_second));
                corner_next.insert(corner_key, next);
            }
            push_face_checked(&mut new_faces, next_ring)?;
        }

        // Pass 3: emit bevel quad for each selected edge having both directed half-edge faces
        for &ek in &selected_edges {
            let (u, v) = unpack_pair(ek);
            let Some(&f_uv) = directed_to_face.get(&pack_pair(u, v)) else {
                continue;
            };
            let Some(&f_vu) = directed_to_face.get(&pack_pair(v, u)) else {
                continue;
            };
            let Some(&c_vu_u) = corner_map.get(&pack_pair(f_vu as u32, u)) else {
                continue;
            };
            let Some(&c_vu_v) = corner_map.get(&pack_pair(f_vu as u32, v)) else {
                continue;
            };
            let Some(&c_uv_v) = corner_map.get(&pack_pair(f_uv as u32, v)) else {
                continue;
            };
            let Some(&c_uv_u) = corner_map.get(&pack_pair(f_uv as u32, u)) else {
                continue;
            };
            push_face_checked(&mut new_faces, vec![c_vu_u, c_vu_v, c_uv_v, c_uv_u])?;
        }

        // Pass 4: emit cyclic corner fan polygon at every touched vertex whose
        // offset vertices form a non-degenerate ring (>= 3 unique vertices).
        let mut fan_vertices: HashMap<u32, BTreeSet<u32>> = HashMap::new();
        for (&key, &idx) in &slide_verts {
            let (v, _) = unpack_pair(key);
            fan_vertices.entry(v).or_default().insert(idx);
        }
        for (v, list) in &fan_corners {
            let set = fan_vertices.entry(*v).or_default();
            for &idx in list {
                set.insert(idx);
            }
        }

        for &v in &touched_verts {
            let Some(fan) = fan_vertices.get(&v) else {
                continue;
            };
            if fan.len() < 3 {
                continue;
            }

            // Prefer the topological cyclic order of incident faces around v so
            // the fan stays watertight even when vertex edits fold local geometry
            // (geometric angle sorting can disagree with face connectivity).
            let mut topological: Option<Vec<u32>> = None;
            if let Some(incident) = vert_faces.get(&v) {
                let incident_unique: BTreeSet<usize> = incident.iter().copied().collect();
                if let Some(&start_fi) = incident_unique.iter().next() {
                    let mut visited: BTreeSet<usize> = BTreeSet::new();
                    let mut sequence: Vec<u32> = Vec::new();
                    let mut fi = start_fi;
                    let mut complete = true;
                    loop {
                        if !visited.insert(fi) {
                            complete = false;
                            break;
                        }
                        let corner_key = pack_pair(fi as u32, v);
                        let Some(&(first, second)) = corner_fan_seq.get(&corner_key) else {
                            complete = false;
                            break;
                        };
                        sequence.push(first);
                        if let Some(second_idx) = second {
                            sequence.push(second_idx);
                        }
                        let Some(&next_v) = corner_next.get(&corner_key) else {
                            complete = false;
                            break;
                        };
                        let Some(&next_face) = directed_to_face.get(&pack_pair(next_v, v)) else {
                            complete = false;
                            break;
                        };
                        if next_face == start_fi {
                            break;
                        }
                        fi = next_face;
                    }
                    if complete && visited.len() == incident_unique.len() {
                        let mut deduped: Vec<u32> = Vec::with_capacity(sequence.len());
                        for idx in sequence {
                            if deduped.last().copied() != Some(idx) {
                                deduped.push(idx);
                            }
                        }
                        if deduped.len() > 1 && deduped.first() == deduped.last() {
                            deduped.pop();
                        }
                        // Walk order follows outgoing half-edges; reverse for
                        // consistent winding against the adjacent faces/quads.
                        deduped.reverse();
                        if deduped.len() == fan.len() {
                            let deduped_set: BTreeSet<u32> =
                                deduped.iter().copied().collect();
                            if deduped_set.len() == fan.len() && &deduped_set == fan {
                                topological = Some(deduped);
                            }
                        }
                    }
                }
            }

            if let Some(ordered) = topological {
                push_face_checked(&mut new_faces, ordered)?;
                continue;
            }

            let mut avg_n = [0.0_f64; 3];
            if let Some(incident) = vert_faces.get(&v) {
                for &fi in incident {
                    if let Some(face) = self.faces.get(fi) {
                        avg_n = add3(avg_n, self.face_normal(face));
                    }
                }
            }
            let expected = normalize3(avg_n, [0.0, 1.0, 0.0]);
            let (u_axis, v_axis) = orthonormal_basis(expected);
            let Some(&pv) = self.vertices.get(v as usize) else {
                continue;
            };

            let mut items: Vec<(f64, f64, u32)> = Vec::with_capacity(fan.len());
            for &idx in fan {
                let Some(&p) = self.vertices.get(idx as usize) else {
                    continue;
                };
                let d = sub3(p, pv);
                let angle = dot3(d, v_axis).atan2(dot3(d, u_axis));
                items.push((angle, dot3(d, d), idx));
            }
            if items.len() < 3 {
                continue;
            }
            items.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let mut ordered: Vec<u32> = items.into_iter().map(|t| t.2).collect();
            let actual = self.face_normal(&ordered);
            if dot3(actual, expected) < 0.0 {
                ordered.reverse();
            }
            push_face_checked(&mut new_faces, ordered)?;
        }

        self.faces = new_faces;
        self.compact_vertices();
        Ok(())
    }

    pub fn subdivide(
        &mut self,
        levels: u32,
        smooth: bool,
    ) -> Result<(), MeshKernelError> {
        let clamped_levels = levels.clamp(1, 3);
        for _ in 0..clamped_levels {
            let orig_v_count = self.vertices.len();
            let orig_f_count = self.faces.len();

            // Face points
            let face_points: Vec<Vec3> =
                self.faces.iter().map(|f| self.face_centroid(f)).collect();

            // Edge adjacency: canon edge key -> incident face indices
            let mut edge_faces: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
            let mut vert_faces: Vec<Vec<usize>> = if smooth {
                vec![Vec::new(); orig_v_count]
            } else {
                Vec::new()
            };
            let mut vert_edges: Vec<BTreeSet<u64>> = if smooth {
                vec![BTreeSet::new(); orig_v_count]
            } else {
                Vec::new()
            };

            for (fi, face) in self.faces.iter().enumerate() {
                let k = face.len();
                for i in 0..k {
                    let (Some(&a), Some(&b)) = (face.get(i), face.get((i + 1) % k)) else {
                        continue;
                    };
                    let e = canon_key(a, b);
                    edge_faces.entry(e).or_default().push(fi);
                    if let Some(list) = vert_faces.get_mut(a as usize) {
                        list.push(fi);
                    }
                    if let Some(set) = vert_edges.get_mut(a as usize) {
                        set.insert(e);
                    }
                    if let Some(set) = vert_edges.get_mut(b as usize) {
                        set.insert(e);
                    }
                }
            }

            let new_vert_count = orig_v_count
                .checked_add(orig_f_count)
                .and_then(|v| v.checked_add(edge_faces.len()))
                .ok_or_else(|| MeshKernelError::BudgetExceeded {
                    detail: "subdivide vertex growth overflow".into(),
                })?;
            let new_face_count = self.faces.iter().try_fold(0usize, |acc, face| {
                acc.checked_add(face.len())
            })
            .ok_or_else(|| MeshKernelError::BudgetExceeded {
                detail: "subdivide face growth overflow".into(),
            })?;
            if new_vert_count > MAX_VERTS || new_face_count > MAX_FACES {
                return Err(MeshKernelError::BudgetExceeded {
                    detail: format!(
                        "subdivide requires {new_vert_count} vertices and {new_face_count} faces (limits: {MAX_VERTS} vertices, {MAX_FACES} faces)"
                    ),
                });
            }

            let mut new_verts: Vec<Vec3> = Vec::with_capacity(new_vert_count);

            // Updated original vertices V'
            for v in 0..orig_v_count {
                let Some(&pos) = self.vertices.get(v) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: format!("subdivide vertex id {v} out of bounds"),
                    });
                };
                if !smooth {
                    new_verts.push(pos);
                    continue;
                }
                let Some(edges_v) = vert_edges.get(v) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: format!("subdivide edge adjacency missing for vertex {v}"),
                    });
                };
                let mut boundary_neighbors: Vec<u32> = edges_v
                    .iter()
                    .filter(|e| edge_faces.get(*e).is_some_and(|fs| fs.len() == 1))
                    .map(|&key| {
                        let (a, b) = unpack_pair(key);
                        if a == v as u32 {
                            b
                        } else {
                            a
                        }
                    })
                    .collect();
                boundary_neighbors.sort_unstable();

                if !boundary_neighbors.is_empty() {
                    if boundary_neighbors.len() >= 2 {
                        let (Some(&p1_id), Some(&p2_id)) =
                            (boundary_neighbors.first(), boundary_neighbors.get(1))
                        else {
                            return Err(MeshKernelError::InvalidOp {
                                detail: "subdivide boundary neighbor out of bounds".into(),
                            });
                        };
                        let (Some(&p1), Some(&p2)) = (
                            self.vertices.get(p1_id as usize),
                            self.vertices.get(p2_id as usize),
                        ) else {
                            return Err(MeshKernelError::InvalidOp {
                                detail: "subdivide boundary neighbor vertex out of bounds".into(),
                            });
                        };
                        new_verts.push([
                            (6.0 * pos[0] + p1[0] + p2[0]) / 8.0,
                            (6.0 * pos[1] + p1[1] + p2[1]) / 8.0,
                            (6.0 * pos[2] + p1[2] + p2[2]) / 8.0,
                        ]);
                    } else {
                        new_verts.push(pos);
                    }
                    continue;
                }

                let Some(faces_v) = vert_faces.get(v) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: format!("subdivide face adjacency missing for vertex {v}"),
                    });
                };
                let n = edges_v.len() as f64;
                let f_count = faces_v.len() as f64;
                if n < 3.0 || f_count < 1.0 {
                    new_verts.push(pos);
                    continue;
                }
                let mut f_avg = [0.0_f64; 3];
                for &fi in faces_v {
                    let Some(&fp) = face_points.get(fi) else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: format!("subdivide face point {fi} out of bounds"),
                        });
                    };
                    f_avg = add3(f_avg, fp);
                }
                f_avg = scale3(f_avg, 1.0 / f_count);

                let mut r_avg = [0.0_f64; 3];
                for &key in edges_v {
                    let (a, b) = unpack_pair(key);
                    let (Some(&pa), Some(&pb)) = (
                        self.vertices.get(a as usize),
                        self.vertices.get(b as usize),
                    ) else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: format!("subdivide edge ({a}, {b}) references missing vertex"),
                        });
                    };
                    let mid = lerp3(pa, pb, 0.5);
                    r_avg = add3(r_avg, mid);
                }
                r_avg = scale3(r_avg, 1.0 / n);

                new_verts.push([
                    (f_avg[0] + 2.0 * r_avg[0] + (n - 3.0) * pos[0]) / n,
                    (f_avg[1] + 2.0 * r_avg[1] + (n - 3.0) * pos[1]) / n,
                    (f_avg[2] + 2.0 * r_avg[2] + (n - 3.0) * pos[2]) / n,
                ]);
            }

            // Face point vertex indices
            let fp_start = new_verts.len() as u32;
            new_verts.extend_from_slice(&face_points);

            // Edge point vertex indices (BTreeMap iteration is deterministic)
            let mut ep_map: HashMap<u64, u32> = HashMap::new();
            for (&key, fs) in &edge_faces {
                let (a, b) = unpack_pair(key);
                let (Some(&pa), Some(&pb)) = (
                    self.vertices.get(a as usize),
                    self.vertices.get(b as usize),
                ) else {
                    return Err(MeshKernelError::InvalidOp {
                        detail: format!("subdivide edge ({a}, {b}) references missing vertex"),
                    });
                };
                let ep = if smooth && fs.len() == 2 {
                    let (Some(&f0_idx), Some(&f1_idx)) = (fs.first(), fs.get(1)) else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: "subdivide edge face adjacency out of bounds".into(),
                        });
                    };
                    let (Some(&f0), Some(&f1)) =
                        (face_points.get(f0_idx), face_points.get(f1_idx))
                    else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: "subdivide face point out of bounds".into(),
                        });
                    };
                    [
                        (pa[0] + pb[0] + f0[0] + f1[0]) * 0.25,
                        (pa[1] + pb[1] + f0[1] + f1[1]) * 0.25,
                        (pa[2] + pb[2] + f0[2] + f1[2]) * 0.25,
                    ]
                } else {
                    lerp3(pa, pb, 0.5)
                };
                let idx = new_verts.len() as u32;
                new_verts.push(ep);
                ep_map.insert(key, idx);
            }

            // Emit k quads per face
            let mut new_faces: Vec<Vec<u32>> = Vec::with_capacity(new_face_count);
            for (fi, face) in self.faces.iter().enumerate() {
                let k = face.len();
                let fp_idx = fp_start + fi as u32;
                for i in 0..k {
                    let (Some(&v), Some(&prev), Some(&next)) = (
                        face.get(i),
                        face.get((i + k - 1) % k),
                        face.get((i + 1) % k),
                    ) else {
                        continue;
                    };
                    let (Some(&e_next), Some(&e_prev)) = (
                        ep_map.get(&canon_key(v, next)),
                        ep_map.get(&canon_key(prev, v)),
                    ) else {
                        return Err(MeshKernelError::InvalidOp {
                            detail: "subdivide edge point mapping missing".into(),
                        });
                    };
                    new_faces.push(vec![v, e_next, fp_idx, e_prev]);
                }
            }

            self.vertices = new_verts;
            self.faces = new_faces;
        }
        Ok(())
    }

    pub fn move_vertices(
        &mut self,
        vertex_ids: &[u32],
        delta: [f64; 3],
    ) -> Result<(), MeshKernelError> {
        for &component in &delta {
            validate_scalar(component, "delta")?;
        }
        validate_id_list(vertex_ids, "vertex_ids")?;
        let unique: BTreeSet<usize> = vertex_ids
            .iter()
            .copied()
            .map(|v| v as usize)
            .filter(|&v| v < self.vertices.len())
            .collect();
        for vi in unique {
            if let Some(slot) = self.vertices.get_mut(vi) {
                *slot = add3(*slot, delta);
            }
        }
        Ok(())
    }

    pub fn apply_ops(&mut self, ops: &[MeshOp]) -> Result<(), MeshKernelError> {
        if ops.len() > MAX_OPS {
            return Err(MeshKernelError::TooManyOps {
                count: ops.len(),
                max: MAX_OPS,
            });
        }
        for op in ops {
            validate_op(op)?;
        }
        for op in ops {
            match op {
                MeshOp::ExtrudeFaces {
                    face_ids, distance, ..
                } => {
                    self.extrude_faces(face_ids, *distance)?;
                }
                MeshOp::InsetFaces {
                    face_ids,
                    amount,
                    depth,
                } => {
                    self.inset_faces(face_ids, *amount, *depth)?;
                }
                MeshOp::BevelEdges { edge_ids, offset } => {
                    self.bevel_edges(edge_ids, *offset)?;
                }
                MeshOp::Subdivide { levels, smooth } => {
                    self.subdivide(*levels, *smooth)?;
                }
                MeshOp::MoveVertices {
                    vertex_ids, delta, ..
                } => {
                    self.move_vertices(vertex_ids, *delta)?;
                }
            }
            if self.vertices.len() > MAX_VERTS || self.faces.len() > MAX_FACES {
                return Err(MeshKernelError::BudgetExceeded {
                    detail: format!(
                        "mesh exceeds limits ({MAX_VERTS} vertices, {MAX_FACES} faces)"
                    ),
                });
            }
        }
        Ok(())
    }

    pub fn triangulate_to_buffers(&self) -> EvaluatedMeshBuffers {
        let edges = self.extract_edges();
        let face_count = self.faces.len();
        let corner_total: usize = self.faces.iter().map(|f| f.len()).sum();
        let tri_count: usize = self.faces.iter().map(|f| f.len().saturating_sub(2)).sum();

        let mut face_normals_vec: Vec<Vec3> = Vec::with_capacity(face_count);
        let mut face_centers_flat: Vec<f32> = Vec::with_capacity(face_count * 3);
        let mut face_normals_flat: Vec<f32> = Vec::with_capacity(face_count * 3);
        let mut face_vert_offsets: Vec<u32> = Vec::with_capacity(face_count + 1);
        let mut face_vert_indices: Vec<u32> = Vec::with_capacity(corner_total);
        let mut vert_to_faces: Vec<Vec<usize>> = vec![Vec::new(); self.vertices.len()];

        for (fi, face) in self.faces.iter().enumerate() {
            let n = self.face_normal(face);
            let c = self.face_centroid(face);
            face_normals_vec.push(n);
            face_normals_flat.extend(n.iter().map(|&v| v as f32));
            face_centers_flat.extend(c.iter().map(|&v| v as f32));
            face_vert_offsets.push(face_vert_indices.len() as u32);
            for &vi in face {
                face_vert_indices.push(vi);
                if let Some(list) = vert_to_faces.get_mut(vi as usize) {
                    list.push(fi);
                }
            }
        }
        face_vert_offsets.push(face_vert_indices.len() as u32);

        let mut positions: Vec<f32> = Vec::with_capacity(corner_total * 3);
        let mut normals: Vec<f32> = Vec::with_capacity(corner_total * 3);
        let mut uvs: Vec<f32> = Vec::with_capacity(corner_total * 2);
        let mut indices: Vec<u32> = Vec::with_capacity(tri_count * 3);
        let mut tri_face_ids: Vec<u32> = Vec::with_capacity(tri_count);

        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            if k < 3 {
                continue;
            }
            let fn_vec = face_normals_vec
                .get(fi)
                .copied()
                .unwrap_or([0.0, 1.0, 0.0]);
            let ax = fn_vec[0].abs();
            let ay = fn_vec[1].abs();
            let az = fn_vec[2].abs();
            let max_axis = ax.max(ay).max(az);

            let base_vert = (positions.len() / 3) as u32;
            for &vi in face {
                let p = self
                    .vertices
                    .get(vi as usize)
                    .copied()
                    .unwrap_or([0.0, 0.0, 0.0]);
                positions.extend(p.iter().map(|&v| v as f32));

                // Crease-angle auto-smooth normal (42°)
                let mut smooth_n = [0.0_f64; 3];
                if let Some(user_faces) = vert_to_faces.get(vi as usize) {
                    for &g in user_faces {
                        let gn = face_normals_vec
                            .get(g)
                            .copied()
                            .unwrap_or([0.0, 0.0, 0.0]);
                        if dot3(fn_vec, gn) >= AUTO_SMOOTH_COS_F64 {
                            smooth_n = add3(smooth_n, gn);
                        }
                    }
                }
                let final_n = normalize3(smooth_n, fn_vec);
                normals.extend(final_n.iter().map(|&v| v as f32));

                // Box-projected planar UV
                if ay >= max_axis - UV_AXIS_EPS {
                    uvs.push(p[0] as f32);
                    uvs.push(p[2] as f32);
                } else if ax >= max_axis - UV_AXIS_EPS {
                    uvs.push(p[2] as f32);
                    uvs.push(p[1] as f32);
                } else {
                    uvs.push(p[0] as f32);
                    uvs.push(p[1] as f32);
                }
            }

            for i in 1..(k - 1) {
                indices.push(base_vert);
                indices.push(base_vert + i as u32);
                indices.push(base_vert + (i + 1) as u32);
                tri_face_ids.push(fi as u32);
            }
        }

        let mut control_vertices: Vec<f32> = Vec::with_capacity(self.vertices.len() * 3);
        for v in &self.vertices {
            control_vertices.extend(v.iter().map(|&c| c as f32));
        }

        let mut edge_segments: Vec<f32> = Vec::with_capacity(edges.len() * 6);
        let mut edge_vertex_pairs: Vec<u32> = Vec::with_capacity(edges.len() * 2);
        for &(a, b) in &edges {
            let pa = self
                .vertices
                .get(a as usize)
                .copied()
                .unwrap_or([0.0, 0.0, 0.0]);
            let pb = self
                .vertices
                .get(b as usize)
                .copied()
                .unwrap_or([0.0, 0.0, 0.0]);
            edge_segments.extend(pa.iter().map(|&c| c as f32));
            edge_segments.extend(pb.iter().map(|&c| c as f32));
            edge_vertex_pairs.push(a);
            edge_vertex_pairs.push(b);
        }

        let triangle_count = tri_face_ids.len() as u32;

        EvaluatedMeshBuffers {
            positions,
            normals,
            uvs,
            indices,
            tri_face_ids,
            control_vertices,
            edge_segments,
            edge_vertex_pairs,
            face_centers: face_centers_flat,
            face_normals: face_normals_flat,
            face_vert_offsets,
            face_vert_indices,
            vertex_count: self.vertices.len() as u32,
            edge_count: edges.len() as u32,
            face_count: face_count as u32,
            triangle_count,
        }
    }
}
