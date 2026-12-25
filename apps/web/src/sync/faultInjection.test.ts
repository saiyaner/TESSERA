import "fake-indexeddb/auto";
import * as Y from "yjs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { apiClient, ApiClientError } from "../api/client";
import type { UserAccount } from "../sandbox/types";
import { useAuthStore } from "../store/useAuthStore";
import { useGovernanceStore } from "../store/useGovernanceStore";
import { getActiveYjsBinding, useSceneDocStore } from "../store/useSceneDocStore";
import type {
  BranchSnapshotResponse,
  CompletedPartEtag,
  FrameAck,
  InitiateUploadResponse,
  OrganizationDto,
  SceneDto,
  WorkspaceDto,
  WsEvent,
} from "../types/protocol";
import { decodeBinaryFrame, encodeBinaryFrame } from "./binaryFrame";
import {
  OfflineSyncDb,
  offlineDbNameForUser,
  STORE_DRAFT_ANNOTATIONS,
  STORE_LOCAL_SNAPSHOTS,
  STORE_PENDING_OPS,
  STORE_STATE_VECTORS,
  type PendingOperationRecord,
} from "./indexedDb";
import { base64ToUint8, uint8ToBase64 } from "./wsClient";
import {
  DEFAULT_MATERIAL,
  DEFAULT_PRIMITIVE_PARAMS,
  YjsSceneBinding,
  type SceneNodeData,
} from "./yjsSceneBinding";

// ---------------------------------------------------------------------------
// Deterministic infrastructure
// ---------------------------------------------------------------------------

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

function jsonResponse(
  body: unknown,
  status = 200,
  headers: Record<string, string> = {}
): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

