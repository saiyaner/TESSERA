import { apiClient, WS_BASE_URL } from "../api/client";
import {
  FRAME_FLAGS,
  type AcquireNodeLockRequest,
  type BranchSnapshotResponse,
  type FrameAck,
  type NodeLockProof,
  type ReleaseNodeLockRequest,
  type RenewNodeLockRequest,
  type ReplayFromSequence,
  type Vec3,
  type WsEvent,
} from "../types/protocol";
import { decodeBinaryFrame, encodeBinaryFrame, type BinaryWsFrame } from "./binaryFrame";
import { OfflineSyncDb, type PendingOperationRecord } from "./indexedDb";

/** Encodes raw bytes to standard Base64 without relying on Node `Buffer`. */
export function uint8ToBase64(bytes: Uint8Array): string {
  if (bytes.byteLength === 0) return "";
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.byteLength; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

/** Decodes a standard Base64 string into raw bytes without relying on Node `Buffer`. */
export function base64ToUint8(b64: string): Uint8Array {
  if (!b64) return new Uint8Array(0);
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

export interface SelectiveRollbackNotice {
  clientOpId: string;
  nodeUuidPath: string;
  errorCode: string;
  message: string;
  occurredAtMs: number;
}

export interface ReconciliationResult {
  ackedCount: number;
  rolledBack: SelectiveRollbackNotice[];
  newAckCursor: number;
}

export type SentFrameKind = "CrdtUpdate" | "Lock" | "Replay";

export interface SentFrameInfo {
  kind: SentFrameKind;
  clientOpId?: string;
}

const TERMINAL_REJECTION_CODES: Record<
  string,
  { status: "ROLLED_BACK" | "PAYLOAD_MISMATCH"; reason: string }
> = {
  ERR_STALE_FENCING_TOKEN: {
    status: "ROLLED_BACK",
    reason: "Node lock expired or acquired by another collaborator during offline window",
  },
  ERR_IDEMPOTENCY_PAYLOAD_MISMATCH: {
    status: "PAYLOAD_MISMATCH",
    reason: "Server rejected reused client_op_id with differing payload_hash (HTTP 409)",
  },
  ERR_PAYLOAD_HASH_MISMATCH: {
    status: "PAYLOAD_MISMATCH",
    reason: "Declared SHA-256 payload_hash did not match uploaded CRDT update bytes",
  },
  ERR_INVALID_YRS_UPDATE: {
    status: "ROLLED_BACK",
    reason: "Server rejected malformed Yrs v1 CRDT update bytes",
  },
  ERR_BRANCH_RELEASE_LOCKED: {
    status: "ROLLED_BACK",
    reason: "Branch is release-locked; CRDT writes are forbidden by server",
  },
  ERR_INVALID_CRDT_EVENT: {
    status: "ROLLED_BACK",
    reason: "Server rejected invalid CRDT event envelope",
  },
  ERR_FORBIDDEN_READ_ONLY: {
    status: "ROLLED_BACK",
    reason: "Session has read-only access; CRDT writes are forbidden by server",
  },
};

/** Root-level scene paths (e.g. `scene/environment`) are not backed by node locks. */
export function isRootSceneKeyPath(nodeUuidPath: string): boolean {
  return nodeUuidPath === "scene" || nodeUuidPath.startsWith("scene/");
}

const textEncoder = new TextEncoder();

/**
 * Coordinates binary WebSocket framing, `ReplayFromSequence` reconnect catch-up,
 * 30–60 Hz ephemeral cursor frames, and IndexedDB v2 selective rollback (`AC-08`).
 */
export class TesseraSyncEngine {
  readonly db: OfflineSyncDb;
  /** Frames awaiting a `FrameAck`, keyed by stringified `message_id` (`AUDIT-P1-17`). */
  readonly sentFrames = new Map<string, SentFrameInfo>();
  private nextMessageId = 1n;
  private lastCursorEmitMs = 0;
  private ackQueue: Promise<void> = Promise.resolve();

  constructor(db = new OfflineSyncDb()) {
    this.db = db;
  }

  /** Single monotonic `message_id` allocator shared by engine and live WS client (`SA7-11`). */
  allocMessageId(): bigint {
    const id = this.nextMessageId;
    this.nextMessageId += 1n;
    return id;
  }

  trackSentFrame(messageId: bigint | number, info: SentFrameInfo): string {
    const key = String(messageId);
    this.sentFrames.set(key, info);
    if (this.sentFrames.size > 4096) {
      const oldest = this.sentFrames.keys().next().value;
      if (oldest !== undefined) this.sentFrames.delete(oldest);
    }
    return key;
  }

  getSentFrame(messageId: bigint | number): SentFrameInfo | undefined {
    return this.sentFrames.get(String(messageId));
  }

  /**
   * Builds the binary `ReplayFromSequence` handshake frame from IndexedDB v2
   * (`state_vectors` + `server_ack_cursor`) sent immediately upon WS reconnect.
   */
  async buildReplayHandshakeFrame(branchId: string): Promise<Uint8Array> {
    const [stateVector, ackCursor] = await Promise.all([
      this.db.getStateVector(branchId),
      this.db.getServerAckCursor(branchId),
    ]);

    const payloadObj: ReplayFromSequence = {
      branch_id: branchId,
      local_state_vector: uint8ToBase64(stateVector),
      last_acked_branch_sequence: ackCursor,
    };
    const messageId = this.allocMessageId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "ReplayFromSequence",
      messageId,
      correlationId: 0n,
      branchSequence: BigInt(ackCursor),
      payload: textEncoder.encode(JSON.stringify(payloadObj)),
    });
    this.trackSentFrame(messageId, { kind: "Replay" });
    return frame;
  }

  /**
   * Builds a throttled (30–60 Hz, min 16ms / 33ms) `EPHEMERAL` `CursorMovement` binary frame.
   * Never writes to IndexedDB.
   */
  buildEphemeralCursorFrame(
    branchId: string,
    userId: string,
    sessionId: string,
    position: Vec3,
    target: Vec3,
    nowMs = Date.now(),
    minIntervalMs = 20
  ): Uint8Array | null {
    if (nowMs - this.lastCursorEmitMs < minIntervalMs) {
      return null;
    }
    this.lastCursorEmitMs = nowMs;

    const evt: WsEvent = {
      event: "CursorMovement",
      data: {
        branch_id: branchId,
        user_id: userId,
        session_id: sessionId,
        position,
        target,
      },
    };
    return encodeBinaryFrame({
      flags: FRAME_FLAGS.EPHEMERAL,
      messageType: "CursorMovement",
      messageId: this.allocMessageId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(evt)),
    });
  }

  /**
   * Builds a durable `RELIABLE | ACK_REQUIRED` binary frame for a queued offline CRDT op.
   * Root-level edits and lock-less ops transmit empty `lock_proofs` (never fabricated token 0).
   */
  buildDurableOpFrame(op: PendingOperationRecord): Uint8Array {
    const lockProofs: NodeLockProof[] =
      op.lock_proofs && op.lock_proofs.length > 0
        ? op.lock_proofs.map((p) => ({
            node_uuid_path: p.node_uuid_path,
            fencing_token: p.fencing_token,
          }))
        : op.last_known_fencing_token > 0 && !isRootSceneKeyPath(op.node_uuid_path)
          ? [
              {
                node_uuid_path: op.node_uuid_path,
                fencing_token: op.last_known_fencing_token,
              },
            ]
          : [];
    const evt: WsEvent = {
      event: "CrdtUpdate",
      data: {
        branch_id: op.branch_id,
        client_op_id: op.client_op_id,
        payload_hash: op.payload_hash,
        update_bytes: uint8ToBase64(op.update_bytes),
        lock_proofs: lockProofs,
      },
    };
    const messageId = this.allocMessageId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "CrdtUpdate",
      messageId,
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(evt)),
    });
    this.trackSentFrame(messageId, { kind: "CrdtUpdate", clientOpId: op.client_op_id });
    return frame;
  }

  /**
   * Serializes ACK reconciliation through a promise queue so concurrent frames
   * never race read-modify-write updates to IndexedDB (`SA7-12`).
   */
  reconcileServerAcks(
    branchId: string,
    acks: FrameAck[]
  ): Promise<ReconciliationResult> {
    const run = this.ackQueue.then(() => this.reconcileServerAcksNow(branchId, acks));
    this.ackQueue = run.then(
      () => undefined,
      () => undefined
    );
    return run;
  }

  private async reconcileServerAcksNow(
    branchId: string,
    acks: FrameAck[]
  ): Promise<ReconciliationResult> {
    let ackedCount = 0;
    const rolledBack: SelectiveRollbackNotice[] = [];

    for (const ack of acks) {
      const key = String(ack.acked_message_id);
      const tracked = this.sentFrames.get(key);
      this.sentFrames.delete(key);

      // Correlate by tracked frame kind; fall back to ACK shape for direct engine calls.
      // A successful lock ACK carries both `client_op_id` (acquire_request_id) and
      // `fencing_token`, so prefer Lock whenever a fencing token is present.
      const explicitKind = (ack as FrameAck & { kind?: SentFrameKind }).kind;
      const kind: SentFrameKind =
        explicitKind ??
        tracked?.kind ??
        (typeof ack.fencing_token === "number"
          ? "Lock"
          : ack.client_op_id
            ? "CrdtUpdate"
            : "Replay");

      // Lock ACKs (accepted or rejected, e.g. ERR_BRANCH_RELEASE_LOCKED on acquire)
      // never own pending CRDT ops. Skip all CRDT rollback/cursor handling so lock
      // rejections cannot create phantom rollback rows or force a full reload.
      if (kind === "Lock") continue;

      const clientOpId = ack.client_op_id ?? tracked?.clientOpId ?? null;

      if (ack.accepted) {
        if (clientOpId) {
          await this.db.removePendingOp(clientOpId);
          ackedCount += 1;
        }
        if ((kind === "CrdtUpdate" || kind === "Replay") && ack.branch_sequence > 0) {
          await this.db.updateServerAckCursor(branchId, ack.branch_sequence);
        }
        continue;
      }

      const terminal = ack.error_code ? TERMINAL_REJECTION_CODES[ack.error_code] : undefined;
      if (!terminal || !clientOpId) continue;

      // `markPendingOpRolledBack` returns the reverted record only when the op
      // actually exists; missing/unknown IDs must never emit a phantom notice
      // (which would inject "unknown_node" rows and force a full reload).
      const updated = await this.db.markPendingOpRolledBack(
        clientOpId,
        terminal.status,
        `${terminal.reason} [${ack.error_code}]`
      );
      if (!updated) continue;
      rolledBack.push({
        clientOpId,
        nodeUuidPath: updated.node_uuid_path,
        errorCode: ack.error_code!,
        message: `Selective rollback applied to '${updated.node_uuid_path}' (${ack.error_code}).`,
        occurredAtMs: Date.now(),
      });
    }

    if (rolledBack.length > 0) {
      try {
        await this.db.pruneTerminalOps(branchId);
      } catch {
        // Bounded tombstone pruning is best-effort; reconciliation result stands.
      }
    }

    const newAckCursor = await this.db.getServerAckCursor(branchId);
    return { ackedCount, rolledBack, newAckCursor };
  }
}

