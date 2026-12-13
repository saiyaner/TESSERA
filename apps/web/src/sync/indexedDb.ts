/**
 * IndexedDB v2 Offline Collaboration Store (`tessera_offline_v2`).
 *
 * Maintains 4 object stores per PRD FR-05 & WORKFLOW §4:
 * 1. `local_snapshots` — last materialized Yrs snapshot + `server_ack_cursor`
 * 2. `state_vectors` — compact Yrs state vector per branch for reconnect catch-up
 * 3. `pending_operations_queue` — offline CRDT deltas keyed by `client_op_id` (UUIDv7) + SHA-256 `payload_hash`
 * 4. `offline_draft_annotations` — spatial annotation pins authored while offline
 */

export const TESSERA_IDB_NAME = "tessera_offline_v2";
export const TESSERA_IDB_VERSION = 2;

export const STORE_LOCAL_SNAPSHOTS = "local_snapshots";
export const STORE_STATE_VECTORS = "state_vectors";
export const STORE_PENDING_OPS = "pending_operations_queue";
export const STORE_DRAFT_ANNOTATIONS = "offline_draft_annotations";

export interface LocalSnapshotRecord {
  branch_id: string;
  snapshot_bytes: Uint8Array;
  server_ack_cursor: number;
  updated_at_ms: number;
}

export interface StateVectorRecord {
  branch_id: string;
  state_vector: Uint8Array;
  updated_at_ms: number;
}

export type PendingOpStatus = "PENDING" | "ROLLED_BACK" | "PAYLOAD_MISMATCH";

export interface PendingOperationRecord {
  client_op_id: string; // RFC 9562 UUIDv7
  branch_id: string;
  node_uuid_path: string;
  last_known_fencing_token: number;
  payload_hash: string; // SHA-256 hex
  update_bytes: Uint8Array;
  status: PendingOpStatus;
  rollback_reason: string | null;
  created_at_ms: number;
}

export interface OfflineDraftAnnotationRecord {
  draft_id: string;
  branch_id: string;
  asset_version_id: string;
  title: string;
  body: string;
  severity: "INFO" | "MINOR" | "BLOCKER";
  position: [number, number, number];
  normal: [number, number, number];
  created_at_ms: number;
}

let lastUuidV7Ms = 0;
let uuidV7Counter = 0;

/**
 * Generates an RFC 9562 time-ordered UUIDv7 string for `client_op_id`.
 */
export function generateUuidV7(nowMs = Date.now()): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);

  if (nowMs === lastUuidV7Ms) {
    uuidV7Counter = (uuidV7Counter + 1) & 0x0fff;
  } else {
    lastUuidV7Ms = nowMs;
    uuidV7Counter = 0;
  }

  // 48-bit big-endian Unix timestamp in milliseconds
  const tsBig = BigInt(nowMs);
  bytes[0] = Number((tsBig >> 40n) & 0xffn);
  bytes[1] = Number((tsBig >> 32n) & 0xffn);
  bytes[2] = Number((tsBig >> 24n) & 0xffn);
  bytes[3] = Number((tsBig >> 16n) & 0xffn);
  bytes[4] = Number((tsBig >> 8n) & 0xffn);
  bytes[5] = Number(tsBig & 0xffn);

  // Version 7 (0111) + 12-bit monotonic sub-ms sequence
  bytes[6] = 0x70 | ((uuidV7Counter >> 8) & 0x0f);
  bytes[7] = uuidV7Counter & 0xff;
  // Variant RFC 4122 (10xx)
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;

  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/**
 * Computes lowercase 64-character SHA-256 hex digest using WebCrypto SubtleCrypto.
 */
export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", copy.buffer);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

