import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  MeshKernelClient,
  evaluatedMeshByteLength,
  meshKernelClient,
} from "./meshKernelClient";
import {
  MAX_ASSET_BYTES,
  handleWasmAuditRequest,
  validateAuditRequest,
} from "./wasmAuditWorker";
import {
  EditableMeshTs,
  MAX_FACES,
  MAX_OPS,
  MAX_SEGMENTS,
  MAX_VERTS,
  MeshKernelError,
  evaluateEditableMesh,
  getVertexIdsForSelection,
  type EvaluatedMeshData,
} from "./meshKernelTs";
import { decodePackedMeshBuffers } from "./wasmMeshWorker";
import type { MeshWorkerRequest, MeshWorkerResponse } from "./wasmMeshWorker";
import {
  initSync,
  evaluate_mesh_ops_wasm,
  evaluate_mesh_ops_wasm_packed,
} from "../wasm/mesh-kernel/wasm_mesh_kernel";
import type {
  MeshEditOp,
  PrimitiveSpec,
  PrimitiveType,
} from "./yjsSceneBinding";

const UNIT_BOX: PrimitiveSpec = {
  type: "box",
  params: { width: 1, height: 1, depth: 1 },
};

const BOX2: PrimitiveSpec = {
  type: "box",
  params: { widthSegments: 2, heightSegments: 2, depthSegments: 2 },
};

function bbox(data: EvaluatedMeshData): {
  min: [number, number, number];
  max: [number, number, number];
} {
  const min: [number, number, number] = [Infinity, Infinity, Infinity];
  const max: [number, number, number] = [-Infinity, -Infinity, -Infinity];
  for (let i = 0; i < data.vertexCount; i += 1) {
    for (let c = 0; c < 3; c += 1) {
      const v = data.controlVertices[i * 3 + c] ?? 0;
      if (v < min[c]!) min[c] = v;
      if (v > max[c]!) max[c] = v;
    }
  }
  return { min, max };
}

function assertFiniteBuffers(data: EvaluatedMeshData, label: string): void {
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
      if (!Number.isFinite(arr[i])) {
        throw new Error(`${label}: non-finite value in ${name}[${i}]`);
      }
    }
  }
  for (let i = 0; i < data.indices.length; i += 1) {
    const idx = data.indices[i] ?? 0;
    if (idx >= data.positions.length / 3) {
      throw new Error(`${label}: index ${idx} out of range`);
    }
  }
}

/**
 * Asserts closed-manifold invariants: every undirected edge has exactly two
 * incident faces, all coordinates/normals are finite, and buffers are within
 * the configured mesh budgets.
 */
function assertManifold(data: EvaluatedMeshData, label: string): void {
  expect(data.vertexCount, `${label}: vertices > 0`).toBeGreaterThan(0);
  expect(data.faceCount, `${label}: faces > 0`).toBeGreaterThan(0);
  expect(data.vertexCount, `${label}: MAX_VERTS`).toBeLessThanOrEqual(MAX_VERTS);
  expect(data.faceCount, `${label}: MAX_FACES`).toBeLessThanOrEqual(MAX_FACES);
  assertFiniteBuffers(data, label);

  const incidence = new Map<string, number>();
  expect(data.faceVertOffsets.length, `${label}: offsets length`).toBe(
    data.faceCount + 1
  );
  for (let fi = 0; fi < data.faceCount; fi += 1) {
    const start = data.faceVertOffsets[fi] ?? 0;
    const end = data.faceVertOffsets[fi + 1] ?? start;
    const k = end - start;
    if (k < 3) throw new Error(`${label}: face ${fi} has ${k} vertices`);
    for (let i = 0; i < k; i += 1) {
      const a = data.faceVertIndices[start + i] ?? 0;
      const b = data.faceVertIndices[start + ((i + 1) % k)] ?? 0;
      if (a >= data.vertexCount || b >= data.vertexCount) {
        throw new Error(`${label}: face ${fi} references out-of-range vertex`);
      }
      const key = a < b ? `${a},${b}` : `${b},${a}`;
      incidence.set(key, (incidence.get(key) ?? 0) + 1);
    }
  }
  expect(incidence.size, `${label}: edge count`).toBeGreaterThan(0);
  for (const [edge, count] of incidence) {
    if (count !== 2) {
      throw new Error(`${label}: edge (${edge}) has incidence ${count}, expected 2`);
    }
  }
}

function buildPentagonalBipyramid(): EditableMeshTs {
  const vertices: Array<[number, number, number]> = [[0, 1, 0]];
  for (let i = 0; i < 5; i += 1) {
    const a = (i / 5) * Math.PI * 2;
    vertices.push([Math.cos(a), 0, Math.sin(a)]);
  }
  vertices.push([0, -1, 0]);
  const bottom = 6;
  const faces: number[][] = [];
  for (let i = 0; i < 5; i += 1) {
    const a = 1 + i;
    const b = 1 + ((i + 1) % 5);
    faces.push([0, b, a]);
    faces.push([bottom, a, b]);
  }
  return new EditableMeshTs(vertices, faces);
}

function allEdgeIds(spec: PrimitiveSpec): number[] {
  return EditableMeshTs.fromPrimitive(spec)
    .extractEdges()
    .map((_, i) => i);
}

function poleEdgeIds(spec: PrimitiveSpec): number[] {
  return EditableMeshTs.fromPrimitive(spec)
    .extractEdges()
    .map((edge, i) => ({ edge, i }))
    .filter(({ edge }) => edge[0] === 0 || edge[1] === 0)
    .map(({ i }) => i);
}

function meshToBuffers(mesh: EditableMeshTs): EvaluatedMeshData {
  return mesh.triangulateToBuffers();
}