export type LiveWsConnectionState = "DISCONNECTED" | "CONNECTING" | "CONNECTED" | "ERROR";

export interface LiveWsHandlers {
  onStateChange?: (state: LiveWsConnectionState) => void;
  onEvent?: (event: WsEvent, frame: BinaryWsFrame) => void;
  onAck?: (
    ack: FrameAck,
    frame: BinaryWsFrame,
    kind?: SentFrameKind,
    lockNodeUuidPath?: string
  ) => void;
  onSnapshotBootstrap?: (snapshot: BranchSnapshotResponse) => void;
  onSelectiveRollback?: (notices: SelectiveRollbackNotice[]) => void;
  onReconnected?: () => void;
  onError?: (reason: string) => void;
}

const textDecoder = new TextDecoder();
const LOCK_HEARTBEAT_INTERVAL_MS = 5_000;
const MAX_RECONNECT_DELAY_MS = 15_000;

/**
 * Live browser WebSocket client speaking TESSERA's 34-byte Big-Endian binary framing.
 * - Authenticates strictly via single-use 30s tickets from `POST /api/v1/ws-tickets`
 * - Automatically renews held node fencing locks every 5s
 * - Reconnects with exponential backoff, sends `ReplayFromSequence`, and flushes IndexedDB v2 pending ops
 * - Bootstraps full Yrs state via REST if the server returns `ERR_SNAPSHOT_TOO_LARGE_USE_REST`
 */
