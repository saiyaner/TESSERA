//! Deterministic polygon/quad mesh topology engine for Phase 2 Edit Mode.
//!
//! Designed for exact 1:1 parity with `apps/web/src/sync/meshKernelTs.ts`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f32::consts::PI;

/// Cosine of 42° used for crease-angle auto-smooth vertex normals.
pub const AUTO_SMOOTH_COS: f32 = 0.743_144_8;

fn default_one() -> u32 {
    1
}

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
        distance: f32,
    },
    InsetFaces {
        face_ids: Vec<u32>,
        amount: f32,
        #[serde(default)]
        depth: f32,
    },
    BevelEdges {
        edge_ids: Vec<u32>,
        offset: f32,
    },
    Subdivide {
        #[serde(default = "default_one")]
        levels: u32,
        #[serde(default = "default_true")]
        smooth: bool,
    },
    MoveVertices {
        vertex_ids: Vec<u32>,
        delta: [f32; 3],
    },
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
    pub vertices: Vec<[f32; 3]>,
    pub faces: Vec<Vec<u32>>,
}

#[inline]
fn canon_edge(a: u32, b: u32) -> (u32, u32) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len_sq = dot3(v, v);
    if len_sq > 1e-12 {
        let inv = 1.0 / len_sq.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

fn param_f32(params: &BTreeMap<String, f64>, key: &str, fallback: f32, min: f32) -> f32 {
    match params.get(key) {
        Some(v) if v.is_finite() => (*v as f32).max(min),
        _ => fallback,
    }
}

fn param_u32(params: &BTreeMap<String, f64>, key: &str, fallback: u32, min: u32) -> u32 {
    match params.get(key) {
        Some(v) if v.is_finite() => (v.round() as i64).max(min as i64) as u32,
        _ => fallback,
    }
}

fn quantize_pos(p: [f32; 3]) -> (i64, i64, i64) {
    (
        (p[0] as f64 * 100_000.0).round() as i64,
        (p[1] as f64 * 100_000.0).round() as i64,
        (p[2] as f64 * 100_000.0).round() as i64,
    )
}

impl EditableMesh {
    pub fn from_primitive(spec: &PrimitiveInput) -> Self {
        let p = &spec.params;
        match spec.kind.as_str() {
            "box" => Self::build_box(
                param_f32(p, "width", 1.0, 0.01),
                param_f32(p, "height", 1.0, 0.01),
                param_f32(p, "depth", 1.0, 0.01),
                param_u32(p, "widthSegments", 1, 1),
                param_u32(p, "heightSegments", 1, 1),
                param_u32(p, "depthSegments", 1, 1),
            ),
            "sphere" => Self::build_sphere(
                param_f32(p, "radius", 0.6, 0.01),
                param_u32(p, "widthSegments", 24, 6),
                param_u32(p, "heightSegments", 16, 4),
            ),
            "cylinder" => Self::build_cylinder(
                param_f32(p, "radiusTop", 0.5, 0.001),
                param_f32(p, "radiusBottom", 0.5, 0.001),
                param_f32(p, "height", 1.2, 0.01),
                param_u32(p, "radialSegments", 24, 6),
            ),
            "cone" => Self::build_cone(
                param_f32(p, "radius", 0.55, 0.01),
                param_f32(p, "height", 1.2, 0.01),
                param_u32(p, "radialSegments", 24, 6),
            ),
            "torus" => Self::build_torus(
                param_f32(p, "radius", 0.55, 0.01),
                param_f32(p, "tube", 0.18, 0.01),
                param_u32(p, "radialSegments", 16, 6),
                param_u32(p, "tubularSegments", 32, 8),
            ),
            "plane" => Self::build_plane(
                param_f32(p, "width", 2.0, 0.01),
                param_f32(p, "height", 2.0, 0.01),
                param_u32(p, "widthSegments", 1, 1),
                param_u32(p, "heightSegments", 1, 1),
            ),
            "capsule" => Self::build_capsule(
                param_f32(p, "radius", 0.35, 0.01),
                param_f32(p, "length", 0.8, 0.01),
                param_u32(p, "capSegments", 6, 2),
                param_u32(p, "radialSegments", 20, 6),
            ),
            _ => Self::build_box(1.0, 1.0, 1.0, 1, 1, 1),
        }
    }

    fn build_box(width: f32, height: f32, depth: f32, ws: u32, hs: u32, ds: u32) -> Self {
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
            return Self { vertices, faces };
        }

        let mut vertices: Vec<[f32; 3]> = Vec::new();
        let mut faces: Vec<Vec<u32>> = Vec::new();
        let mut weld: HashMap<(i64, i64, i64), u32> = HashMap::new();

        let mut get_or_add = |p: [f32; 3]| -> u32 {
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

        let mut add_grid = |origin: [f32; 3], u_vec: [f32; 3], v_vec: [f32; 3], nu: u32, nv: u32| {
            let mut grid: Vec<Vec<u32>> = Vec::with_capacity((nv + 1) as usize);
            for iy in 0..=nv {
                let tv = iy as f32 / nv as f32;
                let mut row = Vec::with_capacity((nu + 1) as usize);
                for ix in 0..=nu {
                    let tu = ix as f32 / nu as f32;
                    let p = add3(origin, add3(scale3(u_vec, tu), scale3(v_vec, tv)));
                    row.push(get_or_add(p));
                }
                grid.push(row);
            }
            for iy in 0..nv {
                for ix in 0..nu {
                    let a = grid[iy as usize][ix as usize];
                    let b = grid[iy as usize][(ix + 1) as usize];
                    let c = grid[(iy + 1) as usize][(ix + 1) as usize];
                    let d = grid[(iy + 1) as usize][ix as usize];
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

        Self { vertices, faces }
    }

    fn build_plane(width: f32, height: f32, ws: u32, hs: u32) -> Self {
        let hx = width * 0.5;
        let hz = height * 0.5;
        let mut vertices = Vec::with_capacity(((ws + 1) * (hs + 1)) as usize);
        let mut faces = Vec::with_capacity((ws * hs) as usize);

        for iz in 0..=hs {
            let tz = iz as f32 / hs as f32;
            let z = hz - tz * height;
            for ix in 0..=ws {
                let tx = ix as f32 / ws as f32;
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
        Self { vertices, faces }
    }

    fn build_cylinder(radius_top: f32, radius_bottom: f32, height: f32, segs: u32) -> Self {
        let hy = height * 0.5;
        let mut vertices = Vec::new();
        let mut faces = Vec::new();

        for i in 0..segs {
            let a = (i as f32 / segs as f32) * 2.0 * PI;
            let c = a.cos();
            let s = a.sin();
            vertices.push([radius_bottom * c, -hy, radius_bottom * s]);
        }
        let top_start = segs;
        let apex_top = radius_top <= 0.001;
        if apex_top {
            vertices.push([0.0, hy, 0.0]);
        } else {
            for i in 0..segs {
                let a = (i as f32 / segs as f32) * 2.0 * PI;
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

        Self { vertices, faces }
    }

    fn build_cone(radius: f32, height: f32, segs: u32) -> Self {
        Self::build_cylinder(0.0, radius, height, segs)
    }

    fn build_sphere(radius: f32, width_segs: u32, height_segs: u32) -> Self {
        let mut vertices = Vec::new();
        let mut faces = Vec::new();

        let top_pole = 0u32;
        vertices.push([0.0, radius, 0.0]);

        let mut rings: Vec<Vec<u32>> = Vec::new();
        for iy in 1..height_segs {
            let phi = (iy as f32 / height_segs as f32) * PI;
            let y = radius * phi.cos();
            let ring_r = radius * phi.sin();
            let mut ring = Vec::with_capacity(width_segs as usize);
            for ix in 0..width_segs {
                let theta = (ix as f32 / width_segs as f32) * 2.0 * PI;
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
                faces.push(vec![top_pole, first_ring[next as usize], first_ring[ix as usize]]);
            }
        }
        for r in 0..rings.len().saturating_sub(1) {
            let r0 = &rings[r];
            let r1 = &rings[r + 1];
            for ix in 0..width_segs {
                let next = (ix + 1) % width_segs;
                faces.push(vec![
                    r0[ix as usize],
                    r0[next as usize],
                    r1[next as usize],
                    r1[ix as usize],
                ]);
            }
        }
        if let Some(last_ring) = rings.last() {
            for ix in 0..width_segs {
                let next = (ix + 1) % width_segs;
                faces.push(vec![bot_pole, last_ring[ix as usize], last_ring[next as usize]]);
            }
        }

        Self { vertices, faces }
    }

    fn build_torus(radius: f32, tube: f32, radial_segs: u32, tubular_segs: u32) -> Self {
        let mut vertices = Vec::with_capacity((radial_segs * tubular_segs) as usize);
        let mut faces = Vec::with_capacity((radial_segs * tubular_segs) as usize);

        for i in 0..tubular_segs {
            let u = (i as f32 / tubular_segs as f32) * 2.0 * PI;
            let cu = u.cos();
            let su = u.sin();
            for j in 0..radial_segs {
                let v = (j as f32 / radial_segs as f32) * 2.0 * PI;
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

        Self { vertices, faces }
    }

    fn build_capsule(radius: f32, length: f32, cap_segs: u32, radial_segs: u32) -> Self {
        let half_len = length * 0.5;
        let mut vertices = Vec::new();
        let mut faces = Vec::new();

        let top_pole = 0u32;
        vertices.push([0.0, half_len + radius, 0.0]);

        let mut rings: Vec<Vec<u32>> = Vec::new();
        // Top hemisphere (excluding pole, including equator)
        for i in 1..=cap_segs {
            let phi = (i as f32 / cap_segs as f32) * (PI * 0.5);
            let y = half_len + radius * phi.cos();
            let r = radius * phi.sin();
            let mut ring = Vec::with_capacity(radial_segs as usize);
            for j in 0..radial_segs {
                let theta = (j as f32 / radial_segs as f32) * 2.0 * PI;
                let idx = vertices.len() as u32;
                vertices.push([r * theta.cos(), y, r * theta.sin()]);
                ring.push(idx);
            }
            rings.push(ring);
        }
        // Bottom hemisphere (including equator, excluding pole)
        for i in 0..cap_segs {
            let phi = (PI * 0.5) + (i as f32 / cap_segs as f32) * (PI * 0.5);
            let y = -half_len + radius * phi.cos();
            let r = radius * phi.sin();
            let mut ring = Vec::with_capacity(radial_segs as usize);
            for j in 0..radial_segs {
                let theta = (j as f32 / radial_segs as f32) * 2.0 * PI;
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
                faces.push(vec![top_pole, first_ring[nj as usize], first_ring[j as usize]]);
            }
        }
        for r in 0..rings.len().saturating_sub(1) {
            let r0 = &rings[r];
            let r1 = &rings[r + 1];
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                faces.push(vec![
                    r0[j as usize],
                    r0[nj as usize],
                    r1[nj as usize],
                    r1[j as usize],
                ]);
            }
        }
        if let Some(last_ring) = rings.last() {
            for j in 0..radial_segs {
                let nj = (j + 1) % radial_segs;
                faces.push(vec![bot_pole, last_ring[j as usize], last_ring[nj as usize]]);
            }
        }

        Self { vertices, faces }
    }

    /// Computes canonical lexicographically sorted unique undirected edges.
    pub fn extract_edges(&self) -> Vec<(u32, u32)> {
        let mut set: BTreeSet<(u32, u32)> = BTreeSet::new();
        for face in &self.faces {
            let k = face.len();
            if k < 2 {
                continue;
            }
            for i in 0..k {
                let a = face[i];
                let b = face[(i + 1) % k];
                if a != b {
                    set.insert(canon_edge(a, b));
                }
            }
        }
        set.into_iter().collect()
    }

    fn face_normal(&self, face: &[u32]) -> [f32; 3] {
        if face.len() < 3 {
            return [0.0, 1.0, 0.0];
        }
        // Newell's method for robust polygon normals
        let mut n = [0.0_f32; 3];
        let k = face.len();
        for i in 0..k {
            let curr = self.vertices[face[i] as usize];
            let next = self.vertices[face[(i + 1) % k] as usize];
            n[0] += (curr[1] - next[1]) * (curr[2] + next[2]);
            n[1] += (curr[2] - next[2]) * (curr[0] + next[0]);
            n[2] += (curr[0] - next[0]) * (curr[1] + next[1]);
        }
        normalize3(n, [0.0, 1.0, 0.0])
    }

    fn face_centroid(&self, face: &[u32]) -> [f32; 3] {
        if face.is_empty() {
            return [0.0, 0.0, 0.0];
        }
        let mut c = [0.0_f32; 3];
        for &vi in face {
            c = add3(c, self.vertices[vi as usize]);
        }
        scale3(c, 1.0 / face.len() as f32)
    }

    fn compact_vertices(&mut self) {
        let mut remap: Vec<Option<u32>> = vec![None; self.vertices.len()];
        let mut new_verts: Vec<[f32; 3]> = Vec::new();
        for face in &mut self.faces {
            for vi in face.iter_mut() {
                let slot = &mut remap[*vi as usize];
                if let Some(new_idx) = *slot {
                    *vi = new_idx;
                } else {
                    let new_idx = new_verts.len() as u32;
                    new_verts.push(self.vertices[*vi as usize]);
                    *slot = Some(new_idx);
                    *vi = new_idx;
                }
            }
        }
        self.vertices = new_verts;
    }

    pub fn extrude_faces(&mut self, face_ids: &[u32], distance: f32) {
        let selected: Vec<usize> = face_ids
            .iter()
            .copied()
            .map(|i| i as usize)
            .filter(|&i| i < self.faces.len())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if selected.is_empty() {
            return;
        }

        let mut avg_n = [0.0_f32; 3];
        let mut directed: HashSet<(u32, u32)> = HashSet::new();
        let mut unique_verts: BTreeSet<u32> = BTreeSet::new();

        for &fi in &selected {
            let f = &self.faces[fi];
            avg_n = add3(avg_n, self.face_normal(f));
            let k = f.len();
            for i in 0..k {
                let a = f[i];
                let b = f[(i + 1) % k];
                directed.insert((a, b));
                unique_verts.insert(a);
            }
        }
        let extrude_dir = normalize3(avg_n, [0.0, 1.0, 0.0]);
        let offset_vec = scale3(extrude_dir, distance);

        let mut v_map: HashMap<u32, u32> = HashMap::new();
        for v in unique_verts {
            let new_idx = self.vertices.len() as u32;
            let p = add3(self.vertices[v as usize], offset_vec);
            self.vertices.push(p);
            v_map.insert(v, new_idx);
        }

        let mut boundary_edges: Vec<(u32, u32)> = Vec::new();
        for &fi in &selected {
            let f = &self.faces[fi];
            let k = f.len();
            for i in 0..k {
                let a = f[i];
                let b = f[(i + 1) % k];
                if !directed.contains(&(b, a)) {
                    boundary_edges.push((a, b));
                }
            }
        }

        for &fi in &selected {
            let f = &mut self.faces[fi];
            for vi in f.iter_mut() {
                if let Some(&mapped) = v_map.get(vi) {
                    *vi = mapped;
                }
            }
        }

        for (a, b) in boundary_edges {
            let ma = v_map[&a];
            let mb = v_map[&b];
            self.faces.push(vec![a, b, mb, ma]);
        }
    }

    pub fn inset_faces(&mut self, face_ids: &[u32], amount: f32, depth: f32) {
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
            return;
        }

        for fi in selected {
            let orig_face = self.faces[fi].clone();
            let k = orig_face.len();
            if k < 3 {
                continue;
            }
            let center = self.face_centroid(&orig_face);
            let normal = self.face_normal(&orig_face);
            let depth_vec = scale3(normal, depth);

            let mut inner_verts = Vec::with_capacity(k);
            for &vi in &orig_face {
                let p = add3(lerp3(self.vertices[vi as usize], center, amt), depth_vec);
                let new_idx = self.vertices.len() as u32;
                self.vertices.push(p);
                inner_verts.push(new_idx);
            }

            for i in 0..k {
                let next = (i + 1) % k;
                self.faces.push(vec![
                    orig_face[i],
                    orig_face[next],
                    inner_verts[next],
                    inner_verts[i],
                ]);
            }
            self.faces[fi] = inner_verts;
        }
    }

    pub fn bevel_edges(&mut self, edge_ids: &[u32], offset: f32) {
        let off = offset.clamp(0.01, 0.45);
        let all_edges = self.extract_edges();
        let selected_edges: BTreeSet<(u32, u32)> = edge_ids
            .iter()
            .copied()
            .filter_map(|eid| all_edges.get(eid as usize).copied())
            .collect();
        if selected_edges.is_empty() {
            return;
        }

        let mut touched_verts: BTreeSet<u32> = BTreeSet::new();
        let mut sel_degree: HashMap<u32, usize> = HashMap::new();
        for &(a, b) in &selected_edges {
            touched_verts.insert(a);
            touched_verts.insert(b);
            *sel_degree.entry(a).or_insert(0) += 1;
            *sel_degree.entry(b).or_insert(0) += 1;
        }

        let mut directed_to_face: HashMap<(u32, u32), usize> = HashMap::new();
        let mut vert_faces: HashMap<u32, Vec<usize>> = HashMap::new();
        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            for i in 0..k {
                let a = face[i];
                let b = face[(i + 1) % k];
                directed_to_face.insert((a, b), fi);
                if touched_verts.contains(&a) {
                    vert_faces.entry(a).or_default().push(fi);
                }
            }
        }

        let orig_vert_count = self.vertices.len();
        let orig_face_normals: Vec<[f32; 3]> =
            self.faces.iter().map(|f| self.face_normal(f)).collect();

        // Shared edge-slide vertices keyed by (touched_vertex, neighbor_vertex)
        let mut slide_verts: HashMap<(u32, u32), u32> = HashMap::new();
        let get_or_create_slide =
            |verts: &mut Vec<[f32; 3]>,
             slides: &mut HashMap<(u32, u32), u32>,
             v: u32,
             neighbor: u32|
             -> u32 {
                if let Some(&idx) = slides.get(&(v, neighbor)) {
                    idx
                } else {
                    let p = lerp3(verts[v as usize], verts[neighbor as usize], off);
                    let idx = verts.len() as u32;
                    verts.push(p);
                    slides.insert((v, neighbor), idx);
                    idx
                }
            };

        // Pass 1: mark every (v, neighbor) pair that slides because an adjacent face has a selected edge at v
        for face in &self.faces {
            let k = face.len();
            if k < 3 {
                continue;
            }
            for i in 0..k {
                let v = face[i];
                if !touched_verts.contains(&v) {
                    continue;
                }
                let prev = face[(i + k - 1) % k];
                let next = face[(i + 1) % k];
                let prev_sel = selected_edges.contains(&canon_edge(prev, v));
                let next_sel = selected_edges.contains(&canon_edge(v, next));
                if prev_sel && !next_sel {
                    let _ = get_or_create_slide(&mut self.vertices, &mut slide_verts, v, next);
                } else if next_sel && !prev_sel {
                    let _ = get_or_create_slide(&mut self.vertices, &mut slide_verts, v, prev);
                }
            }
        }

        // Pass 2: build updated face corner lists and record corner_map[(face_idx, v)]
        let mut corner_map: HashMap<(usize, u32), u32> = HashMap::new();
        let mut new_faces: Vec<Vec<u32>> =
            Vec::with_capacity(self.faces.len() + selected_edges.len());

        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            let mut next_ring: Vec<u32> = Vec::with_capacity(k + 2);
            for i in 0..k {
                let v = face[i];
                if !touched_verts.contains(&v) {
                    next_ring.push(v);
                    continue;
                }
                let prev = face[(i + k - 1) % k];
                let next = face[(i + 1) % k];
                let prev_sel = selected_edges.contains(&canon_edge(prev, v));
                let next_sel = selected_edges.contains(&canon_edge(v, next));

                if prev_sel && next_sel {
                    let pv = self.vertices[v as usize];
                    let p_prev = self.vertices[prev as usize];
                    let p_next = self.vertices[next as usize];
                    let p = add3(
                        pv,
                        scale3(add3(sub3(p_prev, pv), sub3(p_next, pv)), off),
                    );
                    let idx = self.vertices.len() as u32;
                    self.vertices.push(p);
                    corner_map.insert((fi, v), idx);
                    next_ring.push(idx);
                } else if prev_sel {
                    let idx = get_or_create_slide(&mut self.vertices, &mut slide_verts, v, next);
                    corner_map.insert((fi, v), idx);
                    next_ring.push(idx);
                } else if next_sel {
                    let idx = get_or_create_slide(&mut self.vertices, &mut slide_verts, v, prev);
                    corner_map.insert((fi, v), idx);
                    next_ring.push(idx);
                } else {
                    // Cap face corner: emit any active slide vertices along (prev, next) in winding order
                    let s_prev = slide_verts.get(&(v, prev)).copied();
                    let s_next = slide_verts.get(&(v, next)).copied();
                    match (s_prev, s_next) {
                        (Some(a), Some(b)) => {
                            next_ring.push(a);
                            if b != a {
                                next_ring.push(b);
                            }
                            corner_map.insert((fi, v), a);
                        }
                        (Some(a), None) => {
                            next_ring.push(a);
                            corner_map.insert((fi, v), a);
                        }
                        (None, Some(b)) => {
                            next_ring.push(b);
                            corner_map.insert((fi, v), b);
                        }
                        (None, None) => {
                            next_ring.push(v);
                            corner_map.insert((fi, v), v);
                        }
                    }
                }
            }
            new_faces.push(next_ring);
        }

        // Pass 3: emit bevel quad for each selected edge having both directed half-edge faces
        for &(u, v) in &selected_edges {
            if let (Some(&f_uv), Some(&f_vu)) = (
                directed_to_face.get(&(u, v)),
                directed_to_face.get(&(v, u)),
            ) {
                if let (Some(&c_vu_u), Some(&c_vu_v), Some(&c_uv_v), Some(&c_uv_u)) = (
                    corner_map.get(&(f_vu, u)),
                    corner_map.get(&(f_vu, v)),
                    corner_map.get(&(f_uv, v)),
                    corner_map.get(&(f_uv, u)),
                ) {
                    new_faces.push(vec![c_vu_u, c_vu_v, c_uv_v, c_uv_u]);
                }
            }
        }

        // Pass 4: emit corner polygon wherever >= 3 selected edges meet at a vertex
        let orig_faces = self.faces.clone();
        for &v in &touched_verts {
            if sel_degree.get(&v).copied().unwrap_or(0) < 3 {
                continue;
            }
            let Some(incident) = vert_faces.get(&v) else {
                continue;
            };
            if incident.len() < 3 {
                continue;
            }

            // Walk faces in cyclic topological order around vertex v
            let mut ordered_verts: Vec<u32> = Vec::new();
            let mut visited_faces: HashSet<usize> = HashSet::new();
            let mut curr_face = incident[0];

            for _ in 0..incident.len() {
                if !visited_faces.insert(curr_face) {
                    break;
                }
                if let Some(&cv) = corner_map.get(&(curr_face, v)) {
                    if !ordered_verts.contains(&cv) {
                        ordered_verts.push(cv);
                    }
                }
                // Find outgoing edge v -> next in curr_face, then hop across next -> v
                let f = &orig_faces[curr_face];
                let k = f.len();
                let mut next_vert = None;
                for i in 0..k {
                    if f[i] == v {
                        next_vert = Some(f[(i + 1) % k]);
                        break;
                    }
                }
                if let Some(nw) = next_vert {
                    if let Some(&neighbor_face) = directed_to_face.get(&(nw, v)) {
                        curr_face = neighbor_face;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            if ordered_verts.len() >= 3 {
                let mut avg_n = [0.0_f32; 3];
                for &fi in incident {
                    avg_n = add3(avg_n, orig_face_normals[fi]);
                }
                let expected = normalize3(avg_n, [0.0, 1.0, 0.0]);
                let actual = self.face_normal(&ordered_verts);
                if dot3(actual, expected) < 0.0 {
                    ordered_verts.reverse();
                }
                new_faces.push(ordered_verts);
            }
        }

        let _ = orig_vert_count;
        self.faces = new_faces;
        self.compact_vertices();
    }

    pub fn subdivide(&mut self, levels: u32, smooth: bool) {
        let clamped_levels = levels.clamp(1, 3);
        for _ in 0..clamped_levels {
            let orig_v_count = self.vertices.len();
            let orig_f_count = self.faces.len();

            // Face points
            let face_points: Vec<[f32; 3]> =
                self.faces.iter().map(|f| self.face_centroid(f)).collect();

            // Edge adjacency: canon edge -> incident face indices
            let mut edge_faces: BTreeMap<(u32, u32), Vec<usize>> = BTreeMap::new();
            let mut vert_faces: Vec<Vec<usize>> = vec![Vec::new(); orig_v_count];
            let mut vert_edges: Vec<BTreeSet<(u32, u32)>> = vec![BTreeSet::new(); orig_v_count];

            for (fi, face) in self.faces.iter().enumerate() {
                let k = face.len();
                for i in 0..k {
                    let a = face[i];
                    let b = face[(i + 1) % k];
                    let e = canon_edge(a, b);
                    edge_faces.entry(e).or_default().push(fi);
                    vert_faces[a as usize].push(fi);
                    vert_edges[a as usize].insert(e);
                    vert_edges[b as usize].insert(e);
                }
            }

            let mut new_verts: Vec<[f32; 3]> = Vec::with_capacity(
                orig_v_count + orig_f_count + edge_faces.len(),
            );

            // Updated original vertices V'
            for v in 0..orig_v_count {
                let pos = self.vertices[v];
                if !smooth {
                    new_verts.push(pos);
                    continue;
                }
                let boundary_neighbors: Vec<u32> = vert_edges[v]
                    .iter()
                    .filter(|e| edge_faces.get(*e).map_or(false, |fs| fs.len() == 1))
                    .map(|&(a, b)| if a == v as u32 { b } else { a })
                    .collect();

                if !boundary_neighbors.is_empty() {
                    if boundary_neighbors.len() >= 2 {
                        let p1 = self.vertices[boundary_neighbors[0] as usize];
                        let p2 = self.vertices[boundary_neighbors[1] as usize];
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

                let n = vert_edges[v].len() as f32;
                let f_count = vert_faces[v].len() as f32;
                if n < 3.0 || f_count < 1.0 {
                    new_verts.push(pos);
                    continue;
                }
                let mut f_avg = [0.0_f32; 3];
                for &fi in &vert_faces[v] {
                    f_avg = add3(f_avg, face_points[fi]);
                }
                f_avg = scale3(f_avg, 1.0 / f_count);

                let mut r_avg = [0.0_f32; 3];
                for &(a, b) in &vert_edges[v] {
                    let mid = lerp3(self.vertices[a as usize], self.vertices[b as usize], 0.5);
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

            // Edge point vertex indices
            let mut ep_map: HashMap<(u32, u32), u32> = HashMap::new();
            for (&(a, b), fs) in &edge_faces {
                let pa = self.vertices[a as usize];
                let pb = self.vertices[b as usize];
                let ep = if smooth && fs.len() == 2 {
                    let f0 = face_points[fs[0]];
                    let f1 = face_points[fs[1]];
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
                ep_map.insert((a, b), idx);
            }

            // Emit k quads per face
            let mut new_faces: Vec<Vec<u32>> = Vec::new();
            for (fi, face) in self.faces.iter().enumerate() {
                let k = face.len();
                let fp_idx = fp_start + fi as u32;
                for i in 0..k {
                    let v = face[i];
                    let prev = face[(i + k - 1) % k];
                    let next = face[(i + 1) % k];
                    let e_next = ep_map[&canon_edge(v, next)];
                    let e_prev = ep_map[&canon_edge(prev, v)];
                    new_faces.push(vec![v, e_next, fp_idx, e_prev]);
                }
            }

            self.vertices = new_verts;
            self.faces = new_faces;
        }
    }

    pub fn move_vertices(&mut self, vertex_ids: &[u32], delta: [f32; 3]) {
        let unique: BTreeSet<usize> = vertex_ids
            .iter()
            .copied()
            .map(|v| v as usize)
            .filter(|&v| v < self.vertices.len())
            .collect();
        for vi in unique {
            self.vertices[vi] = add3(self.vertices[vi], delta);
        }
    }

    pub fn apply_ops(&mut self, ops: &[MeshOp]) {
        for op in ops {
            match op {
                MeshOp::ExtrudeFaces { face_ids, distance } => {
                    self.extrude_faces(face_ids, *distance);
                }
                MeshOp::InsetFaces {
                    face_ids,
                    amount,
                    depth,
                } => {
                    self.inset_faces(face_ids, *amount, *depth);
                }
                MeshOp::BevelEdges { edge_ids, offset } => {
                    self.bevel_edges(edge_ids, *offset);
                }
                MeshOp::Subdivide { levels, smooth } => {
                    self.subdivide(*levels, *smooth);
                }
                MeshOp::MoveVertices { vertex_ids, delta } => {
                    self.move_vertices(vertex_ids, *delta);
                }
            }
        }
    }

    pub fn triangulate_to_buffers(&self) -> EvaluatedMeshBuffers {
        let edges = self.extract_edges();
        let face_count = self.faces.len();

        let mut face_normals_vec: Vec<[f32; 3]> = Vec::with_capacity(face_count);
        let mut face_centers_flat: Vec<f32> = Vec::with_capacity(face_count * 3);
        let mut face_normals_flat: Vec<f32> = Vec::with_capacity(face_count * 3);
        let mut face_vert_offsets: Vec<u32> = Vec::with_capacity(face_count + 1);
        let mut face_vert_indices: Vec<u32> = Vec::new();
        let mut vert_to_faces: Vec<Vec<usize>> = vec![Vec::new(); self.vertices.len()];

        for (fi, face) in self.faces.iter().enumerate() {
            let n = self.face_normal(face);
            let c = self.face_centroid(face);
            face_normals_vec.push(n);
            face_normals_flat.extend_from_slice(&n);
            face_centers_flat.extend_from_slice(&c);
            face_vert_offsets.push(face_vert_indices.len() as u32);
            for &vi in face {
                face_vert_indices.push(vi);
                vert_to_faces[vi as usize].push(fi);
            }
        }
        face_vert_offsets.push(face_vert_indices.len() as u32);

        let mut positions: Vec<f32> = Vec::new();
        let mut normals: Vec<f32> = Vec::new();
        let mut uvs: Vec<f32> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut tri_face_ids: Vec<u32> = Vec::new();

        for (fi, face) in self.faces.iter().enumerate() {
            let k = face.len();
            if k < 3 {
                continue;
            }
            let fn_vec = face_normals_vec[fi];
            let ax = fn_vec[0].abs();
            let ay = fn_vec[1].abs();
            let az = fn_vec[2].abs();

            let base_vert = (positions.len() / 3) as u32;
            for &vi in face {
                let p = self.vertices[vi as usize];
                positions.extend_from_slice(&p);

                // Crease-angle auto-smooth normal (42°)
                let mut smooth_n = [0.0_f32; 3];
                for &g in &vert_to_faces[vi as usize] {
                    let gn = face_normals_vec[g];
                    if dot3(fn_vec, gn) >= AUTO_SMOOTH_COS {
                        smooth_n = add3(smooth_n, gn);
                    }
                }
                let final_n = normalize3(smooth_n, fn_vec);
                normals.extend_from_slice(&final_n);

                // Box-projected planar UV
                if ay >= ax && ay >= az {
                    uvs.push(p[0]);
                    uvs.push(p[2]);
                } else if ax >= ay && ax >= az {
                    uvs.push(p[2]);
                    uvs.push(p[1]);
                } else {
                    uvs.push(p[0]);
                    uvs.push(p[1]);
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
            control_vertices.extend_from_slice(v);
        }

        let mut edge_segments: Vec<f32> = Vec::with_capacity(edges.len() * 6);
        let mut edge_vertex_pairs: Vec<u32> = Vec::with_capacity(edges.len() * 2);
        for &(a, b) in &edges {
            edge_segments.extend_from_slice(&self.vertices[a as usize]);
            edge_segments.extend_from_slice(&self.vertices[b as usize]);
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
