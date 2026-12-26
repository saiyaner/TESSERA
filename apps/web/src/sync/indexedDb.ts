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
/** Schema v3: ensures compound/multiEntry query indexes exist on pre-index v2 databases. */
export const TESSERA_IDB_VERSION = 3;

/** Age after which stale offline snapshots/vectors/drafts/terminal tombstones are pruned. */
export const DEFAULT_RECORD_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
/** Hard per-branch cap for offline draft annotations so the store grows boundedly. */
export const MAX_RETAINED_DRAFTS_PER_BRANCH = 50;

export const STORE_LOCAL_SNAPSHOTS = "local_snapshots";
export const STORE_STATE_VECTORS = "state_vectors";
export const STORE_PENDING_OPS = "pending_operations_queue";
export const STORE_DRAFT_ANNOTATIONS = "offline_draft_annotations";

const ALL_STORES = [
  STORE_LOCAL_SNAPSHOTS,
  STORE_STATE_VECTORS,
  STORE_PENDING_OPS,
  STORE_DRAFT_ANNOTATIONS,
] as const;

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

export interface PendingOpLockProof {
  node_uuid_path: string;
  fencing_token: number;
}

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
  /** Exact lock proofs captured at edit time; omitted/empty for root-level edits. */
  lock_proofs?: PendingOpLockProof[];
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

/**
 * Builds a tenant-namespaced IndexedDB name (`tessera_offline_v2:${userId}`)
 * so logout/user switches cannot leak offline queues across accounts.
 */