export class LiveBranchWsClient {
  readonly engine: TesseraSyncEngine;
  private socket: WebSocket | null = null;
  private branchId: string | null = null;
  private state: LiveWsConnectionState = "DISCONNECTED";
  private handlers: LiveWsHandlers;
  private readonly heldLocks = new Map<string, number>();
  private readonly sentLockNodes = new Map<string, string>();
  private lockHeartbeatTimer: ReturnType<typeof setInterval> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectAttempt = 0;
  private intentionalDisconnect = false;
  private hasConnectedOnce = false;
  /** Monotonic generation guard for ticket awaits / dual-socket prevention (`SA7-02`). */
  private generation = 0;

  constructor(handlers: LiveWsHandlers = {}, engine = new TesseraSyncEngine()) {
    this.handlers = handlers;
    this.engine = engine;
  }

  getState(): LiveWsConnectionState {
    return this.state;
  }

  /** Tracks a node lock owned by this session so it is renewed every 5s automatically. */
  trackHeldLock(nodeUuidPath: string, fencingToken: number): void {
    this.heldLocks.set(nodeUuidPath, fencingToken);
    this.ensureLockHeartbeatLoop();
  }

  /** Stops renewing a released or expired node lock. */
  untrackHeldLock(nodeUuidPath: string): void {
    this.heldLocks.delete(nodeUuidPath);
    if (this.heldLocks.size === 0) {
      this.stopLockHeartbeatLoop();
    }
  }