function makeUser(id: string, displayName = "M11 Fault Tester"): UserAccount {
  return {
    id,
    displayName,
    email: `${id}@example.test`,
    orgId: "org-m11",
    orgName: "M11 Org",
    role: "ORG_OWNER",
    mfaEnabled: false,
    avatarColor: "#F2542D",
    initials: "MF",
    createdAt: "2026-01-01T00:00:00.000Z",
  };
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

function buildSnapshot(
  branchId: string,
  nodes: SceneNodeData[],
  seq: number
): { snapshot: BranchSnapshotResponse; update: Uint8Array } {
  const binding = new YjsSceneBinding({ branchId });
  binding.seedNodes(nodes);
  const update = binding.encodeFullStateV1();
  binding.destroy();
  return {
    update,
    snapshot: {
      branch_id: branchId,
      head_snapshot_id: `snap-${branchId}-${seq}`,
      branch_sequence: seq,
      state_update_b64: uint8ToBase64(update),
      active_locks: [],
    },
  };
}

function encodeEventFrame(messageType: WsEvent["event"], event: WsEvent): Uint8Array {
  return encodeBinaryFrame({
    flags: 0x01,
    messageType,
    messageId: 1n,
    correlationId: 0n,
    branchSequence: 0n,
    payload: new TextEncoder().encode(JSON.stringify(event)),
  });
}

function encodeAckFrame(ack: FrameAck, headerMessageId: bigint): Uint8Array {
  return encodeBinaryFrame({
    flags: 0x01,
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

function setLiveAuth(
  user: UserAccount,
  token: string,
  overrides: Partial<{
    organizations: OrganizationDto[];
    workspaces: WorkspaceDto[];
    activeOrgId: string;
    activeWorkspaceId: string;
  }> = {}
): void {
  useAuthStore.setState({
    connectionMode: "LIVE_BACKEND",
    isDemoSandbox: false,
    currentUser: user,
    organizations: overrides.organizations ?? [],
    workspaces: overrides.workspaces ?? [],
    activeOrgId: overrides.activeOrgId ?? user.orgId,
    activeWorkspaceId: overrides.activeWorkspaceId ?? "",
    sessions: [],
    mfaVerified: true,
    totpEnrolled: false,
    mfaEnrollUri: null,
    toastMessage: null,
  });
  apiClient.setAccessToken(token);
}

async function resetStoreState(): Promise<void> {
  const clears: Promise<void>[] = [];
  const originalClearAll = OfflineSyncDb.prototype.clearAll;
  const clearSpy = vi
    .spyOn(OfflineSyncDb.prototype, "clearAll")
    .mockImplementation(function (this: OfflineSyncDb) {
      const promise = originalClearAll.call(this);
      clears.push(promise);
      return promise;
    });
  try {
    useSceneDocStore.getState().resetForLogout();
  } finally {
    clearSpy.mockRestore();
  }
  await Promise.allSettled(clears);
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

beforeEach(() => {
  FakeWebSocket.reset();
  vi.stubGlobal("WebSocket", FakeWebSocket as unknown as typeof WebSocket);
});

afterEach(async () => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  await resetStoreState();
  FakeWebSocket.reset();
});

// ---------------------------------------------------------------------------
// 1. Network Drop Mid-Multipart Upload
// ---------------------------------------------------------------------------

async function runMultipartUpload(
  branchId: string,
  chunks: Uint8Array[],
  options: { signal?: AbortSignal; maxAttempts?: number } = {}
): Promise<CompletedPartEtag[]> {
  const init = await apiClient.initiateUpload(branchId, {
    original_filename: "fault-injection.glb",
    expected_size_bytes: chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0),
    expected_sha256: "0".repeat(64),
    part_size_bytes: chunks[0]?.byteLength ?? 1,
  });
  const completed: CompletedPartEtag[] = [];
  for (const part of init.parts) {
    const chunk = chunks[part.part_number - 1];
    if (!chunk) throw new Error(`missing chunk for part ${part.part_number}`);
    const etag = await apiClient.uploadPresignedPart(part.put_url, chunk, options);
    completed.push({ part_number: part.part_number, etag });
  }
  await apiClient.completeUpload(init.session_id, { parts: completed });
  return completed;
}

describe("Fault Injection 1 — Network Drop Mid-Multipart Upload", () => {
  const branchId = "branch-m11-multipart";
  const sessionId = "upload-m11-session";
  const parts = [
    { part_number: 1, put_url: "https://s3.fault.test/part-1" },
    { part_number: 2, put_url: "https://s3.fault.test/part-2" },
    { part_number: 3, put_url: "https://s3.fault.test/part-3" },
  ];
  const chunks = [
    new Uint8Array([1, 2, 3]),
    new Uint8Array([4, 5, 6]),
    new Uint8Array([7, 8, 9]),
  ];
  const initiateBody: InitiateUploadResponse = {
    session_id: sessionId,
    s3_multipart_upload_id: "s3-mp-m11",
    raw_storage_key: "raw/m11.glb",
    part_size_bytes: 3,
    parts,
    expires_at: "2030-01-01T00:00:00.000Z",
  };

  it("503 on part 2 of 3 retries at most 3 times, cancels retry bodies, propagates error, and never completes", async () => {
    enableFakeTimers();
    const calls: Array<{ url: string; method: string }> = [];
    let part2Cancelled = 0;
    const fetchMock = vi.fn(
      async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url = String(input);
        const method = init?.method ?? "GET";
        calls.push({ url, method });
        if (url.endsWith(`/branches/${branchId}/uploads/initiate`)) {
          expect(method).toBe("POST");
          return jsonResponse(initiateBody);
        }
        if (url === parts[0]!.put_url) {
          return new Response(null, { status: 200, headers: { ETag: '"etag-part-1"' } });
        }
        if (url === parts[1]!.put_url) {
          const stream = new ReadableStream<Uint8Array>({
            cancel() {
              part2Cancelled += 1;
            },
          });
          return new Response(stream, { status: 503 });
        }
        throw new Error(`Unexpected fetch ${method} ${url}`);
      }
    );
    vi.stubGlobal("fetch", fetchMock);
    const completeSpy = vi.spyOn(apiClient, "completeUpload");

    const uploadPromise = runMultipartUpload(branchId, chunks);
    const outcomePromise = uploadPromise.then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => ({ ok: false as const, error })
    );

    await waitForCondition(
      () => calls.filter((call) => call.url === parts[1]!.put_url).length === 1,
      "part 2 attempt 1"
    );
    await vi.advanceTimersByTimeAsync(100);
    await waitForCondition(
      () => calls.filter((call) => call.url === parts[1]!.put_url).length === 2,
      "part 2 attempt 2"
    );
    await vi.advanceTimersByTimeAsync(200);

    const outcome = await outcomePromise;
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.error).toBeInstanceOf(ApiClientError);
    expect(outcome.error).toMatchObject({
      status: 503,
      code: "ERR_S3_PART_UPLOAD_FAILED",
      isNetworkError: false,
    });

    const part2Calls = calls.filter((call) => call.url === parts[1]!.put_url);
    expect(part2Calls).toHaveLength(3);
    expect(part2Cancelled).toBe(2);
    expect(calls.filter((call) => call.url === parts[2]!.put_url)).toHaveLength(0);
    expect(calls.some((call) => call.url.endsWith("/complete"))).toBe(false);
    expect(completeSpy).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("network drop on part 2 of 3 rejects with ERR_S3_PART_UPLOAD_FAILED, aborts work, and never completes", async () => {
    enableFakeTimers();
    const calls: string[] = [];
    let part2Attempts = 0;
    const fetchMock = vi.fn(
      async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url = String(input);
        calls.push(url);
        if (url.endsWith(`/branches/${branchId}/uploads/initiate`)) {
          return jsonResponse(initiateBody);
        }
        if (url === parts[0]!.put_url) {
          return new Response(null, { status: 200, headers: { ETag: '"etag-part-1"' } });
        }
        if (url === parts[1]!.put_url) {
          part2Attempts += 1;
          expect(init?.signal).toBeInstanceOf(AbortSignal);
          throw new TypeError("network error: socket hang up");
        }
        throw new Error(`Unexpected fetch ${url}`);
      }
    );
    vi.stubGlobal("fetch", fetchMock);
    const completeSpy = vi.spyOn(apiClient, "completeUpload");

    await expect(
      runMultipartUpload(branchId, chunks, { maxAttempts: 1 })
    ).rejects.toMatchObject({
      name: "ApiClientError",
      status: 0,
      code: "ERR_S3_PART_UPLOAD_FAILED",
      isNetworkError: true,
      message: "network error: socket hang up",
    });

    expect(part2Attempts).toBe(1);
    expect(calls.filter((url) => url === parts[1]!.put_url)).toHaveLength(1);
    expect(calls).not.toContain(parts[2]!.put_url);
    expect(calls.some((url) => url.endsWith("/complete"))).toBe(false);
    expect(completeSpy).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("external abort during part 2 cancels in-flight fetch, removes abort listener, clears timers, and never completes", async () => {
    enableFakeTimers();
    const controller = new AbortController();
    const addSpy = vi.spyOn(controller.signal, "addEventListener");
    const removeSpy = vi.spyOn(controller.signal, "removeEventListener");
    let part2Signal: AbortSignal | undefined;
    let notifyPart2Started!: () => void;
    const part2Started = new Promise<void>((resolve) => {
      notifyPart2Started = resolve;
    });
    const calls: string[] = [];
    const fetchMock = vi.fn(
      (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url = String(input);
        calls.push(url);
        if (url.endsWith(`/branches/${branchId}/uploads/initiate`)) {
          return Promise.resolve(jsonResponse(initiateBody));
        }
        if (url === parts[0]!.put_url) {
          return Promise.resolve(
            new Response(null, { status: 200, headers: { ETag: '"etag-part-1"' } })
          );
        }
        if (url === parts[1]!.put_url) {
          part2Signal = init?.signal ?? undefined;
          notifyPart2Started();
          return new Promise<Response>((_resolve, reject) => {
            part2Signal?.addEventListener(
              "abort",
              () =>
                reject(new DOMException("The operation was aborted.", "AbortError")),
              { once: true }
            );
          });
        }
        return Promise.reject(new Error(`Unexpected fetch ${url}`));
      }
    );
    vi.stubGlobal("fetch", fetchMock);
    const completeSpy = vi.spyOn(apiClient, "completeUpload");

    const uploadPromise = runMultipartUpload(branchId, chunks, {
      signal: controller.signal,
    });
    const outcomePromise = uploadPromise.then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => ({ ok: false as const, error })
    );

    await part2Started;
    expect(part2Signal?.aborted).toBe(false);
    controller.abort();

    const outcome = await outcomePromise;
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.error).toBeInstanceOf(ApiClientError);
    expect(outcome.error).toMatchObject({
      status: 0,
      code: "ERR_UPLOAD_ABORTED",
      isNetworkError: true,
    });

    expect(part2Signal?.aborted).toBe(true);
    expect(calls.filter((url) => url === parts[1]!.put_url)).toHaveLength(1);
    expect(calls).not.toContain(parts[2]!.put_url);
    expect(calls.some((url) => url.endsWith("/complete"))).toBe(false);
    expect(completeSpy).not.toHaveBeenCalled();

    const abortAdds = addSpy.mock.calls.filter(([type]) => type === "abort");
    const part2AbortListener = abortAdds[abortAdds.length - 1]?.[1];
    expect(part2AbortListener).toBeTypeOf("function");
    expect(
      removeSpy.mock.calls.some(
        ([type, listener]) => type === "abort" && listener === part2AbortListener
      )
    ).toBe(true);
    expect(removeSpy.mock.calls.length).toBe(abortAdds.length);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("60s timeout on part 2 aborts fetch, rejects with ERR_S3_PART_UPLOAD_TIMEOUT, clears timers, and never completes", async () => {
    enableFakeTimers();
    let part2Signal: AbortSignal | undefined;
    let notifyPart2Started!: () => void;
    const part2Started = new Promise<void>((resolve) => {
      notifyPart2Started = resolve;
    });
    const calls: string[] = [];
    const fetchMock = vi.fn(
      (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url = String(input);
        calls.push(url);
        if (url.endsWith(`/branches/${branchId}/uploads/initiate`)) {
          return Promise.resolve(jsonResponse(initiateBody));
        }
        if (url === parts[0]!.put_url) {
          return Promise.resolve(
            new Response(null, { status: 200, headers: { ETag: '"etag-part-1"' } })
          );
        }
        if (url === parts[1]!.put_url) {
          part2Signal = init?.signal ?? undefined;
          notifyPart2Started();
          return new Promise<Response>((_resolve, reject) => {
            part2Signal?.addEventListener(
              "abort",
              () =>
                reject(new DOMException("The operation was aborted.", "AbortError")),
              { once: true }
            );
          });
        }
        return Promise.reject(new Error(`Unexpected fetch ${url}`));
      }
    );
    vi.stubGlobal("fetch", fetchMock);
    const completeSpy = vi.spyOn(apiClient, "completeUpload");

    const uploadPromise = runMultipartUpload(branchId, chunks, { maxAttempts: 1 });
    const outcomePromise = uploadPromise.then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => ({ ok: false as const, error })
    );

    await part2Started;
    expect(part2Signal?.aborted).toBe(false);
    expect(vi.getTimerCount()).toBe(1);
    await vi.advanceTimersByTimeAsync(60_000);

    const outcome = await outcomePromise;
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.error).toBeInstanceOf(ApiClientError);
    expect(outcome.error).toMatchObject({
      status: 0,
      code: "ERR_S3_PART_UPLOAD_TIMEOUT",
      isNetworkError: true,
    });
    expect((outcome.error as ApiClientError).message).toContain("timed out after 60s");

    expect(part2Signal?.aborted).toBe(true);
    expect(calls.filter((url) => url === parts[1]!.put_url)).toHaveLength(1);
    expect(calls).not.toContain(parts[2]!.put_url);
    expect(calls.some((url) => url.endsWith("/complete"))).toBe(false);
    expect(completeSpy).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// 2. 401 Refresh Thundering Herd
// ---------------------------------------------------------------------------

describe("Fault Injection 2 — 401 Refresh Thundering Herd", () => {
  it("coalesces 12 simultaneous 401s into one /auth/refresh and retries all callers with the fresh token", async () => {
    vi.stubGlobal("BroadcastChannel", undefined);
    const user = makeUser(`m11-refresh-${crypto.randomUUID()}`);
    setLiveAuth(user, "stale-token");

    const refreshGate = createDeferred<Response>();
    let refreshCalls = 0;
    const apiCalls: Array<{ url: string; auth: string | null }> = [];
    const fetchMock = vi.fn(
      (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url = String(input);
        const auth = new Headers(init?.headers).get("Authorization");
        if (url.endsWith("/auth/refresh")) {
          refreshCalls += 1;
          return refreshGate.promise;
        }
        apiCalls.push({ url, auth });
        if (auth === "Bearer fresh-token") {
          return Promise.resolve(jsonResponse([{ id: "scene-fresh", name: "Fresh" }]));
        }
        return Promise.resolve(
          jsonResponse({ code: "ERR_UNAUTHORIZED", message: "access token expired" }, 401)
        );
      }
    );
    vi.stubGlobal("fetch", fetchMock);

    const herd = Promise.allSettled(
      Array.from({ length: 12 }, (_, i) => apiClient.listScenes(`ws-${i}`))
    );
    await waitForCondition(
      () => apiCalls.length === 12 && refreshCalls >= 1,
      "12 initial 401 callers parked on refresh"
    );
    await drainAsync(4);
    expect(refreshCalls).toBe(1);
    expect(apiCalls).toHaveLength(12);
    expect(apiCalls.every((call) => call.auth === "Bearer stale-token")).toBe(true);

    refreshGate.resolve(
      jsonResponse({ access_token: "fresh-token", expires_in_seconds: 900 })
    );
    const results = await herd;

    expect(results.every((result) => result.status === "fulfilled")).toBe(true);
    const fulfilled = results.filter(
      (result): result is PromiseFulfilledResult<SceneDto[]> =>
        result.status === "fulfilled"
    );
    expect(fulfilled).toHaveLength(12);
    expect(fulfilled.every((result) => result.value[0]?.id === "scene-fresh")).toBe(true);

    expect(refreshCalls).toBe(1);
    expect(
      fetchMock.mock.calls.filter(([input]) => String(input).endsWith("/auth/refresh"))
    ).toHaveLength(1);
    expect(apiCalls).toHaveLength(24);
    expect(apiCalls.filter((call) => call.auth === "Bearer stale-token")).toHaveLength(12);
    expect(apiCalls.filter((call) => call.auth === "Bearer fresh-token")).toHaveLength(12);
    expect(apiClient.getAccessToken()).toBe("fresh-token");
    expect(useAuthStore.getState().connectionMode).toBe("LIVE_BACKEND");
  });

  it.each([401, 403] as const)(
    "fails all 12 concurrent callers cleanly and triggers logout/tenant purge when refresh returns %i",
    async (refreshStatus) => {
      vi.stubGlobal("BroadcastChannel", undefined);
      const suffix = crypto.randomUUID();
      const user = makeUser(`m11-authlost-${refreshStatus}-${suffix}`, "Auth Lost User");
      setLiveAuth(user, "stale-token");

      const dbNameA = offlineDbNameForUser(user.id);
      const userDb = new OfflineSyncDb(undefined, user.id);
      await userDb.enqueuePendingOp({
        branch_id: "branch-auth-lost",
        node_uuid_path: "root/tenant-secret/node",
        last_known_fencing_token: 7,
        update_bytes: new Uint8Array([1, 2, 3]),
      });
      await userDb.saveDraftAnnotation({
        draft_id: `draft-authlost-${suffix}`,
        branch_id: "branch-auth-lost",
        asset_version_id: "av-auth-lost",
        title: "Tenant secret draft",
        body: "must purge on auth loss",
        severity: "MINOR",
        position: [0, 0, 0],
        normal: [0, 1, 0],
        created_at_ms: Date.now(),
      });

      let refreshCalls = 0;
      const endpointCalls: Array<{ url: string; auth: string | null }> = [];
      const fetchMock = vi.fn(
        (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
          const url = String(input);
          const auth = new Headers(init?.headers).get("Authorization");
          if (url.endsWith("/auth/refresh")) {
            refreshCalls += 1;
            return Promise.resolve(
              jsonResponse(
                {
                  code: "ERR_REFRESH_REJECTED",
                  message: `refresh rejected with ${refreshStatus}`,
                },
                refreshStatus
              )
            );
          }
          endpointCalls.push({ url, auth });
          return Promise.resolve(
            jsonResponse({ code: "ERR_UNAUTHORIZED", message: "access token expired" }, 401)
          );
        }
      );
      vi.stubGlobal("fetch", fetchMock);

      const originalClearAll = OfflineSyncDb.prototype.clearAll;
      const clearPromises: Promise<void>[] = [];
      vi.spyOn(OfflineSyncDb.prototype, "clearAll").mockImplementation(function (
        this: OfflineSyncDb
      ) {
        const promise = originalClearAll.call(this);
        clearPromises.push(promise);
        return promise;
      });

      const results = await Promise.allSettled(
        Array.from({ length: 12 }, () => apiClient.listScenes())
      );
      for (const result of results) {
        expect(result.status).toBe("rejected");
        if (result.status !== "rejected") continue;
        expect(result.reason).toBeInstanceOf(ApiClientError);
        expect(result.reason).toMatchObject({
          status: 401,
          code: "ERR_UNAUTHORIZED",
          message: "access token expired",
        });
      }

      expect(refreshCalls).toBe(1);
      expect(
        fetchMock.mock.calls.filter(([input]) => String(input).endsWith("/auth/refresh"))
      ).toHaveLength(1);
      expect(endpointCalls).toHaveLength(12);
      expect(endpointCalls.every((call) => call.auth === "Bearer stale-token")).toBe(true);
      expect(apiClient.getAccessToken()).toBeNull();

      const authAfter = useAuthStore.getState();
      expect(authAfter.connectionMode).toBe("DEMO_OFFLINE");
      expect(authAfter.currentUser).toBeNull();
      expect(authAfter.organizations).toEqual([]);
      expect(authAfter.toastMessage).toMatch(/Sesi berakhir/i);

      const sceneAfter = useSceneDocStore.getState();
      expect(sceneAfter.liveWsState).toBe("DISCONNECTED");
      expect(sceneAfter.nodes).toEqual([]);
      expect(sceneAfter.offlineOps).toEqual([]);

      expect(clearPromises.length).toBeGreaterThanOrEqual(1);
      await Promise.allSettled(clearPromises);
      expect(await countRawStoreRecords(dbNameA)).toEqual({
        [STORE_LOCAL_SNAPSHOTS]: 0,
        [STORE_STATE_VECTORS]: 0,
        [STORE_PENDING_OPS]: 0,
        [STORE_DRAFT_ANNOTATIONS]: 0,
      });
      expect(await userDb.listPendingOps()).toHaveLength(0);
      expect(await userDb.listDraftAnnotations()).toHaveLength(0);
    }
  );
});

// ---------------------------------------------------------------------------
// 3. IndexedDB onblocked & QuotaExceededError Fault Injection
// ---------------------------------------------------------------------------

interface FakeOpenRequest {
  onblocked: (() => void) | null;
  onsuccess: (() => void) | null;
  onerror: (() => void) | null;
  onupgradeneeded: (() => void) | null;
  result: unknown;
}

function makeFakeOpenRequest(): { request: FakeOpenRequest } {
  return {
    request: {
      onblocked: null,
      onsuccess: null,
      onerror: null,
      onupgradeneeded: null,
      result: undefined,
    },
  };
}

describe("Fault Injection 3 — IndexedDB onblocked & QuotaExceededError", () => {
  it("rejects a blocked open immediately and closes a late-opening connection on onsuccess", async () => {
    const db = new OfflineSyncDb(`tessera_m11_blocked_${crypto.randomUUID()}`);
    let captured: FakeOpenRequest | null = null;
    const openSpy = vi.spyOn(indexedDB, "open").mockImplementation((() => {
      const fake = makeFakeOpenRequest();
      captured = fake.request;
      return fake.request as unknown as IDBOpenDBRequest;
    }) as typeof indexedDB.open);

    try {
      const savePromise = db.saveLocalSnapshot({
        branch_id: "branch-blocked",
        snapshot_bytes: new Uint8Array([1, 2]),
        server_ack_cursor: 1,
        updated_at_ms: Date.now(),
      });
      const settled = savePromise.then(
        () => ({ ok: true as const }),
        (error: unknown) => ({ ok: false as const, error })
      );
      expect(captured).not.toBeNull();
      captured!.onblocked?.();

      const blockedOutcome = await settled;
      expect(blockedOutcome.ok).toBe(false);
      if (blockedOutcome.ok) return;
      expect(blockedOutcome.error).toBeInstanceOf(Error);
      expect((blockedOutcome.error as Error).message).toMatch(
        /blocked by another connection/i
      );

      // A late success after rejection must close the abandoned handle, not resolve.
      const close = vi.fn();
      captured!.result = { close } as unknown as IDBDatabase;
      captured!.onsuccess?.();
      expect(close).toHaveBeenCalledTimes(1);
      expect((await settled).ok).toBe(false);
    } finally {
      openSpy.mockRestore();
    }
  });

  it("rejects deleteDatabase when the IDB delete request emits onblocked", async () => {
    const db = new OfflineSyncDb(`tessera_m11_blocked_delete_${crypto.randomUUID()}`);
    let captured: FakeOpenRequest | null = null;
    const deleteSpy = vi.spyOn(indexedDB, "deleteDatabase").mockImplementation((() => {
      const fake = makeFakeOpenRequest();
      captured = fake.request;
      return fake.request as unknown as IDBOpenDBRequest;
    }) as typeof indexedDB.deleteDatabase);

    try {
      const deletePromise = db.deleteDatabase();
      const settled = deletePromise.then(
        () => ({ ok: true as const }),
        (error: unknown) => ({ ok: false as const, error })
      );
      expect(captured).not.toBeNull();
      captured!.onblocked?.();

      const outcome = await settled;
      expect(outcome.ok).toBe(false);
      if (outcome.ok) return;
      expect((outcome.error as Error).message).toMatch(/blocked by an open connection/i);
    } finally {
      deleteSpy.mockRestore();
    }
  });

  it("propagates QuotaExceededError from IDB put while preserving already-persisted ops", async () => {
    const db = new OfflineSyncDb(`tessera_m11_quota_${crypto.randomUUID()}`);
    const branchId = "branch-quota-lowlevel";
    const first = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/quota/existing",
      last_known_fencing_token: 0,
      update_bytes: new Uint8Array([1, 2, 3]),
    });

    const putSpy = vi.spyOn(IDBObjectStore.prototype, "put").mockImplementation(() => {
      throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
    });
    try {
      await expect(
        db.enqueuePendingOp({
          branch_id: branchId,
          node_uuid_path: "root/quota/new",
          last_known_fencing_token: 0,
          update_bytes: new Uint8Array([4, 5, 6]),
        })
      ).rejects.toMatchObject({ name: "QuotaExceededError" });
    } finally {
      putSpy.mockRestore();
    }

    const ops = await db.listPendingOps(branchId);
    expect(ops.map((op) => op.client_op_id)).toEqual([first.client_op_id]);

    const recovered = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/quota/recovered",
      last_known_fencing_token: 0,
      update_bytes: new Uint8Array([7, 8, 9]),
    });
    expect((await db.listPendingOps(branchId)).map((op) => op.client_op_id).sort()).toEqual(
      [first.client_op_id, recovered.client_op_id].sort()
    );
  });

  it("survives QuotaExceededError during offline op persistence without crashing sync or losing in-memory scene state", async () => {
    enableFakeTimers();
    const user = makeUser(`m11-quota-store-${crypto.randomUUID()}`);
    setLiveAuth(user, "quota-token");

    const branchId = "branch-quota-store";
    const baseNode = makeSceneNode("node/quota-base", "Quota Base", [0, 0, 0]);
    const { snapshot } = buildSnapshot(branchId, [baseNode], 4);
    vi.spyOn(apiClient, "getBranchSnapshot").mockResolvedValue(snapshot);
    vi.spyOn(apiClient, "issueWsTicket").mockResolvedValue({
      ticket: "quota-ticket",
      expires_in_seconds: 30,
    });

    const connectPromise = useSceneDocStore.getState().connectLiveBranchWs(branchId);
    await waitForCondition(() => FakeWebSocket.instances.length === 1, "quota ws created");
    const ws = FakeWebSocket.instances[0]!;
    ws.open();
    await connectPromise;
    await waitForCondition(
      () =>
        ws.sent.length > 0 &&
        decodeBinaryFrame(ws.sent[0]!).messageType === "ReplayFromSequence",
      "quota replay handshake"
    );
    await drainAsync(10);
    useGovernanceStore.setState({ activeBranchId: branchId });
    useSceneDocStore.getState().toggleOffline();
    expect(useSceneDocStore.getState().isOffline).toBe(true);

    const enqueueSpy = vi
      .spyOn(OfflineSyncDb.prototype, "enqueuePendingOp")
      .mockRejectedValueOnce(
        new DOMException(
          "QuotaExceededError: offline queue storage quota exceeded",
          "QuotaExceededError"
        )
      );

    expect(() =>
      useSceneDocStore.getState().updateNodePosition("node/quota-base", "X", 2.5)
    ).not.toThrow();
    await waitForCondition(
      () => useSceneDocStore.getState().offlineOps.length === 1,
      "quota-failed op surfaced in UI queue"
    );
    await drainAsync(6);

    const stateAfterQuota = useSceneDocStore.getState();
    expect(stateAfterQuota.liveWsState).toBe("CONNECTED");
    expect(stateAfterQuota.nodes.find((node) => node.id === "node/quota-base")?.position).toEqual(
      [2.5, 0, 0]
    );
    expect(
      getActiveYjsBinding()
        .getNodesSnapshot()
        .find((node) => node.id === "node/quota-base")?.transform.slice(0, 3)
    ).toEqual([2.5, 0, 0]);
    expect(stateAfterQuota.rollbackBanner).toBeNull();
    expect(stateAfterQuota.offlineOps).toHaveLength(1);
    expect(stateAfterQuota.offlineOps[0]?.status).toBe("PENDING");
    expect(stateAfterQuota.offlineOps[0]?.reason).toMatch(/QuotaExceededError/i);
    expect(useAuthStore.getState().toastMessage).toMatch(/IndexedDB/i);

    const userDb = new OfflineSyncDb(undefined, user.id);
    expect(await userDb.listPendingOps(branchId)).toHaveLength(0);
    expect(decodeSentCrdtFrames(ws)).toHaveLength(0);

    // Once quota pressure clears, the same client persists later edits normally.
    enqueueSpy.mockRestore();
    expect(() =>
      useSceneDocStore.getState().updateNodePosition("node/quota-base", "Y", 1)
    ).not.toThrow();
    await waitForCondition(
      () => useSceneDocStore.getState().offlineOps.length === 2,
      "recovered op surfaced in UI queue"
    );
    await waitForAsyncCondition(
      async () => (await userDb.listPendingOps(branchId)).length === 1,
      "recovered op persisted"
    );
    expect(useSceneDocStore.getState().nodes.find((node) => node.id === "node/quota-base")?.position).toEqual(
      [2.5, 1, 0]
    );
    expect(useSceneDocStore.getState().liveWsState).toBe("CONNECTED");
  });
});

// ---------------------------------------------------------------------------
// 4. Rapid Branch Switch + Selective Rollback + Org Switch / Logout Purge
// ---------------------------------------------------------------------------

describe("Fault Injection 4 — Rapid Branch Switch + Selective Rollback + Org Switch / Logout Purge", () => {
  it("keeps zero stale sockets/nodes after org switch and zero tenant records in IndexedDB after logout", async () => {
    enableFakeTimers();
    const suffix = crypto.randomUUID();
    const userA = makeUser(`m11-tenant-a-${suffix}`, "Tenant A Owner");
    const orgA = {
      id: `org-a-${suffix}`,
      name: "Tenant A Org",
      slug: `a-${suffix}`,
    } as unknown as OrganizationDto;
    const orgB = {
      id: `org-b-${suffix}`,
      name: "Tenant B Org",
      slug: `b-${suffix}`,
    } as unknown as OrganizationDto;
    const wsA = {
      id: `ws-a-${suffix}`,
      org_id: orgA.id,
      name: "Tenant A Workspace",
      slug: `ws-a-${suffix}`,
    } as unknown as WorkspaceDto;
    const wsB = {
      id: `ws-b-${suffix}`,
      org_id: orgB.id,
      name: "Tenant B Workspace",
      slug: `ws-b-${suffix}`,
    } as unknown as WorkspaceDto;
    setLiveAuth(userA, "tenant-a-token", {
      organizations: [orgA, orgB],
      workspaces: [wsA, wsB],
      activeOrgId: orgA.id,
      activeWorkspaceId: wsA.id,
    });

    const branches = Array.from({ length: 5 }, (_, i) => `branch-m11-${suffix}-${i}`);
    const finalBranch = branches[branches.length - 1]!;
    const snapshots = new Map<string, BranchSnapshotResponse>();
    const initialUpdates = new Map<string, Uint8Array>();
    branches.forEach((branchId, i) => {
      const nodes = [
        makeSceneNode(`node/${branchId}-keep`, `${branchId} Keep`, [1, 0, 0]),
        makeSceneNode(`node/${branchId}-reject`, `${branchId} Reject`, [2, 0, 0]),
      ];
      const { snapshot, update } = buildSnapshot(branchId, nodes, i + 1);
      snapshots.set(branchId, snapshot);
      initialUpdates.set(branchId, update);
    });

    vi.spyOn(apiClient, "getBranchSnapshot").mockImplementation(async (branchId) => {
      const snapshot = snapshots.get(branchId);
      if (!snapshot) throw new Error(`Missing snapshot for ${branchId}`);
      return snapshot;
    });
    let ticketCounter = 0;
    vi.spyOn(apiClient, "issueWsTicket").mockImplementation(async () => {
      ticketCounter += 1;
      return { ticket: `m11-ticket-${ticketCounter}`, expires_in_seconds: 30 };
    });

    const sockets: FakeWebSocket[] = [];
    for (let i = 0; i < branches.length; i += 1) {
      const branchId = branches[i]!;
      const connectPromise = useSceneDocStore.getState().connectLiveBranchWs(branchId);
      await waitForCondition(
        () => FakeWebSocket.instances.length === i + 1,
        `branch socket ${i} created`
      );
      const ws = FakeWebSocket.instances[i]!;
      sockets.push(ws);
      ws.open();
      await connectPromise;
      await drainAsync(6);

      expect(useSceneDocStore.getState().liveWsState).toBe("CONNECTED");
      expect(getActiveYjsBinding().getBranchId()).toBe(branchId);
      expect(useSceneDocStore.getState().nodes.map((node) => node.id).sort()).toEqual(
        [`node/${branchId}-keep`, `node/${branchId}-reject`].sort()
      );
      for (let j = 0; j < i; j += 1) {
        expect(sockets[j]!.readyState).toBe(FakeWebSocket.CLOSED);
        expect(sockets[j]!.closeCalls).toBeGreaterThanOrEqual(1);
      }
    }
    const wsFinal = sockets[sockets.length - 1]!;

    const userDb = new OfflineSyncDb(undefined, userA.id);
    const dbNameA = offlineDbNameForUser(userA.id);
    await userDb.saveDraftAnnotation({
      draft_id: `draft-m11-${suffix}`,
      branch_id: finalBranch,
      asset_version_id: "av-a",
      title: "Tenant A Draft",
      body: "must be purged on logout",
      severity: "MINOR",
      position: [0, 0, 0],
      normal: [0, 1, 0],
      created_at_ms: Date.now(),
    });
    useGovernanceStore.setState({ activeBranchId: finalBranch });
    const keepId = `node/${finalBranch}-keep`;
    const rejectId = `node/${finalBranch}-reject`;
    const expectedRejectPosition: [number, number, number] = [2, 0, 0];

    useSceneDocStore.getState().toggleOffline();
    expect(useSceneDocStore.getState().isOffline).toBe(true);
    useSceneDocStore.getState().setNodePosition(rejectId, [9, 9, 9]);
    const acceptedNewId = useSceneDocStore.getState().addPrimitive("box", {
      name: "Accepted Offline Node",
      position: [4, 0, 0],
    });
    await waitForCondition(
      () => useSceneDocStore.getState().offlineOps.length >= 2,
      "two offline edits queued in UI"
    );
    await waitForAsyncCondition(
      async () => (await userDb.listPendingOps(finalBranch)).length === 2,
      "two offline edits persisted"
    );
    await drainAsync(4);

    const pendingOps = await userDb.listPendingOps(finalBranch);
    expect(pendingOps.every((op) => op.status === "PENDING")).toBe(true);
    const rejectOp = pendingOps.find((op) => op.node_uuid_path === rejectId);
    const acceptOp = pendingOps.find((op) => op.node_uuid_path === acceptedNewId);
    if (!rejectOp || !acceptOp) {
      throw new Error("expected both rejected and accepted offline ops to be persisted");
    }

    // Authoritative server snapshot merges the committed CRDT stream (accepted op)
    // and server-authored compensating revert of the rejected op field so Yjs
    // causal dependencies stay intact.
    const serverDoc = new Y.Doc();
    Y.applyUpdate(serverDoc, initialUpdates.get(finalBranch)!);
    Y.applyUpdate(serverDoc, rejectOp.update_bytes);
    Y.applyUpdate(serverDoc, acceptOp.update_bytes);
    const serverRoot = serverDoc.getMap("scene");
    const serverNodes = serverRoot.get("nodes");
    if (!(serverNodes instanceof Y.Map)) throw new Error("missing server scene nodes map");
    serverDoc.transact(() => {
      const rejectedEntry = serverNodes.get(rejectId);
      if (!(rejectedEntry instanceof Y.Map)) {
        throw new Error("missing rejected node on server doc");
      }
      rejectedEntry.set("transform", [2, 0, 0, 0, 0, 0, 1, 1, 1]);
    });
    const authoritativeUpdate = Y.encodeStateAsUpdate(serverDoc);
    serverDoc.destroy();
    const rolledBackSeq = snapshots.get(finalBranch)!.branch_sequence + 1;
    snapshots.set(finalBranch, {
      ...snapshots.get(finalBranch)!,
      head_snapshot_id: `snap-rollback-${suffix}`,
      branch_sequence: rolledBackSeq,
      state_update_b64: uint8ToBase64(authoritativeUpdate),
    });

    useSceneDocStore.getState().flushOfflineQueue();
    await waitForCondition(
      () => decodeSentCrdtFrames(wsFinal).length >= 2,
      "offline ops flushed over final branch socket"
    );
    await drainAsync(4);
    expect(useSceneDocStore.getState().isOffline).toBe(false);
    const sentFrames = decodeSentCrdtFrames(wsFinal);
    const rejectFrame = sentFrames.find((frame) => frame.clientOpId === rejectOp.client_op_id);
    const acceptFrame = sentFrames.find((frame) => frame.clientOpId === acceptOp.client_op_id);
    if (!rejectFrame || !acceptFrame) {
      throw new Error("missing crdt frames for queued offline ops");
    }

    let ackHeaderId = 6000n;
    const sendAck = (
      frame: DecodedCrdtFrame,
      op: PendingOperationRecord,
      accepted: boolean,
      branchSequence: number,
      errorCode: string | null
    ): void => {
      ackHeaderId += 1n;
      wsFinal.receiveFrame(
        encodeAckFrame(
          {
            acked_message_id: frame.messageId,
            client_op_id: op.client_op_id,
            branch_sequence: branchSequence,
            accepted,
            error_code: errorCode,
          },
          ackHeaderId
        )
      );
    };

    sendAck(acceptFrame, acceptOp, true, rolledBackSeq, null);
    await waitForAsyncCondition(async () => {
      const ops = await userDb.listPendingOps(finalBranch);
      return ops.every((op) => op.client_op_id !== acceptOp.client_op_id);
    }, "accepted op reconciled out of IndexedDB");
    await waitForCondition(
      () =>
        useSceneDocStore
          .getState()
          .offlineOps.every((op) => op.clientOpId !== acceptOp.client_op_id),
      "accepted op removed from UI queue"
    );

    sendAck(rejectFrame, rejectOp, false, 0, "ERR_STALE_FENCING_TOKEN");
    await waitForCondition(() => {
      const state = useSceneDocStore.getState();
      if (state.rollbackBanner?.clientOpId !== rejectOp.client_op_id) return false;
      if (state.rollbackBanner.errorCode !== "ERR_STALE_FENCING_TOKEN") return false;
      const rejectedUi = state.offlineOps.find(
        (op) => op.clientOpId === rejectOp.client_op_id
      );
      if (rejectedUi?.status !== "ROLLED_BACK") return false;
      const expectedIds = [acceptedNewId, keepId, rejectId].sort();
      const ids = state.nodes.map((node) => node.id).sort();
      if (ids.length !== expectedIds.length) return false;
      if (ids.some((id, index) => id !== expectedIds[index])) return false;
      const rej = state.nodes.find((node) => node.id === rejectId);
      return Boolean(
        rej &&
          rej.position[0] === expectedRejectPosition[0] &&
          rej.position[1] === expectedRejectPosition[1] &&
          rej.position[2] === expectedRejectPosition[2]
      );
    }, "selective rollback reload converged");

    await waitForAsyncCondition(async () => {
      const ops = await userDb.listPendingOps(finalBranch);
      const terminalReject = ops.find((op) => op.client_op_id === rejectOp.client_op_id);
      return (
        terminalReject?.status === "ROLLED_BACK" &&
        terminalReject.rollback_reason?.includes("ERR_STALE_FENCING_TOKEN") === true &&
        ops.every((op) => op.client_op_id !== acceptOp.client_op_id)
      );
    }, "rollback tombstone persisted to IndexedDB");
    await drainAsync(8);

    const rolledBackBinding = getActiveYjsBinding();
    expect(rolledBackBinding.getBranchId()).toBe(finalBranch);
    const bindingNodes = rolledBackBinding.getNodesSnapshot();
    expect(bindingNodes.map((node) => node.id).sort()).toEqual(
      [acceptedNewId, keepId, rejectId].sort()
    );
    expect(
      bindingNodes.find((node) => node.id === rejectId)?.transform.slice(0, 3)
    ).toEqual(expectedRejectPosition);
    expect(
      bindingNodes.find((node) => node.id === keepId)?.transform.slice(0, 3)
    ).toEqual([1, 0, 0]);
    expect(rolledBackBinding.canUndo()).toBe(false);

    const stateAfterRollback = useSceneDocStore.getState();
    expect(stateAfterRollback.nodes.map((node) => node.id).sort()).toEqual(
      [acceptedNewId, keepId, rejectId].sort()
    );
    expect(stateAfterRollback.rollbackBanner?.clientOpId).toBe(rejectOp.client_op_id);
    expect(
      stateAfterRollback.offlineOps.filter((op) => op.status !== "PENDING")
    ).toHaveLength(1);
    expect(stateAfterRollback.liveWsState).toBe("CONNECTED");
    expect(await userDb.getServerAckCursor(finalBranch)).toBe(rolledBackSeq);

    await waitForAsyncCondition(async () => {
      const counts = await countRawStoreRecords(dbNameA);
      return (
        (counts[STORE_PENDING_OPS] ?? 0) >= 1 &&
        (counts[STORE_LOCAL_SNAPSHOTS] ?? 0) >= 1 &&
        (counts[STORE_STATE_VECTORS] ?? 0) >= 1 &&
        counts[STORE_DRAFT_ANNOTATIONS] === 1
      );
    }, "tenant A IndexedDB populated before switch/logout");

    // ---- Org switch -------------------------------------------------------
    vi.spyOn(apiClient, "listOrganizations").mockResolvedValue([orgB]);
    vi.spyOn(apiClient, "listWorkspaces").mockResolvedValue([wsB]);
    vi.spyOn(apiClient, "listScenes").mockResolvedValue([]);
    vi.spyOn(apiClient, "listBranches").mockResolvedValue([]);
    vi.spyOn(apiClient, "listAuditLogs").mockResolvedValue([]);
    vi.spyOn(apiClient, "listWorkspaceMembers").mockResolvedValue([]);
    vi.spyOn(apiClient, "listMergeRequests").mockResolvedValue([]);

    const orgSwitchResult = await useAuthStore.getState().setActiveOrg(orgB.id);
    expect(orgSwitchResult).toBeNull();
    await drainAsync(6);

    expect(useAuthStore.getState().activeOrgId).toBe(orgB.id);
    expect(useAuthStore.getState().activeWorkspaceId).toBe(wsB.id);
    const stateAfterOrgSwitch = useSceneDocStore.getState();
    expect(stateAfterOrgSwitch.liveWsState).toBe("DISCONNECTED");
    expect(stateAfterOrgSwitch.nodes).toEqual([]);
    expect(stateAfterOrgSwitch.offlineOps).toEqual([]);
    expect(stateAfterOrgSwitch.rollbackBanner).toBeNull();
    expect(stateAfterOrgSwitch.activeGlbUrl).toBeNull();

    const bindingAfterOrgSwitch = getActiveYjsBinding();
    expect(bindingAfterOrgSwitch).not.toBe(rolledBackBinding);
    expect(bindingAfterOrgSwitch.getBranchId()).toBe("");
    expect(bindingAfterOrgSwitch.getNodesSnapshot()).toHaveLength(0);

    for (const ws of sockets) {
      expect(ws.readyState).toBe(FakeWebSocket.CLOSED);
      expect(ws.closeCalls).toBeGreaterThanOrEqual(1);
    }
    // Late frames from the previous tenant's socket must never repopulate state.
    wsFinal.receiveFrame(
      encodeEventFrame("CrdtUpdate", {
        event: "CrdtUpdate",
        data: {
          branch_id: finalBranch,
          client_op_id: rejectOp.client_op_id,
          payload_hash: rejectOp.payload_hash,
          update_bytes: uint8ToBase64(rejectOp.update_bytes),
          lock_proofs: [],
        },
      })
    );
    await drainAsync(4);
    expect(useSceneDocStore.getState().nodes).toEqual([]);
    expect(getActiveYjsBinding().getNodesSnapshot()).toHaveLength(0);

    // Org switch must not clear offline records yet; logout is the purge point.
    const countsAfterOrgSwitch = await countRawStoreRecords(dbNameA);
    expect(countsAfterOrgSwitch[STORE_PENDING_OPS]).toBeGreaterThanOrEqual(1);
    expect(countsAfterOrgSwitch[STORE_DRAFT_ANNOTATIONS]).toBe(1);

    // ---- Logout -----------------------------------------------------------
    vi.spyOn(apiClient, "logoutSession").mockResolvedValue({ revoked: true } as never);
    const originalClearAll = OfflineSyncDb.prototype.clearAll;
    const clearedPromises: Promise<void>[] = [];
    const clearAllSpy = vi
      .spyOn(OfflineSyncDb.prototype, "clearAll")
      .mockImplementation(function (this: OfflineSyncDb) {
        const promise = originalClearAll.call(this);
        clearedPromises.push(promise);
        return promise;
      });

    useAuthStore.getState().logoutAccount();
    await Promise.allSettled(clearedPromises);
    await drainAsync(6);

    expect(clearAllSpy.mock.calls.length).toBeGreaterThanOrEqual(1);
    const clearedDbNames = new Set(
      clearAllSpy.mock.instances.map(
        (instance) => (instance as unknown as OfflineSyncDb).dbName
      )
    );
    expect(clearedDbNames.has(dbNameA)).toBe(true);

    const authAfterLogout = useAuthStore.getState();
    expect(authAfterLogout.currentUser).toBeNull();
    expect(authAfterLogout.connectionMode).toBe("DEMO_OFFLINE");
    expect(authAfterLogout.activeOrgId).toBe("");
    expect(authAfterLogout.organizations).toEqual([]);
    expect(apiClient.getAccessToken()).toBeNull();

    const sceneAfterLogout = useSceneDocStore.getState();
    expect(sceneAfterLogout.liveWsState).toBe("DISCONNECTED");
    expect(sceneAfterLogout.nodes).toEqual([]);
    expect(sceneAfterLogout.offlineOps).toEqual([]);
    expect(getActiveYjsBinding().getNodesSnapshot()).toHaveLength(0);
    expect(
      sockets.every(
        (ws) => ws.readyState === FakeWebSocket.CLOSED && ws.closeCalls >= 1
      )
    ).toBe(true);
    expect(vi.getTimerCount()).toBe(0);

    expect(await countRawStoreRecords(dbNameA)).toEqual({
      [STORE_LOCAL_SNAPSHOTS]: 0,
      [STORE_STATE_VECTORS]: 0,
      [STORE_PENDING_OPS]: 0,
      [STORE_DRAFT_ANNOTATIONS]: 0,
    });
    expect(await userDb.listPendingOps()).toHaveLength(0);
    expect(await userDb.listDraftAnnotations()).toHaveLength(0);
    expect(await userDb.getLocalSnapshot(finalBranch)).toBeUndefined();
    expect((await userDb.getStateVector(finalBranch)).byteLength).toBe(0);
    const freshTenantDb = new OfflineSyncDb(undefined, userA.id);
    expect(await freshTenantDb.listPendingOps()).toHaveLength(0);
    expect(await freshTenantDb.listDraftAnnotations()).toHaveLength(0);
  });
});
