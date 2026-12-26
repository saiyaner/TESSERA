import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  EditableMeshTs,
  MAX_FACES,
  MAX_OPS,
  MAX_VERTS,
  MeshKernelError,
  evaluateEditableMesh,
  type EvaluatedMeshData,
} from "./meshKernelTs";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";
import {
  initSync,
  evaluate_mesh_ops_wasm,
  evaluate_mesh_ops_wasm_packed,
} from "../wasm/mesh-kernel/wasm_mesh_kernel";

// ---------------------------------------------------------------------------
// Matching Rust suite: crates/wasm-mesh-kernel/tests/adversarial_geometry_tests.rs
// ---------------------------------------------------------------------------

type Vec3 = [number, number, number];

interface Golden {
  label: string;
  v: number;
  e: number;
  f: number;
  t: number;
  min: Vec3;
  max: Vec3;
  closed: boolean;
  tol: number;
}

interface GoldenCase {
  primitive: PrimitiveSpec;
  ops: MeshEditOp[];
  golden: Golden;
}

const UNIT_BOX_VERTS: Vec3[] = [
  [-0.5, -0.5, 0.5],
  [0.5, -0.5, 0.5],
  [0.5, -0.5, -0.5],
  [-0.5, -0.5, -0.5],
  [-0.5, 0.5, 0.5],
  [0.5, 0.5, 0.5],
  [0.5, 0.5, -0.5],
  [-0.5, 0.5, -0.5],
];

const UNIT_BOX_FACES: number[][] = [
  [4, 5, 6, 7],
  [3, 2, 1, 0],
  [0, 1, 5, 4],
  [2, 3, 7, 6],
  [1, 2, 6, 5],
  [3, 0, 4, 7],
];

function boxSpec(width = 1, height = 1, depth = 1): PrimitiveSpec {
  return { type: "box", params: { width, height, depth } };
}

function planeSpec(
  width: number,
  height: number,
  widthSegments: number,
  heightSegments: number
): PrimitiveSpec {
  return {
    type: "plane",
    params: { width, height, widthSegments, heightSegments },
  };
}

function sphereSpec(radius: number, widthSegments: number, heightSegments: number): PrimitiveSpec {
  return { type: "sphere", params: { radius, widthSegments, heightSegments } };
}

function torus6x8Spec(): PrimitiveSpec {
  return {
    type: "torus",
    params: { radius: 0.55, tube: 0.18, radialSegments: 6, tubularSegments: 8 },
  };
}

function ids(count: number): number[] {
  return Array.from({ length: count }, (_, index) => index);
}

function collapseOps(extra: MeshEditOp[] = []): MeshEditOp[] {
  return [
    { op: "move_vertices", vertex_ids: [4], delta: [0.5, 0, -0.5] },
    { op: "move_vertices", vertex_ids: [5], delta: [-0.5, 0, -0.5] },
    { op: "move_vertices", vertex_ids: [6], delta: [-0.5, 0, 0.5] },
    { op: "move_vertices", vertex_ids: [7], delta: [0.5, 0, 0.5] },
    ...extra,
  ];
}