function openTesseraDb(dbName = TESSERA_IDB_NAME): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(dbName, TESSERA_IDB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE_LOCAL_SNAPSHOTS)) {
        db.createObjectStore(STORE_LOCAL_SNAPSHOTS, { keyPath: "branch_id" });
      }
      if (!db.objectStoreNames.contains(STORE_STATE_VECTORS)) {
        db.createObjectStore(STORE_STATE_VECTORS, { keyPath: "branch_id" });
      }
      if (!db.objectStoreNames.contains(STORE_PENDING_OPS)) {
        const store = db.createObjectStore(STORE_PENDING_OPS, { keyPath: "client_op_id" });
        store.createIndex("by_branch_created", ["branch_id", "created_at_ms"], {
          unique: false,
        });
      }
      if (!db.objectStoreNames.contains(STORE_DRAFT_ANNOTATIONS)) {
        const store = db.createObjectStore(STORE_DRAFT_ANNOTATIONS, { keyPath: "draft_id" });
        store.createIndex("by_branch", "branch_id", { unique: false });
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

function idbReq<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

function idbTxDone(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}

export class OfflineSyncDb {
  private readonly dbName: string;

  constructor(dbName = TESSERA_IDB_NAME) {
    this.dbName = dbName;
  }

  async saveLocalSnapshot(record: LocalSnapshotRecord): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_LOCAL_SNAPSHOTS, "readwrite");
      tx.objectStore(STORE_LOCAL_SNAPSHOTS).put(record);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  async getLocalSnapshot(branchId: string): Promise<LocalSnapshotRecord | undefined> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_LOCAL_SNAPSHOTS, "readonly");
      return await idbReq(tx.objectStore(STORE_LOCAL_SNAPSHOTS).get(branchId));
    } finally {
      db.close();
    }
  }

  async updateServerAckCursor(branchId: string, ackedBranchSequence: number): Promise<void> {
    const existing = await this.getLocalSnapshot(branchId);
    const nextCursor = Math.max(existing?.server_ack_cursor ?? 0, ackedBranchSequence);
    await this.saveLocalSnapshot({
      branch_id: branchId,
      snapshot_bytes: existing?.snapshot_bytes ?? new Uint8Array(),
      server_ack_cursor: nextCursor,
      updated_at_ms: Date.now(),
    });
  }

  async getServerAckCursor(branchId: string): Promise<number> {
    const snap = await this.getLocalSnapshot(branchId);
    return snap?.server_ack_cursor ?? 0;
  }

  async saveStateVector(branchId: string, stateVector: Uint8Array): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_STATE_VECTORS, "readwrite");
      tx.objectStore(STORE_STATE_VECTORS).put({
        branch_id: branchId,
        state_vector: stateVector,
        updated_at_ms: Date.now(),
      } satisfies StateVectorRecord);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  async getStateVector(branchId: string): Promise<Uint8Array> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_STATE_VECTORS, "readonly");
      const rec: StateVectorRecord | undefined = await idbReq(
        tx.objectStore(STORE_STATE_VECTORS).get(branchId)
      );
      return rec?.state_vector ?? new Uint8Array();
    } finally {
      db.close();
    }
  }

  async enqueuePendingOp(params: {
    branch_id: string;
    node_uuid_path: string;
    last_known_fencing_token: number;
    update_bytes: Uint8Array;
    client_op_id?: string;
  }): Promise<PendingOperationRecord> {
    const record: PendingOperationRecord = {
      client_op_id: params.client_op_id ?? generateUuidV7(),
      branch_id: params.branch_id,
      node_uuid_path: params.node_uuid_path,
      last_known_fencing_token: params.last_known_fencing_token,
      payload_hash: await sha256Hex(params.update_bytes),
      update_bytes: params.update_bytes,
      status: "PENDING",
      rollback_reason: null,
      created_at_ms: Date.now(),
    };

    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readwrite");
      tx.objectStore(STORE_PENDING_OPS).put(record);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
    return record;
  }

  async listPendingOps(branchId?: string): Promise<PendingOperationRecord[]> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readonly");
      const all: PendingOperationRecord[] = await idbReq(
        tx.objectStore(STORE_PENDING_OPS).getAll()
      );
      return all
        .filter((op) => !branchId || op.branch_id === branchId)
        .sort((a, b) => a.created_at_ms - b.created_at_ms || a.client_op_id.localeCompare(b.client_op_id));
    } finally {
      db.close();
    }
  }

  async removePendingOp(clientOpId: string): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readwrite");
      tx.objectStore(STORE_PENDING_OPS).delete(clientOpId);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  async markPendingOpRolledBack(
    clientOpId: string,
    status: "ROLLED_BACK" | "PAYLOAD_MISMATCH",
    reason: string
  ): Promise<PendingOperationRecord | undefined> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readwrite");
      const store = tx.objectStore(STORE_PENDING_OPS);
      const existing: PendingOperationRecord | undefined = await idbReq(store.get(clientOpId));
      if (!existing) return undefined;
      const updated: PendingOperationRecord = {
        ...existing,
        status,
        rollback_reason: reason,
      };
      store.put(updated);
      await idbTxDone(tx);
      return updated;
    } finally {
      db.close();
    }
  }

  async saveDraftAnnotation(draft: OfflineDraftAnnotationRecord): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readwrite");
      tx.objectStore(STORE_DRAFT_ANNOTATIONS).put(draft);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  async listDraftAnnotations(branchId?: string): Promise<OfflineDraftAnnotationRecord[]> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readonly");
      const all: OfflineDraftAnnotationRecord[] = await idbReq(
        tx.objectStore(STORE_DRAFT_ANNOTATIONS).getAll()
      );
      return all.filter((d) => !branchId || d.branch_id === branchId);
    } finally {
      db.close();
    }
  }

  async removeDraftAnnotation(draftId: string): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readwrite");
      tx.objectStore(STORE_DRAFT_ANNOTATIONS).delete(draftId);
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }
}
