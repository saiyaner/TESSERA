/// <reference lib="webworker" />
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
  data?: EvaluatedMeshData;
  error?: string;
}

self.onmessage = (event: MessageEvent<MeshWorkerRequest>) => {
  const { id, primitive, ops } = event.data;
  const started = performance.now();

  try {
    const data = evaluateEditableMesh(primitive, ops);
    const response: MeshWorkerResponse = {
      id,
      ok: true,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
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