  getHeldLockToken(nodeUuidPath: string): number | undefined {
    return this.heldLocks.get(nodeUuidPath);
  }

  getHeldLocksSnapshot(): NodeLockProof[] {
    return Array.from(this.heldLocks.entries()).map(([node_uuid_path, fencing_token]) => ({
      node_uuid_path,
      fencing_token,
    }));
  }

  private ensureLockHeartbeatLoop(): void {
    if (this.lockHeartbeatTimer !== null) return;
    this.lockHeartbeatTimer = setInterval(() => {
      if (!this.socket || this.socket.readyState !== WebSocket.OPEN) return;
      for (const [nodeUuidPath, fencingToken] of this.heldLocks.entries()) {
        this.sendRenewNodeLock(nodeUuidPath, fencingToken);
      }
    }, LOCK_HEARTBEAT_INTERVAL_MS);
  }

  private stopLockHeartbeatLoop(): void {
    if (this.lockHeartbeatTimer !== null) {
      clearInterval(this.lockHeartbeatTimer);
      this.lockHeartbeatTimer = null;
    }
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private scheduleReconnect(): void {
    if (this.intentionalDisconnect || !this.branchId || this.reconnectTimer !== null) return;
    const baseDelay = Math.min(MAX_RECONNECT_DELAY_MS, 1000 * 2 ** this.reconnectAttempt);
    const jitter = Math.floor(Math.random() * 250);
    const targetBranchId = this.branchId;
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (!this.intentionalDisconnect && this.branchId === targetBranchId) {
        void this.openSocket(targetBranchId);
      }
    }, baseDelay + jitter);
  }

  private setState(next: LiveWsConnectionState): void {
    this.state = next;
    this.handlers.onStateChange?.(next);
  }

  private allocId(): bigint {
    return this.engine.allocMessageId();
  }

  /** Fetches the full rehydrated Yrs state + active node locks via REST bootstrap endpoint. */
  async bootstrapFromRestSnapshot(branchId: string): Promise<BranchSnapshotResponse | null> {
    try {
      const snapshot = await apiClient.getBranchSnapshot(branchId);
      this.handlers.onSnapshotBootstrap?.(snapshot);
      return snapshot;
    } catch (err) {
      this.handlers.onError?.(
        err instanceof Error ? err.message : "Failed to fetch branch snapshot"
      );
      return null;
    }
  }

  async connect(branchId: string): Promise<boolean> {
    this.disconnect();
    this.intentionalDisconnect = false;
    this.hasConnectedOnce = false;
    this.reconnectAttempt = 0;
    this.branchId = branchId;
    return this.openSocket(branchId);
  }

  private async openSocket(branchId: string): Promise<boolean> {
    this.clearReconnectTimer();
    const gen = ++this.generation;
    this.setState("CONNECTING");

    let ticket: string;
    try {
      const res = await apiClient.issueWsTicket({ branch_id: branchId });
      ticket = res.ticket;
    } catch (err) {
      // Stale connect attempts must never mutate state or schedule reconnects.
      if (gen !== this.generation || this.intentionalDisconnect) {
        return false;
      }
      this.setState("ERROR");
      this.handlers.onError?.(
        err instanceof Error ? err.message : "Failed to issue one-time WS ticket"
      );
      this.scheduleReconnect();
      return false;
    }

    // Guard the ticket-await race (`AUDIT-P1-27` / `SA7-02`): if a newer connect or
    // disconnect happened while awaiting the single-use ticket, abandon it.
    if (gen !== this.generation || this.intentionalDisconnect || this.branchId !== branchId) {
      return false;
    }

    const wsUrl = `${WS_BASE_URL}/branches/${encodeURIComponent(branchId)}?ticket=${encodeURIComponent(ticket)}`;
    return new Promise<boolean>((resolve) => {
      const ws = new WebSocket(wsUrl);
      ws.binaryType = "arraybuffer";
      this.socket = ws;
      let settled = false;
      const settle = (value: boolean) => {
        if (settled) return;
        settled = true;
        resolve(value);
      };

      ws.onopen = () => {
        if (gen !== this.generation || this.socket !== ws) {
          settle(false);
          try {
            ws.close();
          } catch {
            // ignore stale close errors
          }
          return;
        }
        const wasReconnect = this.hasConnectedOnce;
        this.hasConnectedOnce = true;
        this.reconnectAttempt = 0;
        this.setState("CONNECTED");
        settle(true);
        if (wasReconnect) {
          this.handlers.onReconnected?.();
        }
        void this.sendReplayAndFlushPending(ws, branchId, gen);
      };

      ws.onmessage = (ev: MessageEvent) => {
        if (gen !== this.generation || this.socket !== ws) return;
        if (!(ev.data instanceof ArrayBuffer)) return;
        try {
          const decoded = decodeBinaryFrame(new Uint8Array(ev.data));
          const jsonText = textDecoder.decode(decoded.payload);
          if (decoded.messageType === "FrameAck") {
            const ack = JSON.parse(jsonText) as FrameAck;
            const sentInfo = this.engine.getSentFrame(ack.acked_message_id);
            const lockNodeKey = String(ack.acked_message_id);
            const lockNode = this.sentLockNodes.get(lockNodeKey);
            if (lockNode) this.sentLockNodes.delete(lockNodeKey);
            const effectiveKind = sentInfo?.kind ?? (lockNode ? "Lock" : undefined);
            this.handlers.onAck?.(ack, decoded, effectiveKind, lockNode);
            if (!ack.accepted && ack.error_code === "ERR_SNAPSHOT_TOO_LARGE_USE_REST") {
              void this.bootstrapFromRestSnapshot(branchId);
            } else if (effectiveKind !== "Lock") {
              // Lock ACKs are terminal for lock state only and never touch the CRDT queue.
              void this.engine
                .reconcileServerAcks(branchId, [ack])
                .then((res) => {
                  if (gen !== this.generation || this.socket !== ws) return;
                  if (res.rolledBack.length > 0) {
                    this.handlers.onSelectiveRollback?.(res.rolledBack);
                  }
                })
                .catch((err) => {
                  if (gen !== this.generation || this.socket !== ws) return;
                  this.handlers.onError?.(
                    err instanceof Error
                      ? err.message
                      : "Failed to reconcile server ACK in IndexedDB"
                  );
                });
            }
          } else {
            const evt = JSON.parse(jsonText) as WsEvent;
            this.handlers.onEvent?.(evt, decoded);
          }
        } catch (err) {
          this.handlers.onError?.(
            err instanceof Error ? err.message : "Failed to decode incoming binary WS frame"
          );
        }
      };

      ws.onerror = () => {
        if (gen !== this.generation || this.socket !== ws) return;
        this.setState("ERROR");
        settle(false);
      };

      ws.onclose = () => {
        if (gen !== this.generation) {
          settle(false);
          return;
        }
        if (this.socket === ws) {
          this.socket = null;
          this.sentLockNodes.clear();
          this.setState("DISCONNECTED");
          if (!this.intentionalDisconnect) {
            this.scheduleReconnect();
          }
        }
        settle(false);
      };
    });
  }

  private async sendReplayAndFlushPending(
    ws: WebSocket,
    branchId: string,
    gen: number
  ): Promise<void> {
    try {
      if (gen !== this.generation || this.socket !== ws) return;
      const handshake = await this.engine.buildReplayHandshakeFrame(branchId);
      if (gen !== this.generation || this.socket !== ws || ws.readyState !== WebSocket.OPEN) {
        return;
      }
      ws.send(handshake);
      const pendingOps = await this.engine.db.listPendingOps(branchId);
      for (const op of pendingOps) {
        if (op.status !== "PENDING") continue;
        if (gen !== this.generation || this.socket !== ws || ws.readyState !== WebSocket.OPEN) {
          break;
        }
        ws.send(this.engine.buildDurableOpFrame(op));
      }
      // Best-effort age-bounded pruning so offline stores cannot grow forever.
      void this.engine.db.pruneStaleRecords().catch(() => {
        // Pruning failures must never block reconnect replay.
      });
    } catch (err) {
      if (gen !== this.generation || this.socket !== ws) return;
      this.handlers.onError?.(
        err instanceof Error ? err.message : "Failed to replay pending ops on reconnect"
      );
    }
  }

  disconnect(): void {
    this.intentionalDisconnect = true;
    this.generation += 1;
    this.clearReconnectTimer();
    this.stopLockHeartbeatLoop();
    this.heldLocks.clear();
    this.sentLockNodes.clear();
    if (this.socket) {
      const active = this.socket;
      this.socket = null;
      try {
        active.close();
      } catch {
        // ignore close errors
      }
    }
    this.branchId = null;
    this.setState("DISCONNECTED");
  }

  private sendRaw(frame: Uint8Array): boolean {
    if (!this.socket || this.socket.readyState !== WebSocket.OPEN) return false;
    this.socket.send(frame);
    return true;
  }

  sendAcquireNodeLock(nodeUuidPath: string, acquireRequestId: string): boolean {
    if (!this.branchId) return false;
    const req: AcquireNodeLockRequest = {
      branch_id: this.branchId,
      node_uuid_path: nodeUuidPath,
      acquire_request_id: acquireRequestId,
    };
    const messageId = this.allocId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "AcquireNodeLock",
      messageId,
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    const sent = this.sendRaw(frame);
    if (sent) {
      this.engine.trackSentFrame(messageId, { kind: "Lock" });
      this.sentLockNodes.set(String(messageId), nodeUuidPath);
    }
    return sent;
  }

  private sendRenewNodeLock(nodeUuidPath: string, fencingToken: number): boolean {
    if (!this.branchId) return false;
    const req: RenewNodeLockRequest = {
      branch_id: this.branchId,
      node_uuid_path: nodeUuidPath,
      fencing_token: fencingToken,
    };
    const messageId = this.allocId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "RenewNodeLock",
      messageId,
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    const sent = this.sendRaw(frame);
    if (sent) {
      this.engine.trackSentFrame(messageId, { kind: "Lock" });
    }
    return sent;
  }

  sendReleaseNodeLock(nodeUuidPath: string, fencingToken: number): boolean {
    if (!this.branchId) return false;
    const req: ReleaseNodeLockRequest = {
      branch_id: this.branchId,
      node_uuid_path: nodeUuidPath,
      fencing_token: fencingToken,
    };
    const messageId = this.allocId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "ReleaseNodeLock",
      messageId,
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    const sent = this.sendRaw(frame);
    if (sent) {
      this.engine.trackSentFrame(messageId, { kind: "Lock" });
    }
    return sent;
  }

  sendCursorMovement(userId: string, sessionId: string, position: Vec3, target: Vec3): boolean {
    if (!this.branchId) return false;
    const frame = this.engine.buildEphemeralCursorFrame(
      this.branchId,
      userId,
      sessionId,
      position,
      target
    );
    if (!frame) return false;
    return this.sendRaw(frame);
  }

  sendCrdtUpdate(
    clientOpId: string,
    payloadHash: string,
    updateBytes: Uint8Array,
    lockProofs: NodeLockProof[]
  ): boolean {
    if (!this.branchId) return false;
    const evt: WsEvent = {
      event: "CrdtUpdate",
      data: {
        branch_id: this.branchId,
        client_op_id: clientOpId,
        payload_hash: payloadHash,
        update_bytes: uint8ToBase64(updateBytes),
        lock_proofs: lockProofs,
      },
    };
    const messageId = this.allocId();
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "CrdtUpdate",
      messageId,
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(evt)),
    });
    const sent = this.sendRaw(frame);
    if (sent) {
      this.engine.trackSentFrame(messageId, { kind: "CrdtUpdate", clientOpId });
    }
    return sent;
  }
}