describe("meshKernelTs (1:1 parity with crates/wasm-mesh-kernel)", () => {
  it("builds all 7 base primitives with valid finite buffers and triFaceIds", () => {
    const types: PrimitiveType[] = [
      "box",
      "sphere",
      "cylinder",
      "cone",
      "torus",
      "plane",
      "capsule",
    ];
    for (const type of types) {
      const data = evaluateEditableMesh({ type, params: {} }, []);
      expect(data.vertexCount).toBeGreaterThan(0);
      expect(data.edgeCount).toBeGreaterThan(0);
      expect(data.faceCount).toBeGreaterThan(0);
      expect(data.triangleCount).toBeGreaterThan(0);
      expect(data.positions.length).toBe(data.normals.length);
      expect(data.triFaceIds.length).toBe(data.triangleCount);
      assertFiniteBuffers(data, type);
    }
  });

  it("uses uniform default segments matching mesh.rs and SceneRegistry", () => {
    const sphere = evaluateEditableMesh({ type: "sphere", params: {} }, []);
    expect(sphere.faceCount).toBe(32 * 24);
    expect(sphere.vertexCount).toBe(1 + 23 * 32 + 1);

    const torus = evaluateEditableMesh({ type: "torus", params: {} }, []);
    expect(torus.faceCount).toBe(20 * 48);
    expect(torus.vertexCount).toBe(20 * 48);

    const cylinder = evaluateEditableMesh({ type: "cylinder", params: {} }, []);
    expect(cylinder.vertexCount).toBe(32 * 2);
    expect(cylinder.faceCount).toBe(32 + 2);

    const cone = evaluateEditableMesh({ type: "cone", params: {} }, []);
    expect(cone.vertexCount).toBe(32 + 1);
    expect(cone.faceCount).toBe(32 + 1);

    const box = evaluateEditableMesh({ type: "box", params: {} }, []);
    expect(box.vertexCount).toBe(8);
    expect(box.faceCount).toBe(6);

    const plane = evaluateEditableMesh({ type: "plane", params: {} }, []);
    expect(plane.vertexCount).toBe(4);
    expect(plane.faceCount).toBe(1);

    const capsule = evaluateEditableMesh({ type: "capsule", params: {} }, []);
    expect(capsule.vertexCount).toBe(2 + 2 * 8 * 20);
    expect(capsule.faceCount).toBe((2 * 8 + 1) * 20);
  });

  it("clamps segments and guards NaN/Inf/negative params", () => {
    const huge = evaluateEditableMesh(
      {
        type: "sphere",
        params: { widthSegments: 1e18, heightSegments: 24 },
      },
      []
    );
    const atCap = evaluateEditableMesh(
      {
        type: "sphere",
        params: { widthSegments: MAX_SEGMENTS, heightSegments: 24 },
      },
      []
    );
    expect(huge.vertexCount).toBe(atCap.vertexCount);
    expect(huge.vertexCount).toBe(1 + 23 * MAX_SEGMENTS + 1);
    expect(huge.faceCount).toBe(MAX_SEGMENTS * 24);
    assertFiniteBuffers(huge, "huge sphere");

    const plane = evaluateEditableMesh(
      { type: "plane", params: { widthSegments: 1e9, heightSegments: 1 } },
      []
    );
    expect(plane.vertexCount).toBe((MAX_SEGMENTS + 1) * 2);
    expect(plane.faceCount).toBe(MAX_SEGMENTS);

    const guarded = evaluateEditableMesh(
      {
        type: "sphere",
        params: {
          radius: Number.NaN,
          widthSegments: -50,
          heightSegments: Number.POSITIVE_INFINITY,
        },
      },
      []
    );
    expect(guarded.vertexCount).toBe(1 + 23 * 6 + 1);
    assertFiniteBuffers(guarded, "guarded sphere");

    const negativeRadius = evaluateEditableMesh(
      { type: "box", params: { width: -5, height: Number.NaN, depth: 0 } },
      []
    );
    const bb = bbox(negativeRadius);
    expect(bb.max[0] - bb.min[0]).toBeCloseTo(0.01, 5);
    expect(bb.max[1] - bb.min[1]).toBeCloseTo(1, 5);
    expect(bb.max[2] - bb.min[2]).toBeCloseTo(0.01, 5);
    assertFiniteBuffers(negativeRadius, "negative params");
  });

  it("rejects unknown primitives like Rust (no silent box fallback)", () => {
    expect(() =>
      evaluateEditableMesh(
        { type: "torus_knot" as unknown as PrimitiveType, params: {} },
        []
      )
    ).toThrow(MeshKernelError);
    expect(() =>
      EditableMeshTs.fromPrimitive({
        type: "bogus" as unknown as PrimitiveType,
        params: {},
      })
    ).toThrow(/unsupported primitive type: bogus/);
  });

  it("rejects invalid op scalars, excessive ops, and oversized topology", () => {
    expect(() =>
      evaluateEditableMesh(UNIT_BOX, [
        { op: "extrude_faces", face_ids: [0], distance: Number.POSITIVE_INFINITY },
      ])
    ).toThrow(MeshKernelError);
    expect(() =>
      evaluateEditableMesh(UNIT_BOX, [
        { op: "inset_faces", face_ids: [0], amount: 1e300, depth: 0 },
      ])
    ).toThrow(MeshKernelError);
    expect(() =>
      evaluateEditableMesh(UNIT_BOX, [
        { op: "move_vertices", vertex_ids: [0], delta: [0, Number.NaN, 0] },
      ])
    ).toThrow(MeshKernelError);
    expect(() =>
      evaluateEditableMesh(UNIT_BOX, [
        { op: "bevel_edges", edge_ids: [0], offset: Number.NaN },
      ])
    ).toThrow(MeshKernelError);

    const ops64: MeshEditOp[] = Array.from({ length: MAX_OPS }, () => ({
      op: "move_vertices",
      vertex_ids: [0],
      delta: [0, 0, 0],
    }));
    expect(() => evaluateEditableMesh(UNIT_BOX, ops64)).not.toThrow();
    const ops65 = [
      ...ops64,
      { op: "move_vertices", vertex_ids: [0], delta: [0, 0, 0] },
    ];
    expect(() => evaluateEditableMesh(UNIT_BOX, ops65)).toThrow(/too many mesh ops/);

    expect(() =>
      evaluateEditableMesh(
        {
          type: "box",
          params: {
            widthSegments: MAX_SEGMENTS,
            heightSegments: MAX_SEGMENTS,
            depthSegments: MAX_SEGMENTS,
          },
        },
        []
      )
    ).toThrow(/budget exceeded/);

    const s3: MeshEditOp = { op: "subdivide", levels: 3, smooth: true };
    expect(() =>
      evaluateEditableMesh(UNIT_BOX, [s3, s3, s3])
    ).toThrow(/budget exceeded/);
  });

  it("matches extrude_faces and inset_faces topology counts", () => {
    const ex1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ]);
    expect(ex1.vertexCount).toBe(12);
    expect(ex1.faceCount).toBe(10);
    assertManifold(ex1, "extrude one face");

    const ex2 = evaluateEditableMesh(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0, 2], distance: 0.3 },
    ]);
    expect(ex2.vertexCount).toBe(14);
    expect(ex2.faceCount).toBe(12);
    assertManifold(ex2, "extrude two faces");

    const ins = evaluateEditableMesh(UNIT_BOX, [
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
    ]);
    expect(ins.vertexCount).toBe(12);
    expect(ins.faceCount).toBe(10);
    assertManifold(ins, "inset face");
  });

  it("is watertight on bevel_edges for valence 3 (cube) edges", () => {
    const base = EditableMeshTs.fromPrimitive(UNIT_BOX);
    const edges = base.extractEdges();
    const findEdge = (a: number, b: number) =>
      edges.findIndex((e) => e[0] === a && e[1] === b);

    const b1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "bevel_edges", edge_ids: [findEdge(4, 5)], offset: 0.12 },
    ]);
    expect(b1.vertexCount).toBe(10);
    expect(b1.faceCount).toBe(7);
    assertManifold(b1, "bevel one cube edge");

    const topLoop = [
      findEdge(4, 5),
      findEdge(5, 6),
      findEdge(6, 7),
      findEdge(4, 7),
    ];
    const b4 = evaluateEditableMesh(UNIT_BOX, [
      { op: "bevel_edges", edge_ids: topLoop, offset: 0.12 },
    ]);
    expect(b4.vertexCount).toBe(12);
    expect(b4.faceCount).toBe(10);
    assertManifold(b4, "bevel top cube loop");

    const allIds = Array.from({ length: 12 }, (_, i) => i);
    const b12 = evaluateEditableMesh(UNIT_BOX, [
      { op: "bevel_edges", edge_ids: allIds, offset: 0.12 },
    ]);
    expect(b12.vertexCount).toBe(24);
    expect(b12.faceCount).toBe(26);
    assertManifold(b12, "bevel all cube edges");
  });

  it("is watertight on bevel_edges for valence 4 and valence 5+ vertices", () => {
    // Valence 4: 2-segmented box edge midpoints, single + mixed + all edges.
    const box2Edges = allEdgeIds(BOX2);
    for (const ids of [[box2Edges[0]!], [0, 5, 13], box2Edges]) {
      const data = evaluateEditableMesh(BOX2, [
        { op: "bevel_edges", edge_ids: ids, offset: 0.12 },
      ]);
      assertManifold(data, `valence4 box2 bevel ${ids.length} edges`);
    }

    // Default sphere has valence-4 ring vertices and valence-32 poles.
    const sphereAll = evaluateEditableMesh({ type: "sphere", params: {} }, [
      { op: "bevel_edges", edge_ids: allEdgeIds({ type: "sphere", params: {} }), offset: 0.1 },
    ]);
    assertManifold(sphereAll, "default sphere all-edge bevel");

    const smallSphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 12, heightSegments: 8 },
    };
    const smallSphereMesh = EditableMeshTs.fromPrimitive(smallSphere);
    const poleEdges = smallSphereMesh
      .extractEdges()
      .map((e, i) => ({ e, i }))
      .filter(({ e }) => e[0] === 0 || e[1] === 0)
      .map(({ i }) => i);
    const poleBevel = evaluateEditableMesh(smallSphere, [
      { op: "bevel_edges", edge_ids: poleEdges, offset: 0.12 },
    ]);
    assertManifold(poleBevel, "sphere pole fan bevel (valence 12)");

    const cyl = evaluateEditableMesh({ type: "cylinder", params: {} }, [
      { op: "bevel_edges", edge_ids: allEdgeIds({ type: "cylinder", params: {} }), offset: 0.12 },
    ]);
    assertManifold(cyl, "default cylinder all-edge bevel");

    // Explicit valence-5 + valence-4 pentagonal bipyramid.
    const pyramid = buildPentagonalBipyramid();
    const pyrEdges = pyramid.extractEdges().map((_, i) => i);
    const pyrSingle = buildPentagonalBipyramid();
    pyrSingle.bevelEdges([0], 0.15);
    assertManifold(meshToBuffers(pyrSingle), "valence5 pyramid single-edge bevel");
    const pyrAll = buildPentagonalBipyramid();
    pyrAll.bevelEdges(pyrEdges, 0.15);
    assertManifold(meshToBuffers(pyrAll), "valence5 pyramid all-edge bevel");
  });

  it("is watertight after bevel_edges -> subdivide(smooth=true)", () => {
    const cases: Array<{ label: string; spec: PrimitiveSpec; edgeIds: number[] }> = [
      { label: "cube all", spec: UNIT_BOX, edgeIds: allEdgeIds(UNIT_BOX) },
      { label: "box2 single", spec: BOX2, edgeIds: [0] },
      { label: "box2 all", spec: BOX2, edgeIds: allEdgeIds(BOX2) },
      {
        label: "sphere 12x8 all",
        spec: { type: "sphere", params: { widthSegments: 12, heightSegments: 8 } },
        edgeIds: allEdgeIds({
          type: "sphere",
          params: { widthSegments: 12, heightSegments: 8 },
        }),
      },
      {
        label: "cylinder 8 all",
        spec: { type: "cylinder", params: { radialSegments: 8 } },
        edgeIds: allEdgeIds({ type: "cylinder", params: { radialSegments: 8 } }),
      },
    ];
    for (const c of cases) {
      const data = evaluateEditableMesh(c.spec, [
        { op: "bevel_edges", edge_ids: c.edgeIds, offset: 0.12 },
        { op: "subdivide", levels: 1, smooth: true },
      ]);
      assertManifold(data, `bevel->subdivide ${c.label}`);
    }

    const pyramid = buildPentagonalBipyramid();
    pyramid.bevelEdges(pyramid.extractEdges().map((_, i) => i), 0.12);
    pyramid.subdivide(1, true);
    assertManifold(meshToBuffers(pyramid), "bevel->subdivide valence5 pyramid");
  });

  it("sorts boundary neighbors deterministically in subdivide(smooth=true)", () => {
    // Vertex 0 has four boundary neighbors; insertion order is [5, 6, 1, 2].
    const mesh = new EditableMeshTs(
      [
        [0, 0, 0],
        [1, 0, 0],
        [0, 0, 1],
        [-1, 0, 0],
        [0, 0, -1],
      ],
      [
        [0, 4, 3],
        [0, 2, 1],
      ]
    );
    mesh.subdivide(1, true);
    // Rust picks sorted boundary_neighbors[0..2] = [1, 2].
    const v0 = mesh.vertices[0]!;
    expect(v0[0]).toBeCloseTo((6 * 0 + 1 + 0) / 8, 6);
    expect(v0[1]).toBeCloseTo(0, 6);
    expect(v0[2]).toBeCloseTo((6 * 0 + 0 + 1) / 8, 6);
  });

  it("matches Catmull-Clark subdivide levels 1 & 2 and move_vertices", () => {
    const s1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "subdivide", levels: 1, smooth: true },
    ]);
    expect(s1.faceCount).toBe(24);
    expect(s1.vertexCount).toBe(26);
    assertManifold(s1, "subdivide cube level1");

    const s2 = evaluateEditableMesh(UNIT_BOX, [
      { op: "subdivide", levels: 2, smooth: true },
    ]);
    expect(s2.faceCount).toBe(96);
    expect(s2.vertexCount).toBe(98);
    assertManifold(s2, "subdivide cube level2");

    const moved = evaluateEditableMesh(UNIT_BOX, [
      { op: "move_vertices", vertex_ids: [4, 5], delta: [0, 0.25, 0] },
    ]);
    expect(moved.controlVertices[4 * 3 + 1]).toBeCloseTo(0.75, 5);
    expect(moved.controlVertices[0 * 3 + 1]).toBeCloseTo(-0.5, 5);
  });

  it("achieves exact cross-language parity with Rust wasm-mesh-kernel chained ops", () => {
    const ops: MeshEditOp[] = [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.0 },
      { op: "bevel_edges", edge_ids: [0, 1], offset: 0.12 },
      { op: "subdivide", levels: 1, smooth: true },
      { op: "move_vertices", vertex_ids: [0, 1], delta: [0.0, 0.2, 0.0] },
    ];
    const data = evaluateEditableMesh(UNIT_BOX, ops);
    const bounds = bbox(data);

    // Exact output verified from `cargo test -p wasm-mesh-kernel -- --nocapture`:
    // PARITY v=68 e=132 f=66 t=132 min=[-0.5, -0.5, -0.5] max=[0.5, 1.2, 0.5]
    expect(data.vertexCount).toBe(68);
    expect(data.edgeCount).toBe(132);
    expect(data.faceCount).toBe(66);
    expect(data.triangleCount).toBe(132);
    expect(bounds.min[0]).toBeCloseTo(-0.5, 4);
    expect(bounds.min[1]).toBeCloseTo(-0.5, 4);
    expect(bounds.min[2]).toBeCloseTo(-0.5, 4);
    expect(bounds.max[0]).toBeCloseTo(0.5, 4);
    expect(bounds.max[1]).toBeCloseTo(1.2, 4);
    expect(bounds.max[2]).toBeCloseTo(0.5, 4);
    assertManifold(data, "chained parity");

    const topFaceVerts = getVertexIdsForSelection(
      evaluateEditableMesh(UNIT_BOX, []),
      "face",
      [0]
    );
    expect(topFaceVerts).toEqual([4, 5, 6, 7]);
  });
});

