//! Deterministic benchmark harness for the WASM mesh kernel.
//!
//! Mirrors `apps/web/src/sync/meshKernelBench.test.ts`: evaluates low (~1k
//! tris), medium (~10k tris), and high (~50k tris) closed sphere meshes through
//! `extrude`, `inset`, `bevel_edges`, and `subdivide` (plus honest `loop_cut`
//! rejection measurement, since `loop_cut` is not a supported `MeshOp`).
//! Each case reports structured single-line `[BENCH]` p50/p95/stddev metrics
//! and asserts finite/valid buffers plus generous upper latency bounds.

use std::collections::BTreeMap;
use std::time::Instant;
use wasm_mesh_kernel::{
    evaluate_primitive_with_ops, EditableMesh, EvaluatedMeshBuffers, MeshKernelError, MeshOp,
    PrimitiveInput, MAX_FACES, MAX_VERTS,
};

struct Tier {
    name: &'static str,
    approx_tris: usize,
    spec: PrimitiveInput,
    warmups: usize,
    runs: usize,
    p95_bound_ms: f64,
}

fn sphere_spec(width_segments: f64, height_segments: f64) -> PrimitiveInput {
    let mut params = BTreeMap::new();
    params.insert("radius".to_string(), 0.6);
    params.insert("widthSegments".to_string(), width_segments);
    params.insert("heightSegments".to_string(), height_segments);
    PrimitiveInput {
        kind: "sphere".to_string(),
        params,
    }
}

fn tiers() -> [Tier; 3] {
    [
        Tier {
            name: "low",
            approx_tris: 1056,
            spec: sphere_spec(24.0, 22.0),
            warmups: 1,
            runs: 5,
            p95_bound_ms: 1500.0,
        },
        Tier {
            name: "medium",
            approx_tris: 10240,
            spec: sphere_spec(80.0, 64.0),
            warmups: 1,
            runs: 3,
            p95_bound_ms: 3000.0,
        },
        Tier {
            name: "high",
            approx_tris: 48672,
            spec: sphere_spec(156.0, 156.0),
            warmups: 1,
            runs: 3,
            p95_bound_ms: 6000.0,
        },
    ]
}

fn select_ids(count: usize, picks: usize) -> Vec<u32> {
    let mut ids: Vec<u32> = Vec::with_capacity(picks);
    for i in 0..picks {
        let idx = (((i as f64 + 0.5) * count as f64) / picks as f64).floor() as usize;
        ids.push(idx.min(count.saturating_sub(1)) as u32);
    }
    ids
}

fn run_case(tier: &Tier, ops: &[MeshOp]) -> Result<EvaluatedMeshBuffers, MeshKernelError> {
    let mut mesh = EditableMesh::from_primitive(&tier.spec)?;
    mesh.apply_ops(ops)?;
    Ok(mesh.triangulate_to_buffers())
}

struct Stats {
    p50: f64,
    p95: f64,
    mean: f64,
    stddev: f64,
    min: f64,
    max: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted.len() as f64).ceil() as isize - 1;
    let idx = rank.clamp(0, sorted.len() as isize - 1) as usize;
    sorted[idx]
}

fn compute_stats(samples: &[f64]) -> Stats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len() as f64;
    let mean = sorted.iter().sum::<f64>() / n.max(1.0);
    let variance = sorted
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n.max(1.0);
    Stats {
        p50: percentile(&sorted, 0.5),
        p95: percentile(&sorted, 0.95),
        mean,
        stddev: variance.sqrt(),
        min: sorted.first().copied().unwrap_or(0.0),
        max: sorted.last().copied().unwrap_or(0.0),
    }
}

fn assert_finite_slice(name: &str, values: &[f32], label: &str) {
    for (i, &v) in values.iter().enumerate() {
        assert!(v.is_finite(), "{label}: non-finite {name}[{i}]");
    }
}

fn assert_valid(buf: &EvaluatedMeshBuffers, label: &str) {
    assert!(buf.vertex_count > 0, "{label}: vertex_count > 0");
    assert!(buf.face_count > 0, "{label}: face_count > 0");
    assert!(buf.triangle_count > 0, "{label}: triangle_count > 0");
    assert!(
        buf.vertex_count as usize <= MAX_VERTS,
        "{label}: vertex budget"
    );
    assert!(buf.face_count as usize <= MAX_FACES, "{label}: face budget");
    assert_eq!(
        buf.positions.len(),
        buf.normals.len(),
        "{label}: positions/normals length"
    );
    assert_eq!(
        buf.tri_face_ids.len(),
        buf.triangle_count as usize,
        "{label}: tri_face_ids length"
    );
    assert_eq!(
        buf.indices.len(),
        buf.triangle_count as usize * 3,
        "{label}: indices length"
    );
    assert_eq!(
        buf.uvs.len(),
        (buf.positions.len() / 3) * 2,
        "{label}: uvs length"
    );
    assert_eq!(
        buf.face_vert_offsets.len(),
        buf.face_count as usize + 1,
        "{label}: face_vert_offsets length"
    );
    assert_finite_slice("positions", &buf.positions, label);
    assert_finite_slice("normals", &buf.normals, label);
    assert_finite_slice("uvs", &buf.uvs, label);
    assert_finite_slice("control_vertices", &buf.control_vertices, label);
    assert_finite_slice("edge_segments", &buf.edge_segments, label);
    assert_finite_slice("face_centers", &buf.face_centers, label);
    assert_finite_slice("face_normals", &buf.face_normals, label);

    let pos_vertex_count = buf.positions.len() / 3;
    for &idx in &buf.indices {
        assert!(
            (idx as usize) < pos_vertex_count,
            "{label}: index {idx} out of range"
        );
    }
    for &idx in &buf.edge_vertex_pairs {
        assert!(
            idx < buf.vertex_count,
            "{label}: edge vertex {idx} out of range"
        );
    }
    for &idx in &buf.face_vert_indices {
        assert!(
            idx < buf.vertex_count,
            "{label}: face vertex {idx} out of range"
        );
    }
    let mut prev_offset = 0u32;
    for &offset in &buf.face_vert_offsets {
        assert!(
            offset >= prev_offset && (offset as usize) <= buf.face_vert_indices.len(),
            "{label}: invalid face offset {offset}"
        );
        prev_offset = offset;
    }
}

