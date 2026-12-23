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
});
