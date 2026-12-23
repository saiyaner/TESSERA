import { evaluateEditableMesh, type EvaluatedMeshData } from "./meshKernelTs";
import type { MeshWorkerRequest, MeshWorkerResponse } from "./wasmMeshWorker";
import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

const MAX_CACHE_ENTRIES = 64;

interface PendingCall {
  resolve: (data: EvaluatedMeshData) => void;
  reject: (err: Error) => void;
}

class MeshKernelClient {
  private worker: Worker | null = null;
  private workerFailed = false;
  private nextId = 1;
  private readonly pending = new Map<string, PendingCall>();
  private readonly cache = new Map<string, EvaluatedMeshData>();

  private ensureWorker(): Worker | null {
    if (this.worker) return this.worker;
    if (this.workerFailed || typeof Worker === "undefined") return null;

    try {
      const worker = new Worker(new URL("./wasmMeshWorker.ts", import.meta.url), {
        type: "module",
      });
      worker.onmessage = (event: MessageEvent<MeshWorkerResponse>) => {
        const msg = event.data;
        const call = this.pending.get(msg.id);
        if (!call) return;
        this.pending.delete(msg.id);
        if (msg.ok && msg.data) {
          call.resolve(msg.data);
        } else {
          call.reject(new Error(msg.error ?? "Mesh worker evaluation failed"));
        }
      };
      worker.onerror = (evt) => {
        const err = new Error(evt.message || "Mesh worker crashed");
        this.pending.forEach((call) => call.reject(err));
        this.pending.clear();
        this.workerFailed = true;
        this.worker = null;
      };
      this.worker = worker;
      return worker;
    } catch {
      this.workerFailed = true;
      return null;
    }
  }

  private getCached(key: string): EvaluatedMeshData | undefined {
    const hit = this.cache.get(key);
    if (!hit) return undefined;
    // Refresh LRU order
    this.cache.delete(key);
    this.cache.set(key, hit);
    return hit;
  }

  private setCached(key: string, data: EvaluatedMeshData): void {
    if (this.cache.has(key)) {
      this.cache.delete(key);
    } else if (this.cache.size >= MAX_CACHE_ENTRIES) {
      const oldestKey = this.cache.keys().next().value;
      if (oldestKey !== undefined) this.cache.delete(oldestKey);
    }
    this.cache.set(key, data);
  }

  async evaluate(primitive: PrimitiveSpec, ops: MeshEditOp[]): Promise<EvaluatedMeshData> {
    const key = JSON.stringify({ primitive, ops });
    const cached = this.getCached(key);
    if (cached) return cached;

    const worker = this.ensureWorker();
    if (!worker) {
      const data = evaluateEditableMesh(primitive, ops);
      this.setCached(key, data);
      return data;
    }

    const id = `mesh-${this.nextId}`;
    this.nextId += 1;

    const data = await new Promise<EvaluatedMeshData>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      const payload: MeshWorkerRequest = { id, primitive, ops };
      worker.postMessage(payload);
    });

    this.setCached(key, data);
    return data;
  }

  clearCache(): void {
    this.cache.clear();
  }

  getCacheSize(): number {
    return this.cache.size;
  }
}

export const meshKernelClient = new MeshKernelClient();