// ---------------------------------------------------------------------------
// Real WASM-vs-TS differential tests (Node: fs.readFileSync + initSync)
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
    fileURLToPath(
      new URL("../wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm", import.meta.url)
    )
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
    const d = Math.abs((a[i] ?? 0) - (b[i] ?? 0));
    if (d > max) max = d;
  }
  return max;
}

function expectParity(
  tsData: EvaluatedMeshData,
  raw: RawWasmMeshOutput,
  label: string,
  compareUvs = true
): void {
  const wasmData = rawToData(raw);
  expect(wasmData.vertexCount, `${label} vertexCount`).toBe(tsData.vertexCount);
  expect(wasmData.edgeCount, `${label} edgeCount`).toBe(tsData.edgeCount);
  expect(wasmData.faceCount, `${label} faceCount`).toBe(tsData.faceCount);
  expect(wasmData.triangleCount, `${label} triangleCount`).toBe(tsData.triangleCount);
  expect(Array.from(wasmData.indices), `${label} indices`).toEqual(
    Array.from(tsData.indices)
  );
  expect(Array.from(wasmData.triFaceIds), `${label} triFaceIds`).toEqual(
    Array.from(tsData.triFaceIds)
  );
  expect(Array.from(wasmData.edgeVertexPairs), `${label} edgeVertexPairs`).toEqual(
    Array.from(tsData.edgeVertexPairs)
  );
  expect(Array.from(wasmData.faceVertOffsets), `${label} faceVertOffsets`).toEqual(
    Array.from(tsData.faceVertOffsets)
  );
  expect(Array.from(wasmData.faceVertIndices), `${label} faceVertIndices`).toEqual(
    Array.from(tsData.faceVertIndices)
  );
  const tolerance = 5e-4;
  expect(maxAbsDiff(wasmData.positions, tsData.positions), `${label} positions`).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasmData.normals, tsData.normals), `${label} normals`).toBeLessThanOrEqual(tolerance);
  if (compareUvs) {
    expect(maxAbsDiff(wasmData.uvs, tsData.uvs), `${label} uvs`).toBeLessThanOrEqual(tolerance);
  }
  expect(maxAbsDiff(wasmData.controlVertices, tsData.controlVertices), `${label} controlVertices`).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasmData.edgeSegments, tsData.edgeSegments), `${label} edgeSegments`).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasmData.faceCenters, tsData.faceCenters), `${label} faceCenters`).toBeLessThanOrEqual(tolerance);
  expect(maxAbsDiff(wasmData.faceNormals, tsData.faceNormals), `${label} faceNormals`).toBeLessThanOrEqual(tolerance);
}

