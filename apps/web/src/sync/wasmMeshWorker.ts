/// <reference lib="webworker" />
import initMeshWasm, {
  evaluate_mesh_ops_wasm,
} from "../wasm/mesh-kernel/wasm_mesh_kernel";
import * as meshWasmExports from "../wasm/mesh-kernel/wasm_mesh_kernel";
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
  positions: ArrayLike<number>;
  normals: ArrayLike<number>;
  uvs: ArrayLike<number>;
  indices: ArrayLike<number>;
  tri_face_ids: ArrayLike<number>;
  control_vertices: ArrayLike<number>;
  edge_segments: ArrayLike<number>;
  edge_vertex_pairs: ArrayLike<number>;
  face_centers: ArrayLike<number>;
  face_normals: ArrayLike<number>;
  face_vert_offsets: ArrayLike<number>;
  face_vert_indices: ArrayLike<number>;
  vertex_count: number;
  edge_count: number;
  face_count: number;
  triangle_count: number;
}

type PackedEvaluator = (primitiveJson: string, opsJson: string) => Uint8Array | ArrayLike<number>;

const PACKED_EVALUATOR_EXPORT = "evaluate_mesh_ops_wasm_packed";

const packedMeshevaluator = (
  meshWasmExports as unknown as Record<string, unknown>
)[PACKED_EVALUATOR_EXPORT] as PackedEvaluator | undefined;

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

const PACKED_HEADER_BYTES = 8 + 16 + 12 * 4; // magic + version + 4 scalar counts + 12 section lengths

/**
 * Decodes the Rust `TMEB` little-endian packed buffer layout produced by
 * `encode_mesh_buffers_packed` (`crates/wasm-mesh-kernel/src/lib.rs`):
 * `magic` ("TMEB", 4 bytes), `u32 version`, four scalar counts
 * (`vertex_count`, `edge_count`, `face_count`, `triangle_count`), twelve `u32`
 * section lengths, then raw little-endian `f32`/`u32` payloads back-to-back.
 */
