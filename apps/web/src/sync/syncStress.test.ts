import "fake-indexeddb/auto";
import * as Y from "yjs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { apiClient } from "../api/client";
import { useAuthStore } from "../store/useAuthStore";
import { useGovernanceStore } from "../store/useGovernanceStore";
import { getActiveYjsBinding, useSceneDocStore } from "../store/useSceneDocStore";
import type { UserAccount } from "../sandbox/types";
import {
  FRAME_FLAGS,
  type BranchSnapshotResponse,
  type FrameAck,
  type IssueWsTicketResponse,
  type WsEvent,
} from "../types/protocol";
import { decodeBinaryFrame, encodeBinaryFrame } from "./binaryFrame";
import {
  OfflineSyncDb,
  offlineDbNameForUser,
  STORE_DRAFT_ANNOTATIONS,
  STORE_LOCAL_SNAPSHOTS,
  STORE_PENDING_OPS,
  STORE_STATE_VECTORS,
  TESSERA_IDB_NAME,
  type PendingOperationRecord,
} from "./indexedDb";
import {
  base64ToUint8,
  LiveBranchWsClient,
  TesseraSyncEngine,
  uint8ToBase64,
  type LiveWsConnectionState,
} from "./wsClient";
import {
  DEFAULT_MATERIAL,
  DEFAULT_PRIMITIVE_PARAMS,
  type SceneNodeData,
  YjsSceneBinding,
} from "./yjsSceneBinding";

// ---------------------------------------------------------------------------
// Deterministic fakes / helpers
// ---------------------------------------------------------------------------

class FakeWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static instances: FakeWebSocket[] = [];

  static reset(): void {
    FakeWebSocket.instances = [];
  }

  readonly url: string;
  binaryType = "blob";
  readyState = FakeWebSocket.CONNECTING;
  sent: Uint8Array[] = [];
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  onclose: ((ev: unknown) => void) | null = null;
  closeCalls = 0;

  constructor(url: string) {
    this.url = url;
    FakeWebSocket.instances.push(this);
  }

  send(data: Uint8Array | ArrayBuffer | string): void {
    if (this.readyState !== FakeWebSocket.OPEN) {
      throw new Error("FakeWebSocket.send called while socket is not OPEN");
    }
    if (data instanceof Uint8Array) {
      this.sent.push(new Uint8Array(data));
    } else if (data instanceof ArrayBuffer) {
      this.sent.push(new Uint8Array(data.slice(0)));
    } else {
      this.sent.push(new TextEncoder().encode(data));
    }
  }

  close(): void {
    this.closeCalls += 1;
    if (this.readyState === FakeWebSocket.CLOSED) return;
    this.readyState = FakeWebSocket.CLOSED;
    queueMicrotask(() => {
      this.onclose?.({ type: "close", code: 1000 });
    });
  }

  open(): void {
    if (this.readyState !== FakeWebSocket.CONNECTING) return;
    this.readyState = FakeWebSocket.OPEN;
    this.onopen?.({ type: "open" });
  }

  forceOpenHandler(): void {
    this.onopen?.({ type: "open" });
  }

  serverClose(): void {
    if (this.readyState === FakeWebSocket.CLOSED) return;
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.({ type: "close", code: 1006 });
  }

  forceCloseHandler(): void {
    this.onclose?.({ type: "close", code: 1006 });
  }

  fireError(): void {
    this.onerror?.({ type: "error" });
  }

  receiveFrame(frame: Uint8Array): void {
    const buffer = frame.buffer.slice(
      frame.byteOffset,
      frame.byteOffset + frame.byteLength
    ) as ArrayBuffer;
    this.onmessage?.({ data: buffer });
  }
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface CapturedTicket {
  branchId: string;
  deferred: Deferred<IssueWsTicketResponse>;
}

const realSetImmediate = (globalThis as unknown as {
  setImmediate: (cb: () => void) => unknown;
}).setImmediate;

async function drainAsync(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await new Promise<void>((resolve) => {
      realSetImmediate(resolve);
    });
  }
}

async function flushMicrotasks(rounds = 6): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

async function waitForCondition(
  predicate: () => boolean,
  label: string,
  maxRounds = 4000
): Promise<void> {
  for (let i = 0; i < maxRounds; i += 1) {
    if (predicate()) return;
    await new Promise<void>((resolve) => {
      realSetImmediate(resolve);
    });
  }
  throw new Error(`waitForCondition timed out: ${label}`);
}

async function waitForAsyncCondition(
  predicate: () => Promise<boolean>,
  label: string,
  maxRounds = 4000
): Promise<void> {
  for (let i = 0; i < maxRounds; i += 1) {
    if (await predicate()) return;
    await new Promise<void>((resolve) => {
      realSetImmediate(resolve);
    });
  }
  throw new Error(`waitForAsyncCondition timed out: ${label}`);
}

function enableFakeTimers(): void {
  // Keep setImmediate real so fake-indexeddb transaction scheduling is deterministic.
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
  });
}

function makeUser(id: string, displayName = "Wave Tester"): UserAccount {
  return {
    id,
    displayName,
    email: `${id}@example.test`,
    orgId: "org-w5",
    orgName: "Wave Five Org",
    role: "ORG_OWNER",
    mfaEnabled: false,
    avatarColor: "#F2542D",
    initials: "WT",
    createdAt: "2026-01-01T00:00:00.000Z",
  };
}

function createIsolatedEngine(): TesseraSyncEngine {
  return new TesseraSyncEngine(new OfflineSyncDb(`tessera_w5_client_${crypto.randomUUID()}`));
}

function makeSceneNode(
  id: string,
  name: string,
  position: [number, number, number] = [0, 0, 0]
): SceneNodeData {
  return {
    id,
    parent_id: null,
    name,
    kind: "primitive",
    transform: [position[0], position[1], position[2], 0, 0, 0, 1, 1, 1],
    material: { ...DEFAULT_MATERIAL },
    lighting: null,
    primitive: { type: "box", params: { ...DEFAULT_PRIMITIVE_PARAMS.box } },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  };
}

function buildBranchSnapshot(branchId: string, seq: number): BranchSnapshotResponse {
  const binding = new YjsSceneBinding({ branchId });
  binding.seedNodes([makeSceneNode(`node/${branchId}`, branchId)]);
  const update = binding.encodeFullStateV1();
  binding.destroy();
  return {
    branch_id: branchId,
    head_snapshot_id: `snap-${seq}`,
    branch_sequence: seq,
    state_update_b64: uint8ToBase64(update),
    active_locks: [],
  };
}

function encodeEventFrame(messageType: WsEvent["event"], event: WsEvent): Uint8Array {
  return encodeBinaryFrame({
    flags: FRAME_FLAGS.RELIABLE,
    messageType,
    messageId: 1n,
    correlationId: 0n,
    branchSequence: 0n,
    payload: new TextEncoder().encode(JSON.stringify(event)),
  });
}

function encodeAckFrame(ack: FrameAck, headerMessageId = 1n): Uint8Array {
  return encodeBinaryFrame({
    flags: FRAME_FLAGS.RELIABLE,
    messageType: "FrameAck",
    messageId: headerMessageId,
    correlationId: 0n,
    branchSequence: BigInt(ack.branch_sequence),
    payload: new TextEncoder().encode(JSON.stringify(ack)),
  });
}

