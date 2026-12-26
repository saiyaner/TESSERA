import { evaluateEditableMesh, type EvaluatedMeshData } from "./meshKernelTs";
import type { MeshWorkerRequest, MeshWorkerResponse } from "./wasmMeshWorker";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

export const DEFAULT_MESH_WORKER_TIMEOUT_MS = 8000;
export const MAX_CACHE_BYTES = 32 * 1024 * 1024;

export interface MeshKernelClientOptions {
  requestTimeoutMs?: number;
  maxCacheBytes?: number;
  createWorker?: () => Worker | null;
}

interface PendingCall {
  resolve: (data: EvaluatedMeshData) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout> | null;
}

interface CacheEntry {
  data: EvaluatedMeshData;
  bytes: number;
}

/** Approximate heap footprint of an evaluated mesh buffer set. */
export function evaluatedMeshByteLength(data: EvaluatedMeshData): number {
  return (
    data.positions.byteLength +
    data.normals.byteLength +
    data.uvs.byteLength +
    data.indices.byteLength +
    data.triFaceIds.byteLength +
    data.controlVertices.byteLength +
    data.edgeSegments.byteLength +
    data.edgeVertexPairs.byteLength +
    data.faceCenters.byteLength +
    data.faceNormals.byteLength +
    data.faceVertOffsets.byteLength +
    data.faceVertIndices.byteLength
  );
}

export class MeshKernelClient {
  private worker: Worker | null = null;
  private workerFailed = false;
  private nextId = 1;
  private readonly pending = new Map<string, PendingCall>();
  private readonly cache = new Map<string, CacheEntry>();
  private cacheBytes = 0;
  private readonly requestTimeoutMs: number;
  private readonly maxCacheBytes: number;
  private readonly createWorker: (() => Worker | null) | undefined;
  private readonly terminated = new WeakSet<object>();

  constructor(options: MeshKernelClientOptions = {}) {
    this.requestTimeoutMs = Math.max(
      1,
      options.requestTimeoutMs ?? DEFAULT_MESH_WORKER_TIMEOUT_MS
    );
    this.maxCacheBytes = Math.max(0, options.maxCacheBytes ?? MAX_CACHE_BYTES);
    this.createWorker = options.createWorker;
  }

  private terminateWorker(worker: Worker): void {
    if (this.terminated.has(worker)) return;
    this.terminated.add(worker);
    try {
      worker.terminate();
    } catch {
      // Best-effort worker teardown.
    }
  }

  private failWorker(worker: Worker, error: Error): void {
    this.terminateWorker(worker);
    if (this.worker === worker) {
      this.worker = null;
      this.workerFailed = true;
    }
    const calls = Array.from(this.pending.values());
    for (const call of calls) {
      call.reject(error);
    }
  }

  private ensureWorker(): Worker | null {
    if (this.worker) return this.worker;
    if (this.workerFailed) return null;

    try {
      let worker: Worker | null;
      if (this.createWorker) {
        worker = this.createWorker();
      } else if (typeof Worker !== "undefined") {
        worker = new Worker(new URL("./wasmMeshWorker.ts", import.meta.url), {
          type: "module",
        });
      } else {
        return null;
      }
      if (!worker) {
        return null;
      }
      worker.onmessage = (event: MessageEvent<MeshWorkerResponse>) => {
        const msg = event.data;
        if (!msg || typeof msg.id !== "string") return;
        const call = this.pending.get(msg.id);
        if (!call) return;
        if (msg.ok && msg.data) {
          call.resolve(msg.data);
        } else {
          call.reject(new Error(msg.error ?? "Mesh worker evaluation failed"));
        }
      };
      worker.onerror = (evt: ErrorEvent) => {
        const message =
          evt && typeof evt.message === "string" && evt.message.length > 0
            ? evt.message
            : "Mesh worker crashed";
        this.failWorker(worker, new Error(message));
      };
      worker.onmessageerror = () => {
        this.failWorker(worker, new Error("Mesh worker message serialization error"));
      };
      this.worker = worker;
      return worker;
    } catch {
      this.workerFailed = true;
      this.worker = null;
      return null;
    }
  }

  private callWorker(
    worker: Worker,
    primitive: PrimitiveSpec,
    ops: MeshEditOp[]
  ): Promise<EvaluatedMeshData> {
    const id = `mesh-${this.nextId}`;
    this.nextId += 1;
    return new Promise<EvaluatedMeshData>((resolve, reject) => {
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        this.failWorker(
          worker,
          new Error(`Mesh worker timed out after ${this.requestTimeoutMs}ms`)
        );
      }, this.requestTimeoutMs);

      const call: PendingCall = {
        resolve: (data) => {
          if (settled) return;
          settled = true;
          if (call.timer !== null) clearTimeout(call.timer);
          this.pending.delete(id);
          resolve(data);
        },
        reject: (err) => {
          if (settled) return;
          settled = true;
          if (call.timer !== null) clearTimeout(call.timer);
          this.pending.delete(id);
          reject(err);
        },
        timer,
      };
      this.pending.set(id, call);
      try {
        const payload: MeshWorkerRequest = { id, primitive, ops };
        worker.postMessage(payload);
      } catch (err) {
        call.reject(err instanceof Error ? err : new Error(String(err)));
        this.failWorker(
          worker,
          err instanceof Error ? err : new Error(String(err))
        );
      }
    });
  }

  private getCached(key: string): EvaluatedMeshData | undefined {
    const entry = this.cache.get(key);
    if (!entry) return undefined;
    // Refresh LRU position (Map preserves insertion order).
    this.cache.delete(key);
    this.cache.set(key, entry);
    return entry.data;
  }

  private setCached(key: string, data: EvaluatedMeshData): void {
    const bytes = evaluatedMeshByteLength(data);
    const existing = this.cache.get(key);
    if (existing) {
      this.cache.delete(key);
      this.cacheBytes -= existing.bytes;
      if (this.cacheBytes < 0) this.cacheBytes = 0;
    }
    if (bytes > this.maxCacheBytes) {
      return;
    }
    while (this.cacheBytes + bytes > this.maxCacheBytes && this.cache.size > 0) {
      const oldestKey = this.cache.keys().next().value;
      if (oldestKey === undefined) break;
      const oldest = this.cache.get(oldestKey);
      this.cache.delete(oldestKey);
      if (oldest) this.cacheBytes -= oldest.bytes;
      if (this.cacheBytes < 0) this.cacheBytes = 0;
    }
    this.cache.set(key, { data, bytes });
    this.cacheBytes += bytes;
  }

  async evaluate(primitive: PrimitiveSpec, ops: MeshEditOp[]): Promise<EvaluatedMeshData> {
    const key = JSON.stringify({ primitive, ops });
    const cached = this.getCached(key);
    if (cached) return cached;

    let data: EvaluatedMeshData | null = null;
    const worker = this.ensureWorker();
    if (worker) {
      try {
        data = await this.callWorker(worker, primitive, ops);
      } catch {
        // Worker hung, crashed, or failed evaluation; retry via the TS kernel.
        data = null;
      }
    }
    if (!data) {
      data = evaluateEditableMesh(primitive, ops);
    }
    this.setCached(key, data);
    return data;
  }

  clearCache(): void {
    this.cache.clear();
    this.cacheBytes = 0;
  }

  getCacheSize(): number {
    return this.cache.size;
  }

  getCacheBytes(): number {
    return this.cacheBytes;
  }

  getMaxCacheBytes(): number {
    return this.maxCacheBytes;
  }
}

export const meshKernelClient = new MeshKernelClient();