const wasmDefaultsCurrent = (() => {
  if (!wasmReady) return false;
  try {
    // Wave-3/Wave-5 rebuilt defaults: sphere 32x24, torus 20x48, cylinder 32.
    const sphere = callWasm({ type: "sphere", params: {} }, []);
    const torus = callWasm({ type: "torus", params: {} }, []);
    const cylinder = callWasm({ type: "cylinder", params: {} }, []);
    return (
      sphere.vertex_count === 1 + 23 * 32 + 1 &&
      sphere.face_count === 32 * 24 &&
      torus.vertex_count === 20 * 48 &&
      torus.face_count === 20 * 48 &&
      cylinder.vertex_count === 32 * 2 &&
      cylinder.face_count === 32 + 2
    );
  } catch {
    return false;
  }
})();

function isManifoldData(data: EvaluatedMeshData): boolean {
  if (data.faceVertOffsets.length !== data.faceCount + 1) return false;
  const incidence = new Map<string, number>();
  for (let fi = 0; fi < data.faceCount; fi += 1) {
    const start = data.faceVertOffsets[fi] ?? 0;
    const end = data.faceVertOffsets[fi + 1] ?? start;
    const k = end - start;
    if (k < 3) return false;
    for (let i = 0; i < k; i += 1) {
      const a = data.faceVertIndices[start + i] ?? 0;
      const b = data.faceVertIndices[start + ((i + 1) % k)] ?? 0;
      if (a >= data.vertexCount || b >= data.vertexCount) return false;
      const key = a < b ? `${a},${b}` : `${b},${a}`;
      incidence.set(key, (incidence.get(key) ?? 0) + 1);
    }
  }
  if (incidence.size === 0) return false;
  for (const count of incidence.values()) if (count !== 2) return false;
  return true;
}

