import { performance } from "node:perf_hooks";
import { describe, expect, it } from "vitest";
import {
  EditableMeshTs,
  MAX_FACES,
  MAX_VERTS,
  MeshKernelError,
  evaluateEditableMesh,
  type EvaluatedMeshData,
} from "./meshKernelTs";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

interface TierSpec {
  name: "low" | "medium" | "high";
  approxTris: number;
  spec: PrimitiveSpec;
  warmups: number;
  runs: number;
  p95BoundMs: number;
}

// Closed manifold spheres at ~1k / ~10k / ~50k triangles.
const TIERS: TierSpec[] = [
  {
    name: "low",
    approxTris: 1056,
    spec: { type: "sphere", params: { radius: 0.6, widthSegments: 24, heightSegments: 22 } },
    warmups: 2,
    runs: 9,
    p95BoundMs: 750,
  },
  {
    name: "medium",
    approxTris: 10240,
    spec: { type: "sphere", params: { radius: 0.6, widthSegments: 80, heightSegments: 64 } },
    warmups: 2,
    runs: 7,
    p95BoundMs: 2000,
  },
  {
    name: "high",
    approxTris: 48672,
    spec: { type: "sphere", params: { radius: 0.6, widthSegments: 156, heightSegments: 156 } },
    warmups: 2,
    runs: 5,
    p95BoundMs: 6000,
  },
];

interface Stats {
  runs: number;
  p50: number;
  p95: number;
  mean: number;
  stddev: number;
  min: number;
  max: number;
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const rank = Math.ceil(p * sorted.length) - 1;
  const idx = Math.max(0, Math.min(sorted.length - 1, rank));
  return sorted[idx] ?? 0;
}

function computeStats(samples: number[]): Stats {
  const sorted = [...samples].sort((a, b) => a - b);
  const mean = sorted.reduce((acc, v) => acc + v, 0) / Math.max(1, sorted.length);
  const variance =
    sorted.reduce((acc, v) => acc + (v - mean) * (v - mean), 0) /
    Math.max(1, sorted.length);
  return {
    runs: sorted.length,
    p50: percentile(sorted, 0.5),
    p95: percentile(sorted, 0.95),
    mean,
    stddev: Math.sqrt(variance),
    min: sorted[0] ?? 0,
    max: sorted[sorted.length - 1] ?? 0,
  };
}

function assertValidOutput(data: EvaluatedMeshData, label: string): void {
  expect(data.vertexCount, `${label}: vertices > 0`).toBeGreaterThan(0);
  expect(data.faceCount, `${label}: faces > 0`).toBeGreaterThan(0);
  expect(data.triangleCount, `${label}: triangles > 0`).toBeGreaterThan(0);
  expect(data.vertexCount, `${label}: <= MAX_VERTS`).toBeLessThanOrEqual(MAX_VERTS);
  expect(data.faceCount, `${label}: <= MAX_FACES`).toBeLessThanOrEqual(MAX_FACES);
  expect(data.positions.length, `${label}: positions = normals`).toBe(data.normals.length);
  expect(data.triFaceIds.length, `${label}: triFaceIds`).toBe(data.triangleCount);
  expect(data.indices.length, `${label}: indices = 3*tris`).toBe(data.triangleCount * 3);
  expect(data.uvs.length, `${label}: uvs`).toBe((data.positions.length / 3) * 2);

  for (const [name, arr] of [
    ["positions", data.positions],
    ["normals", data.normals],
    ["uvs", data.uvs],
    ["controlVertices", data.controlVertices],
    ["edgeSegments", data.edgeSegments],
    ["faceCenters", data.faceCenters],
    ["faceNormals", data.faceNormals],
  ] as Array<[string, ArrayLike<number>]>) {
    for (let i = 0; i < arr.length; i += 1) {
      if (!Number.isFinite(arr[i])) {
        throw new Error(`${label}: non-finite ${name}[${i}]`);
      }
    }
  }

  const posVertexCount = data.positions.length / 3;
  for (let i = 0; i < data.indices.length; i += 1) {
    const idx = data.indices[i] ?? 0;
    if (idx >= posVertexCount) throw new Error(`${label}: index ${idx} out of range`);
  }
  for (let i = 0; i < data.edgeVertexPairs.length; i += 1) {
    const idx = data.edgeVertexPairs[i] ?? 0;
    if (idx >= data.vertexCount) throw new Error(`${label}: edge vertex ${idx} out of range`);
  }
  for (let i = 0; i < data.faceVertIndices.length; i += 1) {
    const idx = data.faceVertIndices[i] ?? 0;
    if (idx >= data.vertexCount) throw new Error(`${label}: face vertex ${idx} out of range`);
  }
  expect(data.faceVertOffsets.length, `${label}: faceVertOffsets`).toBe(data.faceCount + 1);
  for (let fi = 0; fi < data.faceCount; fi += 1) {
    const start = data.faceVertOffsets[fi] ?? 0;
    const end = data.faceVertOffsets[fi + 1] ?? -1;
    if (end < start || end > data.faceVertIndices.length) {
      throw new Error(`${label}: invalid face offset at ${fi}`);
    }
  }
}