fn bench_op(tier: &Tier, op_name: &str, ops: &[MeshOp]) -> f64 {
    let mut last: Option<EvaluatedMeshBuffers> = None;
    for _ in 0..tier.warmups {
        last = Some(run_case(tier, ops).expect("benchmark evaluation must succeed"));
    }
    let mut samples: Vec<f64> = Vec::with_capacity(tier.runs);
    for _ in 0..tier.runs {
        let start = Instant::now();
        let buf = run_case(tier, ops).expect("benchmark evaluation must succeed");
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        last = Some(buf);
    }
    let buf = last.expect("at least one benchmark run");
    let label = format!("{op_name}/{}", tier.name);
    assert_valid(&buf, &label);
    let st = compute_stats(&samples);
    println!(
        "[BENCH] rust/{op_name}/{} tris~{} runs={} p50={:.3}ms p95={:.3}ms mean={:.3}ms stddev={:.3}ms min={:.3}ms max={:.3}ms outTris={}",
        tier.name,
        tier.approx_tris,
        samples.len(),
        st.p50,
        st.p95,
        st.mean,
        st.stddev,
        st.min,
        st.max,
        buf.triangle_count
    );
    assert!(
        st.p50.is_finite() && st.p95.is_finite() && st.stddev.is_finite(),
        "{label}: non-finite stats"
    );
    assert!(
        st.p50 < tier.p95_bound_ms,
        "{label}: p50 {:.3}ms exceeds {:.1}ms bound",
        st.p50,
        tier.p95_bound_ms
    );
    assert!(
        st.p95 < tier.p95_bound_ms,
        "{label}: p95 {:.3}ms exceeds {:.1}ms bound",
        st.p95,
        tier.p95_bound_ms
    );
    st.p95
}

#[test]
fn deterministic_mesh_op_benchmarks() {
    let suite_start = Instant::now();
    for tier in &tiers() {
        let base = EditableMesh::from_primitive(&tier.spec).expect("base sphere");
        let edge_count = base.extract_edges().len();
        let face_ids = select_ids(base.faces.len(), 16);
        let edge_ids = select_ids(edge_count, 16);

        let cases: [(&str, Vec<MeshOp>); 4] = [
            (
                "extrude",
                vec![MeshOp::ExtrudeFaces {
                    face_ids: face_ids.clone(),
                    distance: 0.05,
                }],
            ),
            (
                "inset",
                vec![MeshOp::InsetFaces {
                    face_ids: face_ids.clone(),
                    amount: 0.15,
                    depth: 0.02,
                }],
            ),
            (
                "bevel_edges",
                vec![MeshOp::BevelEdges {
                    edge_ids: edge_ids.clone(),
                    offset: 0.05,
                }],
            ),
            (
                "subdivide",
                vec![MeshOp::Subdivide {
                    levels: 1,
                    smooth: true,
                }],
            ),
        ];
        for (op_name, ops) in &cases {
            bench_op(tier, op_name, ops.as_slice());
        }

        // Honest `loop_cut` handling: there is no `MeshOp::LoopCut` variant in
        // Rust (nor in TS). Both reject `{"op":"loop_cut"}` deterministically.
        // Measure the JSON entrypoint rejection latency across tiers.
        let prim_json = format!(
            r#"{{"type":"sphere","params":{{"radius":0.6,"widthSegments":{},"heightSegments":{}}}}}"#,
            tier.spec.params.get("widthSegments").copied().unwrap_or(0.0),
            tier.spec.params.get("heightSegments").copied().unwrap_or(0.0)
        );
        let ops_json = r#"[{"op":"loop_cut","edge_ids":[0],"cuts":1}]"#;
        let mut loop_samples: Vec<f64> = Vec::with_capacity(tier.runs);
        for _ in 0..tier.runs {
            let start = Instant::now();
            let result = evaluate_primitive_with_ops(&prim_json, ops_json);
            loop_samples.push(start.elapsed().as_secs_f64() * 1000.0);
            assert!(
                matches!(result, Err(MeshKernelError::InvalidOpsJson(_))),
                "loop_cut/{}: expected explicit unknown-op rejection",
                tier.name
            );
        }
        let loop_stats = compute_stats(&loop_samples);
        println!(
            "[BENCH] rust/loop_cut/{} tris~{} runs={} p50={:.3}ms p95={:.3}ms mean={:.3}ms stddev={:.3}ms min={:.3}ms max={:.3}ms outTris=0 supported=false reason=unsupported_op",
            tier.name,
            tier.approx_tris,
            loop_samples.len(),
            loop_stats.p50,
            loop_stats.p95,
            loop_stats.mean,
            loop_stats.stddev,
            loop_stats.min,
            loop_stats.max
        );
        assert!(
            loop_stats.p95 < 250.0,
            "loop_cut/{}: rejection p95 {:.3}ms exceeds 250ms",
            tier.name,
            loop_stats.p95
        );
    }
    let total_ms = suite_start.elapsed().as_secs_f64() * 1000.0;
    println!("[BENCH] rust/suite total={total_ms:.1}ms");
    assert!(
        total_ms < 10_000.0,
        "rust benchmark suite exceeded 10s sanity bound ({total_ms:.1}ms)"
    );
}
