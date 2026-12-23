/// <reference lib="webworker" />
import initMeshWasm, {
  evaluate_mesh_ops_wasm,
} from "../wasm/mesh-kernel/wasm_mesh_kernel";
import { evaluateEditableMesh, type EvaluatedMeshData } from "./meshKernelTs";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

export interface MeshWorkerRequest {
  id: string;
  primitive: PrimitiveSpec;
  ops: MeshEditOp[];
}

export interface MeshWorkerResponse {
  id: string;
  ok: boolean;
  elapsedMs: number;
  engine?: "rust_wasm" | "ts_fallback";
  data?: EvaluatedMeshData;
  error?: string;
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

let wasmInitPromise: Promise<unknown> | null = null;
let wasmUnavailable = false;

async function ensureMeshWasmInitialized(): Promise<boolean> {
  if (wasmUnavailable) return false;
  try {
    if (!wasmInitPromise) {
      wasmInitPromise = initMeshWasm();
    }
    await wasmInitPromise;
    return true;
  } catch {
    wasmUnavailable = true;
    return false;
  }
}

function mapWasmOutput(raw: RawWasmMeshOutput): EvaluatedMeshData {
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

self.onmessage = async (event: MessageEvent<MeshWorkerRequest>) => {
  const { id, primitive, ops } = event.data;
  const started = performance.now();

  try {
    let data: EvaluatedMeshData;
    let engine: "rust_wasm" | "ts_fallback" = "ts_fallback";

    const wasmReady = await ensureMeshWasmInitialized();
    if (wasmReady) {
      try {
        const raw = evaluate_mesh_ops_wasm(
          JSON.stringify(primitive),
          JSON.stringify(ops)
        ) as RawWasmMeshOutput;
        data = mapWasmOutput(raw);
        engine = "rust_wasm";
      } catch {
        data = evaluateEditableMesh(primitive, ops);
        engine = "ts_fallback";
      }
    } else {
      data = evaluateEditableMesh(primitive, ops);
    }

    const response: MeshWorkerResponse = {
      id,
      ok: true,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      engine,
      data,
    };

    const transferSet = new Set<ArrayBuffer>([
      data.positions.buffer as ArrayBuffer,
      data.normals.buffer as ArrayBuffer,
      data.uvs.buffer as ArrayBuffer,
      data.indices.buffer as ArrayBuffer,
      data.triFaceIds.buffer as ArrayBuffer,
      data.controlVertices.buffer as ArrayBuffer,
      data.edgeSegments.buffer as ArrayBuffer,
      data.edgeVertexPairs.buffer as ArrayBuffer,
      data.faceCenters.buffer as ArrayBuffer,
      data.faceNormals.buffer as ArrayBuffer,
      data.faceVertOffsets.buffer as ArrayBuffer,
      data.faceVertIndices.buffer as ArrayBuffer,
    ]);
    self.postMessage(response, Array.from(transferSet));
  } catch (err) {
    const response: MeshWorkerResponse = {
      id,
      ok: false,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      error: err instanceof Error ? err.message : String(err),
    };
    self.postMessage(response);
  }
};