const wasmBevelFixed = (() => {
  if (!wasmReady) return false;
  try {
    // Wave-3/5 valence>3 fan fix: bevel all pole edges (valence 8) of an 8x6 sphere.
    const sphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 8, heightSegments: 6 },
    };
    const ops: MeshEditOp[] = [
      { op: "bevel_edges", edge_ids: poleEdgeIds(sphere), offset: 0.12 },
    ];
    const ts = evaluateEditableMesh(sphere, ops);
    const raw = rawToData(callWasm(sphere, ops));
    return (
      raw.vertexCount === ts.vertexCount &&
      raw.edgeCount === ts.edgeCount &&
      raw.faceCount === ts.faceCount &&
      raw.triangleCount === ts.triangleCount &&
      isManifoldData(raw)
    );
  } catch {
    return false;
  }
})();

const wasmIt = it;

describe("WASM-vs-TS differential parity (Node initSync)", () => {
  wasmIt("loads the bundled wasm kernel in Node", () => {
    expect(wasmLoadError).toBeNull();
    expect(wasmReady).toBe(true);
    expect(
      wasmDefaultsCurrent,
      "bundled WASM must expose rebuilt default segments (32x24 sphere / 20x48 torus / 32 radial cylinder)"
    ).toBe(true);
    expect(
      wasmBevelFixed,
      "bundled WASM must include Wave-3/5 valence>3 bevel fan fix"
    ).toBe(true);
    expect(
      typeof evaluate_mesh_ops_wasm_packed,
      "bundled WASM must expose evaluate_mesh_ops_wasm_packed (TMEB)"
    ).toBe("function");
  });

  wasmIt("bundled mesh-kernel wasm matches infra/wasm-checksums.sha256", () => {
    const wasmPath = fileURLToPath(
      new URL("../wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm", import.meta.url)
    );
    const actual = createHash("sha256").update(readFileSync(wasmPath)).digest("hex");
    const manifest = readFileSync(
      fileURLToPath(new URL("../../../../infra/wasm-checksums.sha256", import.meta.url)),
      "utf8"
    );
    const entry = manifest
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) =>
        line.endsWith("apps/web/src/wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm")
      );
    expect(entry, "mesh-kernel entry in infra/wasm-checksums.sha256").toBeDefined();
    const expected = /^([0-9a-f]{64})\s/.exec(entry ?? "")?.[1];
    expect(expected, "valid sha256 entry for bundled mesh-kernel wasm").toBeDefined();
    expect(actual, "bundled mesh-kernel wasm checksum freshness").toBe(expected);
  });

  wasmIt("matches box/sphere/torus + extrude/inset/subdivide buffers", () => {
    const explicitPrimitives: PrimitiveSpec[] = [
      {
        type: "box",
        params: { width: 1, height: 1, depth: 1 },
      },
      {
        type: "sphere",
        params: { radius: 0.6, widthSegments: 12, heightSegments: 8 },
      },
      {
        type: "torus",
        params: {
          radius: 0.55,
          tube: 0.18,
          radialSegments: 10,
          tubularSegments: 16,
        },
      },
      {
        type: "cylinder",
        params: { radiusTop: 0.5, radiusBottom: 0.5, height: 1.2, radialSegments: 8 },
      },
      {
        type: "cone",
        params: { radius: 0.55, height: 1.2, radialSegments: 8 },
      },
      { type: "plane", params: { width: 2, height: 2, widthSegments: 2, heightSegments: 2 } },
      { type: "capsule", params: { radius: 0.35, length: 0.8, capSegments: 4, radialSegments: 8 } },
    ];
    // Rebuilt f64 Rust kernel: all buffers including UVs must match TS.
    for (const primitive of explicitPrimitives) {
      const ts = evaluateEditableMesh(primitive, []);
      const raw = callWasm(primitive, []);
      expectParity(ts, raw, `${primitive.type} explicit`, true);
    }

    const opCases: Array<{ label: string; primitive: PrimitiveSpec; ops: MeshEditOp[] }> = [
      {
        label: "extrude",
        primitive: UNIT_BOX,
        ops: [
          { op: "extrude_faces", face_ids: [0], distance: 0.5 },
          { op: "extrude_faces", face_ids: [0], distance: 0.25 },
        ],
      },
      {
        label: "inset",
        primitive: UNIT_BOX,
        ops: [{ op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 }],
      },
      {
        label: "subdivide smooth",
        primitive: UNIT_BOX,
        ops: [{ op: "subdivide", levels: 1, smooth: true }],
      },
      {
        label: "subdivide flat",
        primitive: {
          type: "plane",
          params: { width: 2, height: 2, widthSegments: 2, heightSegments: 2 },
        },
        ops: [{ op: "subdivide", levels: 2, smooth: true }],
      },
      {
        label: "move_vertices",
        primitive: UNIT_BOX,
        ops: [{ op: "move_vertices", vertex_ids: [4, 5], delta: [0, 0.25, 0] }],
      },
    ];
    for (const c of opCases) {
      expectParity(
        evaluateEditableMesh(c.primitive, c.ops),
        callWasm(c.primitive, c.ops),
        c.label,
        true
      );
    }

    // No `loop_cut` variant exists in the Rust MeshOp enum or TS kernel;
    // both engines must reject it identically instead of silently ignoring it.
    let tsThrew = false;
    try {
      evaluateEditableMesh(UNIT_BOX, [{ op: "loop_cut", edge_ids: [0], cuts: 1 }]);
    } catch {
      tsThrew = true;
    }
    expect(tsThrew, "TS rejects unknown loop_cut op").toBe(true);

    let wasmThrew = false;
    try {
      callWasm(UNIT_BOX, [{ op: "loop_cut", edge_ids: [0], cuts: 1 }]);
    } catch {
      wasmThrew = true;
    }
    expect(wasmThrew, "WASM rejects unknown loop_cut op").toBe(true);
  });

  wasmIt("matches default primitive segments when wasm is rebuilt", () => {
    expect(
      wasmDefaultsCurrent,
      "bundled WASM must expose rebuilt default segments (32x24 sphere / 20x48 torus)"
    ).toBe(true);
    for (const type of [
      "box",
      "sphere",
      "torus",
      "cylinder",
      "cone",
      "plane",
      "capsule",
    ] as PrimitiveType[]) {
      const primitive: PrimitiveSpec = { type, params: {} };
      expectParity(
        evaluateEditableMesh(primitive, []),
        callWasm(primitive, []),
        `default ${type}`,
        true
      );
    }
    expect(() =>
      callWasm({ type: "bogus" as unknown as PrimitiveType, params: {} }, [])
    ).toThrow();
  });

  wasmIt("matches bevel_edges / bevel->subdivide when wasm has fan fix", () => {
    expect(
      wasmBevelFixed,
      "bundled WASM must include Wave-3/5 valence>3 bevel fan fix"
    ).toBe(true);
    const smallSphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 12, heightSegments: 8 },
    };
    const cases: Array<{ label: string; spec: PrimitiveSpec; ops: MeshEditOp[] }> = [
      {
        label: "bevel cube all",
        spec: UNIT_BOX,
        ops: [{ op: "bevel_edges", edge_ids: allEdgeIds(UNIT_BOX), offset: 0.12 }],
      },
      {
        label: "bevel box2 single",
        spec: BOX2,
        ops: [{ op: "bevel_edges", edge_ids: [0], offset: 0.12 }],
      },
      {
        label: "bevel sphere all",
        spec: smallSphere,
        ops: [{ op: "bevel_edges", edge_ids: allEdgeIds(smallSphere), offset: 0.1 }],
      },
      {
        label: "bevel->subdivide box2",
        spec: BOX2,
        ops: [
          { op: "bevel_edges", edge_ids: [0], offset: 0.12 },
          { op: "subdivide", levels: 1, smooth: true },
        ],
      },
      {
        label: "bevel->subdivide sphere",
        spec: smallSphere,
        ops: [
          { op: "bevel_edges", edge_ids: allEdgeIds(smallSphere), offset: 0.1 },
          { op: "subdivide", levels: 1, smooth: true },
        ],
      },
    ];
    for (const c of cases) {
      const ts = evaluateEditableMesh(c.spec, c.ops);
      assertManifold(ts, `TS ${c.label}`);
      const raw = callWasm(c.spec, c.ops);
      expectParity(ts, raw, c.label, true);
    }

    // Valence-8 pole fan bevel (sphere 8x6) must be watertight in both engines.
    const poleSphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 8, heightSegments: 6 },
    };
    const poleOps: MeshEditOp[] = [
      { op: "bevel_edges", edge_ids: poleEdgeIds(poleSphere), offset: 0.12 },
    ];
    const poleTs = evaluateEditableMesh(poleSphere, poleOps);
    assertManifold(poleTs, "TS valence>3 pole bevel");
    expectParity(poleTs, callWasm(poleSphere, poleOps), "valence>3 pole bevel", true);
  });

  wasmIt("matches packed TMEB buffers on defaults, valence>3 bevel, and UV tie-break chain", () => {
    expect(typeof evaluate_mesh_ops_wasm_packed).toBe("function");
    const poleSphere: PrimitiveSpec = {
      type: "sphere",
      params: { widthSegments: 8, heightSegments: 6 },
    };
    // Regression chain that previously flipped a symmetric torus face's UV
    // projection axis between JS trig and Rust WASM trig.
    const tieTorus: PrimitiveSpec = {
      type: "torus",
      params: {
        radius: 0.6488776521058753,
        tube: 0.12369169379584491,
        radialSegments: 8,
        tubularSegments: 12,
      },
    };
    const tieOps: MeshEditOp[] = [
      { op: "extrude_faces", face_ids: [40], distance: 0.5336480502039194 },
      {
        op: "move_vertices",
        vertex_ids: [37, 52],
        delta: [0.2836239088326693, -0.19988834373652936, 0.20238273032009602],
      },
      { op: "extrude_faces", face_ids: [16], distance: -0.29020784199237826 },
    ];
    const cases: Array<{ label: string; primitive: PrimitiveSpec; ops: MeshEditOp[] }> = [
      { label: "packed default sphere", primitive: { type: "sphere", params: {} }, ops: [] },
      { label: "packed default torus", primitive: { type: "torus", params: {} }, ops: [] },
      {
        label: "packed sphere8x6 valence>3 pole bevel",
        primitive: poleSphere,
        ops: [{ op: "bevel_edges", edge_ids: poleEdgeIds(poleSphere), offset: 0.12 }],
      },
      { label: "packed torus UV tie-break chain", primitive: tieTorus, ops: tieOps },
    ];
    for (const c of cases) {
      const ts = evaluateEditableMesh(c.primitive, c.ops);
      const raw = callWasm(c.primitive, c.ops);
      expectParity(ts, raw, c.label, true);
      const packed = evaluate_mesh_ops_wasm_packed(
        JSON.stringify(c.primitive),
        JSON.stringify(c.ops)
      );
      expect(packed, `${c.label}: Uint8Array`).toBeInstanceOf(Uint8Array);
      expect(Array.from(packed.subarray(0, 4)), `${c.label}: TMEB magic`).toEqual([
        0x54, 0x4d, 0x45, 0x42,
      ]);
      const decoded = decodePackedMeshBuffers(packed);
      const unpacked = rawToData(raw);
      expect(decoded.vertexCount, `${c.label}: TMEB vertexCount`).toBe(unpacked.vertexCount);
      expect(decoded.edgeCount, `${c.label}: TMEB edgeCount`).toBe(unpacked.edgeCount);
      expect(decoded.faceCount, `${c.label}: TMEB faceCount`).toBe(unpacked.faceCount);
      expect(decoded.triangleCount, `${c.label}: TMEB triangleCount`).toBe(
        unpacked.triangleCount
      );
      const exactKeys = [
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
      for (const key of exactKeys) {
        expect(Array.from(decoded[key]), `${c.label}: TMEB ${key} == JSON wasm`).toEqual(
          Array.from(unpacked[key])
        );
      }
    }
  });
});