export function offlineDbNameForUser(userId?: string | null): string {
  const trimmed = userId?.trim();
  return trimmed ? `${TESSERA_IDB_NAME}:${trimmed}` : TESSERA_IDB_NAME;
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
    let settled = false;
    const rejectOnce = (err: unknown) => {
      if (settled) return;
      settled = true;
      reject(
        err instanceof Error ? err : new Error(`Failed to open IndexedDB "${dbName}"`)
      );
    };

    let req: IDBOpenDBRequest;
    try {
      req = indexedDB.open(dbName, TESSERA_IDB_VERSION);
    } catch (err) {
      rejectOnce(err);
      return;
    }

    req.onupgradeneeded = () => {
      const db = req.result;
      const tx = req.transaction;
      if (!tx) return;
      if (!db.objectStoreNames.contains(STORE_LOCAL_SNAPSHOTS)) {
        db.createObjectStore(STORE_LOCAL_SNAPSHOTS, { keyPath: "branch_id" });
      }
      if (!db.objectStoreNames.contains(STORE_STATE_VECTORS)) {
        db.createObjectStore(STORE_STATE_VECTORS, { keyPath: "branch_id" });
      }
      const pendingStore = db.objectStoreNames.contains(STORE_PENDING_OPS)
        ? tx.objectStore(STORE_PENDING_OPS)
        : db.createObjectStore(STORE_PENDING_OPS, { keyPath: "client_op_id" });
      if (!pendingStore.indexNames.contains("by_branch_created")) {
        pendingStore.createIndex("by_branch_created", ["branch_id", "created_at_ms"], {
          unique: false,
        });
      }
      const draftStore = db.objectStoreNames.contains(STORE_DRAFT_ANNOTATIONS)
        ? tx.objectStore(STORE_DRAFT_ANNOTATIONS)
        : db.createObjectStore(STORE_DRAFT_ANNOTATIONS, { keyPath: "draft_id" });
      if (!draftStore.indexNames.contains("by_branch")) {
        draftStore.createIndex("by_branch", "branch_id", { unique: false });
      }
    };
    req.onblocked = () => {
      rejectOnce(
        new Error(`Opening IndexedDB "${dbName}" is blocked by another connection`)
      );
    };
    req.onsuccess = () => {
      const db = req.result;
      if (settled) {
        // A blocked request may still complete after we rejected; release the
        // late connection so it never leaks or blocks another tab's upgrade.
        try {
          db.close();
        } catch {
          // Ignore close errors on an abandoned handle.
        }
        return;
      }
      settled = true;
      // Release the connection automatically if another tab requests an upgrade/delete.
      db.onversionchange = () => {
        try {
          db.close();
        } catch {
          // Ignore close errors during versionchange.
        }
      };
      resolve(db);
    };
    req.onerror = () =>
      rejectOnce(req.error ?? new Error(`Failed to open IndexedDB "${dbName}"`));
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

function branchRange(branchId: string): IDBKeyRange {
  return IDBKeyRange.bound(
    [branchId, 0],
    [branchId, Number.MAX_SAFE_INTEGER],
    false,
    false
  );
}

export class OfflineSyncDb {
  readonly dbName: string;

  constructor(dbName = TESSERA_IDB_NAME, userId?: string | null) {
    const trimmed = userId?.trim();
    this.dbName = trimmed
      ? dbName === TESSERA_IDB_NAME
        ? offlineDbNameForUser(trimmed)
        : `${dbName}:${trimmed}`
      : dbName;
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

  /**
   * Atomically reads and advances `server_ack_cursor` inside a SINGLE `readwrite`
   * transaction, preserving `snapshot_bytes` so concurrent ACKs can never regress
   * the cursor or wipe the materialized snapshot (`SA7-12`).
   */
  async updateServerAckCursor(
    branchId: string,
    ackedBranchSequence: number
  ): Promise<number> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_LOCAL_SNAPSHOTS, "readwrite");
      const store = tx.objectStore(STORE_LOCAL_SNAPSHOTS);
      const existing: LocalSnapshotRecord | undefined = await idbReq(store.get(branchId));
      const prevCursor = existing?.server_ack_cursor ?? 0;
      const incoming = Number.isFinite(ackedBranchSequence)
        ? Math.max(0, Math.floor(ackedBranchSequence))
        : 0;
      const nextCursor = Math.max(prevCursor, incoming);
      const next: LocalSnapshotRecord = {
        branch_id: branchId,
        snapshot_bytes: existing?.snapshot_bytes ?? new Uint8Array(),
        server_ack_cursor: nextCursor,
        updated_at_ms: Date.now(),
      };
      store.put(next);
      await idbTxDone(tx);
      return nextCursor;
    } finally {
      db.close();
    }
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
    lock_proofs?: PendingOpLockProof[];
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
      ...(params.lock_proofs ? { lock_proofs: params.lock_proofs } : {}),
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

  /**
   * Lists pending operations ordered by creation time. Uses the compound
   * `by_branch_created` index range query when a `branchId` is provided.
   */
  async listPendingOps(branchId?: string): Promise<PendingOperationRecord[]> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readonly");
      const store = tx.objectStore(STORE_PENDING_OPS);
      const index = store.index("by_branch_created");
      const rows: PendingOperationRecord[] = branchId
        ? await idbReq(index.getAll(branchRange(branchId)))
        : await idbReq(index.getAll());
      return rows
        .filter((op) => !branchId || op.branch_id === branchId)
        .sort(
          (a, b) =>
            a.created_at_ms - b.created_at_ms || a.client_op_id.localeCompare(b.client_op_id)
        );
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

  /**
   * Bounds terminal (non-PENDING) operation tombstones per branch, deleting the
   * oldest terminal rows beyond `maxRetained` (`SA7-24`). Never deletes PENDING ops.
   */
  async pruneTerminalOps(branchId: string, maxRetained = 50): Promise<number> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_PENDING_OPS, "readwrite");
      const store = tx.objectStore(STORE_PENDING_OPS);
      const index = store.index("by_branch_created");
      const rows: PendingOperationRecord[] = await idbReq(index.getAll(branchRange(branchId)));
      const terminal = rows
        .filter((op) => op.branch_id === branchId && op.status !== "PENDING")
        .sort(
          (a, b) =>
            a.created_at_ms - b.created_at_ms || a.client_op_id.localeCompare(b.client_op_id)
        );
      const retained = Math.max(0, Math.floor(maxRetained));
      const excess = terminal.length - retained;
      if (excess > 0) {
        for (const op of terminal.slice(0, excess)) {
          store.delete(op.client_op_id);
        }
      }
      await idbTxDone(tx);
      return Math.max(0, excess);
    } finally {
      db.close();
    }
  }

  async saveDraftAnnotation(draft: OfflineDraftAnnotationRecord): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readwrite");
      const store = tx.objectStore(STORE_DRAFT_ANNOTATIONS);
      store.put(draft);
      const existing: OfflineDraftAnnotationRecord[] = await idbReq(
        store.index("by_branch").getAll(draft.branch_id)
      );
      if (existing.length > MAX_RETAINED_DRAFTS_PER_BRANCH) {
        existing.sort(
          (a, b) =>
            a.created_at_ms - b.created_at_ms || a.draft_id.localeCompare(b.draft_id)
        );
        const excess = existing.length - MAX_RETAINED_DRAFTS_PER_BRANCH;
        for (const stale of existing.slice(0, excess)) {
          if (stale.draft_id !== draft.draft_id) {
            store.delete(stale.draft_id);
          }
        }
      }
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  /**
   * Caps offline draft annotations per branch, deleting the oldest rows beyond
   * `maxRetained` (`SA7-24`).
   */
  async pruneDraftAnnotations(
    branchId: string,
    maxRetained = MAX_RETAINED_DRAFTS_PER_BRANCH
  ): Promise<number> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readwrite");
      const store = tx.objectStore(STORE_DRAFT_ANNOTATIONS);
      const rows: OfflineDraftAnnotationRecord[] = await idbReq(
        store.index("by_branch").getAll(branchId)
      );
      const sorted = rows
        .filter((draft) => draft.branch_id === branchId)
        .sort(
          (a, b) =>
            a.created_at_ms - b.created_at_ms || a.draft_id.localeCompare(b.draft_id)
        );
      const retained = Math.max(0, Math.floor(maxRetained));
      const excess = sorted.length - retained;
      if (excess > 0) {
        for (const draft of sorted.slice(0, excess)) {
          store.delete(draft.draft_id);
        }
      }
      await idbTxDone(tx);
      return Math.max(0, excess);
    } finally {
      db.close();
    }
  }

  /**
   * Age-bounded pruning across all stores (`SA7-24`): deletes snapshots, state
   * vectors, draft annotations, and terminal operation tombstones older than
   * `maxAgeMs`. PENDING operations are never deleted because they represent
   * unsent user edits.
   */
  async pruneStaleRecords(
    maxAgeMs = DEFAULT_RECORD_MAX_AGE_MS,
    nowMs = Date.now()
  ): Promise<{
    snapshots: number;
    stateVectors: number;
    drafts: number;
    terminalOps: number;
  }> {
    const ageLimit =
      Number.isFinite(maxAgeMs) && maxAgeMs > 0 ? maxAgeMs : DEFAULT_RECORD_MAX_AGE_MS;
    const cutoff = nowMs - ageLimit;
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction(
        [
          STORE_LOCAL_SNAPSHOTS,
          STORE_STATE_VECTORS,
          STORE_DRAFT_ANNOTATIONS,
          STORE_PENDING_OPS,
        ],
        "readwrite"
      );
      const snapshotStore = tx.objectStore(STORE_LOCAL_SNAPSHOTS);
      const vectorStore = tx.objectStore(STORE_STATE_VECTORS);
      const draftStore = tx.objectStore(STORE_DRAFT_ANNOTATIONS);
      const pendingStore = tx.objectStore(STORE_PENDING_OPS);

      const snapsReq = snapshotStore.getAll();
      const vectorsReq = vectorStore.getAll();
      const draftsReq = draftStore.getAll();
      const pendingReq = pendingStore.getAll();

      const snapshots: LocalSnapshotRecord[] = await idbReq(snapsReq);
      const vectors: StateVectorRecord[] = await idbReq(vectorsReq);
      const drafts: OfflineDraftAnnotationRecord[] = await idbReq(draftsReq);
      const pending: PendingOperationRecord[] = await idbReq(pendingReq);

      let snapshotsPruned = 0;
      for (const snap of snapshots) {
        if (snap.updated_at_ms < cutoff) {
          snapshotStore.delete(snap.branch_id);
          snapshotsPruned += 1;
        }
      }
      let vectorsPruned = 0;
      for (const vec of vectors) {
        if (vec.updated_at_ms < cutoff) {
          vectorStore.delete(vec.branch_id);
          vectorsPruned += 1;
        }
      }
      let draftsPruned = 0;
      for (const draft of drafts) {
        if (draft.created_at_ms < cutoff) {
          draftStore.delete(draft.draft_id);
          draftsPruned += 1;
        }
      }
      let terminalPruned = 0;
      for (const op of pending) {
        if (op.status !== "PENDING" && op.created_at_ms < cutoff) {
          pendingStore.delete(op.client_op_id);
          terminalPruned += 1;
        }
      }

      await idbTxDone(tx);
      return {
        snapshots: snapshotsPruned,
        stateVectors: vectorsPruned,
        drafts: draftsPruned,
        terminalOps: terminalPruned,
      };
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

  /** Clears all four object stores for this tenant namespace (logout / user switch purge). */
  async clearAll(): Promise<void> {
    const db = await openTesseraDb(this.dbName);
    try {
      const tx = db.transaction([...ALL_STORES], "readwrite");
      for (const storeName of ALL_STORES) {
        tx.objectStore(storeName).clear();
      }
      await idbTxDone(tx);
    } finally {
      db.close();
    }
  }

  /** Deletes the entire tenant IndexedDB database (used when purging account data). */
  deleteDatabase(): Promise<void> {
    return new Promise((resolve, reject) => {
      const req = indexedDB.deleteDatabase(this.dbName);
      req.onblocked = () =>
        reject(new Error(`Deleting IndexedDB "${this.dbName}" is blocked by an open connection`));
      req.onsuccess = () => resolve();
      req.onerror = () => reject(req.error);
    });
  }
}