export function decodePackedMeshBuffers(bytes: Uint8Array): EvaluatedMeshData {
  if (bytes.byteLength < 8) {
    throw new Error("Invalid packed mesh payload: truncated header");
  }
  if (
    bytes[0] !== 0x54 ||
    bytes[1] !== 0x4d ||
    bytes[2] !== 0x45 ||
    bytes[3] !== 0x42
  ) {
    throw new Error("Invalid packed mesh payload: bad magic");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint32(4, true);
  if (version !== 1) {
    throw new Error(`Unsupported packed mesh payload version: ${version}`);
  }
  if (bytes.byteLength < PACKED_HEADER_BYTES) {
    throw new Error("Invalid packed mesh payload: truncated header");
  }
  const vertexCount = view.getUint32(8, true);
  const edgeCount = view.getUint32(12, true);
  const faceCount = view.getUint32(16, true);
  const triangleCount = view.getUint32(20, true);

  const lengths: number[] = [];
  let payloadOffset = PACKED_HEADER_BYTES;
  let totalPayloadBytes = 0;
  for (let i = 0; i < 12; i += 1) {
    const len = view.getUint32(24 + i * 4, true);
    const byteLen = len * 4;
    if (!Number.isSafeInteger(byteLen) || payloadOffset + totalPayloadBytes + byteLen > bytes.byteLength) {
      throw new Error("Invalid packed mesh payload: section length out of bounds");
    }
    lengths.push(len);
    totalPayloadBytes += byteLen;
  }
  if (payloadOffset + totalPayloadBytes !== bytes.byteLength) {
    throw new Error("Invalid packed mesh payload: trailing bytes");
  }

  const readF32 = (): Float32Array => {
    const len = lengths.shift() ?? 0;
    const slice = bytes.slice(payloadOffset, payloadOffset + len * 4);
    payloadOffset += len * 4;
    return new Float32Array(slice.buffer, slice.byteOffset, len);
  };
  const readU32 = (): Uint32Array => {
    const len = lengths.shift() ?? 0;
    const slice = bytes.slice(payloadOffset, payloadOffset + len * 4);
    payloadOffset += len * 4;
    return new Uint32Array(slice.buffer, slice.byteOffset, len);
  };

  const positions = readF32();
  const normals = readF32();
  const uvs = readF32();
  const indices = readU32();
  const triFaceIds = readU32();
  const controlVertices = readF32();
  const edgeSegments = readF32();
  const edgeVertexPairs = readU32();
  const faceCenters = readF32();
  const faceNormals = readF32();
  const faceVertOffsets = readU32();
  const faceVertIndices = readU32();

  // Header scalar counts must agree with the packed buffer cardinalities.
  if (
    vertexCount !== Math.floor(controlVertices.length / 3) ||
    edgeCount !== Math.floor(edgeVertexPairs.length / 2) ||
    faceCount !== Math.max(0, faceVertOffsets.length - 1) ||
    triangleCount !== triFaceIds.length
  ) {
    throw new Error("Invalid packed mesh payload: scalar counts disagree with buffers");
  }

  return {
    positions,
    normals,
    uvs,
    indices,
    triFaceIds,
    controlVertices,
    edgeSegments,
    edgeVertexPairs,
    faceCenters,
    faceNormals,
    faceVertOffsets,
    faceVertIndices,
    vertexCount,
    edgeCount,
    faceCount,
    triangleCount,
  };
}

function safeErrorMessage(err: unknown): string {
  let message: string;
  if (err instanceof Error) message = err.message;
  else if (typeof err === "string") message = err;
  else message = "Mesh worker evaluation failed";
  return message.length > 500 ? `${message.slice(0, 497)}...` : message;
}

export async function handleMeshWorkerRequest(
  request: MeshWorkerRequest
): Promise<MeshWorkerResponse> {
  const started = performance.now();
  const id = request && typeof request.id === "string" ? request.id : "";

  try {
    if (
      !request ||
      typeof request.id !== "string" ||
      !request.primitive ||
      typeof request.primitive !== "object" ||
      !Array.isArray(request.ops)
    ) {
      throw new Error("Invalid mesh worker request payload");
    }
    const { primitive, ops } = request;
    let data: EvaluatedMeshData;
    let engine: "rust_wasm" | "ts_fallback" = "ts_fallback";

    const wasmReady = await ensureMeshWasmInitialized();
    if (wasmReady) {
      try {
        const primitiveJson = JSON.stringify(primitive);
        const opsJson = JSON.stringify(ops);
        if (typeof packedMeshevaluator === "function") {
          const packed = packedMeshevaluator(primitiveJson, opsJson);
          const packedBytes =
            packed instanceof Uint8Array
              ? packed
              : new Uint8Array(packed as ArrayLike<number>);
          data = decodePackedMeshBuffers(packedBytes);
        } else {
          const raw = evaluate_mesh_ops_wasm(primitiveJson, opsJson) as RawWasmMeshOutput;
          data = mapWasmOutput(raw);
        }
        engine = "rust_wasm";
      } catch {
        data = evaluateEditableMesh(primitive, ops);
        engine = "ts_fallback";
      }
    } else {
      data = evaluateEditableMesh(primitive, ops);
    }

    return {
      id,
      ok: true,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      engine,
      data,
    };
  } catch (err) {
    return {
      id,
      ok: false,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      error: safeErrorMessage(err),
    };
  }
}

if (
  typeof self !== "undefined" &&
  typeof (self as unknown as { postMessage?: unknown }).postMessage === "function"
) {
  const workerScope = self as unknown as DedicatedWorkerGlobalScope;
  workerScope.onmessage = async (event: MessageEvent<MeshWorkerRequest>) => {
    const requestId =
      event.data && typeof event.data.id === "string" ? event.data.id : "";
    try {
      const response = await handleMeshWorkerRequest(event.data);
      if (response.ok && response.data) {
        const transferSet = new Set<ArrayBuffer>([
          response.data.positions.buffer as ArrayBuffer,
          response.data.normals.buffer as ArrayBuffer,
          response.data.uvs.buffer as ArrayBuffer,
          response.data.indices.buffer as ArrayBuffer,
          response.data.triFaceIds.buffer as ArrayBuffer,
          response.data.controlVertices.buffer as ArrayBuffer,
          response.data.edgeSegments.buffer as ArrayBuffer,
          response.data.edgeVertexPairs.buffer as ArrayBuffer,
          response.data.faceCenters.buffer as ArrayBuffer,
          response.data.faceNormals.buffer as ArrayBuffer,
          response.data.faceVertOffsets.buffer as ArrayBuffer,
          response.data.faceVertIndices.buffer as ArrayBuffer,
        ]);
        workerScope.postMessage(response, Array.from(transferSet));
      } else {
        workerScope.postMessage(response);
      }
    } catch (err) {
      const response: MeshWorkerResponse = {
        id: requestId,
        ok: false,
        elapsedMs: 0,
        error: safeErrorMessage(err),
      };
      workerScope.postMessage(response);
    }
  };
}