function logBench(
  op: string,
  tier: TierSpec,
  stats: Stats,
  tris: number,
  extra = ""
): void {
  console.log(
    `[BENCH] ts/${op}/${tier.name} tris~${tier.approxTris} runs=${stats.runs} ` +
      `p50=${stats.p50.toFixed(3)}ms p95=${stats.p95.toFixed(3)}ms ` +
      `mean=${stats.mean.toFixed(3)}ms stddev=${stats.stddev.toFixed(3)}ms ` +
      `min=${stats.min.toFixed(3)}ms max=${stats.max.toFixed(3)}ms outTris=${tris}${extra}`
  );
}

describe("meshKernelTs deterministic benchmarks (p50/p95/stddev)", () => {
  it("benchmarks extrude/inset/bevel/subdivide and loop_cut rejection across tiers", () => {
    const suiteStart = performance.now();

    for (const tier of TIERS) {
      // Deterministic workload selection independent of timing.
      const base = EditableMeshTs.fromPrimitive(tier.spec);
      const faceCount = base.faces.length;
      const edgeCount = base.extractEdges().length;
      const faceIds = Array.from({ length: 16 }, (_, i) =>
        Math.min(faceCount - 1, Math.floor(((i + 0.5) * faceCount) / 16))
      );
      const edgeIds = Array.from({ length: 16 }, (_, i) =>
        Math.min(edgeCount - 1, Math.floor(((i + 0.5) * edgeCount) / 16))
      );

      const opCases: Array<{ op: string; ops: MeshEditOp[] }> = [
        {
          op: "extrude",
          ops: [{ op: "extrude_faces", face_ids: faceIds, distance: 0.05 }],
        },
        {
          op: "inset",
          ops: [{ op: "inset_faces", face_ids: faceIds, amount: 0.15, depth: 0.02 }],
        },
        {
          op: "bevel_edges",
          ops: [{ op: "bevel_edges", edge_ids: edgeIds, offset: 0.05 }],
        },
        {
          op: "subdivide",
          ops: [{ op: "subdivide", levels: 1, smooth: true }],
        },
      ];

      for (const c of opCases) {
        let last: EvaluatedMeshData | null = null;
        const runOnce = (): EvaluatedMeshData => evaluateEditableMesh(tier.spec, c.ops);
        for (let i = 0; i < tier.warmups; i += 1) last = runOnce();
        const samples: number[] = [];
        for (let i = 0; i < tier.runs; i += 1) {
          const t0 = performance.now();
          last = runOnce();
          samples.push(performance.now() - t0);
        }
        const stats = computeStats(samples);
        expect(last).not.toBeNull();
        if (last) {
          assertValidOutput(last, `${c.op}/${tier.name}`);
          logBench(c.op, tier, stats, last.triangleCount);
        }
        expect(Number.isFinite(stats.p50), `${c.op}/${tier.name} p50 finite`).toBe(true);
        expect(Number.isFinite(stats.p95), `${c.op}/${tier.name} p95 finite`).toBe(true);
        expect(Number.isFinite(stats.stddev), `${c.op}/${tier.name} stddev finite`).toBe(true);
        expect(stats.p50, `${c.op}/${tier.name} p50 upper bound`).toBeLessThan(tier.p95BoundMs);
        expect(stats.p95, `${c.op}/${tier.name} p95 upper bound`).toBeLessThan(tier.p95BoundMs);
      }

      // Honest loop_cut handling: neither Rust nor TS implements a `loop_cut`
      // MeshOp; both reject it deterministically as an unknown op. Measure the
      // rejection latency across tiers and assert the explicit error.
      const loopCutOp = {
        op: "loop_cut",
        edge_ids: [0],
        cuts: 1,
      } as unknown as MeshEditOp;
      const loopSamples: number[] = [];
      let lastError: unknown = null;
      for (let i = 0; i < tier.runs; i += 1) {
        const t0 = performance.now();
        try {
          evaluateEditableMesh(tier.spec, [loopCutOp]);
        } catch (err) {
          lastError = err;
        }
        loopSamples.push(performance.now() - t0);
      }
      expect(lastError, `loop_cut/${tier.name} must reject`).toBeInstanceOf(MeshKernelError);
      expect(String(lastError), `loop_cut/${tier.name} error`).toMatch(
        /unsupported mesh op: loop_cut/
      );
      const loopStats = computeStats(loopSamples);
      logBench("loop_cut", tier, loopStats, 0, " supported=false reason=unsupported_op");
      expect(loopStats.p95, `loop_cut/${tier.name} rejection p95`).toBeLessThan(250);
    }

    const totalMs = performance.now() - suiteStart;
    console.log(`[BENCH] ts/suite total=${totalMs.toFixed(1)}ms`);
    expect(totalMs).toBeLessThan(5000);
  }, 30000);
});