function chain64Ops(): MeshEditOp[] {
  const ops: MeshEditOp[] = [
    { op: "extrude_faces", face_ids: [0], distance: 0.25 },
    { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
    { op: "bevel_edges", edge_ids: [0, 1], offset: 0.1 },
    { op: "subdivide", levels: 1, smooth: true },
  ];
  for (let i = 4; i < MAX_OPS; i += 1) {
    ops.push({
      op: "move_vertices",
      vertex_ids: [i % 8, (i * 7) % 16],
      delta: [((i % 3) - 1) * 0.01, 0.005, ((i % 5) - 2) * 0.002],
    });
  }
  return ops;
}

function torusCheckerIds(): number[] {
  const result: number[] = [];
  for (let i = 0; i < 8; i += 1) {
    for (let j = 0; j < 6; j += 1) {
      if ((i + j) % 2 === 0) result.push(i * 6 + j);
    }
  }
  return result;
}

function boundsOf(data: EvaluatedMeshData): { min: Vec3; max: Vec3 } {
  const min: Vec3 = [Infinity, Infinity, Infinity];
  const max: Vec3 = [-Infinity, -Infinity, -Infinity];
  for (let i = 0; i < data.vertexCount; i += 1) {
    for (let axis = 0; axis < 3; axis += 1) {
      const value = data.controlVertices[i * 3 + axis] ?? 0;
      if (value < min[axis]!) min[axis] = value;
      if (value > max[axis]!) max[axis] = value;
    }
  }
  return { min, max };
}

function edgeIncidence(data: EvaluatedMeshData): Map<number, number> {
  const incidence = new Map<number, number>();
  for (let fi = 0; fi < data.faceCount; fi += 1) {
    const start = data.faceVertOffsets[fi] ?? 0;
    const end = data.faceVertOffsets[fi + 1] ?? start;
    const k = end - start;
    if (k < 2) continue;
    for (let i = 0; i < k; i += 1) {
      const a = data.faceVertIndices[start + i] ?? 0;
      const b = data.faceVertIndices[start + ((i + 1) % k)] ?? 0;
      const key = a <= b ? a * 1_000_000 + b : b * 1_000_000 + a;
      incidence.set(key, (incidence.get(key) ?? 0) + 1);
    }
  }
  return incidence;
}

function assertBufferInvariants(data: EvaluatedMeshData, label: string): void {
  expect(data.vertexCount, `${label}: vertex budget`).toBeLessThanOrEqual(MAX_VERTS);
  expect(data.faceCount, `${label}: face budget`).toBeLessThanOrEqual(MAX_FACES);
  expect(data.positions.length % 3, `${label}: positions % 3`).toBe(0);
  const cornerCount = data.positions.length / 3;
  expect(data.normals.length, `${label}: normals`).toBe(data.positions.length);
  expect(data.uvs.length, `${label}: uvs`).toBe(cornerCount * 2);
  expect(data.controlVertices.length, `${label}: controlVertices`).toBe(data.vertexCount * 3);
  expect(data.edgeSegments.length, `${label}: edgeSegments`).toBe(data.edgeCount * 6);
  expect(data.edgeVertexPairs.length, `${label}: edgeVertexPairs`).toBe(data.edgeCount * 2);
  expect(data.faceCenters.length, `${label}: faceCenters`).toBe(data.faceCount * 3);
  expect(data.faceNormals.length, `${label}: faceNormals`).toBe(data.faceCount * 3);
  expect(data.faceVertOffsets.length, `${label}: faceVertOffsets`).toBe(data.faceCount + 1);
  expect(data.faceVertIndices.length, `${label}: faceVertIndices`).toBe(
    data.faceVertOffsets[data.faceCount]
  );
  expect(data.indices.length, `${label}: indices`).toBe(data.triangleCount * 3);
  expect(data.triFaceIds.length, `${label}: triFaceIds`).toBe(data.triangleCount);

  const arrays: Array<[string, ArrayLike<number>]> = [
    ["positions", data.positions],
    ["normals", data.normals],
    ["uvs", data.uvs],
    ["controlVertices", data.controlVertices],
    ["edgeSegments", data.edgeSegments],
    ["faceCenters", data.faceCenters],
    ["faceNormals", data.faceNormals],
  ];
  for (const [name, arr] of arrays) {
    for (let i = 0; i < arr.length; i += 1) {
      const value = arr[i] ?? Number.NaN;
      if (!Number.isFinite(value)) {
        throw new Error(`${label}: non-finite ${name}[${i}]`);
      }
    }
  }
  for (let i = 0; i < data.indices.length; i += 1) {
    const idx = data.indices[i] ?? 0;
    if (idx >= cornerCount) {
      throw new Error(`${label}: indices[${i}] out of bounds (${cornerCount})`);
    }
  }
  for (let i = 0; i < data.edgeVertexPairs.length; i += 1) {
    const idx = data.edgeVertexPairs[i] ?? 0;
    if (idx >= data.vertexCount) {
      throw new Error(`${label}: edgeVertexPairs[${i}] out of bounds`);
    }
  }
  for (let i = 0; i < data.faceVertIndices.length; i += 1) {
    const idx = data.faceVertIndices[i] ?? 0;
    if (idx >= data.vertexCount) {
      throw new Error(`${label}: faceVertIndices[${i}] out of bounds`);
    }
  }
  for (let i = 0; i < data.triFaceIds.length; i += 1) {
    const faceId = data.triFaceIds[i] ?? 0;
    if (faceId >= data.faceCount) {
      throw new Error(`${label}: triFaceIds[${i}] out of bounds`);
    }
  }
  let previous = 0;
  for (let i = 0; i < data.faceVertOffsets.length; i += 1) {
    const offset = data.faceVertOffsets[i] ?? 0;
    if (offset < previous) {
      throw new Error(`${label}: faceVertOffsets[${i}] decreases`);
    }
    if (offset > data.faceVertIndices.length) {
      throw new Error(`${label}: faceVertOffsets[${i}] exceeds corner count`);
    }
    previous = offset;
  }
  expect(previous, `${label}: final faceVertOffsets`).toBe(data.faceVertIndices.length);
}

function assertGolden(data: EvaluatedMeshData, golden: Golden): void {
  const label = golden.label;
  assertBufferInvariants(data, label);
  expect(data.vertexCount, `${label}: vertexCount`).toBe(golden.v);
  expect(data.edgeCount, `${label}: edgeCount`).toBe(golden.e);
  expect(data.faceCount, `${label}: faceCount`).toBe(golden.f);
  expect(data.triangleCount, `${label}: triangleCount`).toBe(golden.t);
  const bounds = boundsOf(data);
  for (let axis = 0; axis < 3; axis += 1) {
    expect(
      Math.abs((bounds.min[axis] ?? 0) - (golden.min[axis] ?? 0)),
      `${label}: min[${axis}] expected ${golden.min[axis]} got ${bounds.min[axis]}`
    ).toBeLessThanOrEqual(golden.tol);
    expect(
      Math.abs((bounds.max[axis] ?? 0) - (golden.max[axis] ?? 0)),
      `${label}: max[${axis}] expected ${golden.max[axis]} got ${bounds.max[axis]}`
    ).toBeLessThanOrEqual(golden.tol);
  }
  const incidence = edgeIncidence(data);
  expect(incidence.size, `${label}: edge incidence entries`).toBeGreaterThan(0);
  for (const [key, count] of incidence) {
    if (golden.closed) {
      expect(count, `${label}: edge ${key} incidence`).toBe(2);
    } else {
      expect(count, `${label}: edge ${key} max incidence`).toBeLessThanOrEqual(2);
    }
  }
}

function evaluateCustom(vertices: Vec3[], faces: number[][], ops: MeshEditOp[]): EvaluatedMeshData {
  const mesh = new EditableMeshTs(
    vertices.map((v): Vec3 => [v[0], v[1], v[2]]),
    faces.map((face) => [...face])
  );
  mesh.applyOps(ops);
  return mesh.triangulateToBuffers();
}

function checkCustom(
  label: string,
  vertices: Vec3[],
  faces: number[][],
  ops: MeshEditOp[],
  golden: Omit<Golden, "label">
): void {
  assertGolden(evaluateCustom(vertices, faces, ops), { label, ...golden });
}

function expectSameMesh(a: EvaluatedMeshData, b: EvaluatedMeshData, label: string): void {
  expect(b.vertexCount, `${label}: vertexCount`).toBe(a.vertexCount);
  expect(b.edgeCount, `${label}: edgeCount`).toBe(a.edgeCount);
  expect(b.faceCount, `${label}: faceCount`).toBe(a.faceCount);
  expect(b.triangleCount, `${label}: triangleCount`).toBe(a.triangleCount);
  const keys = [
    "positions",
    "normals",
    "uvs",
    "indices",
    "triFaceIds",
    "controlVertices",
    "edgeSegments",
    "edgeVertexPairs",
    "faceCenters",
    "faceNormals",
    "faceVertOffsets",
    "faceVertIndices",
  ] as const;
  for (const key of keys) {
    expect(Array.from(b[key]), `${label}: ${key}`).toEqual(Array.from(a[key]));
  }
}

function goldenCases(): GoldenCase[] {
  const box = boxSpec();
  const huge = boxSpec(1e6, 1e6, 1e6);
  const box2: PrimitiveSpec = {
    type: "box",
    params: { widthSegments: 2, heightSegments: 2, depthSegments: 2 },
  };
  const sphere12 = sphereSpec(0.6, 12, 8);
  const sphere32 = sphereSpec(0.6, 32, 4);
  const plane11 = planeSpec(2, 2, 1, 1);
  const plane22 = planeSpec(2, 2, 2, 2);
  const plane4 = planeSpec(2, 2, 4, 4);
  const torus = torus6x8Spec();
  const s3: MeshEditOp = { op: "subdivide", levels: 3, smooth: true };
  const collapseExtrude: MeshEditOp[] = [
    ...collapseOps(),
    { op: "extrude_faces", face_ids: [0], distance: 0.5 },
  ];
  const collapseInset: MeshEditOp[] = [
    ...collapseOps(),
    { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.1 },
  ];
  const collapseBevel0: MeshEditOp[] = [
    ...collapseOps(),
    { op: "bevel_edges", edge_ids: [0], offset: 0.12 },
  ];
  const collapseBevelAll: MeshEditOp[] = [
    ...collapseOps(),
    { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
  ];
  const collapseSubdivFlat: MeshEditOp[] = [
    ...collapseOps(),
    { op: "subdivide", levels: 1, smooth: false },
  ];
  const collapseSubdivSmooth: MeshEditOp[] = [
    ...collapseOps(),
    { op: "subdivide", levels: 1, smooth: true },
  ];
  const plane4Checker = [0, 2, 5, 7, 8, 10, 13, 15];
  const subdivChecker = [0, 2, 4, 6, 8, 10, 12, 14];
  const foldBox = [{ op: "move_vertices", vertex_ids: [4], delta: [1, -1, 0] }] as MeshEditOp[];
  const foldBox2 = [
    { op: "move_vertices", vertex_ids: [0], delta: [0.4, -0.4, 0.4] },
  ] as MeshEditOp[];
  const foldSphere12 = [
    { op: "move_vertices", vertex_ids: [0], delta: [0.3, -0.4, 0.2] },
  ] as MeshEditOp[];
  const foldSphere32 = [
    { op: "move_vertices", vertex_ids: [0], delta: [0.1, -0.6, -0.1] },
  ] as MeshEditOp[];

  return [
    // --- Degenerate faces & collapsed geometry ---
    {
      primitive: box,
      ops: collapseOps(),
      golden: {
        label: "collapse-only",
        v: 8,
        e: 12,
        f: 6,
        t: 12,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseExtrude,
      golden: {
        label: "collapse-extrude",
        v: 12,
        e: 20,
        f: 10,
        t: 20,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 1, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseInset,
      golden: {
        label: "collapse-inset",
        v: 12,
        e: 20,
        f: 10,
        t: 20,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.6000000238418579, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseBevel0,
      golden: {
        label: "collapse-bevel0",
        v: 10,
        e: 15,
        f: 7,
        t: 16,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.4399999976158142],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseBevelAll,
      golden: {
        label: "collapse-bevel-all",
        v: 24,
        e: 48,
        f: 26,
        t: 44,
        min: [-0.4399999976158142, -0.5, -0.4399999976158142],
        max: [0.4399999976158142, 0.5, 0.4399999976158142],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseSubdivFlat,
      golden: {
        label: "collapse-subdiv-flat",
        v: 26,
        e: 48,
        f: 24,
        t: 48,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: collapseSubdivSmooth,
      golden: {
        label: "collapse-subdiv-smooth",
        v: 26,
        e: 48,
        f: 24,
        t: 48,
        min: [-0.3125, -0.5, -0.3125],
        max: [0.3125, 0.5, 0.3125],
        closed: true,
        tol: 1e-4,
      },
    },
    // --- Extreme 1e6 coordinates followed by ops ---
    {
      primitive: huge,
      ops: [{ op: "extrude_faces", face_ids: [0], distance: 100000 }],
      golden: {
        label: "huge-extrude",
        v: 12,
        e: 20,
        f: 10,
        t: 20,
        min: [-500000, -500000, -500000],
        max: [500000, 600000, 500000],
        closed: true,
        tol: 1,
      },
    },
    {
      primitive: huge,
      ops: [{ op: "inset_faces", face_ids: [0], amount: 0.25, depth: 100000 }],
      golden: {
        label: "huge-inset",
        v: 12,
        e: 20,
        f: 10,
        t: 20,
        min: [-500000, -500000, -500000],
        max: [500000, 600000, 500000],
        closed: true,
        tol: 1,
      },
    },
    {
      primitive: huge,
      ops: [{ op: "bevel_edges", edge_ids: [0], offset: 0.45 }],
      golden: {
        label: "huge-bevel0",
        v: 10,
        e: 15,
        f: 7,
        t: 16,
        min: [-500000, -500000, -500000],
        max: [500000, 500000, 500000],
        closed: true,
        tol: 1,
      },
    },
    {
      primitive: huge,
      ops: [{ op: "subdivide", levels: 1, smooth: false }],
      golden: {
        label: "huge-subdiv-flat",
        v: 26,
        e: 48,
        f: 24,
        t: 48,
        min: [-500000, -500000, -500000],
        max: [500000, 500000, 500000],
        closed: true,
        tol: 1,
      },
    },
    {
      primitive: huge,
      ops: [{ op: "subdivide", levels: 1, smooth: true }],
      golden: {
        label: "huge-subdiv-smooth",
        v: 26,
        e: 48,
        f: 24,
        t: 48,
        min: [-500000, -500000, -500000],
        max: [500000, 500000, 500000],
        closed: true,
        tol: 1,
      },
    },
    // --- Non-manifold, corner-touch, checkerboard, folded bevels, open boundaries ---
    {
      primitive: plane22,
      ops: [
        { op: "subdivide", levels: 1, smooth: false },
        { op: "extrude_faces", face_ids: subdivChecker, distance: 0.5 },
      ],
      golden: {
        label: "subdivided-plane-checker-extrude",
        v: 57,
        e: 104,
        f: 48,
        t: 96,
        min: [-1, 0, -1],
        max: [1, 0.5, 1],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: plane4,
      ops: [{ op: "extrude_faces", face_ids: plane4Checker, distance: 0.5 }],
      golden: {
        label: "plane4-checker-extrude",
        v: 57,
        e: 104,
        f: 48,
        t: 96,
        min: [-1, 0, -1],
        max: [1, 0.5, 1],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: plane4,
      ops: [{ op: "inset_faces", face_ids: plane4Checker, amount: 0.25, depth: 0.1 }],
      golden: {
        label: "plane4-checker-inset",
        v: 57,
        e: 104,
        f: 48,
        t: 96,
        min: [-1, 0, -1],
        max: [1, 0.10000000149011612, 1],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: torus,
      ops: [{ op: "extrude_faces", face_ids: torusCheckerIds(), distance: 0.2 }],
      golden: {
        label: "torus6x8-checker-extrude",
        v: 144,
        e: 288,
        f: 144,
        t: 288,
        min: [-0.7300000190734863, -0.15588457882404327, -0.7300000190734863],
        max: [0.7300000190734863, 0.3558845818042755, 0.7300000190734863],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: torus,
      ops: [{ op: "inset_faces", face_ids: torusCheckerIds(), amount: 0.25, depth: 0.05 }],
      golden: {
        label: "torus6x8-checker-inset",
        v: 144,
        e: 288,
        f: 144,
        t: 288,
        min: [-0.7344292402267456, -0.20588457584381104, -0.7344292402267456],
        max: [0.7344292402267456, 0.20588457584381104, 0.7344292402267456],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: [...foldBox, { op: "bevel_edges", edge_ids: [8], offset: 0.12 }],
      golden: {
        label: "fold-v3-bevel-single",
        v: 10,
        e: 15,
        f: 7,
        t: 16,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: [...foldBox, { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 }],
      golden: {
        label: "fold-v3-bevel-all",
        v: 24,
        e: 48,
        f: 26,
        t: 44,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box2,
      ops: [...foldBox2, { op: "bevel_edges", edge_ids: ids(48), offset: 0.12 }],
      golden: {
        label: "fold-v4-bevel-all",
        v: 96,
        e: 192,
        f: 98,
        t: 188,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.8040000200271606],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box2,
      ops: [...foldBox2, { op: "bevel_edges", edge_ids: [0, 5, 13], offset: 0.12 }],
      golden: {
        label: "fold-v4-bevel-partial",
        v: 34,
        e: 62,
        f: 30,
        t: 64,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.8519999980926514],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: sphere12,
      ops: [...foldSphere12, { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 }],
      golden: {
        label: "fold-v12-bevel-pole",
        v: 121,
        e: 240,
        f: 121,
        t: 238,
        min: [-0.6000000238418579, -0.6000000238418579, -0.6000000238418579],
        max: [0.6000000238418579, 0.5543277263641357, 0.6000000238418579],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: sphere32,
      ops: [...foldSphere32, { op: "bevel_edges", edge_ids: ids(32), offset: 0.08 }],
      golden: {
        label: "fold-v32-bevel-pole",
        v: 193,
        e: 384,
        f: 193,
        t: 382,
        min: [-0.6000000238418579, -0.6000000238418579, -0.6000000238418579],
        max: [0.6000000238418579, 0.4242640733718872, 0.6000000238418579],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: sphere32,
      ops: [...foldSphere32, { op: "bevel_edges", edge_ids: ids(224), offset: 0.08 }],
      golden: {
        label: "fold-v32-bevel-all",
        v: 448,
        e: 896,
        f: 450,
        t: 892,
        min: [-0.5850188136100769, -0.5718822479248047, -0.5850188136100769],
        max: [0.5850188136100769, 0.3903229534626007, 0.5850188136100769],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: [{ op: "bevel_edges", edge_ids: [8, 10, 11], offset: 0.12 }],
      golden: {
        label: "box-partial-ring3",
        v: 12,
        e: 19,
        f: 9,
        t: 20,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box2,
      ops: [{ op: "bevel_edges", edge_ids: ids(24), offset: 0.12 }],
      golden: {
        label: "box2-partial-24",
        v: 70,
        e: 134,
        f: 66,
        t: 136,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: plane22,
      ops: [{ op: "bevel_edges", edge_ids: ids(12), offset: 0.12 }],
      golden: {
        label: "plane22-bevel-all",
        v: 16,
        e: 24,
        f: 9,
        t: 18,
        min: [-0.8799999952316284, 0, -0.8799999952316284],
        max: [0.8799999952316284, 0, 0.8799999952316284],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: plane22,
      ops: [
        { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
        { op: "subdivide", levels: 1, smooth: true },
      ],
      golden: {
        label: "plane22-bevel-subdiv-smooth",
        v: 49,
        e: 84,
        f: 36,
        t: 72,
        min: [-0.8799999952316284, 0, -0.8799999952316284],
        max: [0.8799999952316284, 0, 0.8799999952316284],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: plane11,
      ops: [{ op: "bevel_edges", edge_ids: ids(4), offset: 0.12 }],
      golden: {
        label: "plane11-bevel-all",
        v: 4,
        e: 4,
        f: 1,
        t: 2,
        min: [-0.7599999904632568, 0, -0.7599999904632568],
        max: [0.7599999904632568, 0, 0.7599999904632568],
        closed: false,
        tol: 1e-4,
      },
    },
    {
      primitive: plane11,
      ops: [
        { op: "bevel_edges", edge_ids: ids(4), offset: 0.12 },
        { op: "subdivide", levels: 1, smooth: true },
      ],
      golden: {
        label: "plane11-bevel-subdiv-smooth",
        v: 9,
        e: 12,
        f: 4,
        t: 8,
        min: [-0.7599999904632568, 0, -0.7599999904632568],
        max: [0.7599999904632568, 0, 0.7599999904632568],
        closed: false,
        tol: 1e-4,
      },
    },
    // --- 64-op chain & near-ceiling subdivision ---
    {
      primitive: box,
      ops: chain64Ops(),
      golden: {
        label: "chain64",
        v: 68,
        e: 132,
        f: 66,
        t: 132,
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.8438888788223267, 0.5],
        closed: true,
        tol: 1e-4,
      },
    },
    {
      primitive: box,
      ops: [s3, s3, { op: "subdivide", levels: 1, smooth: true }],
      golden: {
        label: "budget-near-7levels",
        v: 98306,
        e: 196608,
        f: 98304,
        t: 196608,
        min: [-0.4197719097137451, -0.4197719097137451, -0.4197719097137451],
        max: [0.4197719097137451, 0.4197719097137451, 0.4197719097137451],
        closed: true,
        tol: 1e-4,
      },
    },
  ];
}

function buildBipyramid(): { verts: Vec3[]; faces: number[][] } {
  const verts: Vec3[] = [[0, 1, 0]];
  for (let i = 0; i < 5; i += 1) {
    const a = (i / 5) * Math.PI * 2;
    verts.push([Math.cos(a), 0, Math.sin(a)]);
  }
  verts.push([0, -1, 0]);
  const faces: number[][] = [];
  for (let i = 0; i < 5; i += 1) {
    const a = 1 + i;
    const b = 1 + ((i + 1) % 5);
    faces.push([0, b, a]);
    faces.push([6, a, b]);
  }
  return { verts, faces };
}

describe("adversarial geometry torture (TS 1:1 parity with Rust)", () => {
  it("degenerate faces & collapsed geometry: zero-area, inverted, flipped, tiny 1e-12", () => {
    const zeroVerts: Vec3[] = [
      [0, 0, 0],
      [1, 0, 0],
      [2, 0, 0],
      [3, 0, 0],
    ];
    const zeroFaces = [[0, 1, 2, 3]];
    checkCustom("zeroquad-base", zeroVerts, zeroFaces, [], {
      v: 4,
      e: 4,
      f: 1,
      t: 2,
      min: [0, 0, 0],
      max: [3, 0, 0],
      closed: false,
      tol: 1e-4,
    });
    checkCustom("zeroquad-extrude", zeroVerts, zeroFaces, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ], {
      v: 8,
      e: 12,
      f: 5,
      t: 10,
      min: [0, 0, 0],
      max: [3, 0.5, 0],
      closed: false,
      tol: 1e-4,
    });
    checkCustom("zeroquad-inset", zeroVerts, zeroFaces, [
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.1 },
    ], {
      v: 8,
      e: 12,
      f: 5,
      t: 10,
      min: [0, 0, 0],
      max: [3, 0.10000000149011612, 0],
      closed: false,
      tol: 1e-4,
    });
    checkCustom("zeroquad-bevel", zeroVerts, zeroFaces, [
      { op: "bevel_edges", edge_ids: [0, 1, 2, 3], offset: 0.12 },
    ], {
      v: 4,
      e: 4,
      f: 1,
      t: 2,
      min: [0.47999998927116394, 0, 0],
      max: [2.5199999809265137, 0, 0],
      closed: false,
      tol: 1e-4,
    });
    checkCustom("zeroquad-subdiv-flat", zeroVerts, zeroFaces, [
      { op: "subdivide", levels: 1, smooth: false },
    ], {
      v: 9,
      e: 12,
      f: 4,
      t: 8,
      min: [0, 0, 0],
      max: [3, 0, 0],
      closed: false,
      tol: 1e-4,
    });
    checkCustom("zeroquad-subdiv-smooth", zeroVerts, zeroFaces, [
      { op: "subdivide", levels: 1, smooth: true },
    ], {
      v: 9,
      e: 12,
      f: 4,
      t: 8,
      min: [0.5, 0, 0],
      max: [2.5, 0, 0],
      closed: false,
      tol: 1e-4,
    });

    const invVerts = UNIT_BOX_VERTS.map((v): Vec3 => [v[0], v[1], v[2]]);
    const invFaces = UNIT_BOX_FACES.map((face) => [...face].reverse());
    checkCustom("invbox-base", invVerts, invFaces, [], {
      v: 8, e: 12, f: 6, t: 12,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-extrude", invVerts, invFaces, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ], {
      v: 12, e: 20, f: 10, t: 20,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-inset", invVerts, invFaces, [
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
    ], {
      v: 12, e: 20, f: 10, t: 20,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-bevel0", invVerts, invFaces, [
      { op: "bevel_edges", edge_ids: [0], offset: 0.12 },
    ], {
      v: 10, e: 15, f: 7, t: 16,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-bevel-all", invVerts, invFaces, [
      { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
    ], {
      v: 24, e: 48, f: 26, t: 44,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-subdiv-flat", invVerts, invFaces, [
      { op: "subdivide", levels: 1, smooth: false },
    ], {
      v: 26, e: 48, f: 24, t: 48,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("invbox-subdiv-smooth", invVerts, invFaces, [
      { op: "subdivide", levels: 1, smooth: true },
    ], {
      v: 26, e: 48, f: 24, t: 48,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });

    const flipFaces = UNIT_BOX_FACES.map((face) => [...face]);
    flipFaces[0]?.reverse();
    checkCustom("flipface-extrude", invVerts, flipFaces, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ], {
      v: 12, e: 20, f: 10, t: 20,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: true, tol: 1e-4,
    });
    checkCustom("flipface-bevel-all", invVerts, flipFaces, [
      { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
    ], {
      v: 24, e: 48, f: 22, t: 36,
      min: [-0.5, -0.5, -0.5], max: [0.5, 0.5, 0.5], closed: false, tol: 1e-4,
    });

    const tinyVerts = UNIT_BOX_VERTS.map((v): Vec3 => [v[0] * 1e-12, v[1] * 1e-12, v[2] * 1e-12]);
    const tinyMin: Vec3 = [
      -4.999999980020986e-13,
      -4.999999980020986e-13,
      -4.999999980020986e-13,
    ];
    const tinyMax: Vec3 = [
      4.999999980020986e-13,
      4.999999980020986e-13,
      4.999999980020986e-13,
    ];
    const tinyTol = 1e-24;
    checkCustom("tiny-base", tinyVerts, UNIT_BOX_FACES, [], {
      v: 8, e: 12, f: 6, t: 12, min: tinyMin, max: tinyMax, closed: true, tol: tinyTol,
    });
    const tinyExtrudeMax: Vec3 = [
      4.999999980020986e-13,
      1.4999999940062958e-12,
      4.999999980020986e-13,
    ];
    checkCustom("tiny-extrude", tinyVerts, UNIT_BOX_FACES, [
      { op: "extrude_faces", face_ids: [0], distance: 1e-12 },
    ], {
      v: 12, e: 20, f: 10, t: 20, min: tinyMin, max: tinyExtrudeMax, closed: true, tol: tinyTol,
    });
    checkCustom("tiny-inset", tinyVerts, UNIT_BOX_FACES, [
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 1e-12 },
    ], {
      v: 12, e: 20, f: 10, t: 20, min: tinyMin, max: tinyExtrudeMax, closed: true, tol: tinyTol,
    });
    checkCustom("tiny-bevel0", tinyVerts, UNIT_BOX_FACES, [
      { op: "bevel_edges", edge_ids: [0], offset: 0.12 },
    ], {
      v: 10, e: 15, f: 7, t: 16, min: tinyMin, max: tinyMax, closed: true, tol: tinyTol,
    });
    checkCustom("tiny-subdiv-flat", tinyVerts, UNIT_BOX_FACES, [
      { op: "subdivide", levels: 1, smooth: false },
    ], {
      v: 26, e: 48, f: 24, t: 48, min: tinyMin, max: tinyMax, closed: true, tol: tinyTol,
    });
    checkCustom("tiny-subdiv-smooth", tinyVerts, UNIT_BOX_FACES, [
      { op: "subdivide", levels: 1, smooth: true },
    ], {
      v: 26, e: 48, f: 24, t: 48, min: tinyMin, max: tinyMax, closed: true, tol: tinyTol,
    });
  });

  it("non-manifold & corner-touch edge cases: folded valence-5 bipyramid bevel", () => {
    const { verts, faces } = buildBipyramid();
    const foldApex: MeshEditOp = { op: "move_vertices", vertex_ids: [0], delta: [0.3, -0.5, 0.2] };
    checkCustom("fold-v5-bevel-all", verts, faces, [
      foldApex,
      { op: "bevel_edges", edge_ids: ids(15), offset: 0.15 },
    ], {
      v: 30,
      e: 60,
      f: 32,
      t: 56,
      min: [-0.6876644492149353, -0.699999988079071, -0.753907322883606],
      max: [0.7913525700569153, 0.3499999940395355, 0.7839073538780212],
      closed: true,
      tol: 1e-3,
    });
    checkCustom("fold-v5-bevel-single", verts, faces, [
      foldApex,
      { op: "bevel_edges", edge_ids: [0], offset: 0.15 },
    ], {
      v: 12,
      e: 23,
      f: 13,
      t: 20,
      min: [-0.80901700258255, -1, -0.9510565400123596],
      max: [0.8963525295257568, 0.42500001192092896, 0.9510565400123596],
      closed: true,
      tol: 1e-3,
    });
  });

  it("64-op boundary chains & budget ceilings", () => {
    const ops64 = chain64Ops();
    expect(ops64.length).toBe(64);
    expect(ops64.length).toBe(MAX_OPS);
    const ok = evaluateEditableMesh(boxSpec(), ops64);
    assertBufferInvariants(ok, "chain64");
    expect([ok.vertexCount, ok.edgeCount, ok.faceCount, ok.triangleCount]).toEqual([
      68, 132, 66, 132,
    ]);

    const ops65 = [...ops64, { op: "move_vertices", vertex_ids: [0], delta: [0, 0, 0] }];
    expect(() => evaluateEditableMesh(boxSpec(), ops65)).toThrow(MeshKernelError);
    let caught: unknown = null;
    try {
      evaluateEditableMesh(boxSpec(), ops65);
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(MeshKernelError);
    expect((caught as Error).message).toMatch(/too many mesh ops: 65 exceeds maximum 64/);

    const s3: MeshEditOp = { op: "subdivide", levels: 3, smooth: true };
    let budgetErr: unknown = null;
    try {
      evaluateEditableMesh(boxSpec(), [s3, s3, s3]);
    } catch (err) {
      budgetErr = err;
    }
    expect(budgetErr).toBeInstanceOf(MeshKernelError);
    const budgetMsg = (budgetErr as Error).message;
    expect(budgetMsg).toMatch(/mesh budget exceeded/);
    expect(budgetMsg).toContain("393218");
    expect(budgetMsg).toContain("393216");
    expect(budgetMsg).toContain("limits: 100000 vertices, 100000 faces");
  });

  it("golden topological invariants match Rust suite", () => {
    const cases = goldenCases();
    expect(cases.length).toBe(32);
    for (const { primitive, ops, golden } of cases) {
      assertGolden(evaluateEditableMesh(primitive, ops), golden);
    }
  });

  it("is deterministic across repeated adversarial evaluations", () => {
    const chainA = evaluateEditableMesh(boxSpec(), chain64Ops());
    const chainB = evaluateEditableMesh(boxSpec(), chain64Ops());
    expectSameMesh(chainA, chainB, "chain64 repeat");
    const collapseA = evaluateEditableMesh(boxSpec(), collapseOps());
    const collapseB = evaluateEditableMesh(boxSpec(), collapseOps());
    expectSameMesh(collapseA, collapseB, "collapse repeat");
  });
});

// ---------------------------------------------------------------------------
// Bundled WASM (initSync) differential parity for supported explicit chains
// ---------------------------------------------------------------------------

interface RawWasmMeshOutput {
  positions: number[];
  normals: number[];
  uvs: number[];
  indices: number[];
  tri_face_ids: number[];
  control_vertices: number[];
  edge_segments: number[];
  edge_vertex_pairs: number[];
  face_centers: number[];
  face_normals: number[];
  face_vert_offsets: number[];
  face_vert_indices: number[];
  vertex_count: number;
  edge_count: number;
  face_count: number;
  triangle_count: number;
}

let wasmReady = false;
let wasmLoadError: unknown = null;
try {
  const wasmBytes = readFileSync(
    fileURLToPath(new URL("../wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm", import.meta.url))
  );
  initSync({ module: wasmBytes });
  wasmReady = true;
} catch (err) {
  wasmLoadError = err;
}

function callWasm(primitive: PrimitiveSpec, ops: MeshEditOp[]): RawWasmMeshOutput {
  return evaluate_mesh_ops_wasm(
    JSON.stringify(primitive),
    JSON.stringify(ops)
  ) as RawWasmMeshOutput;
}

function rawToData(raw: RawWasmMeshOutput): EvaluatedMeshData {
  return {
    positions: new Float32Array(raw.positions),
    normals: new Float32Array(raw.normals),
    uvs: new Float32Array(raw.uvs),
    indices: new Uint32Array(raw.indices),
    triFaceIds: new Uint32Array(raw.tri_face_ids),
    controlVertices: new Float32Array(raw.control_vertices),
    edgeSegments: new Float32Array(raw.edge_segments),
    edgeVertexPairs: new Uint32Array(raw.edge_vertex_pairs),
    faceCenters: new Float32Array(raw.face_centers),
    faceNormals: new Float32Array(raw.face_normals),
    faceVertOffsets: new Uint32Array(raw.face_vert_offsets),
    faceVertIndices: new Uint32Array(raw.face_vert_indices),
    vertexCount: raw.vertex_count,
    edgeCount: raw.edge_count,
    faceCount: raw.face_count,
    triangleCount: raw.triangle_count,
  };
}

function maxAbsDiff(a: ArrayLike<number>, b: ArrayLike<number>): number {
  if (a.length !== b.length) return Infinity;
  let max = 0;
  for (let i = 0; i < a.length; i += 1) {
    const diff = Math.abs((a[i] ?? 0) - (b[i] ?? 0));
    if (diff > max) max = diff;
  }
  return max;
}

function expectWasmParity(
  tsData: EvaluatedMeshData,
  raw: RawWasmMeshOutput,
  label: string,
  compareUvs: boolean
): void {
  const wasmData = rawToData(raw);
  expect(wasmData.vertexCount, `${label}: vertexCount`).toBe(tsData.vertexCount);
  expect(wasmData.edgeCount, `${label}: edgeCount`).toBe(tsData.edgeCount);
  expect(wasmData.faceCount, `${label}: faceCount`).toBe(tsData.faceCount);
  expect(wasmData.triangleCount, `${label}: triangleCount`).toBe(tsData.triangleCount);
  expect(Array.from(wasmData.indices), `${label}: indices`).toEqual(Array.from(tsData.indices));
  expect(Array.from(wasmData.triFaceIds), `${label}: triFaceIds`).toEqual(
    Array.from(tsData.triFaceIds)
  );
  expect(Array.from(wasmData.edgeVertexPairs), `${label}: edgeVertexPairs`).toEqual(
    Array.from(tsData.edgeVertexPairs)
  );
  expect(Array.from(wasmData.faceVertOffsets), `${label}: faceVertOffsets`).toEqual(
    Array.from(tsData.faceVertOffsets)
  );
  expect(Array.from(wasmData.faceVertIndices), `${label}: faceVertIndices`).toEqual(
    Array.from(tsData.faceVertIndices)
  );
  const tolerance = 5e-4;
  const pairs: Array<[string, ArrayLike<number>, ArrayLike<number>]> = [
    ["positions", wasmData.positions, tsData.positions],
    ["normals", wasmData.normals, tsData.normals],
  ];
  if (compareUvs) pairs.push(["uvs", wasmData.uvs, tsData.uvs]);
  pairs.push(
    ["controlVertices", wasmData.controlVertices, tsData.controlVertices],
    ["edgeSegments", wasmData.edgeSegments, tsData.edgeSegments],
    ["faceCenters", wasmData.faceCenters, tsData.faceCenters],
    ["faceNormals", wasmData.faceNormals, tsData.faceNormals]
  );
  for (const [name, wasmArr, tsArr] of pairs) {
    expect(maxAbsDiff(wasmArr, tsArr), `${label}: ${name}`).toBeLessThanOrEqual(tolerance);
  }
}

const wasmKernelCurrent = (() => {
  if (!wasmReady) return false;
  try {
    const plane = planeSpec(2, 2, 4, 4);
    const ops: MeshEditOp[] = [
      { op: "extrude_faces", face_ids: [0, 2, 5, 7, 8, 10, 13, 15], distance: 0.5 },
    ];
    const ts = evaluateEditableMesh(plane, ops);
    const raw = callWasm(plane, ops);
    const cornerTouchOk =
      raw.vertex_count === ts.vertexCount &&
      raw.edge_count === ts.edgeCount &&
      raw.face_count === ts.faceCount &&
      raw.triangle_count === ts.triangleCount;
    const box2: PrimitiveSpec = {
      type: "box",
      params: { widthSegments: 2, heightSegments: 2, depthSegments: 2 },
    };
    const bevelOps: MeshEditOp[] = [{ op: "bevel_edges", edge_ids: [0], offset: 0.12 }];
    const tsBevel = evaluateEditableMesh(box2, bevelOps);
    const rawBevel = callWasm(box2, bevelOps);
    const bevelOk =
      rawBevel.vertex_count === tsBevel.vertexCount &&
      rawBevel.edge_count === tsBevel.edgeCount &&
      rawBevel.face_count === tsBevel.faceCount &&
      rawBevel.triangle_count === tsBevel.triangleCount;

    // Rebuilt Wave-3/5 defaults: sphere 32x24, torus 20x48.
    const rawDefaultSphere = callWasm({ type: "sphere", params: {} }, []);
    const rawDefaultTorus = callWasm({ type: "torus", params: {} }, []);
    const defaultsOk =
      rawDefaultSphere.vertex_count === 1 + 23 * 32 + 1 &&
      rawDefaultSphere.face_count === 32 * 24 &&
      rawDefaultTorus.vertex_count === 20 * 48 &&
      rawDefaultTorus.face_count === 20 * 48;

    // Valence>3 fan fix: bevel all valence-8 pole edges on an 8x6 sphere.
    const poleSphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 8, heightSegments: 6 },
    };
    const poleEdgeIds = EditableMeshTs.fromPrimitive(poleSphere)
      .extractEdges()
      .map((edge, i) => ({ edge, i }))
      .filter(({ edge }) => edge[0] === 0 || edge[1] === 0)
      .map(({ i }) => i);
    const poleOps: MeshEditOp[] = [
      { op: "bevel_edges", edge_ids: poleEdgeIds, offset: 0.12 },
    ];
    const tsPole = evaluateEditableMesh(poleSphere, poleOps);
    const rawPole = callWasm(poleSphere, poleOps);
    const poleOk =
      rawPole.vertex_count === tsPole.vertexCount &&
      rawPole.edge_count === tsPole.edgeCount &&
      rawPole.face_count === tsPole.faceCount &&
      rawPole.triangle_count === tsPole.triangleCount;

    // Packed TMEB entrypoint present and emitting the right magic/version.
    const packed = evaluate_mesh_ops_wasm_packed(
      JSON.stringify(box2),
      JSON.stringify(bevelOps)
    );
    const packedOk =
      packed instanceof Uint8Array &&
      packed.byteLength >= 24 &&
      packed[0] === 0x54 &&
      packed[1] === 0x4d &&
      packed[2] === 0x45 &&
      packed[3] === 0x42;

    return cornerTouchOk && bevelOk && defaultsOk && poleOk && packedOk;
  } catch {
    return false;
  }
})();

const wasmIt = it;

describe("bundled WASM initSync differential parity", () => {
  wasmIt("loads the bundled wasm kernel in Node", () => {
    expect(wasmLoadError).toBeNull();
    expect(wasmReady).toBe(true);
    expect(
      wasmKernelCurrent,
      "bundled WASM must include rebuilt corner-touch extrude + valence>3 bevel behavior"
    ).toBe(true);
  });

  wasmIt("matches explicit-param adversarial chains against bundled WASM", () => {
    const sphere12 = sphereSpec(0.6, 12, 8);
    const plane4 = planeSpec(2, 2, 4, 4);
    const plane22 = planeSpec(2, 2, 2, 2);
    const cylinder8: PrimitiveSpec = {
      type: "cylinder",
      params: { radiusTop: 0.5, radiusBottom: 0.5, height: 1.2, radialSegments: 8 },
    };
    const cases: Array<{ label: string; primitive: PrimitiveSpec; ops: MeshEditOp[] }> = [
      {
        label: "box explicit chain",
        primitive: boxSpec(1.25, 0.75, 1.5),
        ops: [
          { op: "extrude_faces", face_ids: [0], distance: 0.35 },
          { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
          { op: "subdivide", levels: 1, smooth: true },
          { op: "move_vertices", vertex_ids: [0, 1], delta: [0.01, -0.02, 0.03] },
        ],
      },
      { label: "collapse-only", primitive: boxSpec(), ops: collapseOps() },
      {
        label: "collapse-extrude",
        primitive: boxSpec(),
        ops: [...collapseOps(), { op: "extrude_faces", face_ids: [0], distance: 0.5 }],
      },
      {
        label: "collapse-inset",
        primitive: boxSpec(),
        ops: [...collapseOps(), { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.1 }],
      },
      {
        label: "collapse-subdivide-flat",
        primitive: boxSpec(),
        ops: [...collapseOps(), { op: "subdivide", levels: 1, smooth: false }],
      },
      {
        label: "collapse-subdivide-smooth",
        primitive: boxSpec(),
        ops: [...collapseOps(), { op: "subdivide", levels: 1, smooth: true }],
      },
      {
        label: "sphere12 fold+subdivide",
        primitive: sphere12,
        ops: [
          { op: "move_vertices", vertex_ids: [0, 1], delta: [0.1, 0.1, -0.1] },
          { op: "subdivide", levels: 1, smooth: true },
        ],
      },
      {
        label: "cylinder8 extrude+inset",
        primitive: cylinder8,
        ops: [
          { op: "extrude_faces", face_ids: [0], distance: 0.2 },
          { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
        ],
      },
      {
        label: "plane4 checker inset",
        primitive: plane4,
        ops: [
          {
            op: "inset_faces",
            face_ids: [0, 2, 5, 7, 8, 10, 13, 15],
            amount: 0.25,
            depth: 0.1,
          },
        ],
      },
      {
        label: "plane2x2 subdivide smooth",
        primitive: plane22,
        ops: [{ op: "subdivide", levels: 1, smooth: true }],
      },
      {
        label: "torus6x8 subdivide smooth",
        primitive: torus6x8Spec(),
        ops: [{ op: "subdivide", levels: 1, smooth: true }],
      },
    ];
    for (const c of cases) {
      expectWasmParity(
        evaluateEditableMesh(c.primitive, c.ops),
        callWasm(c.primitive, c.ops),
        c.label,
        true
      );
    }
  });

  wasmIt("matches newer corner-touch/bevel chains once bundled WASM is rebuilt", () => {
    expect(
      wasmKernelCurrent,
      "bundled WASM must include Wave-3/5/9 corner-touch + bevel fan fixes"
    ).toBe(true);
    const checkerOps: MeshEditOp[] = [
      { op: "extrude_faces", face_ids: [0, 2, 5, 7, 8, 10, 13, 15], distance: 0.5 },
    ];
    const cases: Array<{ label: string; primitive: PrimitiveSpec; ops: MeshEditOp[] }> = [
      { label: "plane4 checker extrude", primitive: planeSpec(2, 2, 4, 4), ops: checkerOps },
      {
        label: "torus6x8 checker extrude",
        primitive: torus6x8Spec(),
        ops: [{ op: "extrude_faces", face_ids: torusCheckerIds(), distance: 0.2 }],
      },
      {
        label: "collapse bevel all",
        primitive: boxSpec(),
        ops: [...collapseOps(), { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 }],
      },
      {
        label: "folded valence3 bevel all",
        primitive: boxSpec(),
        ops: [
          { op: "move_vertices", vertex_ids: [4], delta: [1, -1, 0] },
          { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
        ],
      },
      {
        label: "plane2x2 bevel->subdivide",
        primitive: planeSpec(2, 2, 2, 2),
        ops: [
          { op: "bevel_edges", edge_ids: ids(12), offset: 0.12 },
          { op: "subdivide", levels: 1, smooth: true },
        ],
      },
    ];
    for (const c of cases) {
      expectWasmParity(
        evaluateEditableMesh(c.primitive, c.ops),
        callWasm(c.primitive, c.ops),
        c.label,
        true
      );
    }
  });
});
