import "fake-indexeddb/auto";
import { describe, expect, it } from "vitest";
import {
  FRAME_FLAGS,
  FRAME_HEADER_BYTES,
  MAX_FRAME_BYTES,
  type FrameAck,
  type ReplayFromSequence,
} from "../types/protocol";
import {
  BinaryFrameError,
  decodeBinaryFrame,
  encodeBinaryFrame,
  rejectRawGlbOnWs,
} from "./binaryFrame";
import {
  generateUuidV7,
  OfflineSyncDb,
  offlineDbNameForUser,
  sha256Hex,
} from "./indexedDb";
import { base64ToUint8, TesseraSyncEngine } from "./wsClient";

describe("Binary WebSocket Framing (Big-Endian, 256 KiB Cap)", () => {
  it("round-trips header fields and payload faithfully", () => {
    const payload = new TextEncoder().encode(JSON.stringify({ ok: true }));
    const wire = encodeBinaryFrame({
      flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
      messageType: "CrdtUpdate",
      messageId: 0x0102030405060708n,
      correlationId: 99n,
      branchSequence: 1428n,
      payload,
    });

    expect(wire.byteLength).toBe(FRAME_HEADER_BYTES + payload.byteLength);
    expect(wire[0]).toBe(0x54);
    expect(wire[1]).toBe(0x53);

    const decoded = decodeBinaryFrame(wire);
    expect(decoded.flags).toBe(FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED);
    expect(decoded.messageType).toBe("CrdtUpdate");
    expect(decoded.messageId).toBe(0x0102030405060708n);
    expect(decoded.correlationId).toBe(99n);
    expect(decoded.branchSequence).toBe(1428n);
    expect(Array.from(decoded.payload)).toEqual(Array.from(payload));
  });

  it("rejects invalid magic, frames > 256 KiB, contradictory flags, and raw GLB", () => {
    const valid = encodeBinaryFrame({
      flags: FRAME_FLAGS.EPHEMERAL,
      messageType: "CursorMovement",
      messageId: 1n,
      correlationId: 0n,
      branchSequence: 0n,
      payload: new Uint8Array([1, 2, 3]),
    });

    const badMagic = valid.slice();
    badMagic[0] = 0xde;
    expect(() => decodeBinaryFrame(badMagic)).toThrow(BinaryFrameError);

    const overCapPayload = new Uint8Array(MAX_FRAME_BYTES - FRAME_HEADER_BYTES + 1);
    expect(() =>
      encodeBinaryFrame({
        flags: FRAME_FLAGS.RELIABLE,
        messageType: "CrdtUpdate",
        messageId: 2n,
        correlationId: 0n,
        branchSequence: 1n,
        payload: overCapPayload,
      })
    ).toThrow(/256 KiB/);

    expect(() =>
      encodeBinaryFrame({
        flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.EPHEMERAL,
        messageType: "CrdtUpdate",
        messageId: 3n,
        correlationId: 0n,
        branchSequence: 1n,
        payload: new Uint8Array(),
      })
    ).toThrow(/mutually exclusive/);

    expect(() => rejectRawGlbOnWs(new Uint8Array([0x67, 0x6c, 0x54, 0x46, 0x02]))).toThrow(
      /Raw GLB/
    );
  });

  it("rejects zero flags and EPHEMERAL|ACK_REQUIRED flag combinations (SA3-20)", () => {
    const base = {
      messageType: "CrdtUpdate" as const,
      messageId: 9n,
      correlationId: 0n,
      branchSequence: 0n,
      payload: new Uint8Array([1]),
    };
    expect(() => encodeBinaryFrame({ ...base, flags: 0 })).toThrow(BinaryFrameError);
    expect(() =>
      encodeBinaryFrame({
        ...base,
        flags: FRAME_FLAGS.EPHEMERAL | FRAME_FLAGS.ACK_REQUIRED,
      })
    ).toThrow(/EPHEMERAL/);
    // Exactly one of RELIABLE or EPHEMERAL must be set; RELIABLE alone is valid.
    expect(() =>
      encodeBinaryFrame({ ...base, flags: FRAME_FLAGS.RELIABLE })
    ).not.toThrow();

    const validEphemeral = encodeBinaryFrame({
      ...base,
      messageType: "CursorMovement",
      flags: FRAME_FLAGS.EPHEMERAL,
    });
    const zeroFlags = validEphemeral.slice();
    zeroFlags[3] = 0;
    expect(() => decodeBinaryFrame(zeroFlags)).toThrow(BinaryFrameError);

    const ephAck = validEphemeral.slice();
    ephAck[3] = FRAME_FLAGS.EPHEMERAL | FRAME_FLAGS.ACK_REQUIRED;
    expect(() => decodeBinaryFrame(ephAck)).toThrow(BinaryFrameError);
  });
});

