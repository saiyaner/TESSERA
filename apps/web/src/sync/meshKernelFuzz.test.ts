import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  EditableMeshTs,
  MAX_DIMENSION,
  MAX_FACES,
  MAX_OPS,
  MAX_VERTS,
  MeshKernelError,
  evaluateEditableMesh,
  type EvaluatedMeshData,
} from "./meshKernelTs";
import { initSync, evaluate_mesh_ops_wasm } from "../wasm/mesh-kernel/wasm_mesh_kernel";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

const FUZZ_SEED = 0x5eed4e55;

const KNOWN_PRIMITIVES: PrimitiveSpec["type"][] = [
  "box",
  "sphere",
  "cylinder",
  "cone",
  "torus",
  "plane",
  "capsule",
];
const CLOSED_PRIMITIVES = new Set<string>([
  "box",
  "sphere",
  "cylinder",
  "cone",
  "torus",
  "capsule",
]);
const UNKNOWN_PRIMITIVES = [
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
const ALL_PARAM_KEYS = [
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

function createRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function randInt(rng: () => number, bound: number): number {
  if (bound <= 0) return 0;
  return Math.min(bound - 1, Math.floor(rng() * bound));
}

function randFloat(rng: () => number, min: number, max: number): number {
  return min + (max - min) * rng();
}

function pick<T>(rng: () => number, items: readonly T[]): T {
  return items[randInt(rng, items.length)] as T;
}

function isClosedPrimitive(type: string): boolean {
  return CLOSED_PRIMITIVES.has(type);
}

function assertFiniteArray(name: string, values: ArrayLike<number>, label: string): void {
  for (let i = 0; i < values.length; i += 1) {
    const value = values[i];
    if (value === undefined || !Number.isFinite(value)) {
      throw new Error(`${label}: non-finite ${name}[${i}] = ${String(value)}`);
    }
  }
}

function assertBuffersValid(data: EvaluatedMeshData, label: string): void {
  expect(data.vertexCount, `${label}: vertex budget`).toBeLessThanOrEqual(MAX_VERTS);
  expect(data.faceCount, `${label}: face budget`).toBeLessThanOrEqual(MAX_FACES);
  expect(data.positions.length % 3, `${label}: positions % 3`).toBe(0);
  const cornerCount = data.positions.length / 3;
  expect(data.normals.length, `${label}: normals length`).toBe(data.positions.length);
  expect(data.uvs.length, `${label}: uvs length`).toBe(cornerCount * 2);
  expect(data.controlVertices.length, `${label}: controlVertices length`).toBe(
    data.vertexCount * 3
  );
  expect(data.edgeSegments.length, `${label}: edgeSegments length`).toBe(data.edgeCount * 6);
  expect(data.edgeVertexPairs.length, `${label}: edgeVertexPairs length`).toBe(
    data.edgeCount * 2
  );
  expect(data.faceCenters.length, `${label}: faceCenters length`).toBe(data.faceCount * 3);
  expect(data.faceNormals.length, `${label}: faceNormals length`).toBe(data.faceCount * 3);
  expect(data.faceVertOffsets.length, `${label}: faceVertOffsets length`).toBe(
    data.faceCount + 1
  );
  expect(data.indices.length, `${label}: indices length`).toBe(data.triangleCount * 3);
  expect(data.triFaceIds.length, `${label}: triFaceIds length`).toBe(data.triangleCount);

  assertFiniteArray("positions", data.positions, label);
  assertFiniteArray("normals", data.normals, label);
  assertFiniteArray("uvs", data.uvs, label);
  assertFiniteArray("controlVertices", data.controlVertices, label);
  assertFiniteArray("edgeSegments", data.edgeSegments, label);
  assertFiniteArray("faceCenters", data.faceCenters, label);
  assertFiniteArray("faceNormals", data.faceNormals, label);

  for (let i = 0; i < data.indices.length; i += 1) {
    const idx = data.indices[i] ?? 0;
    if (idx >= cornerCount) {
      throw new Error(`${label}: indices[${i}] = ${idx} out of bounds (${cornerCount})`);
    }
  }
  for (let i = 0; i < data.edgeVertexPairs.length; i += 1) {
    const idx = data.edgeVertexPairs[i] ?? 0;
    if (idx >= data.vertexCount) {
      throw new Error(
        `${label}: edgeVertexPairs[${i}] = ${idx} out of bounds (${data.vertexCount})`
      );
    }
  }
  for (let i = 0; i < data.faceVertIndices.length; i += 1) {
    const idx = data.faceVertIndices[i] ?? 0;
    if (idx >= data.vertexCount) {
      throw new Error(
        `${label}: faceVertIndices[${i}] = ${idx} out of bounds (${data.vertexCount})`
      );
    }
  }
  for (let i = 0; i < data.triFaceIds.length; i += 1) {
    const faceId = data.triFaceIds[i] ?? 0;
    if (faceId >= data.faceCount) {
      throw new Error(
        `${label}: triFaceIds[${i}] = ${faceId} out of bounds (${data.faceCount})`
      );
    }
  }
  let previous = 0;
  for (let i = 0; i < data.faceVertOffsets.length; i += 1) {
    const offset = data.faceVertOffsets[i] ?? 0;
    if (offset < previous) {
      throw new Error(`${label}: faceVertOffsets[${i}] decreases (${previous} -> ${offset})`);
    }
    if (offset > data.faceVertIndices.length) {
      throw new Error(
        `${label}: faceVertOffsets[${i}] = ${offset} exceeds corner count`
      );
    }
    previous = offset;
  }
  if (previous !== data.faceVertIndices.length) {
    throw new Error(
      `${label}: final faceVertOffsets ${previous} != faceVertIndices ${data.faceVertIndices.length}`
    );
  }
}

function assertManifold(data: EvaluatedMeshData, label: string): void {
  assertBuffersValid(data, label);
  if (data.vertexCount === 0) throw new Error(`${label}: expected vertices`);
  if (data.faceCount === 0) throw new Error(`${label}: expected faces`);
  const incidence = new Map<number, number>();
  for (let fi = 0; fi < data.faceCount; fi += 1) {
    const start = data.faceVertOffsets[fi] ?? 0;
    const end = data.faceVertOffsets[fi + 1] ?? start;
    const k = end - start;
    if (k < 3) throw new Error(`${label}: face ${fi} has ${k} vertices`);
    for (let i = 0; i < k; i += 1) {
      const a = data.faceVertIndices[start + i] ?? -1;
      const b = data.faceVertIndices[start + ((i + 1) % k)] ?? -1;
      if (a < 0 || b < 0 || a >= data.vertexCount || b >= data.vertexCount) {
        throw new Error(`${label}: face ${fi} references out-of-range vertex`);
      }
      if (a === b) {
        throw new Error(`${label}: face ${fi} repeats vertex ${a}`);
      }
      const key = a < b ? a * 100_000 + b : b * 100_000 + a;
      incidence.set(key, (incidence.get(key) ?? 0) + 1);
    }
  }
  if (incidence.size === 0) throw new Error(`${label}: expected edges`);
  let bad = 0;
  let firstEdge = "";
  for (const [key, count] of incidence) {
    if (count !== 2) {
      bad += 1;
      if (firstEdge === "") {
        const a = Math.floor(key / 100_000);
        const b = key % 100_000;
        firstEdge = `(${a},${b}) incidence=${count}`;
      }
    }
  }
  if (bad > 0) {
    throw new Error(
      `${label}: ${bad} non-manifold edges out of ${incidence.size} (first ${firstEdge})`
    );
  }
}

function expectKernelError(fn: () => unknown, label: string): void {
  try {
    fn();
  } catch (err) {
    if (err instanceof MeshKernelError) return;
    throw new Error(`${label}: expected MeshKernelError, got ${String(err)}`);
  }
  throw new Error(`${label}: expected MeshKernelError, but call succeeded`);
}

function smallPrimitiveSpec(type: PrimitiveSpec["type"], rng: () => number): PrimitiveSpec {
  const params: Record<string, number> = {};
  switch (type) {
    case "box":
      params.width = randFloat(rng, 0.5, 2);
      params.height = randFloat(rng, 0.5, 2);
      params.depth = randFloat(rng, 0.5, 2);
      params.widthSegments = 1 + randInt(rng, 3);
      params.heightSegments = 1 + randInt(rng, 3);
      params.depthSegments = 1 + randInt(rng, 3);
      break;
    case "sphere":
      params.radius = randFloat(rng, 0.2, 1);
      params.widthSegments = 6 + randInt(rng, 7);
      params.heightSegments = 4 + randInt(rng, 5);
      break;
    case "cylinder":
      params.radiusTop = randInt(rng, 4) === 0 ? 0.001 : randFloat(rng, 0.2, 1);
      params.radiusBottom = randFloat(rng, 0.2, 1);
      params.height = randFloat(rng, 0.5, 2);
      params.radialSegments = 6 + randInt(rng, 7);
      break;
    case "cone":
      params.radius = randFloat(rng, 0.2, 1);
      params.height = randFloat(rng, 0.5, 2);
      params.radialSegments = 6 + randInt(rng, 7);
      break;
    case "torus":
      params.radius = randFloat(rng, 0.4, 1);
      params.tube = randFloat(rng, 0.05, 0.3);
      params.radialSegments = 6 + randInt(rng, 5);
      params.tubularSegments = 8 + randInt(rng, 7);
      break;
    case "plane":
      params.width = randFloat(rng, 0.5, 2);
      params.height = randFloat(rng, 0.5, 2);
      params.widthSegments = 1 + randInt(rng, 3);
      params.heightSegments = 1 + randInt(rng, 3);
      break;
    case "capsule":
      params.radius = randFloat(rng, 0.1, 0.5);
      params.length = randFloat(rng, 0.2, 1);
      params.capSegments = 2 + randInt(rng, 3);
      params.radialSegments = 6 + randInt(rng, 5);
      break;
  }
  return { type, params };
}

function explicitDifferentialPrimitive(
  type: PrimitiveSpec["type"],
  rng: () => number
): PrimitiveSpec {
  const params: Record<string, number> = {};
  switch (type) {
    case "box":
      params.width = randFloat(rng, 0.5, 2);
      params.height = randFloat(rng, 0.5, 2);
      params.depth = randFloat(rng, 0.5, 2);
      params.widthSegments = 1 + randInt(rng, 3);
      params.heightSegments = 1 + randInt(rng, 3);
      params.depthSegments = 1 + randInt(rng, 3);
      break;
    case "sphere":
      params.radius = randFloat(rng, 0.3, 0.9);
      params.widthSegments = 6 + randInt(rng, 5);
      params.heightSegments = 4 + randInt(rng, 5);
      break;
    case "cylinder":
      params.radiusTop = randFloat(rng, 0.15, 0.8);
      params.radiusBottom = randFloat(rng, 0.15, 0.8);
      params.height = randFloat(rng, 0.4, 1.6);
      params.radialSegments = 6 + randInt(rng, 5);
      break;
    case "cone":
      params.radius = randFloat(rng, 0.15, 0.8);
      params.height = randFloat(rng, 0.4, 1.6);
      params.radialSegments = 6 + randInt(rng, 5);
      break;
    case "torus":
      params.radius = randFloat(rng, 0.4, 0.9);
      params.tube = randFloat(rng, 0.08, 0.25);
      params.radialSegments = 6 + randInt(rng, 3);
      params.tubularSegments = 8 + randInt(rng, 5);
      break;
    case "plane":
      params.width = randFloat(rng, 1, 2);
      params.height = randFloat(rng, 1, 2);
      params.widthSegments = 1 + randInt(rng, 3);
      params.heightSegments = 1 + randInt(rng, 3);
      break;
    case "capsule":
      params.radius = randFloat(rng, 0.15, 0.4);
      params.length = randFloat(rng, 0.3, 0.9);
      params.capSegments = 2 + randInt(rng, 3);
      params.radialSegments = 6 + randInt(rng, 3);
      break;
  }
  return { type, params };
}

const NORMAL_SEGMENTS = [
  0, -0, -1, -1000, 1, 2, 3, 4, 5, 6, 8, 10, 12, 16, 24, 0.4, 2.5, -0.5,
];
const EXTREME_SEGMENTS = [
  Number.NaN,
  Number.POSITIVE_INFINITY,
  Number.NEGATIVE_INFINITY,
  1e12,
  4_294_967_296,
  1e300,
  -1e300,
  255.6,
];
const COMMON_DIMENSIONS = [0.01, 0.1, 0.25, 0.5, 1, 2, 5, 10, -1, -10, 0, 0.001];
const EXTREME_DIMENSIONS = [
  Number.NaN,
  Number.POSITIVE_INFINITY,
  Number.NEGATIVE_INFINITY,
  MAX_DIMENSION,
  -MAX_DIMENSION,
  MAX_DIMENSION + 1,
  -MAX_DIMENSION - 1,
  1e12,
  -1e12,
  1e300,
  -1e300,
  Number.MIN_VALUE,
];

function randomSegmentValue(rng: () => number): number {
  return randInt(rng, 20) !== 0
    ? pick(rng, NORMAL_SEGMENTS)
    : pick(rng, EXTREME_SEGMENTS);
}

function randomDimensionValue(rng: () => number): number {
  return randInt(rng, 10) < 7
    ? pick(rng, COMMON_DIMENSIONS)
    : pick(rng, EXTREME_DIMENSIONS);
}

function randomIdList(
  rng: () => number,
  validExclusive: number,
  allowOutOfRange: boolean
): number[] {
  const count = 1 + randInt(rng, 3);
  const bound = Math.max(1, validExclusive);
  const ids: number[] = [];
  for (let i = 0; i < count; i += 1) {
    let id = randInt(rng, bound);
    if (allowOutOfRange && randInt(rng, 5) === 0) {
      id = pick(rng, [bound + 7, 4_294_967_295, bound + 1000, -1]);
    }
    ids.push(id);
  }
  if (randInt(rng, 4) === 0) ids.push(ids[0] ?? 0);
  return ids;
}

function randomScalar(
  rng: () => number,
  injectInvalid: boolean,
  allowExtreme: boolean
): number {
  if (injectInvalid) {
    return pick(rng, [
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      MAX_DIMENSION * 2,
      -MAX_DIMENSION * 2,
    ]);
  }
  switch (randInt(rng, 10)) {
    case 0:
      return 0;
    case 1:
      return -0;
    case 2:
      return -randFloat(rng, 0.01, 2);
    case 3:
      return randFloat(rng, 0.01, 2);
    case 4:
      return allowExtreme ? MAX_DIMENSION : randFloat(rng, 0.01, 1);
    case 5:
      return allowExtreme ? -MAX_DIMENSION : randFloat(rng, 0.01, 1);
    default:
      return randFloat(rng, 0.01, 1);
  }
}

function randomOp(
  rng: () => number,
  scratch: EditableMeshTs,
  injectInvalid: boolean
): MeshEditOp {
  if (randInt(rng, 100) < 4) {
    const opName = pick(rng, ["loop_cut", "bogus_op", ""]);
    return { op: opName, edge_ids: [0], cuts: 1 };
  }
  const faceCount = scratch.faces.length;
  const vertexCount = scratch.vertices.length;
  const roll = randInt(rng, 100);
  if (roll < 25) {
    return {
      op: "extrude_faces",
      face_ids: randomIdList(rng, faceCount, randInt(rng, 5) === 0),
      distance: randomScalar(rng, injectInvalid, true),
    };
  }
  if (roll < 45) {
    return {
      op: "inset_faces",
      face_ids: randomIdList(rng, faceCount, randInt(rng, 5) === 0),
      amount: randomScalar(rng, injectInvalid, true),
      depth: randomScalar(rng, injectInvalid && randInt(rng, 2) === 0, true),
    };
  }
  if (roll < 65) {
    const edgeCount = scratch.extractEdges().length;
    const selectAll =
      !injectInvalid && edgeCount > 0 && faceCount < 600 && randInt(rng, 100) < 15;
    const edgeIds: number[] = selectAll
      ? Array.from({ length: edgeCount }, (_, i) => i)
      : randomIdList(rng, edgeCount, randInt(rng, 4) === 0);
    return {
      op: "bevel_edges",
      edge_ids: edgeIds,
      offset: randomScalar(rng, injectInvalid, true),
    };
  }
  if (roll < 85) {
    const levelRoll = randInt(rng, 20);
    const levels = levelRoll === 0 ? 0 : levelRoll <= 14 ? 1 : levelRoll <= 18 ? 2 : 3;
    return {
      op: "subdivide",
      levels,
      smooth: randInt(rng, 2) === 0,
    };
  }
  return {
    op: "move_vertices",
    vertex_ids: randomIdList(rng, vertexCount, randInt(rng, 5) === 0),
    delta: [
      randomScalar(rng, injectInvalid, true),
      randomScalar(rng, injectInvalid && randInt(rng, 2) === 0, true),
      randomScalar(rng, injectInvalid && randInt(rng, 2) === 0, true),
    ],
  };
}

function randomDifferentialOp(rng: () => number, scratch: EditableMeshTs): MeshEditOp {
  const faceCount = Math.max(1, scratch.faces.length);
  const vertexCount = Math.max(1, scratch.vertices.length);
  const roll = randInt(rng, 100);
  if (roll < 35) {
    return {
      op: "extrude_faces",
      face_ids: [randInt(rng, faceCount)],
      distance: randFloat(rng, -0.8, 0.8),
    };
  }
  if (roll < 55) {
    const ids = [randInt(rng, faceCount)];
    if (randInt(rng, 3) === 0) ids.push(randInt(rng, faceCount));
    return {
      op: "inset_faces",
      face_ids: ids,
      amount: randFloat(rng, -0.5, 1.5),
      depth: randFloat(rng, -0.4, 0.4),
    };
  }
  if (roll < 80) {
    return {
      op: "subdivide",
      levels: randInt(rng, 5) === 0 ? 2 : 1,
      smooth: randInt(rng, 2) === 0,
    };
  }
  const ids = [randInt(rng, vertexCount)];
  if (randInt(rng, 3) === 0) ids.push(randInt(rng, vertexCount));
  return {
    op: "move_vertices",
    vertex_ids: ids,
    delta: [randFloat(rng, -0.4, 0.4), randFloat(rng, -0.4, 0.4), randFloat(rng, -0.4, 0.4)],
  };
}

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
  return evaluate_mesh_ops_wasm(JSON.stringify(primitive), JSON.stringify(ops)) as RawWasmMeshOutput;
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

const UV_TIE_TORUS: PrimitiveSpec = {
  type: "torus",
  params: {
    radius: 0.6488776521058753,
    tube: 0.12369169379584491,
    radialSegments: 8,
    tubularSegments: 12,
  },
};
const UV_TIE_OPS: MeshEditOp[] = [
  { op: "extrude_faces", face_ids: [40], distance: 0.5336480502039194 },
  {
    op: "move_vertices",
    vertex_ids: [37, 52],
    delta: [0.2836239088326693, -0.19988834373652936, 0.20238273032009602],
  },
  { op: "extrude_faces", face_ids: [16], distance: -0.29020784199237826 },
];

const wasmUvParity = (() => {
  if (!wasmReady) return false;
  try {
    const probes: PrimitiveSpec[] = [
      { type: "box", params: { width: 1, height: 1, depth: 1 } },
      { type: "sphere", params: {} },
      { type: "sphere", params: { radius: 0.6, widthSegments: 12, heightSegments: 8 } },
      { type: "torus", params: {} },
      {
        type: "torus",
        params: { radius: 0.55, tube: 0.18, radialSegments: 10, tubularSegments: 16 },
      },
      {
        type: "cylinder",
        params: { radiusTop: 0.5, radiusBottom: 0.5, height: 1.2, radialSegments: 8 },
      },
      { type: "cone", params: { radius: 0.55, height: 1.2, radialSegments: 8 } },
      { type: "plane", params: { width: 2, height: 2, widthSegments: 2, heightSegments: 2 } },
      {
        type: "capsule",
        params: { radius: 0.35, length: 0.8, capSegments: 4, radialSegments: 8 },
      },
    ];
    for (const probe of probes) {
      const ts = evaluateEditableMesh(probe, []);
      const wasm = rawToData(callWasm(probe, []));
      if (maxAbsDiff(ts.uvs, wasm.uvs) > 1e-3) return false;
    }
    const tieTs = evaluateEditableMesh(UV_TIE_TORUS, UV_TIE_OPS);
    const tieWasm = rawToData(callWasm(UV_TIE_TORUS, UV_TIE_OPS));
    if (maxAbsDiff(tieTs.uvs, tieWasm.uvs) > 1e-3) return false;
    return true;
  } catch {
    return false;
  }
})();

function expectParity(raw: RawWasmMeshOutput, ts: EvaluatedMeshData, label: string): void {
  const wasm = rawToData(raw);
  expect(wasm.vertexCount, `${label} vertexCount`).toBe(ts.vertexCount);
  expect(wasm.edgeCount, `${label} edgeCount`).toBe(ts.edgeCount);
  expect(wasm.faceCount, `${label} faceCount`).toBe(ts.faceCount);
  expect(wasm.triangleCount, `${label} triangleCount`).toBe(ts.triangleCount);
  expect(Array.from(wasm.indices), `${label} indices`).toEqual(Array.from(ts.indices));
  expect(Array.from(wasm.triFaceIds), `${label} triFaceIds`).toEqual(Array.from(ts.triFaceIds));
  expect(Array.from(wasm.edgeVertexPairs), `${label} edgeVertexPairs`).toEqual(
    Array.from(ts.edgeVertexPairs)
  );
  expect(Array.from(wasm.faceVertOffsets), `${label} faceVertOffsets`).toEqual(
    Array.from(ts.faceVertOffsets)
  );
  expect(Array.from(wasm.faceVertIndices), `${label} faceVertIndices`).toEqual(
    Array.from(ts.faceVertIndices)
  );
  const tolerance = 5e-4;
  expect(maxAbsDiff(wasm.positions, ts.positions), `${label} positions`).toBeLessThanOrEqual(
    tolerance
  );
  expect(maxAbsDiff(wasm.normals, ts.normals), `${label} normals`).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasm.uvs, ts.uvs), `${label} uvs`).toBeLessThanOrEqual(tolerance);
  expect(
    maxAbsDiff(wasm.controlVertices, ts.controlVertices),
    `${label} controlVertices`
  ).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasm.edgeSegments, ts.edgeSegments), `${label} edgeSegments`).toBeLessThanOrEqual(
    tolerance
  );
  expect(maxAbsDiff(wasm.faceCenters, ts.faceCenters), `${label} faceCenters`).toBeLessThanOrEqual(
    tolerance
  );
  expect(maxAbsDiff(wasm.faceNormals, ts.faceNormals), `${label} faceNormals`).toBeLessThanOrEqual(
    tolerance
  );
}