interface DecodedCrdtFrame {
  clientOpId: string;
  messageId: number;
  updateBytes: Uint8Array;
  sentIndex: number;
}

function decodeSentCrdtFrames(ws: FakeWebSocket): DecodedCrdtFrame[] {
  const frames: DecodedCrdtFrame[] = [];
  ws.sent.forEach((raw, sentIndex) => {
    const decoded = decodeBinaryFrame(raw);
    if (decoded.messageType !== "CrdtUpdate") return;
    const evt = JSON.parse(new TextDecoder().decode(decoded.payload)) as {
      event: string;
      data: { client_op_id: string; update_bytes: string };
    };
    frames.push({
      messageId: Number(decoded.messageId),
      clientOpId: evt.data.client_op_id,
      updateBytes: base64ToUint8(evt.data.update_bytes),
      sentIndex,
    });
  });
  return frames;
}

async function countRawStoreRecords(dbName: string): Promise<Record<string, number>> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(dbName);
    req.onerror = () => reject(req.error);
    req.onsuccess = () => {
      const db = req.result;
      const storeNames = [
        STORE_LOCAL_SNAPSHOTS,
        STORE_STATE_VECTORS,
        STORE_PENDING_OPS,
        STORE_DRAFT_ANNOTATIONS,
      ];
      const tx = db.transaction(storeNames, "readonly");
      const counts: Record<string, number> = {};
      for (const storeName of storeNames) {
        const countReq = tx.objectStore(storeName).count();
        countReq.onsuccess = () => {
          counts[storeName] = countReq.result;
        };
      }
      tx.oncomplete = () => {
        db.close();
        resolve(counts);
      };
      tx.onerror = () => {
        db.close();
        reject(tx.error);
      };
    };
  });
}

async function resetStoreState(): Promise<void> {
  const clearSpy = vi.spyOn(OfflineSyncDb.prototype, "clearAll");
  useSceneDocStore.getState().resetForLogout();
  const clears = clearSpy.mock.results
    .map((r) => r.value)
    .filter((v): v is Promise<void> => v instanceof Promise);
  await Promise.allSettled(clears);
  clearSpy.mockRestore();
  useGovernanceStore.getState().resetForLogout();
  useAuthStore.setState({
    connectionMode: "DEMO_OFFLINE",
    isDemoSandbox: false,
    currentUser: null,
    organizations: [],
    workspaces: [],
    activeOrgId: "",
    activeWorkspaceId: "",
    sessions: [],
    mfaVerified: false,
    totpEnrolled: false,
    mfaEnrollUri: null,
    toastMessage: null,
  });
  apiClient.setAccessToken(null);
}

const activeUser = makeUser(`w5-sync-${crypto.randomUUID()}`);

beforeEach(() => {
  FakeWebSocket.reset();
  vi.stubGlobal("WebSocket", FakeWebSocket as unknown as typeof WebSocket);
  useAuthStore.setState({
    connectionMode: "LIVE_BACKEND",
    isDemoSandbox: false,
    currentUser: activeUser,
    organizations: [],
    workspaces: [],
    activeOrgId: "org-w5",
    activeWorkspaceId: "ws-w5",
    sessions: [],
    mfaVerified: true,
    totpEnrolled: false,
    mfaEnrollUri: null,
    toastMessage: null,
  });
  useGovernanceStore.setState({ activeBranchId: "" });
  apiClient.setAccessToken("w5-test-token");
});

afterEach(async () => {
  await resetStoreState();
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  FakeWebSocket.reset();
});

// ---------------------------------------------------------------------------
// 1. Rapid branch switching stress (25 switches)
// ---------------------------------------------------------------------------