describe("IndexedDB v2 Offline Store & Selective Rollback Reconciliation (AC-08)", () => {
  it("persists all 4 stores, UUIDv7 + SHA-256 ops, ReplayFromSequence, and selective rollback", async () => {
    const db = new OfflineSyncDb(`tessera_test_${crypto.randomUUID()}`);
    const engine = new TesseraSyncEngine(db);
    const branchId = "11111111-1111-4111-8111-111111111111";

    // 1. UUIDv7 monotonicity & format
    const id1 = generateUuidV7(1_760_000_000_000);
    const id2 = generateUuidV7(1_760_000_000_000);
    expect(id1).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(id2 > id1).toBe(true);

    // 2. Store local_snapshots (server_ack_cursor), state_vectors, & offline_draft_annotations
    await db.saveLocalSnapshot({
      branch_id: branchId,
      snapshot_bytes: new Uint8Array([10, 20, 30]),
      server_ack_cursor: 1420,
      updated_at_ms: Date.now(),
    });
    await db.saveStateVector(branchId, new Uint8Array([1, 0, 5]));
    await db.saveDraftAnnotation({
      draft_id: "draft-01",
      branch_id: branchId,
      asset_version_id: "av-01",
      title: "Offline intake bevel note",
      body: "Check chamfer radius on front intake",
      severity: "MINOR",
      position: [1.2, 0.8, -0.4],
      normal: [0, 1, 0],
      created_at_ms: Date.now(),
    });

    const drafts = await db.listDraftAnnotations(branchId);
    expect(drafts).toHaveLength(1);
    expect(drafts[0]?.title).toBe("Offline intake bevel note");

    // 3. Build ReplayFromSequence handshake frame from IndexedDB state
    const handshakeWire = await engine.buildReplayHandshakeFrame(branchId);
    const decodedHandshake = decodeBinaryFrame(handshakeWire);
    expect(decodedHandshake.messageType).toBe("ReplayFromSequence");
    const handshakePayload = JSON.parse(
      new TextDecoder().decode(decodedHandshake.payload)
    ) as ReplayFromSequence;
    expect(handshakePayload.last_acked_branch_sequence).toBe(1420);
    expect(handshakePayload.local_state_vector).toBe("AQAF");
    expect(Array.from(base64ToUint8(handshakePayload.local_state_vector))).toEqual([1, 0, 5]);

    // 4. Enqueue 3 offline operations with SHA-256 payload_hash
    const bytesA = new Uint8Array([1, 2, 3, 4]);
    const opValid = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/chassis/wheel_fl",
      last_known_fencing_token: 42,
      update_bytes: bytesA,
    });
    expect(opValid.payload_hash).toBe(await sha256Hex(bytesA));

    const opStale = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/chassis/spoiler_rear",
      last_known_fencing_token: 19,
      update_bytes: new Uint8Array([9, 8, 7]),
    });

    const opUnflushed = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/lighting/key_light",
      last_known_fencing_token: 51,
      update_bytes: new Uint8Array([4, 5, 6]),
    });

    // Verify durable CrdtUpdate encodes update_bytes as Base64 and round-trips faithfully
    const durableWire = engine.buildDurableOpFrame(opValid);
    const decodedDurable = decodeBinaryFrame(durableWire);
    expect(decodedDurable.messageType).toBe("CrdtUpdate");
    const durableEvt = JSON.parse(new TextDecoder().decode(decodedDurable.payload)) as {
      event: string;
      data: { update_bytes: string };
    };
    expect(durableEvt.event).toBe("CrdtUpdate");
    expect(durableEvt.data.update_bytes).toBe("AQIDBA==");
    expect(Array.from(base64ToUint8(durableEvt.data.update_bytes))).toEqual([1, 2, 3, 4]);

    // 5. Reconcile ACKs: opValid succeeds, opStale fails ERR_STALE_FENCING_TOKEN (selective rollback),
    //    opUnflushed remains PENDING untouched!
    const acks: FrameAck[] = [
      {
        acked_message_id: 1,
        client_op_id: opValid.client_op_id,
        branch_sequence: 1421,
        accepted: true,
        error_code: null,
      },
      {
        acked_message_id: 2,
        client_op_id: opStale.client_op_id,
        branch_sequence: 1421,
        accepted: false,
        error_code: "ERR_STALE_FENCING_TOKEN",
      },
    ];

    const result = await engine.reconcileServerAcks(branchId, acks);
    expect(result.ackedCount).toBe(1);
    expect(result.newAckCursor).toBe(1421);
    expect(result.rolledBack).toHaveLength(1);
    expect(result.rolledBack[0]?.nodeUuidPath).toBe("root/chassis/spoiler_rear");
    expect(result.rolledBack[0]?.errorCode).toBe("ERR_STALE_FENCING_TOKEN");

    const remaining = await db.listPendingOps(branchId);
    expect(remaining).toHaveLength(2);
    expect(remaining.find((r) => r.client_op_id === opValid.client_op_id)).toBeUndefined();
    expect(remaining.find((r) => r.client_op_id === opStale.client_op_id)?.status).toBe(
      "ROLLED_BACK"
    );
    expect(remaining.find((r) => r.client_op_id === opUnflushed.client_op_id)?.status).toBe(
      "PENDING"
    );

    // 6. Ephemeral cursor throttling works without touching IndexedDB
    const c1 = engine.buildEphemeralCursorFrame(
      branchId,
      "u1",
      "s1",
      { x: 1, y: 2, z: 3 },
      { x: 0, y: 0, z: 0 },
      1000
    );
    const c2Throttled = engine.buildEphemeralCursorFrame(
      branchId,
      "u1",
      "s1",
      { x: 1, y: 2, z: 3 },
      { x: 0, y: 0, z: 0 },
      1005
    );
    expect(c1).not.toBeNull();
    expect(c2Throttled).toBeNull();
  });

  it("never advances server_ack_cursor from Lock ACKs carrying fencing_token/branch_sequence (AUDIT-P1-17)", async () => {
    const db = new OfflineSyncDb(`tessera_test_${crypto.randomUUID()}`);
    const engine = new TesseraSyncEngine(db);
    const branchId = "22222222-2222-4222-8222-222222222222";
    await db.saveLocalSnapshot({
      branch_id: branchId,
      snapshot_bytes: new Uint8Array([4, 5, 6]),
      server_ack_cursor: 500,
      updated_at_ms: Date.now(),
    });

    const lockMessageId = engine.allocMessageId();
    engine.trackSentFrame(lockMessageId, { kind: "Lock" });
    const lockAckResult = await engine.reconcileServerAcks(branchId, [
      {
        acked_message_id: Number(lockMessageId),
        client_op_id: null,
        branch_sequence: 0,
        fencing_token: 9999,
        accepted: true,
        error_code: null,
      },
    ]);
    expect(lockAckResult.newAckCursor).toBe(500);
    expect(await db.getServerAckCursor(branchId)).toBe(500);

    // Even a malformed/overloaded lock ACK with a non-zero branch_sequence must not advance.
    const secondLockId = engine.allocMessageId();
    engine.trackSentFrame(secondLockId, { kind: "Lock" });
    const overloadedLockResult = await engine.reconcileServerAcks(branchId, [
      {
        acked_message_id: Number(secondLockId),
        client_op_id: null,
        branch_sequence: 9999,
        fencing_token: 9999,
        accepted: true,
        error_code: null,
      },
    ]);
    expect(overloadedLockResult.newAckCursor).toBe(500);
    const preserved = await db.getLocalSnapshot(branchId);
    expect(preserved?.server_ack_cursor).toBe(500);
    expect(Array.from(preserved?.snapshot_bytes ?? [])).toEqual([4, 5, 6]);

    // Accepted CRDT ACK still advances cursor normally.
    const crdtMessageId = engine.allocMessageId();
    engine.trackSentFrame(crdtMessageId, { kind: "CrdtUpdate" });
    const crdtResult = await engine.reconcileServerAcks(branchId, [
      {
        acked_message_id: Number(crdtMessageId),
        client_op_id: null,
        branch_sequence: 501,
        accepted: true,
        error_code: null,
      },
    ]);
    expect(crdtResult.newAckCursor).toBe(501);
    expect(await db.getServerAckCursor(branchId)).toBe(501);
  });

  it("classifies all terminal rejection codes as rolled back without leaving PENDING ops", async () => {
    const db = new OfflineSyncDb(`tessera_test_${crypto.randomUUID()}`);
    const engine = new TesseraSyncEngine(db);
    const branchId = "33333333-3333-4333-8333-333333333333";
    const codes = [
      "ERR_STALE_FENCING_TOKEN",
      "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH",
      "ERR_PAYLOAD_HASH_MISMATCH",
      "ERR_INVALID_YRS_UPDATE",
      "ERR_BRANCH_RELEASE_LOCKED",
      "ERR_INVALID_CRDT_EVENT",
      "ERR_FORBIDDEN_READ_ONLY",
    ] as const;

    for (let i = 0; i < codes.length; i += 1) {
      const op = await db.enqueuePendingOp({
        branch_id: branchId,
        node_uuid_path: `root/chassis/node_${i}`,
        last_known_fencing_token: 0,
        update_bytes: new Uint8Array([i + 1, i + 2]),
      });
      const messageId = engine.allocMessageId();
      engine.trackSentFrame(messageId, { kind: "CrdtUpdate", clientOpId: op.client_op_id });
      const result = await engine.reconcileServerAcks(branchId, [
        {
          acked_message_id: Number(messageId),
          client_op_id: op.client_op_id,
          branch_sequence: 0,
          accepted: false,
          error_code: codes[i]!,
        },
      ]);
      expect(result.rolledBack).toHaveLength(1);
      expect(result.rolledBack[0]?.errorCode).toBe(codes[i]);
      expect(result.newAckCursor).toBe(0);
    }

    const remaining = await db.listPendingOps(branchId);
    expect(remaining).toHaveLength(codes.length);
    expect(remaining.every((op) => op.status !== "PENDING")).toBe(true);
    expect(
      remaining.find((op) => op.rollback_reason?.includes("ERR_IDEMPOTENCY_PAYLOAD_MISMATCH"))
        ?.status
    ).toBe("PAYLOAD_MISMATCH");
    expect(
      remaining.find((op) => op.rollback_reason?.includes("ERR_PAYLOAD_HASH_MISMATCH"))?.status
    ).toBe("PAYLOAD_MISMATCH");
    expect(
      remaining.find((op) => op.rollback_reason?.includes("ERR_STALE_FENCING_TOKEN"))?.status
    ).toBe("ROLLED_BACK");
  });

  it("updateServerAckCursor is atomic and preserves snapshot_bytes, pruneTerminalOps bounds tombstones, and clearAll purges all stores (SA7-06, SA7-12, SA7-24)", async () => {
    const db = new OfflineSyncDb(`tessera_test_${crypto.randomUUID()}`);
    const branchId = "44444444-4444-4444-8444-444444444444";
    await db.saveLocalSnapshot({
      branch_id: branchId,
      snapshot_bytes: new Uint8Array([9, 8, 7, 6]),
      server_ack_cursor: 100,
      updated_at_ms: 1,
    });

    await Promise.all([
      db.updateServerAckCursor(branchId, 130),
      db.updateServerAckCursor(branchId, 120),
      db.updateServerAckCursor(branchId, 150),
      db.updateServerAckCursor(branchId, 110),
    ]);
    const snapshot = await db.getLocalSnapshot(branchId);
    expect(snapshot?.server_ack_cursor).toBe(150);
    expect(Array.from(snapshot?.snapshot_bytes ?? [])).toEqual([9, 8, 7, 6]);

    await db.saveStateVector(branchId, new Uint8Array([1, 2]));
    await db.saveDraftAnnotation({
      draft_id: "draft-purge",
      branch_id: branchId,
      asset_version_id: "av-purge",
      title: "Draft",
      body: "Offline note",
      severity: "MINOR",
      position: [0, 1, 0],
      normal: [0, 1, 0],
      created_at_ms: Date.now(),
    });

    for (let i = 0; i < 6; i += 1) {
      const op = await db.enqueuePendingOp({
        branch_id: branchId,
        node_uuid_path: `root/chassis/terminal_${i}`,
        last_known_fencing_token: 0,
        update_bytes: new Uint8Array([i, 10]),
      });
      await db.markPendingOpRolledBack(op.client_op_id, "ROLLED_BACK", "test terminal");
    }
    await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/chassis/still_pending",
      last_known_fencing_token: 0,
      update_bytes: new Uint8Array([99, 100]),
    });

    const pruned = await db.pruneTerminalOps(branchId, 2);
    expect(pruned).toBe(4);
    const afterPrune = await db.listPendingOps(branchId);
    expect(afterPrune.filter((op) => op.status !== "PENDING")).toHaveLength(2);
    expect(afterPrune.filter((op) => op.status === "PENDING")).toHaveLength(1);

    await db.clearAll();
    expect(await db.getLocalSnapshot(branchId)).toBeUndefined();
    expect((await db.getStateVector(branchId)).byteLength).toBe(0);
    expect(await db.listPendingOps(branchId)).toHaveLength(0);
    expect(await db.listDraftAnnotations(branchId)).toHaveLength(0);
  });

  it("prunes stale records by age and bounds draft annotations per branch (SA7-24)", async () => {
    const db = new OfflineSyncDb(`tessera_test_${crypto.randomUUID()}`);
    const branchId = "55555555-5555-4555-8555-555555555555";
    const now = Date.now();
    const old = now - 10_000;
    await db.saveLocalSnapshot({
      branch_id: branchId,
      snapshot_bytes: new Uint8Array([1, 2]),
      server_ack_cursor: 10,
      updated_at_ms: old,
    });
    await db.saveStateVector(branchId, new Uint8Array([3, 4]));
    for (let i = 0; i < 4; i += 1) {
      await db.saveDraftAnnotation({
        draft_id: `draft-old-${i}`,
        branch_id: branchId,
        asset_version_id: "av",
        title: `Old ${i}`,
        body: "body",
        severity: "MINOR",
        position: [0, 0, 0],
        normal: [0, 1, 0],
        created_at_ms: old + i,
      });
    }
    // Cap drafts per branch on write.
    for (let i = 0; i < 6; i += 1) {
      await db.saveDraftAnnotation({
        draft_id: `draft-new-${i}`,
        branch_id: branchId,
        asset_version_id: "av",
        title: `New ${i}`,
        body: "body",
        severity: "MINOR",
        position: [0, 0, 0],
        normal: [0, 1, 0],
        created_at_ms: now + i,
      });
    }
    const prunedDrafts = await db.pruneDraftAnnotations(branchId, 5);
    expect(prunedDrafts).toBe(5);
    const remainingDrafts = await db.listDraftAnnotations(branchId);
    expect(remainingDrafts).toHaveLength(5);

    const pending = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/chassis/kept",
      last_known_fencing_token: 0,
      update_bytes: new Uint8Array([7, 8]),
    });
    const stale = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: "root/chassis/stale",
      last_known_fencing_token: 0,
      update_bytes: new Uint8Array([9, 10]),
    });
    await db.markPendingOpRolledBack(stale.client_op_id, "ROLLED_BACK", "old terminal");

    // Save state vector and snapshot with stale timestamps to prove age pruning.
    const rawDb = await new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open(db.dbName);
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error);
    });
    try {
      await new Promise<void>((resolve, reject) => {
        const tx = rawDb.transaction(["local_snapshots", "state_vectors", "pending_operations_queue"], "readwrite");
        tx.objectStore("local_snapshots").put({
          branch_id: branchId,
          snapshot_bytes: new Uint8Array([1]),
          server_ack_cursor: 10,
          updated_at_ms: old,
        });
        tx.objectStore("state_vectors").put({
          branch_id: branchId,
          state_vector: new Uint8Array([2]),
          updated_at_ms: old,
        });
        tx.objectStore("pending_operations_queue").put({
          ...stale,
          status: "ROLLED_BACK",
          created_at_ms: old,
        });
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
      });
    } finally {
      rawDb.close();
    }

    const result = await db.pruneStaleRecords(5_000, now);
    expect(result.snapshots).toBe(1);
    expect(result.stateVectors).toBe(1);
    expect(result.terminalOps).toBe(1);
    expect(result.drafts).toBe(0);
    expect(await db.getLocalSnapshot(branchId)).toBeUndefined();
    expect((await db.getStateVector(branchId)).byteLength).toBe(0);
    const ops = await db.listPendingOps(branchId);
    expect(ops.find((op) => op.client_op_id === pending.client_op_id)?.status).toBe("PENDING");
    expect(ops.find((op) => op.client_op_id === stale.client_op_id)).toBeUndefined();
  });

  it("namespaces IndexedDB by userId suffix for tenant isolation (SA7-06 / AUDIT-P1-27)", () => {
    expect(offlineDbNameForUser("user-a")).toBe("tessera_offline_v2:user-a");
    expect(offlineDbNameForUser(null)).toBe("tessera_offline_v2");
    const namespaced = new OfflineSyncDb(undefined, "user-a");
    expect(namespaced.dbName).toBe("tessera_offline_v2:user-a");
    const base = new OfflineSyncDb();
    expect(base.dbName).toBe("tessera_offline_v2");
  });
});