const wasmIt = it;

describe("meshKernelTs seeded property fuzzing", () => {
  it("covers primitives and adversarial parameters without uncaught errors", () => {
    const rng = createRng(FUZZ_SEED);
    let evaluated = 0;
    let rejected = 0;
    const seen = new Set<string>();
    for (let testCase = 0; testCase < 100; testCase += 1) {
      const unknown = randInt(rng, 10) >= 8;
      const type = unknown ? pick(rng, UNKNOWN_PRIMITIVES) : pick(rng, KNOWN_PRIMITIVES);
      seen.add(type);
      const params: Record<string, number> = {};
      const paramCount = randInt(rng, 6);
      for (let i = 0; i < paramCount; i += 1) {
        const key = pick(rng, ALL_PARAM_KEYS);
        const isSegment = key.endsWith("Segments") || key === "segments";
        params[key] = isSegment ? randomSegmentValue(rng) : randomDimensionValue(rng);
      }
      const spec = { type, params } as unknown as PrimitiveSpec;
      const label = `primitive case ${testCase} type=${type} params=${JSON.stringify(params)}`;
      if (unknown) {
        expectKernelError(() => evaluateEditableMesh(spec, []), label);
        rejected += 1;
        continue;
      }
      try {
        const data = evaluateEditableMesh(spec, []);
        evaluated += 1;
        assertBuffersValid(data, label);
        if (isClosedPrimitive(type)) assertManifold(data, label);
      } catch (err) {
        if (!(err instanceof MeshKernelError)) throw err;
        rejected += 1;
      }
    }
    for (const type of KNOWN_PRIMITIVES) {
      expect(seen.has(type), `expected primitive coverage for ${type}`).toBe(true);
    }
    expect(evaluated).toBeGreaterThanOrEqual(40);
    expect(rejected).toBeGreaterThanOrEqual(15);
  });

  it("holds invariants for 150 seeded adversarial op chains", () => {
    const rng = createRng(FUZZ_SEED ^ 0x13579bdf);
    const chainCount = 150;
    let successes = 0;
    let rejected = 0;
    let closedManifoldChecks = 0;
    for (let chain = 0; chain < chainCount; chain += 1) {
      const closed = randInt(rng, 100) < 85;
      const type = closed ? pick(rng, ["box", "sphere", "cylinder", "cone", "torus", "capsule"] as const) : "plane";
      const spec = smallPrimitiveSpec(type, rng);
      const scratch = EditableMeshTs.fromPrimitive(spec);
      const opCount = 1 + randInt(rng, 6);
      const ops: MeshEditOp[] = [];
      let expectFailure = false;
      for (let step = 0; step < opCount; step += 1) {
        const injectInvalid = randInt(rng, 100) < 10;
        const op = randomOp(rng, scratch, injectInvalid);
        ops.push(op);
        try {
          scratch.applyOps([op]);
        } catch (err) {
          if (!(err instanceof MeshKernelError)) throw err;
          expectFailure = true;
          break;
        }
        if (scratch.vertices.length > 4_000 || scratch.faces.length > 2_000) break;
      }
      const label = `chain case ${chain} type=${type} ops=${JSON.stringify(ops)}`;
      try {
        const data = evaluateEditableMesh(spec, ops);
        if (expectFailure) {
          throw new Error(`${label}: scratch rejected chain but fresh evaluation succeeded`);
        }
        successes += 1;
        assertBuffersValid(data, label);
        if (isClosedPrimitive(type)) {
          assertManifold(data, label);
          closedManifoldChecks += 1;
        }
      } catch (err) {
        if (!(err instanceof MeshKernelError)) throw err;
        if (!expectFailure) throw err;
        rejected += 1;
      }
    }
    expect(successes).toBeGreaterThanOrEqual(80);
    expect(rejected).toBeGreaterThanOrEqual(5);
    expect(closedManifoldChecks).toBeGreaterThanOrEqual(60);
  });

  it("holds full invariants and watertightness on 120 Wave-3 bevel/subdivide chains", () => {
    const rng = createRng(FUZZ_SEED ^ 0x2468ace1);
    const chainCount = 120;
    let bevelOps = 0;
    let subdivideOps = 0;
    for (let chain = 0; chain < chainCount; chain += 1) {
      const type = pick(rng, ["box", "sphere", "cylinder", "cone", "torus", "capsule"] as const);
      const spec = smallPrimitiveSpec(type, rng);
      const scratch = EditableMeshTs.fromPrimitive(spec);
      const opCount = 1 + randInt(rng, 4);
      const ops: MeshEditOp[] = [];
      for (let step = 0; step < opCount; step += 1) {
        const roll = randInt(rng, 100);
        let op: MeshEditOp;
        if (roll < 45) {
          const edgeCount = scratch.extractEdges().length;
          if (edgeCount === 0) break;
          const selectAll =
            scratch.faces.length < 500 && randInt(rng, 100) < 25;
          const edgeIds = selectAll
            ? Array.from({ length: edgeCount }, (_, i) => i)
            : randomIdList(rng, edgeCount, false);
          op = {
            op: "bevel_edges",
            edge_ids: edgeIds,
            offset: randFloat(rng, -1.2, 1.2),
          };
        } else if (roll < 80) {
          op = {
            op: "subdivide",
            levels: randInt(rng, 8) === 0 ? 2 : 1,
            smooth: randInt(rng, 2) === 0,
          };
        } else if (roll < 90) {
          op = {
            op: "extrude_faces",
            face_ids: randomIdList(rng, scratch.faces.length, false),
            distance: randFloat(rng, -0.6, 0.6),
          };
        } else if (roll < 96) {
          op = {
            op: "inset_faces",
            face_ids: randomIdList(rng, scratch.faces.length, false),
            amount: randFloat(rng, -0.5, 1.5),
            depth: randFloat(rng, -0.4, 0.4),
          };
        } else {
          op = {
            op: "move_vertices",
            vertex_ids: randomIdList(rng, scratch.vertices.length, false),
            delta: [randFloat(rng, -0.8, 0.8), randFloat(rng, -0.8, 0.8), randFloat(rng, -0.8, 0.8)],
          };
        }
        try {
          scratch.applyOps([op]);
        } catch (err) {
          if (!(err instanceof MeshKernelError)) throw err;
          break;
        }
        ops.push(op);
        if (scratch.vertices.length > 3_000 || scratch.faces.length > 1_500) break;
      }
      if (ops.length === 0) continue;
      const label = `wave3 chain ${chain} type=${type} ops=${JSON.stringify(ops)}`;
      const data = evaluateEditableMesh(spec, ops);
      assertManifold(data, label);
      if (ops.some((op) => op.op === "bevel_edges")) bevelOps += 1;
      if (ops.some((op) => op.op === "subdivide")) subdivideOps += 1;
    }
    expect(bevelOps).toBeGreaterThanOrEqual(50);
    expect(subdivideOps).toBeGreaterThanOrEqual(70);
  });

  it("rejects unknown loop_cut, invalid scalars, and over-long chains with MeshKernelError", () => {
    const box: PrimitiveSpec = {
      type: "box",
      params: { width: 1, height: 1, depth: 1 },
    };
    expectKernelError(
      () => evaluateEditableMesh(box, [{ op: "loop_cut", edge_ids: [0], cuts: 1 }]),
      "loop_cut"
    );
    expectKernelError(
      () => evaluateEditableMesh(box, [{ op: "bogus_op" }]),
      "bogus_op"
    );
    expectKernelError(
      () =>
        evaluateEditableMesh(box, [
          { op: "extrude_faces", face_ids: [0], distance: Number.NaN },
        ]),
      "extrude NaN"
    );
    expectKernelError(
      () =>
        evaluateEditableMesh(box, [
          { op: "inset_faces", face_ids: [0], amount: 1e300, depth: 0 },
        ]),
      "inset huge"
    );
    expectKernelError(
      () =>
        evaluateEditableMesh(box, [
          { op: "bevel_edges", edge_ids: [0], offset: Number.POSITIVE_INFINITY },
        ]),
      "bevel inf"
    );
    expectKernelError(
      () =>
        evaluateEditableMesh(box, [
          { op: "move_vertices", vertex_ids: [0], delta: [0, Number.NaN, 0] },
        ]),
      "move NaN"
    );
    const validOps: MeshEditOp[] = Array.from({ length: MAX_OPS }, () => ({
      op: "move_vertices",
      vertex_ids: [0],
      delta: [0, 0, 0],
    }));
    expect(() => evaluateEditableMesh(box, validOps)).not.toThrow();
    expectKernelError(
      () =>
        evaluateEditableMesh(box, [
          ...validOps,
          { op: "move_vertices", vertex_ids: [0], delta: [0, 0, 0] },
        ]),
      "65 ops"
    );
    expectKernelError(() => evaluateEditableMesh(null as unknown as PrimitiveSpec, []), "null spec");
  });

  it("regression: folded bevel and vertex-touching extrude chains stay watertight", () => {
    const cylinder: PrimitiveSpec = {
      type: "cylinder",
      params: {
        height: 1.7761066324387147,
        radialSegments: 6,
        radiusBottom: 0.8019400482885628,
        radiusTop: 0.001,
      },
    };
    const beveledExtrude: MeshEditOp[] = [
      {
        op: "bevel_edges",
        edge_ids: Array.from({ length: 12 }, (_, i) => i),
        offset: -0,
      },
      { op: "extrude_faces", face_ids: [10, 4_294_967_295, 13], distance: 0 },
      { op: "subdivide", levels: 1, smooth: true },
    ];
    assertManifold(evaluateEditableMesh(cylinder, beveledExtrude), "regression bevel+extrude");

    const cone: PrimitiveSpec = {
      type: "cone",
      params: {
        height: 1.6457775931757594,
        radialSegments: 12,
        radius: 0.5073195967724373,
      },
    };
    const foldedBevel: MeshEditOp[] = [
      { op: "extrude_faces", face_ids: [12, 12], distance: -0.06104933409124647 },
      {
        op: "move_vertices",
        vertex_ids: [5, 5, 12],
        delta: [0.690760326811854, 0.8131979562453031, -0.32458584752314495],
      },
      {
        op: "bevel_edges",
        edge_ids: Array.from({ length: 48 }, (_, i) => i),
        offset: -1.194558923534564,
      },
    ];
    assertManifold(evaluateEditableMesh(cone, foldedBevel), "regression folded bevel");
  });
});

