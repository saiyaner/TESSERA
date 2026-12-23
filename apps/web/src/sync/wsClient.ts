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

const textEncoder = new TextEncoder();

/**
 * Coordinates binary WebSocket framing, `ReplayFromSequence` reconnect catch-up,
 * 30–60 Hz ephemeral cursor frames, and IndexedDB v2 selective rollback (`AC-08`).
 */
export class TesseraSyncEngine {
  readonly db: OfflineSyncDb;
  private nextMessageId = 1n;
  private lastCursorEmitMs = 0;

  constructor(db = new OfflineSyncDb()) {
    this.db = db;
  }

  private allocMessageId(): bigint {
    const id = this.nextMessageId;
    this.nextMessageId += 1n;
    return id;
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

    return encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "ReplayFromSequence",
      messageId: this.allocMessageId(),
      correlationId: 0n,
      branchSequence: BigInt(ackCursor),
      payload: textEncoder.encode(JSON.stringify(payloadObj)),
    });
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
   */
  buildDurableOpFrame(op: PendingOperationRecord): Uint8Array {
    const evt: WsEvent = {
      event: "CrdtUpdate",
      data: {
        branch_id: op.branch_id,
        client_op_id: op.client_op_id,
        payload_hash: op.payload_hash,
        update_bytes: uint8ToBase64(op.update_bytes),
        lock_proofs: [
          {
            node_uuid_path: op.node_uuid_path,
            fencing_token: op.last_known_fencing_token,
          },
        ],
      },
    };
    return encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "CrdtUpdate",
      messageId: this.allocMessageId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(evt)),
    });
  }

  /**
   * Reconciles server ACKs after reconnect flush:
   * - Accepted ops are removed from `pending_operations_queue` and advance `server_ack_cursor`.
   * - `ERR_STALE_FENCING_TOKEN` triggers **selective rollback** ONLY on that specific node/op,
   *   preserving all other valid edits in IndexedDB.
   * - `ERR_IDEMPOTENCY_PAYLOAD_MISMATCH` marks the op as conflicted without retrying.
   */
  async reconcileServerAcks(
    branchId: string,
    acks: FrameAck[]
  ): Promise<ReconciliationResult> {
    let ackedCount = 0;
    const rolledBack: SelectiveRollbackNotice[] = [];

    for (const ack of acks) {
      if (!ack.client_op_id) continue;

      if (ack.accepted) {
        await this.db.removePendingOp(ack.client_op_id);
        await this.db.updateServerAckCursor(branchId, ack.branch_sequence);
        ackedCount += 1;
      } else if (ack.error_code === "ERR_STALE_FENCING_TOKEN") {
        const updated = await this.db.markPendingOpRolledBack(
          ack.client_op_id,
          "ROLLED_BACK",
          "Node lock expired or acquired by another collaborator during offline window"
        );
        rolledBack.push({
          clientOpId: ack.client_op_id,
          nodeUuidPath: updated?.node_uuid_path ?? "unknown_node",
          errorCode: "ERR_STALE_FENCING_TOKEN",
          message: `Selective rollback applied to '${updated?.node_uuid_path ?? ack.client_op_id}' (stale fencing token).`,
          occurredAtMs: Date.now(),
        });
      } else if (ack.error_code === "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH") {
        const updated = await this.db.markPendingOpRolledBack(
          ack.client_op_id,
          "PAYLOAD_MISMATCH",
          "Server rejected reused client_op_id with differing payload_hash (HTTP 409)"
        );
        rolledBack.push({
          clientOpId: ack.client_op_id,
          nodeUuidPath: updated?.node_uuid_path ?? "unknown_node",
          errorCode: "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH",
          message: `Idempotency payload mismatch on op ${ack.client_op_id}.`,
          occurredAtMs: Date.now(),
        });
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
  onAck?: (ack: FrameAck, frame: BinaryWsFrame) => void;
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
  private nextMsgId = 100n;
  private handlers: LiveWsHandlers;
  private readonly heldLocks = new Map<string, number>();
  private lockHeartbeatTimer: ReturnType<typeof setInterval> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectAttempt = 0;
  private intentionalDisconnect = false;
  private hasConnectedOnce = false;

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
    const id = this.nextMsgId;
    this.nextMsgId += 1n;
    return id;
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
    this.setState("CONNECTING");

    let ticket: string;
    try {
      const res = await apiClient.issueWsTicket({ branch_id: branchId });
      ticket = res.ticket;
    } catch (err) {
      this.setState("ERROR");
      this.handlers.onError?.(
        err instanceof Error ? err.message : "Failed to issue one-time WS ticket"
      );
      this.scheduleReconnect();
      return false;
    }

    const wsUrl = `${WS_BASE_URL}/branches/${encodeURIComponent(branchId)}?ticket=${encodeURIComponent(ticket)}`;
    return new Promise<boolean>((resolve) => {
      const ws = new WebSocket(wsUrl);
      ws.binaryType = "arraybuffer";
      this.socket = ws;
      let settled = false;

      ws.onopen = () => {
        const wasReconnect = this.hasConnectedOnce;
        this.hasConnectedOnce = true;
        this.reconnectAttempt = 0;
        this.setState("CONNECTED");
        if (!settled) {
          settled = true;
          resolve(true);
        }
        if (wasReconnect) {
          this.handlers.onReconnected?.();
        }
        void this.sendReplayAndFlushPending(ws, branchId);
      };

      ws.onmessage = (ev: MessageEvent) => {
        if (!(ev.data instanceof ArrayBuffer)) return;
        try {
          const decoded = decodeBinaryFrame(new Uint8Array(ev.data));
          const jsonText = textDecoder.decode(decoded.payload);
          if (decoded.messageType === "FrameAck") {
            const ack = JSON.parse(jsonText) as FrameAck;
            this.handlers.onAck?.(ack, decoded);
            if (!ack.accepted && ack.error_code === "ERR_SNAPSHOT_TOO_LARGE_USE_REST") {
              void this.bootstrapFromRestSnapshot(branchId);
            } else {
              void this.engine
                .reconcileServerAcks(branchId, [ack])
                .then((res) => {
                  if (res.rolledBack.length > 0) {
                    this.handlers.onSelectiveRollback?.(res.rolledBack);
                  }
                })
                .catch(() => {
                  // IndexedDB unavailable in restricted environments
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
        this.setState("ERROR");
        if (!settled) {
          settled = true;
          resolve(false);
        }
      };

      ws.onclose = () => {
        if (this.socket === ws) {
          this.socket = null;
          this.setState("DISCONNECTED");
          if (!this.intentionalDisconnect) {
            this.scheduleReconnect();
          }
        }
        if (!settled) {
          settled = true;
          resolve(false);
        }
      };
    });
  }

  private async sendReplayAndFlushPending(ws: WebSocket, branchId: string): Promise<void> {
    try {
      const handshake = await this.engine.buildReplayHandshakeFrame(branchId);
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(handshake);
      }
      const pendingOps = await this.engine.db.listPendingOps(branchId);
      for (const op of pendingOps) {
        if (op.status !== "PENDING") continue;
        if (ws.readyState !== WebSocket.OPEN) break;
        ws.send(this.engine.buildDurableOpFrame(op));
      }
    } catch {
      // Non-fatal if IndexedDB unavailable in restricted context
    }
  }

  disconnect(): void {
    this.intentionalDisconnect = true;
    this.clearReconnectTimer();
    this.stopLockHeartbeatLoop();
    this.heldLocks.clear();
    if (this.socket) {
      try {
        this.socket.close();
      } catch {
        // ignore close errors
      }
      this.socket = null;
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
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "AcquireNodeLock",
      messageId: this.allocId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    return this.sendRaw(frame);
  }

  sendRenewNodeLock(nodeUuidPath: string, fencingToken: number): boolean {
    if (!this.branchId) return false;
    const req: RenewNodeLockRequest = {
      branch_id: this.branchId,
      node_uuid_path: nodeUuidPath,
      fencing_token: fencingToken,
    };
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "RenewNodeLock",
      messageId: this.allocId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    return this.sendRaw(frame);
  }

  sendReleaseNodeLock(nodeUuidPath: string, fencingToken: number): boolean {
    if (!this.branchId) return false;
    const req: ReleaseNodeLockRequest = {
      branch_id: this.branchId,
      node_uuid_path: nodeUuidPath,
      fencing_token: fencingToken,
    };
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "ReleaseNodeLock",
      messageId: this.allocId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(req)),
    });
    return this.sendRaw(frame);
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
    const frame = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "CrdtUpdate",
      messageId: this.allocId(),
      correlationId: 0n,
      branchSequence: 0n,
      payload: textEncoder.encode(JSON.stringify(evt)),
    });
    return this.sendRaw(frame);
  }
}