describe("Wave 5 Sync Stress — Rapid Branch Switching", () => {
  it("isolates sockets, Y.Doc listeners and locks across 25 rapid branch switches", async () => {
    enableFakeTimers();
    const branches = Array.from({ length: 25 }, (_, i) => `branch-w5-${i}`);
    const snapshots = new Map<string, BranchSnapshotResponse>();
    branches.forEach((id, i) => snapshots.set(id, buildBranchSnapshot(id, i + 1)));

    vi.spyOn(apiClient, "getBranchSnapshot").mockImplementation(async (branchId) => {
      const snap = snapshots.get(branchId);
      if (!snap) throw new Error(`Missing snapshot for ${branchId}`);
      return snap;
    });
    let ticketCounter = 0;
    vi.spyOn(apiClient, "issueWsTicket").mockImplementation(async () => {
      ticketCounter += 1;
      return { ticket: `switch-ticket-${ticketCounter}`, expires_in_seconds: 30 };
    });

    const bindings: YjsSceneBinding[] = [];
    const sockets: FakeWebSocket[] = [];

    for (let i = 0; i < branches.length; i += 1) {
      const branchId = branches[i]!;
      const connectPromise = useSceneDocStore.getState().connectLiveBranchWs(branchId);
      await waitForCondition(
        () => FakeWebSocket.instances.length === i + 1,
        `socket ${i} created`
      );
      const ws = FakeWebSocket.instances[i]!;
      sockets.push(ws);
      ws.open();
      await connectPromise;
      await drainAsync(3);

      expect(useSceneDocStore.getState().liveWsState).toBe("CONNECTED");
      const activeBinding = getActiveYjsBinding();
      expect(activeBinding.getBranchId()).toBe(branchId);
      bindings.push(activeBinding);
      expect(
        useSceneDocStore.getState().nodes.map((n) => n.id)
      ).toEqual([`node/${branchId}`]);

      // Every superseded socket must be closed immediately by the switch.
      for (let j = 0; j < i; j += 1) {
        expect(sockets[j]!.readyState).toBe(FakeWebSocket.CLOSED);
        expect(sockets[j]!.closeCalls).toBeGreaterThanOrEqual(1);
      }

      // Attach a lock on the first branch so its heartbeat interval must be cleared.
      if (i === 0) {
        ws.receiveFrame(
          encodeEventFrame("NodeLockAcquired", {
            event: "NodeLockAcquired",
            data: {
              branch_id: branchId,
              node_uuid_path: `node/${branchId}`,
              holder_user_id: activeUser.id,
              holder_session_id: "sess-w5",
              acquire_request_id: "req-w5",
              fencing_token: 7,
              expires_at_epoch_ms: Date.now() + 10_000,
            },
          })
        );
        await flushMicrotasks();
        expect(useSceneDocStore.getState().nodes[0]?.lockedBy?.fencingToken).toBe(7);
        expect(vi.getTimerCount()).toBe(1);
      }
    }

    const finalBranch = branches[branches.length - 1]!;
    const activeBinding = getActiveYjsBinding();
    expect(activeBinding.getBranchId()).toBe(finalBranch);
    expect(activeBinding.doc).not.toBe(bindings[0]!.doc);

    // Stale socket frames, errors and close events must never touch active branch state.
    for (let i = 0; i < sockets.length - 1; i += 1) {
      const oldWs = sockets[i]!;
      oldWs.receiveFrame(
        encodeEventFrame("UserJoined", {
          event: "UserJoined",
          data: {
            branch_id: branches[i]!,
            user_id: `ghost-${i}`,
            session_id: `ghost-session-${i}`,
            display_name: `Ghost ${i}`,
          },
        })
      );
      oldWs.receiveFrame(
        encodeEventFrame("CursorMovement", {
          event: "CursorMovement",
          data: {
            branch_id: branches[i]!,
            user_id: `ghost-${i}`,
            session_id: `ghost-session-${i}`,
            position: { x: 1, y: 2, z: 3 },
            target: { x: 0, y: 0, z: 0 },
          },
        })
      );
      oldWs.receiveFrame(
        encodeEventFrame("NodeLockAcquired", {
          event: "NodeLockAcquired",
          data: {
            branch_id: branches[i]!,
            node_uuid_path: `node/${finalBranch}`,
            holder_user_id: `intruder-${i}`,
            holder_session_id: `intruder-session-${i}`,
            acquire_request_id: `intruder-req-${i}`,
            fencing_token: 900 + i,
            expires_at_epoch_ms: Date.now() + 10_000,
          },
        })
      );
      oldWs.fireError();
      oldWs.forceCloseHandler();
    }
    await drainAsync(4);

    const finalState = useSceneDocStore.getState();
    expect(finalState.liveWsState).toBe("CONNECTED");
    expect(finalState.collaborators).toHaveLength(0);
    expect(finalState.remoteCursors).toHaveLength(0);
    expect(finalState.nodes).toHaveLength(1);
    expect(finalState.nodes[0]?.id).toBe(`node/${finalBranch}`);
    expect(finalState.nodes[0]?.lockedBy).toBeNull();
    expect(FakeWebSocket.instances).toHaveLength(branches.length);

    // Destroyed old Yjs bindings must not emit into the active store.
    bindings[0]!.addPrimitiveNode("box", { name: "Zombie Leak" });
    bindings[0]!.setEnvironment({ exposure: 9.9 });
    await flushMicrotasks();
    expect(useSceneDocStore.getState().nodes.map((n) => n.id)).toEqual([
      `node/${finalBranch}`,
    ]);
    expect(getActiveYjsBinding()).toBe(activeBinding);

    // No zombie reconnect/heartbeat timers remain from any superseded branch.
    expect(vi.getTimerCount()).toBe(0);

    useSceneDocStore.getState().disconnectLiveBranchWs();
    expect(useSceneDocStore.getState().liveWsState).toBe("DISCONNECTED");
    expect(sockets[sockets.length - 1]!.readyState).toBe(FakeWebSocket.CLOSED);
    expect(vi.getTimerCount()).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// 2. StrictMode-style mount/unmount/remount WS race
// ---------------------------------------------------------------------------

describe("Wave 5 Sync Stress — StrictMode WS Mount/Unmount/Remount Races", () => {
  it("ignores stale tickets, stale sockets and leaves zero zombie reconnect timers", async () => {
    enableFakeTimers();
    const tickets: CapturedTicket[] = [];
    vi.spyOn(apiClient, "issueWsTicket").mockImplementation((req) => {
      const deferred = createDeferred<IssueWsTicketResponse>();
      tickets.push({ branchId: req.branch_id, deferred });
      return deferred.promise;
    });

    const states: LiveWsConnectionState[] = [];
    const events: WsEvent[] = [];
    const errors: string[] = [];
    let reconnected = 0;
    const client = new LiveBranchWsClient(
      {
        onStateChange: (s) => states.push(s),
        onEvent: (evt) => events.push(evt),
        onError: (reason) => errors.push(reason),
        onReconnected: () => {
          reconnected += 1;
        },
      },
      createIsolatedEngine()
    );

    // Mount 1 -> unmount -> Mount 2 while first ticket is still in flight.
    const p1 = client.connect("branch-A");
    expect(tickets).toHaveLength(1);
    client.disconnect();
    expect(client.getState()).toBe("DISCONNECTED");
    const p2 = client.connect("branch-A");
    expect(tickets).toHaveLength(2);

    // Stale ticket 1 resolves after remount: must be abandoned silently.
    tickets[0]!.deferred.resolve({ ticket: "stale-ticket", expires_in_seconds: 30 });
    await expect(p1).resolves.toBe(false);
    expect(FakeWebSocket.instances).toHaveLength(0);
    expect(client.getState()).toBe("CONNECTING");
    expect(errors).toHaveLength(0);

    // Ticket 2 resolves and creates socket; unmount immediately while CONNECTING.
    tickets[1]!.deferred.resolve({ ticket: "ticket-2", expires_in_seconds: 30 });
    await waitForCondition(() => FakeWebSocket.instances.length === 1, "ws0 created");
    const ws0 = FakeWebSocket.instances[0]!;
    client.disconnect();
    await expect(p2).resolves.toBe(false);
    expect(ws0.closeCalls).toBeGreaterThanOrEqual(1);

    // Remount again -> ticket 3; stale socket 0 fires open/message/close/error late.
    const p3 = client.connect("branch-A");
    expect(tickets).toHaveLength(3);
    tickets[2]!.deferred.resolve({ ticket: "ticket-3", expires_in_seconds: 30 });
    await waitForCondition(() => FakeWebSocket.instances.length === 2, "ws1 created");
    const ws1 = FakeWebSocket.instances[1]!;

    ws0.forceOpenHandler();
    ws0.receiveFrame(
      encodeEventFrame("UserJoined", {
        event: "UserJoined",
        data: {
          branch_id: "branch-A",
          user_id: "stale-user",
          session_id: "stale-session",
          display_name: "Stale Socket",
        },
      })
    );
    await flushMicrotasks();
    expect(client.getState()).toBe("CONNECTING");
    expect(events).toHaveLength(0);
    expect(errors).toHaveLength(0);

    ws1.open();
    await expect(p3).resolves.toBe(true);
    expect(client.getState()).toBe("CONNECTED");

    ws0.forceCloseHandler();
    ws0.fireError();
    ws0.receiveFrame(
      encodeEventFrame("CursorMovement", {
        event: "CursorMovement",
        data: {
          branch_id: "branch-A",
          user_id: "stale-user",
          session_id: "stale-session",
          position: { x: 9, y: 9, z: 9 },
          target: { x: 0, y: 0, z: 0 },
        },
      })
    );
    await flushMicrotasks();
    expect(client.getState()).toBe("CONNECTED");
    expect(errors).toHaveLength(0);
    expect(events).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);

    // Server drops ws1: reconnect timer + held-lock heartbeat appear.
    client.trackHeldLock("node/locked", 55);
    expect(client.getState()).toBe("CONNECTED");
    expect(vi.getTimerCount()).toBe(1);
    ws1.serverClose();
    expect(client.getState()).toBe("DISCONNECTED");
    expect(vi.getTimerCount()).toBe(2);

    // Remount/connect while reconnect timer is pending must cancel it and clear heartbeat.
    const p4 = client.connect("branch-A");
    expect(tickets).toHaveLength(4);
    expect(vi.getTimerCount()).toBe(0);
    tickets[3]!.deferred.resolve({ ticket: "ticket-4", expires_in_seconds: 30 });
    await waitForCondition(() => FakeWebSocket.instances.length === 3, "ws2 created");
    const ws2 = FakeWebSocket.instances[2]!;
    ws2.open();
    await expect(p4).resolves.toBe(true);
    expect(client.getState()).toBe("CONNECTED");

    // Advance well past all backoff windows: stale timer must never open another socket.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(FakeWebSocket.instances).toHaveLength(3);
    expect(vi.getTimerCount()).toBe(0);
    expect(client.getState()).toBe("CONNECTED");

    // Unexpected close with no remount still reconnects normally, then cleans up fully.
    client.trackHeldLock("node/locked", 56);
    ws2.serverClose();
    expect(client.getState()).toBe("DISCONNECTED");
    expect(vi.getTimerCount()).toBe(2);
    await vi.advanceTimersByTimeAsync(16_000);
    expect(tickets).toHaveLength(5);
    tickets[4]!.deferred.resolve({ ticket: "ticket-5", expires_in_seconds: 30 });
    await waitForCondition(() => FakeWebSocket.instances.length === 4, "ws3 created");
    const ws3 = FakeWebSocket.instances[3]!;
    ws3.open();
    expect(client.getState()).toBe("CONNECTED");
    expect(reconnected).toBe(1);

    // Explicit unmount clears heartbeat + reconnect timers and prevents future opens.
    client.disconnect();
    expect(client.getState()).toBe("DISCONNECTED");
    expect(client.getHeldLocksSnapshot()).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(FakeWebSocket.instances).toHaveLength(4);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("survives 24 rapid StrictMode connect/disconnect cycles with out-of-order tickets", async () => {
    enableFakeTimers();
    const tickets: CapturedTicket[] = [];
    vi.spyOn(apiClient, "issueWsTicket").mockImplementation((req) => {
      const deferred = createDeferred<IssueWsTicketResponse>();
      tickets.push({ branchId: req.branch_id, deferred });
      return deferred.promise;
    });

    const errors: string[] = [];
    const client = new LiveBranchWsClient(
      { onError: (reason) => errors.push(reason) },
      createIsolatedEngine()
    );

    let finalPromise!: Promise<boolean>;
    for (let i = 0; i < 24; i += 1) {
      finalPromise = client.connect("branch-stress");
      if (i < 23) {
        client.disconnect();
      }
    }
    expect(tickets).toHaveLength(24);

    // Resolve/reject stale tickets in reverse order; only ticket 23 is current.
    for (let i = 22; i >= 0; i -= 1) {
      if (i % 3 === 0) {
        tickets[i]!.deferred.reject(new Error(`stale-ticket-${i}`));
      } else {
        tickets[i]!.deferred.resolve({
          ticket: `stale-ticket-${i}`,
          expires_in_seconds: 30,
        });
      }
    }
    await drainAsync(4);
    expect(FakeWebSocket.instances).toHaveLength(0);
    expect(errors).toHaveLength(0);
    expect(client.getState()).toBe("CONNECTING");

    tickets[23]!.deferred.resolve({ ticket: "fresh-ticket", expires_in_seconds: 30 });
    await waitForCondition(() => FakeWebSocket.instances.length === 1, "fresh socket");
    const ws = FakeWebSocket.instances[0]!;
    expect(ws.url).toContain("fresh-ticket");
    ws.open();
    await expect(finalPromise).resolves.toBe(true);
    expect(client.getState()).toBe("CONNECTED");
    expect(FakeWebSocket.instances).toHaveLength(1);

    // Stale rejected ticket from earlier must never schedule a reconnect or error.
    await vi.advanceTimersByTimeAsync(30_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
    expect(errors).toHaveLength(0);

    client.disconnect();
    expect(client.getState()).toBe("DISCONNECTED");
    expect(vi.getTimerCount()).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// 3. Offline queue storm + selective rollback Y.Doc revert
// ---------------------------------------------------------------------------

describe("Wave 5 Sync Stress — Offline Queue Storm & Selective Rollback", () => {
  it("reverts only rejected edits while accepted commits and survivors stay intact in Y.Doc", async () => {
    enableFakeTimers();
    const user = makeUser(`w5-rollback-${crypto.randomUUID()}`);
    useAuthStore.setState({ connectionMode: "LIVE_BACKEND", currentUser: user });
    apiClient.setAccessToken("rollback-token");

    const branchId = "branch-w5-rollback";
    const userId = user.id;
    const userDb = new OfflineSyncDb(undefined, userId);

    // Seed 18 base nodes on the authoritative server doc.
    const baseNodes = Array.from({ length: 18 }, (_, i) =>
      makeSceneNode(`node/base-${i}`, `Base ${i}`)
    );
    const serverBinding = new YjsSceneBinding({ branchId });
    serverBinding.seedNodes(baseNodes);
    const initialUpdate = serverBinding.encodeFullStateV1();
    expect(initialUpdate.byteLength).toBeGreaterThan(0);

    let currentSnapshot: BranchSnapshotResponse = {
      branch_id: branchId,
      head_snapshot_id: "snap-initial",
      branch_sequence: 10,
      state_update_b64: uint8ToBase64(initialUpdate),
      active_locks: [],
    };
    let snapshotCalls = 0;
    vi.spyOn(apiClient, "getBranchSnapshot").mockImplementation(async () => {
      snapshotCalls += 1;
      return currentSnapshot;
    });
    let ticketCounter = 0;
    vi.spyOn(apiClient, "issueWsTicket").mockImplementation(async () => {
      ticketCounter += 1;
      return { ticket: `rollback-ticket-${ticketCounter}`, expires_in_seconds: 30 };
    });

    const connectPromise = useSceneDocStore.getState().connectLiveBranchWs(branchId);
    await waitForCondition(() => FakeWebSocket.instances.length === 1, "rollback ws");
    const ws = FakeWebSocket.instances[0]!;
    ws.open();
    await connectPromise;
    await waitForCondition(
      () =>
        ws.sent.length > 0 &&
        decodeBinaryFrame(ws.sent[0]!).messageType === "ReplayFromSequence",
      "initial replay handshake sent"
    );
    await drainAsync(12);
    expect(useSceneDocStore.getState().liveWsState).toBe("CONNECTED");
    expect(useSceneDocStore.getState().nodes).toHaveLength(18);
    expect(snapshotCalls).toBe(1);

    // Go offline, then enqueue a 36-edit storm (18 position edits + 18 new nodes).
    const enqueued: Promise<PendingOperationRecord>[] = [];
    const originalEnqueue = OfflineSyncDb.prototype.enqueuePendingOp;
    const enqueueSpy = vi
      .spyOn(OfflineSyncDb.prototype, "enqueuePendingOp")
      .mockImplementation(function (
        this: OfflineSyncDb,
        params: Parameters<OfflineSyncDb["enqueuePendingOp"]>[0]
      ) {
        const pending = originalEnqueue.call(this, params);
        enqueued.push(pending);
        return pending;
      });

    useSceneDocStore.getState().toggleOffline();
    const expectedClientOpIds: string[] = [];
    const applyEdit = async (action: () => void): Promise<void> => {
      const before = enqueued.length;
      action();
      expect(enqueued.length).toBe(before + 1);
      await enqueued[before]!;
      await flushMicrotasks(4);
      const queued = useSceneDocStore.getState().offlineOps;
      const latest = queued[queued.length - 1];
      expect(latest).toBeDefined();
      expectedClientOpIds.push(latest!.clientOpId);
    };

    for (let i = 0; i < 18; i += 1) {
      await applyEdit(() => {
        useSceneDocStore.getState().setNodePosition(`node/base-${i}`, [i + 1, 0, 0]);
      });
    }
    const addedNodeIds: string[] = [];
    for (let i = 0; i < 18; i += 1) {
      await applyEdit(() => {
        const id = useSceneDocStore
          .getState()
          .addPrimitive("box", { name: `Storm Node ${i}`, position: [i + 10, 0, 0] });
        addedNodeIds.push(id);
      });
    }
    enqueueSpy.mockRestore();
    expect(expectedClientOpIds).toHaveLength(36);

    const pendingOps = await userDb.listPendingOps(branchId);
    expect(pendingOps).toHaveLength(36);
    expect(pendingOps.every((op) => op.status === "PENDING")).toBe(true);
    const opsInOrder: PendingOperationRecord[] = pendingOps;
    expect(new Set(opsInOrder.map((op) => op.client_op_id)).size).toBe(36);

    // Flush the offline queue over the live WS.
    useSceneDocStore.getState().flushOfflineQueue();
    await waitForCondition(
      () => decodeSentCrdtFrames(ws).length >= 36,
      "offline ops flushed to ws"
    );
    await drainAsync(3);
    expect(useSceneDocStore.getState().isOffline).toBe(false);
    const firstWaveFrames = decodeSentCrdtFrames(ws);
    expect(firstWaveFrames).toHaveLength(36);
    const frameByClientOp = new Map<string, DecodedCrdtFrame>();
    for (const frame of firstWaveFrames) {
      frameByClientOp.set(frame.clientOpId, frame);
    }
    for (const op of opsInOrder) {
      expect(frameByClientOp.has(op.client_op_id)).toBe(true);
    }

    // Selective server outcome: 25 accepted, 5 rejected, 6 survivors unACKed.
    const rejectedIndexes = new Set([2, 7, 13, 19, 29]);
    const rejectedOps = new Set<PendingOperationRecord>();
    const acceptedOps = new Set<PendingOperationRecord>();
    const survivorOps = new Set<PendingOperationRecord>();
    opsInOrder.forEach((op, index) => {
      if (index >= 30) survivorOps.add(op);
      else if (rejectedIndexes.has(index)) rejectedOps.add(op);
      else acceptedOps.add(op);
    });
    expect(acceptedOps.size).toBe(25);
    expect(rejectedOps.size).toBe(5);
    expect(survivorOps.size).toBe(6);

    // Authoritative server snapshot: merge the committed CRDT stream, then apply
    // server-authored compensating reverts for rejected op fields. Keeping the
    // rejected structs in Yjs history preserves causal clocks for later survivors.
    const serverDoc = new Y.Doc();
    Y.applyUpdate(serverDoc, initialUpdate);
    let seq = 10;
    const acks: FrameAck[] = [];
    const rejectionCodes = [
      "ERR_STALE_FENCING_TOKEN",
      "ERR_PAYLOAD_HASH_MISMATCH",
      "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH",
      "ERR_BRANCH_RELEASE_LOCKED",
      "ERR_STALE_FENCING_TOKEN",
    ];
    let rejectionOrdinal = 0;
    for (let index = 0; index < 30; index += 1) {
      const op = opsInOrder[index]!;
      const frame = frameByClientOp.get(op.client_op_id)!;
      Y.applyUpdate(serverDoc, frame.updateBytes);
      const isRejected = rejectedIndexes.has(index);
      if (isRejected) {
        const code = rejectionCodes[rejectionOrdinal % rejectionCodes.length]!;
        rejectionOrdinal += 1;
        acks.push({
          acked_message_id: frame.messageId,
          client_op_id: op.client_op_id,
          branch_sequence: 0,
          accepted: false,
          error_code: code,
        });
      } else {
        seq += 1;
        acks.push({
          acked_message_id: frame.messageId,
          client_op_id: op.client_op_id,
          branch_sequence: seq,
          accepted: true,
          error_code: null,
        });
      }
    }
    // Revert only the rejected fields on the authoritative doc.
    const serverRoot = serverDoc.getMap("scene");
    const serverNodes = serverRoot.get("nodes") as Y.Map<Y.Map<unknown>>;
    serverDoc.transact(() => {
      for (const baseIndex of [2, 7, 13]) {
        const entry = serverNodes.get(`node/base-${baseIndex}`);
        if (entry instanceof Y.Map) {
          entry.set("transform", [0, 0, 0, 0, 0, 0, 1, 1, 1]);
        }
      }
      serverNodes.delete(addedNodeIds[1]!);
      serverNodes.delete(addedNodeIds[11]!);
    });
    const authoritativeUpdate = Y.encodeStateAsUpdate(serverDoc);
    currentSnapshot = {
      branch_id: branchId,
      head_snapshot_id: `snap-${seq}`,
      branch_sequence: seq,
      state_update_b64: uint8ToBase64(authoritativeUpdate),
      active_locks: [],
    };

    // Expected final Y.Doc = authoritative accepted state + surviving pending edits.
    const expectedBinding = new YjsSceneBinding({ branchId });
    expectedBinding.replaceWithRemoteState(authoritativeUpdate);
    for (const op of opsInOrder) {
      if (survivorOps.has(op)) {
        expectedBinding.applyRemoteUpdate(frameByClientOp.get(op.client_op_id)!.updateBytes);
      }
    }
    const expectedNodes = expectedBinding.getNodesSnapshot();
    const expectedById = new Map(expectedNodes.map((n) => [n.id, n]));
    expect(expectedById.has(addedNodeIds[0]!)).toBe(true);
    // Rejected new-node indices are 19 (Storm Node 1), 29 (Storm Node 11).
    expect(expectedById.has(addedNodeIds[1]!)).toBe(false);
    expect(expectedById.has(addedNodeIds[2]!)).toBe(true);
    expect(expectedById.has(addedNodeIds[10]!)).toBe(true);
    expect(expectedById.has(addedNodeIds[11]!)).toBe(false);
    expect(expectedById.has(addedNodeIds[12]!)).toBe(true); // survivor index 30
    expect(expectedById.has(addedNodeIds[17]!)).toBe(true); // survivor index 35
    // Rejected base position indices are 2, 7, 13 -> original x = 0.
    expect(expectedById.get("node/base-2")?.transform[0]).toBe(0);
    expect(expectedById.get("node/base-7")?.transform[0]).toBe(0);
    expect(expectedById.get("node/base-13")?.transform[0]).toBe(0);
    // Accepted base edits applied.
    expect(expectedById.get("node/base-0")?.transform[0]).toBe(1);
    expect(expectedById.get("node/base-17")?.transform[0]).toBe(18);
    expect(expectedById.get("node/base-12")?.transform[0]).toBe(13);
    expectedBinding.destroy();

    // Phase 1: deliver ACK frames 0..28 (indices 2, 7, 13, 19 are rejections).
    let ackHeaderId = 1000n;
    for (const ack of acks.slice(0, 29)) {
      ackHeaderId += 1n;
      ws.receiveFrame(encodeAckFrame(ack, ackHeaderId));
    }
    await waitForAsyncCondition(async () => {
      const state = useSceneDocStore.getState();
      if (state.offlineOps.length !== 11) return false;
      if (state.offlineOps.filter((op) => op.status !== "PENDING").length !== 4) {
        return false;
      }
      const dbPending = await userDb.listPendingOps(branchId);
      return dbPending.filter((op) => op.status === "PENDING").length === 7;
    }, "phase 1 acks reconciled");
    // Let all four rejection-triggered reloads finish before the final ACK.
    await drainAsync(80);

    const matchesExpectedNodes = (): boolean => {
      const state = useSceneDocStore.getState();
      if (state.nodes.length !== expectedNodes.length) return false;
      for (const node of state.nodes) {
        const expected = expectedById.get(node.id);
        if (!expected) return false;
        if (node.name !== expected.name) return false;
        if (node.transform.some((v, idx) => v !== expected.transform[idx])) return false;
      }
      return state.rollbackBanner !== null && state.offlineOps.filter((op) => op.status !== "PENDING").length === 5;
    };

    const sentBeforeFinalAck = ws.sent.length;

    // Phase 2: final ACK (index 29) is a rejection so the last reload observes
    // all rolled-back + accepted operations already reconciled.
    ackHeaderId += 1n;
    ws.receiveFrame(encodeAckFrame(acks[29]!, ackHeaderId));
    await waitForCondition(matchesExpectedNodes, "selective rollback reload converged", 8000);
    await drainAsync(20);

    const finalState = useSceneDocStore.getState();
    const activeBinding = getActiveYjsBinding();
    expect(activeBinding.getBranchId()).toBe(branchId);
    expect(activeBinding.canUndo()).toBe(false);
    expect(activeBinding.getNodesSnapshot().map((n) => n.id).sort()).toEqual(
      expectedNodes.map((n) => n.id).sort()
    );
    for (const [id, expected] of expectedById) {
      const actual = activeBinding.getNodesSnapshot().find((n) => n.id === id);
      expect(actual?.transform).toEqual(expected.transform);
      expect(actual?.name).toBe(expected.name);
    }
    expect(finalState.rollbackBanner?.errorCode).toMatch(/^ERR_/);
    expect(snapshotCalls).toBeGreaterThanOrEqual(2);

    // UI offlineOps: 5 terminal rejections + 6 survivors still PENDING.
    const terminalUiOps = finalState.offlineOps.filter((op) => op.status !== "PENDING");
    const pendingUiOps = finalState.offlineOps.filter((op) => op.status === "PENDING");
    expect(terminalUiOps).toHaveLength(5);
    expect(terminalUiOps.every((op) => rejectedOps.has(
      opsInOrder.find((o) => o.client_op_id === op.clientOpId)!
    ))).toBe(true);
    expect(pendingUiOps.map((op) => op.clientOpId).sort()).toEqual(
      Array.from(survivorOps, (op) => op.client_op_id).sort()
    );

    // IndexedDB state: accepted removed, rejected terminal, survivors still PENDING.
    await drainAsync(10);
    const dbOpsAfter = await userDb.listPendingOps(branchId);
    expect(dbOpsAfter.filter((op) => op.status === "PENDING")).toHaveLength(6);
    const dbById = new Map(dbOpsAfter.map((op) => [op.client_op_id, op]));
    for (const op of acceptedOps) {
      expect(dbById.has(op.client_op_id)).toBe(false);
    }
    for (const op of rejectedOps) {
      const rec = dbById.get(op.client_op_id);
      expect(rec).toBeDefined();
      expect(rec!.status).not.toBe("PENDING");
      expect(rec!.rollback_reason).toMatch(/ERR_/);
    }
    for (const op of survivorOps) {
      expect(dbById.get(op.client_op_id)?.status).toBe("PENDING");
    }
    const payloadMismatch = dbOpsAfter.filter((op) => op.status === "PAYLOAD_MISMATCH");
    expect(payloadMismatch.length).toBeGreaterThanOrEqual(2);
    expect(dbOpsAfter.filter((op) => op.status === "ROLLED_BACK").length).toBe(
      5 - payloadMismatch.length
    );
    expect(await userDb.getServerAckCursor(branchId)).toBe(seq);

    // Survivors must be re-applied on top of snapshot and re-sent after final reload.
    const postFinalAckFrames = decodeSentCrdtFrames(ws).filter(
      (frame) => frame.sentIndex >= sentBeforeFinalAck
    );
    expect(postFinalAckFrames.map((frame) => frame.clientOpId).sort()).toEqual(
      Array.from(survivorOps, (op) => op.client_op_id).sort()
    );
  });

  it("discards a slow earlier selective-rollback reload that resolves after a newer reload", async () => {
    enableFakeTimers();
    const user = makeUser(`w5-stale-reload-${crypto.randomUUID()}`);
    useAuthStore.setState({ connectionMode: "LIVE_BACKEND", currentUser: user });
    apiClient.setAccessToken("stale-reload-token");

    const branchId = "branch-w5-stale-reload";
    const userDb = new OfflineSyncDb(undefined, user.id);
    const serverBinding = new YjsSceneBinding({ branchId });
    serverBinding.seedNodes([makeSceneNode("node/base-0", "Base 0")]);
    const initialUpdate = serverBinding.encodeFullStateV1();

    let currentSnapshot: BranchSnapshotResponse = {
      branch_id: branchId,
      head_snapshot_id: "snap-initial",
      branch_sequence: 10,
      state_update_b64: uint8ToBase64(initialUpdate),
      active_locks: [],
    };
    vi.spyOn(apiClient, "getBranchSnapshot").mockImplementation(async () => currentSnapshot);
    vi.spyOn(apiClient, "issueWsTicket").mockResolvedValue({
      ticket: "stale-reload-ticket",
      expires_in_seconds: 30,
    });

    const connectPromise = useSceneDocStore.getState().connectLiveBranchWs(branchId);
    await waitForCondition(() => FakeWebSocket.instances.length === 1, "stale reload ws");
    const ws = FakeWebSocket.instances[0]!;
    ws.open();
    await connectPromise;
    await waitForCondition(() => ws.sent.length >= 1, "stale reload replay handshake");
    await drainAsync(12);

    const enqueued: Promise<PendingOperationRecord>[] = [];
    const originalEnqueue = OfflineSyncDb.prototype.enqueuePendingOp;
    vi.spyOn(OfflineSyncDb.prototype, "enqueuePendingOp").mockImplementation(function (
      this: OfflineSyncDb,
      params: Parameters<OfflineSyncDb["enqueuePendingOp"]>[0]
    ) {
      const pending = originalEnqueue.call(this, params);
      enqueued.push(pending);
      return pending;
    });

    useSceneDocStore.getState().toggleOffline();
    const addedIds: string[] = [];
    for (let i = 0; i < 4; i += 1) {
      const before = enqueued.length;
      const id = useSceneDocStore
        .getState()
        .addPrimitive("box", { name: `Stale Reload ${i}`, position: [i + 1, 0, 0] });
      addedIds.push(id);
      expect(enqueued.length).toBe(before + 1);
      await enqueued[before]!;
      await flushMicrotasks(4);
    }
    expect(addedIds).toHaveLength(4);

    useSceneDocStore.getState().flushOfflineQueue();
    await waitForCondition(() => decodeSentCrdtFrames(ws).length >= 4, "stale reload flush");
    await drainAsync(3);
    const sentFrames = decodeSentCrdtFrames(ws);
    const frameByOp = new Map(sentFrames.map((f) => [f.clientOpId, f]));
    const dbOps = await userDb.listPendingOps(branchId);
    expect(dbOps).toHaveLength(4);
    const opFrames = dbOps.map((op) => frameByOp.get(op.client_op_id)!);

    // Authoritative snapshot: merge all 4 ops, then revert rejected op0 and op2.
    const serverDoc = new Y.Doc();
    Y.applyUpdate(serverDoc, initialUpdate);
    for (const frame of opFrames.slice(0, 3)) {
      Y.applyUpdate(serverDoc, frame.updateBytes);
    }
    const serverNodes = serverDoc.getMap("scene").get("nodes") as Y.Map<Y.Map<unknown>>;
    serverDoc.transact(() => {
      serverNodes.delete(addedIds[0]!);
      serverNodes.delete(addedIds[2]!);
    });
    const authoritativeUpdate = Y.encodeStateAsUpdate(serverDoc);
    currentSnapshot = {
      branch_id: branchId,
      head_snapshot_id: "snap-11",
      branch_sequence: 11,
      state_update_b64: uint8ToBase64(authoritativeUpdate),
      active_locks: [],
    };

    // Expected final state: authoritative + survivor op3.
    const expectedBinding = new YjsSceneBinding({ branchId });
    expectedBinding.replaceWithRemoteState(authoritativeUpdate);
    expectedBinding.applyRemoteUpdate(opFrames[3]!.updateBytes);
    const expectedIds = expectedBinding.getNodesSnapshot().map((n) => n.id).sort();
    expect(expectedIds).toEqual(
      ["node/base-0", addedIds[1]!, addedIds[3]!].sort()
    );
    expectedBinding.destroy();

    // Hold the first reload's listPendingOps so it captures a stale queue snapshot.
    const originalList = OfflineSyncDb.prototype.listPendingOps;
    let intercepted = false;
    let staleQueueSnapshot: PendingOperationRecord[] | null = null;
    let releaseStaleReload!: () => void;
    const releaseGate = new Promise<void>((resolve) => {
      releaseStaleReload = resolve;
    });
    vi.spyOn(OfflineSyncDb.prototype, "listPendingOps").mockImplementation(async function (
      this: OfflineSyncDb,
      branchIdArg?: string
    ) {
      if (!intercepted) {
        intercepted = true;
        staleQueueSnapshot = await originalList.call(this, branchIdArg);
        await releaseGate;
        return staleQueueSnapshot;
      }
      return originalList.call(this, branchIdArg);
    });

    let headerId = 2000n;
    const sendAck = (index: number, accepted: boolean, errorCode: string | null) => {
      headerId += 1n;
      ws.receiveFrame(
        encodeAckFrame(
          {
            acked_message_id: opFrames[index]!.messageId,
            client_op_id: dbOps[index]!.client_op_id,
            branch_sequence: accepted ? 11 : 0,
            accepted,
            error_code: errorCode,
          },
          headerId
        )
      );
    };

    // Reject op0 -> reload #1 starts and is held inside listPendingOps.
    sendAck(0, false, "ERR_STALE_FENCING_TOKEN");
    await waitForCondition(() => intercepted && staleQueueSnapshot !== null, "stale reload captured");
    expect(staleQueueSnapshot!.map((op) => op.client_op_id).sort()).toEqual(
      dbOps.map((op) => op.client_op_id).sort()
    );

    // While reload #1 is in flight, accept op1 and reject op2 -> newer reload #2 finishes.
    sendAck(1, true, null);
    sendAck(2, false, "ERR_PAYLOAD_HASH_MISMATCH");
    await waitForCondition(() => {
      const state = useSceneDocStore.getState();
      const ids = state.nodes.map((n) => n.id).sort();
      return (
        state.offlineOps.filter((op) => op.status !== "PENDING").length === 2 &&
        ids.length === expectedIds.length &&
        ids.every((id, i) => id === expectedIds[i])
      );
    }, "newer reload converged");
    await drainAsync(20);
    const sentBeforeRelease = ws.sent.length;

    // Release the stale reload: it must NOT apply or re-send op1/op2/op3 from its stale queue.
    releaseStaleReload();
    await drainAsync(30);

    const finalBinding = getActiveYjsBinding();
    expect(finalBinding.getNodesSnapshot().map((n) => n.id).sort()).toEqual(expectedIds);
    const finalState = useSceneDocStore.getState();
    expect(finalState.nodes.map((n) => n.id).sort()).toEqual(expectedIds);
    expect(finalState.nodes.some((n) => n.id === addedIds[2]!)).toBe(false);
    expect(finalState.nodes.some((n) => n.id === addedIds[0]!)).toBe(false);
    const framesAfterRelease = decodeSentCrdtFrames(ws).filter(
      (frame) => frame.sentIndex >= sentBeforeRelease
    );
    expect(framesAfterRelease.map((f) => f.clientOpId)).not.toContain(dbOps[2]!.client_op_id);
    expect(framesAfterRelease.map((f) => f.clientOpId)).not.toContain(dbOps[1]!.client_op_id);
    expect(framesAfterRelease.map((f) => f.clientOpId)).not.toContain(dbOps[0]!.client_op_id);
  });
});

// ---------------------------------------------------------------------------
// 4. Logout IndexedDB purge stress
// ---------------------------------------------------------------------------

describe("Wave 5 Sync Stress — Logout IDB Purge", () => {
  it("purges every tenant/branch store record and leaves zero cross-tenant residual reads", async () => {
    const suffix = crypto.randomUUID();
    const userA = makeUser(`w5-logout-a-${suffix}`, "Tenant A");
    const userB = makeUser(`w5-logout-b-${suffix}`, "Tenant B");
    const dbNameA = offlineDbNameForUser(userA.id);
    const dbNameB = offlineDbNameForUser(userB.id);
    expect(dbNameA).toBe(`${TESSERA_IDB_NAME}:${userA.id}`);
    expect(dbNameB).toBe(`${TESSERA_IDB_NAME}:${userB.id}`);

    const dbA = new OfflineSyncDb(undefined, userA.id);
    const dbBase = new OfflineSyncDb();
    const dbB = new OfflineSyncDb(undefined, userB.id);

    const branchIds = Array.from({ length: 8 }, (_, i) => `purge-branch-${suffix}-${i}`);
    const expectedOpIdsA = new Set<string>();
    const populateDb = async (
      db: OfflineSyncDb,
      branches: string[],
      opIds: Set<string>,
      tag: string
    ): Promise<void> => {
      for (const branchId of branches) {
        await db.saveLocalSnapshot({
          branch_id: branchId,
          snapshot_bytes: new Uint8Array([1, 2, 3, 4]),
          server_ack_cursor: 100,
          updated_at_ms: Date.now(),
        });
        await db.saveStateVector(branchId, new Uint8Array([5, 6, 7]));
        await Promise.all(
          Array.from({ length: 10 }, async (_, i) => {
            const op = await db.enqueuePendingOp({
              branch_id: branchId,
              node_uuid_path: `root/${tag}/node_${i}`,
              last_known_fencing_token: 40 + i,
              update_bytes: new Uint8Array([i, 1, 2, 3]),
            });
            opIds.add(op.client_op_id);
          })
        );
        await Promise.all(
          Array.from({ length: 4 }, async (_, i) => {
            await db.saveDraftAnnotation({
              draft_id: `${tag}-${branchId}-draft-${i}`,
              branch_id: branchId,
              asset_version_id: `av-${i}`,
              title: `Draft ${tag} ${i}`,
              body: "offline annotation",
              severity: i % 2 === 0 ? "MINOR" : "BLOCKER",
              position: [i, 0, 0],
              normal: [0, 1, 0],
              created_at_ms: Date.now(),
            });
          })
        );
      }
      // Also enqueue terminal tombstones so every status is exercised.
      const terminalTarget = branches[0]!;
      const terminal = await db.enqueuePendingOp({
        branch_id: terminalTarget,
        node_uuid_path: `root/${tag}/rolled_back`,
        last_known_fencing_token: 1,
        update_bytes: new Uint8Array([9, 9]),
      });
      await db.markPendingOpRolledBack(
        terminal.client_op_id,
        "ROLLED_BACK",
        "ERR_STALE_FENCING_TOKEN test seed"
      );
      opIds.add(terminal.client_op_id);
    };

    await populateDb(dbA, branchIds, expectedOpIdsA, "tenantA");
    await populateDb(dbBase, [branchIds[0]!], new Set<string>(), "base");
    const bOp = await dbB.enqueuePendingOp({
      branch_id: `branch-b-${suffix}`,
      node_uuid_path: "root/tenantB/only",
      last_known_fencing_token: 9,
      update_bytes: new Uint8Array([7, 7, 7]),
    });
    await dbB.saveDraftAnnotation({
      draft_id: `tenantB-draft-${suffix}`,
      branch_id: `branch-b-${suffix}`,
      asset_version_id: "av-b",
      title: "Tenant B draft",
      body: "must survive tenant A logout",
      severity: "INFO",
      position: [0, 0, 0],
      normal: [0, 1, 0],
      created_at_ms: Date.now(),
    });
    await drainAsync(5);

    // Confirm tenant A / base are populated before logout.
    expect(await dbA.listPendingOps()).toHaveLength(8 * 10 + 1);
    expect(await dbA.listDraftAnnotations()).toHaveLength(8 * 4);
    expect(await countRawStoreRecords(dbNameA)).toMatchObject({
      [STORE_LOCAL_SNAPSHOTS]: 8,
      [STORE_STATE_VECTORS]: 8,
      [STORE_PENDING_OPS]: 81,
      [STORE_DRAFT_ANNOTATIONS]: 32,
    });
    expect(await countRawStoreRecords(TESSERA_IDB_NAME)).toMatchObject({
      [STORE_LOCAL_SNAPSHOTS]: 1,
      [STORE_PENDING_OPS]: 11,
    });

    useAuthStore.setState({ connectionMode: "LIVE_BACKEND", currentUser: userA });
    vi.spyOn(apiClient, "logoutSession").mockResolvedValue({ revoked: true } as never);
    const clearSpy = vi.spyOn(OfflineSyncDb.prototype, "clearAll");

    // Trigger the real logout path; resetForLogout fires clearAll promises.
    useAuthStore.getState().logoutAccount();
    const clearPromises = clearSpy.mock.results
      .map((r) => r.value)
      .filter((v): v is Promise<void> => v instanceof Promise);
    expect(clearSpy.mock.calls.length).toBeGreaterThanOrEqual(2);
    const clearedNames = new Set(
      clearSpy.mock.instances.map((instance) => (instance as OfflineSyncDb).dbName)
    );
    expect(clearedNames.has(TESSERA_IDB_NAME)).toBe(true);
    expect(clearedNames.has(dbNameA)).toBe(true);
    await Promise.all(clearPromises);
    await flushMicrotasks();

    // Auth state cleared and every tenant/base store is 100% empty.
    const authAfter = useAuthStore.getState();
    expect(authAfter.currentUser).toBeNull();
    expect(authAfter.connectionMode).toBe("DEMO_OFFLINE");
    expect(await dbA.listPendingOps()).toHaveLength(0);
    expect(await dbA.listDraftAnnotations()).toHaveLength(0);
    expect((await dbA.getStateVector(branchIds[0]!)).byteLength).toBe(0);
    expect(await dbA.getLocalSnapshot(branchIds[0]!)).toBeUndefined();
    for (const branchId of branchIds) {
      expect(await dbA.getLocalSnapshot(branchId)).toBeUndefined();
      expect((await dbA.getStateVector(branchId)).byteLength).toBe(0);
    }
    expect(await countRawStoreRecords(dbNameA)).toEqual({
      [STORE_LOCAL_SNAPSHOTS]: 0,
      [STORE_STATE_VECTORS]: 0,
      [STORE_PENDING_OPS]: 0,
      [STORE_DRAFT_ANNOTATIONS]: 0,
    });
    expect(await countRawStoreRecords(TESSERA_IDB_NAME)).toEqual({
      [STORE_LOCAL_SNAPSHOTS]: 0,
      [STORE_STATE_VECTORS]: 0,
      [STORE_PENDING_OPS]: 0,
      [STORE_DRAFT_ANNOTATIONS]: 0,
    });

    // Zero cross-tenant residual reads: tenant B only sees its own records.
    const bOps = await dbB.listPendingOps();
    expect(bOps.map((op) => op.client_op_id)).toEqual([bOp.client_op_id]);
    expect(bOps.some((op) => expectedOpIdsA.has(op.client_op_id))).toBe(false);
    const bDrafts = await dbB.listDraftAnnotations();
    expect(bDrafts).toHaveLength(1);
    expect(bDrafts[0]?.title).toBe("Tenant B draft");
    expect(await dbB.listPendingOps(branchIds[0]!)).toHaveLength(0);

    // A fresh tenant-scoped read for another account after logout starts empty.
    const userC = makeUser(`w5-logout-c-${suffix}`, "Tenant C");
    const dbC = new OfflineSyncDb(undefined, userC.id);
    expect(await dbC.listPendingOps()).toHaveLength(0);
    expect(await dbC.listDraftAnnotations()).toHaveLength(0);
    expect(await dbC.getStateVector(branchIds[0]!)).toHaveLength(0);

    // Repeated logout/purge stress remains idempotent.
    useAuthStore.getState().logoutAccount();
    const secondClears = clearSpy.mock.results
      .map((r) => r.value)
      .filter((v): v is Promise<void> => v instanceof Promise);
    await Promise.all(secondClears);
    expect(await countRawStoreRecords(dbNameA)).toEqual({
      [STORE_LOCAL_SNAPSHOTS]: 0,
      [STORE_STATE_VECTORS]: 0,
      [STORE_PENDING_OPS]: 0,
      [STORE_DRAFT_ANNOTATIONS]: 0,
    });
  });
});