// ---------------------------------------------------------------------------
// Packed binary worker payload decoder (Rust TMEB format)
// ---------------------------------------------------------------------------

function encodePackedForTest(data: EvaluatedMeshData): Uint8Array {
  const parts: Array<{ kind: "f32" | "u32"; arr: ArrayLike<number> }> = [
    { kind: "f32", arr: data.positions },
    { kind: "f32", arr: data.normals },
    { kind: "f32", arr: data.uvs },
    { kind: "u32", arr: data.indices },
    { kind: "u32", arr: data.triFaceIds },
    { kind: "f32", arr: data.controlVertices },
    { kind: "f32", arr: data.edgeSegments },
    { kind: "u32", arr: data.edgeVertexPairs },
    { kind: "f32", arr: data.faceCenters },
    { kind: "f32", arr: data.faceNormals },
    { kind: "u32", arr: data.faceVertOffsets },
    { kind: "u32", arr: data.faceVertIndices },
  ];
  const total = 8 + 16 + 12 * 4 + parts.reduce((sum, p) => sum + p.arr.length * 4, 0);
  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  out[0] = 0x54;
  out[1] = 0x4d;
  out[2] = 0x45;
  out[3] = 0x42;
  view.setUint32(4, 1, true);
  // Rust `encode_mesh_buffers_packed` header: 4 scalar counts + 12 section lengths.
  view.setUint32(8, data.vertexCount, true);
  view.setUint32(12, data.edgeCount, true);
  view.setUint32(16, data.faceCount, true);
  view.setUint32(20, data.triangleCount, true);
  let offset = 24;
  for (const part of parts) {
    view.setUint32(offset, part.arr.length, true);
    offset += 4;
  }
  for (const part of parts) {
    for (let i = 0; i < part.arr.length; i += 1) {
      const value = part.arr[i] ?? 0;
      if (part.kind === "f32") view.setFloat32(offset + i * 4, value, true);
      else view.setUint32(offset + i * 4, value >>> 0, true);
    }
    offset += part.arr.length * 4;
  }
  return out;
}

