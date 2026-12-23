import { describe, expect, it } from "vitest";
import { meshKernelClient } from "./meshKernelClient";
import {
  EditableMeshTs,
  evaluateEditableMesh,
  getVertexIdsForSelection,
  type EvaluatedMeshData,
} from "./meshKernelTs";
import type { MeshEditOp, PrimitiveSpec, PrimitiveType } from "./yjsSceneBinding";

const UNIT_BOX: PrimitiveSpec = {
  type: "box",
  params: { width: 1, height: 1, depth: 1 },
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
      for (let i = 0; i < data.normals.length; i += 1) {
        expect(Number.isFinite(data.normals[i])).toBe(true);
      }
    }
  });

  it("matches extrude_faces and inset_faces topology counts", () => {
    const ex1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0], distance: 0.5 },
    ]);
    expect(ex1.vertexCount).toBe(12);
    expect(ex1.faceCount).toBe(10);

    const ex2 = evaluateEditableMesh(UNIT_BOX, [
      { op: "extrude_faces", face_ids: [0, 2], distance: 0.3 },
    ]);
    expect(ex2.vertexCount).toBe(14);
    expect(ex2.faceCount).toBe(12);

    const ins = evaluateEditableMesh(UNIT_BOX, [
      { op: "inset_faces", face_ids: [0], amount: 0.25, depth: 0.05 },
    ]);
    expect(ins.vertexCount).toBe(12);
    expect(ins.faceCount).toBe(10);
  });

  it("matches watertight manifold bevel_edges on 1, 4, and 12 cube edges", () => {
    const base = EditableMeshTs.fromPrimitive(UNIT_BOX);
    const edges = base.extractEdges();

    const findEdge = (a: number, b: number) =>
      edges.findIndex((e) => e[0] === a && e[1] === b);

    const b1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "bevel_edges", edge_ids: [findEdge(4, 5)], offset: 0.12 },
    ]);
    expect(b1.vertexCount).toBe(10);
    expect(b1.faceCount).toBe(7);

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

    const allIds = Array.from({ length: 12 }, (_, i) => i);
    const b12 = evaluateEditableMesh(UNIT_BOX, [
      { op: "bevel_edges", edge_ids: allIds, offset: 0.12 },
    ]);
    expect(b12.vertexCount).toBe(24);
    expect(b12.faceCount).toBe(26);
  });

  it("matches Catmull-Clark subdivide levels 1 & 2 and move_vertices", () => {
    const s1 = evaluateEditableMesh(UNIT_BOX, [
      { op: "subdivide", levels: 1, smooth: true },
    ]);
    expect(s1.faceCount).toBe(24);
    expect(s1.vertexCount).toBe(26);

    const s2 = evaluateEditableMesh(UNIT_BOX, [
      { op: "subdivide", levels: 2, smooth: true },
    ]);
    expect(s2.faceCount).toBe(96);
    expect(s2.vertexCount).toBe(98);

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

    // Also verify selection-to-vertex helper
    const topFaceVerts = getVertexIdsForSelection(
      evaluateEditableMesh(UNIT_BOX, []),
      "face",
      [0]
    );
    expect(topFaceVerts).toEqual([4, 5, 6, 7]);
  });

  it("caches evaluations cleanly in meshKernelClient (Node fallback)", async () => {
    meshKernelClient.clearCache();
    expect(meshKernelClient.getCacheSize()).toBe(0);

    const ops: MeshEditOp[] = [{ op: "extrude_faces", face_ids: [0], distance: 0.4 }];
    const r1 = await meshKernelClient.evaluate(UNIT_BOX, ops);
    const r2 = await meshKernelClient.evaluate(UNIT_BOX, ops);
    expect(r1).toBe(r2);
    expect(meshKernelClient.getCacheSize()).toBe(1);
    expect(r1.vertexCount).toBe(12);
  });
});