describe("meshKernelTs vs bundled WASM seeded differential", () => {
  wasmIt("loads the bundled wasm kernel in Node", () => {
    expect(wasmLoadError).toBeNull();
    expect(wasmReady).toBe(true);
    expect(
      wasmUvParity,
      "bundled WASM must expose rebuilt default-segment/tie-break UV parity"
    ).toBe(true);
  });

  wasmIt("matches 120 seeded explicit-param primitive + matching-op chains", () => {
    expect(wasmUvParity, "bundled WASM UV parity probe must be active").toBe(true);
    const rng = createRng(FUZZ_SEED ^ 0xabcdef01);
    const chainCount = 120;
    let comparedChains = 0;
    for (let chain = 0; chain < chainCount; chain += 1) {
      const type = pick(rng, KNOWN_PRIMITIVES);
      const spec = explicitDifferentialPrimitive(type, rng);
      const scratch = EditableMeshTs.fromPrimitive(spec);
      const opCount = 1 + randInt(rng, 4);
      const ops: MeshEditOp[] = [];
      for (let step = 0; step < opCount; step += 1) {
        const op = randomDifferentialOp(rng, scratch);
        try {
          scratch.applyOps([op]);
        } catch (err) {
          if (!(err instanceof MeshKernelError)) throw err;
          break;
        }
        ops.push(op);
        if (scratch.vertices.length > 1_500 || scratch.faces.length > 1_200) break;
      }
      const label = `differential chain ${chain} type=${type} ops=${JSON.stringify(ops)}`;
      const ts = evaluateEditableMesh(spec, ops);
      assertBuffersValid(ts, label);
      if (isClosedPrimitive(type)) assertManifold(ts, label);
      const raw = callWasm(spec, ops);
      expectParity(raw, ts, label);
      comparedChains += 1;
    }
    expect(comparedChains).toBe(chainCount);
  });
});