describe("wasmMeshWorker packed binary codec", () => {
  it("decodes TMEB buffers without JSON array serialization", () => {
    const expected = evaluateEditableMesh(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ]);
    const decoded = decodePackedMeshBuffers(encodePackedForTest(expected));
    expect(decoded.vertexCount).toBe(expected.vertexCount);
    expect(decoded.edgeCount).toBe(expected.edgeCount);
    expect(decoded.faceCount).toBe(expected.faceCount);
    expect(decoded.triangleCount).toBe(expected.triangleCount);
    expect(Array.from(decoded.positions)).toEqual(Array.from(expected.positions));
    expect(Array.from(decoded.indices)).toEqual(Array.from(expected.indices));
    expect(Array.from(decoded.edgeVertexPairs)).toEqual(
      Array.from(expected.edgeVertexPairs)
    );
    expect(Array.from(decoded.faceVertIndices)).toEqual(
      Array.from(expected.faceVertIndices)
    );
  });

  it("rejects malformed packed payloads", () => {
    expect(() => decodePackedMeshBuffers(new Uint8Array([1, 2, 3]))).toThrow();
    const bad = encodePackedForTest(evaluateEditableMesh(UNIT_BOX, []));
    bad[0] = 0x00;
    expect(() => decodePackedMeshBuffers(bad)).toThrow(/magic/);
  });
});

// ---------------------------------------------------------------------------
// Worker client: timeout, crash fallback, and byte-bounded LRU cache
// ---------------------------------------------------------------------------

