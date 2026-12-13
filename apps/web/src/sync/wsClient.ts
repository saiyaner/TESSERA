import { apiClient, WS_BASE_URL } from "../api/client";
import {
  FRAME_FLAGS,
  type AcquireNodeLockRequest,
  type FrameAck,
  type NodeLockProof,
  type ReleaseNodeLockRequest,
  type ReplayFromSequence,
  type Vec3,
  type WsEvent,
} from "../types/protocol";
import { decodeBinaryFrame, encodeBinaryFrame, type BinaryWsFrame } from "./binaryFrame";
import { OfflineSyncDb, type PendingOperationRecord } from "./indexedDb";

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
      local_state_vector: Array.from(stateVector),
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
        update_bytes: Array.from(op.update_bytes),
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
  onError?: (reason: string) => void;
}

const textDecoder = new TextDecoder();

/**
 * Live browser WebSocket client speaking TESSERA's 34-byte Big-Endian binary framing.
 * Authenticates strictly via single-use 30s tickets from `POST /api/v1/ws-tickets`
 * (never passing a JWT in the WebSocket query string).
 */
export class LiveBranchWsClient {
  private readonly engine: TesseraSyncEngine;
  private socket: WebSocket | null = null;
  private branchId: string | null = null;
  private state: LiveWsConnectionState = "DISCONNECTED";
  private nextMsgId = 100n;
  private handlers: LiveWsHandlers;

  constructor(handlers: LiveWsHandlers = {}, engine = new TesseraSyncEngine()) {
    this.handlers = handlers;
    this.engine = engine;
  }

  getState(): LiveWsConnectionState {
    return this.state;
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

  async connect(branchId: string): Promise<boolean> {
    this.disconnect();
    this.branchId = branchId;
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
      return false;
    }

    const wsUrl = `${WS_BASE_URL}/branches/${encodeURIComponent(branchId)}?ticket=${encodeURIComponent(ticket)}`;
    return new Promise<boolean>((resolve) => {
      const ws = new WebSocket(wsUrl);
      ws.binaryType = "arraybuffer";
      this.socket = ws;
      let settled = false;

      ws.onopen = () => {
        this.setState("CONNECTED");
        if (!settled) {
          settled = true;
          resolve(true);
        }
        void this.engine
          .buildReplayHandshakeFrame(branchId)
          .then((frame) => {
            if (ws.readyState === WebSocket.OPEN) {
              ws.send(frame);
            }
          })
          .catch(() => {
            // Non-fatal if IndexedDB unavailable in restricted context
          });
      };

      ws.onmessage = (ev: MessageEvent) => {
        if (!(ev.data instanceof ArrayBuffer)) return;
        try {
          const decoded = decodeBinaryFrame(new Uint8Array(ev.data));
          const jsonText = textDecoder.decode(decoded.payload);
          if (decoded.messageType === "FrameAck") {
            const ack = JSON.parse(jsonText) as FrameAck;
            this.handlers.onAck?.(ack, decoded);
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
        }
        if (!settled) {
          settled = true;
          resolve(false);
        }
      };
    });
  }

  disconnect(): void {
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
        update_bytes: Array.from(updateBytes),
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