class FakeWorker {
  onmessage: ((event: MessageEvent<MeshWorkerResponse>) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: ((event: MessageEvent) => void) | null = null;
  terminated = false;
  posted: MeshWorkerRequest[] = [];
  constructor(
    private readonly handler?: (worker: FakeWorker, req: MeshWorkerRequest) => void
  ) {}

  postMessage(req: MeshWorkerRequest): void {
    this.posted.push(req);
    this.handler?.(this, req);
  }

  terminate(): void {
    this.terminated = true;
  }

  respond(req: MeshWorkerRequest, response?: EvaluatedMeshData, error?: string): void {
    const msg: MeshWorkerResponse =
      response !== undefined
        ? { id: req.id, ok: true, elapsedMs: 1, engine: "rust_wasm", data: response }
        : { id: req.id, ok: false, elapsedMs: 1, error: error ?? "worker failed" };
    this.onmessage?.({ data: msg } as MessageEvent<MeshWorkerResponse>);
  }
}

describe("meshKernelClient (worker timeout/fallback + byte-bounded cache)", () => {
  it("caches evaluations cleanly in meshKernelClient (Node fallback)", async () => {
    meshKernelClient.clearCache();
    expect(meshKernelClient.getCacheSize()).toBe(0);
    expect(meshKernelClient.getCacheBytes()).toBe(0);

    const ops: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.4 }];
    const r1 = await meshKernelClient.evaluate(UNIT_BOX, ops);
    const r2 = await meshKernelClient.evaluate(UNIT_BOX, ops);
    expect(r1).toBe(r2);
    expect(meshKernelClient.getCacheSize()).toBe(1);
    expect(meshKernelClient.getCacheBytes()).toBe(evaluatedMeshByteLength(r1));
    expect(r1.vertexCount).toBe(12);
  });

  it("times out a hung worker, terminates it, and retries via TS fallback", async () => {
    const fake = new FakeWorker();
    let factoryCalls = 0;
    const client = new MeshKernelClient({
      requestTimeoutMs: 25,
      createWorker: () => {
        factoryCalls += 1;
        return fake as unknown as Worker;
      },
    });
    const ops: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.3 }];
    const result = await client.evaluate(UNIT_BOX, ops);
    expect(fake.terminated).toBe(true);
    expect(factoryCalls).toBe(1);
    const expected = evaluateEditableMesh(UNIT_BOX, ops);
    expect(result.vertexCount).toBe(expected.vertexCount);
    expect(Array.from(result.positions)).toEqual(Array.from(expected.positions));

    // Subsequent calls use TS fallback directly (no worker respawn).
    const second = await client.evaluate(UNIT_BOX, [
      { op: "move_vertices", vertex_ids: [0], delta: [0, 0.1, 0] },
    ]);
    expect(factoryCalls).toBe(1);
    expect(second.vertexCount).toBe(8);
  });

  it("terminates a crashed worker and falls back to TS", async () => {
    const fake = new FakeWorker((worker) => {
      worker.onerror?.({ message: "worker crashed" } as ErrorEvent);
    });
    const client = new MeshKernelClient({
      requestTimeoutMs: 1000,
      createWorker: () => fake as unknown as Worker,
    });
    const result = await client.evaluate(UNIT_BOX, []);
    expect(fake.terminated).toBe(true);
    expect(result.vertexCount).toBe(8);
    expect(fake.posted.length).toBe(1);
  });

  it("retries failed worker evaluations through TS fallback", async () => {
    const fake = new FakeWorker((worker, req) => {
      queueMicrotask(() => worker.respond(req, undefined, "wasm evaluation failed"));
    });
    const client = new MeshKernelClient({
      requestTimeoutMs: 1000,
      createWorker: () => fake as unknown as Worker,
    });
    const result = await client.evaluate(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ]);
    expect(result.vertexCount).toBe(12);
    expect(result.faceCount).toBe(10);
    expect(fake.terminated).toBe(false);
  });

  it("evicts cache entries by total byte budget using LRU order", async () => {
    const opsA: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.1 }];
    const opsB: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.2 }];
    const opsC: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.3 }];
    const probe = new MeshKernelClient({ createWorker: () => null });
    const sizeA = evaluatedMeshByteLength(await probe.evaluate(UNIT_BOX, opsA));
    const maxBytes = sizeA * 2 + 1;

    const client = new MeshKernelClient({
      maxCacheBytes: maxBytes,
      createWorker: () => null,
    });
    const rA = await client.evaluate(UNIT_BOX, opsA);
    const rB = await client.evaluate(UNIT_BOX, opsB);
    expect(client.getCacheSize()).toBe(2);
    expect(client.getCacheBytes()).toBeLessThanOrEqual(maxBytes);

    // Refresh A so B becomes the least-recently-used entry.
    expect(await client.evaluate(UNIT_BOX, opsA)).toBe(rA);
    await client.evaluate(UNIT_BOX, opsC);
    expect(client.getCacheSize()).toBe(2);
    expect(client.getCacheBytes()).toBeLessThanOrEqual(maxBytes);
    expect(await client.evaluate(UNIT_BOX, opsA)).toBe(rA);
    expect(await client.evaluate(UNIT_BOX, opsB)).not.toBe(rB);

    // An entry larger than the whole budget is returned but never cached.
    const tiny = new MeshKernelClient({ maxCacheBytes: 8, createWorker: () => null });
    const big = await tiny.evaluate(UNIT_BOX, []);
    expect(big.vertexCount).toBe(8);
    expect(tiny.getCacheSize()).toBe(0);
    expect(tiny.getCacheBytes()).toBe(0);
  });
});

describe("wasmAuditWorker bounds and safe errors", () => {
  it("enforces MAX_ASSET_BYTES and rejects malformed audit requests", async () => {
    expect(MAX_ASSET_BYTES).toBeGreaterThan(0);
    const buffer = new ArrayBuffer(16);
    expect(validateAuditRequest({ id: "a", buffer }, 8)).toMatch(
      /exceeds MAX_ASSET_BYTES/
    );
    expect(validateAuditRequest({ id: "", buffer })).toMatch(/missing id/);
    expect(validateAuditRequest({ id: "a", buffer: new ArrayBuffer(0) })).toMatch(
      /empty/
    );
    expect(
      validateAuditRequest({ id: "a", buffer: "nope" as unknown as ArrayBuffer })
    ).toMatch(/missing.*buffer/i);

    const invalid = await handleWasmAuditRequest(null);
    expect(invalid.ok).toBe(false);
    expect(invalid.error).toMatch(/Invalid audit worker request/);

    const empty = await handleWasmAuditRequest({ id: "empty", buffer: new ArrayBuffer(0) });
    expect(empty.ok).toBe(false);
    expect(empty.error).toMatch(/empty/);
  });
});
