import "fake-indexeddb/auto";
import { describe, expect, it } from "vitest";
import { FRAME_FLAGS, type WsEvent } from "../types/protocol";
import { decodeBinaryFrame, encodeBinaryFrame } from "./binaryFrame";
import { base64ToUint8, LiveBranchWsClient, uint8ToBase64 } from "./wsClient";
import { YjsSceneBinding } from "./yjsSceneBinding";

describe("YjsSceneBinding (Granular CRDT Scene Graph & Per-User UndoManager)", () => {
  it("supports primitives, lights, grouping, CSG, rename, visibility, duplicate, and soft delete", () => {
    const binding = new YjsSceneBinding();
    const boxId = binding.addPrimitiveNode("box", { name: "Base Box", position: [1, 2, 3] });
    const sphereId = binding.addPrimitiveNode("sphere", { name: "Cut Sphere", position: [1.2, 2, 3] });
    const lightId = binding.addLightNode("spot", { name: "Key Spot" });

    expect(binding.getNodesSnapshot()).toHaveLength(3);

    expect(binding.renameNode(boxId, "Hero Box")).toBe(true);
    expect(binding.setNodeVisibility(boxId, false)).toBe(true);
    expect(binding.updateNodeMaterial(boxId, { color: "#F2542D", metalness: 0.8 })).toBe(true);
    expect(binding.updateNodePrimitiveParams(boxId, { width: 2.5 })).toBe(true);

    const csgId = binding.createCsgNode("subtract", [boxId, sphereId], "Hero Cutout");
    expect(csgId).not.toBeNull();
    const csgNode = binding.getNodesSnapshot().find((n) => n.id === csgId);
    expect(csgNode?.kind).toBe("csg");
    expect(csgNode?.csg?.op).toBe("subtract");

    const groupId = binding.addGroupNode([lightId], "Lighting Rig");
    expect(binding.getNodesSnapshot().find((n) => n.id === lightId)?.parent_id).toBe(groupId);

    const dupIds = binding.duplicateNodes([boxId], [2, 0, 0]);
    expect(dupIds).toHaveLength(1);
    const dupNode = binding.getNodesSnapshot().find((n) => n.id === dupIds[0]);
    expect(dupNode?.transform[0]).toBeCloseTo(3);

    // Deleting CSG parent cascades soft-delete to its children (including duplicated child)
    expect(binding.softDeleteNodes([csgId!])).toBe(true);
    const remainingIds = binding.getNodesSnapshot().map((n) => n.id);
    expect(remainingIds).not.toContain(csgId);
    expect(remainingIds).not.toContain(boxId);
    expect(remainingIds).not.toContain(sphereId);
    expect(remainingIds).not.toContain(dupIds[0]);
    expect(remainingIds).toContain(groupId);
    expect(remainingIds).toContain(lightId);

    binding.destroy();
  });

  it("rejects self-parenting and multi-hop hierarchy cycles", () => {
    const binding = new YjsSceneBinding();
    const a = binding.addPrimitiveNode("box", { name: "A" });
    const b = binding.addPrimitiveNode("box", { name: "B", parentId: a });
    const c = binding.addPrimitiveNode("box", { name: "C", parentId: b });

    expect(binding.reparentNode(a, a)).toBe(false);
    expect(binding.reparentNode(a, b)).toBe(false);
    expect(binding.reparentNode(a, c)).toBe(false);
    expect(binding.reparentNode(c, null)).toBe(true);
    expect(binding.reparentNode(a, c)).toBe(true);

    binding.destroy();
  });

  it("isolates Y.UndoManager per collaborator and converges over Base64 34-byte WS frames", () => {
    const enc = new TextEncoder();
    const dec = new TextDecoder();

    const outboundA: Uint8Array[] = [];
    const outboundB: Uint8Array[] = [];

    const clientA = new YjsSceneBinding({
      onLocalUpdate: ({ update }) => {
        const evt: WsEvent = {
          event: "CrdtUpdate",
          data: {
            branch_id: "11111111-1111-4111-8111-111111111111",
            client_op_id: crypto.randomUUID(),
            payload_hash: "0".repeat(64),
            update_bytes: uint8ToBase64(update),
            lock_proofs: [],
          },
        };
        outboundA.push(
          encodeBinaryFrame({
            flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
            messageType: "CrdtUpdate",
            messageId: 1n,
            correlationId: 0n,
            branchSequence: 1n,
            payload: enc.encode(JSON.stringify(evt)),
          })
        );
      },
    });

    const clientB = new YjsSceneBinding({
      onLocalUpdate: ({ update }) => {
        const evt: WsEvent = {
          event: "CrdtUpdate",
          data: {
            branch_id: "11111111-1111-4111-8111-111111111111",
            client_op_id: crypto.randomUUID(),
            payload_hash: "0".repeat(64),
            update_bytes: uint8ToBase64(update),
            lock_proofs: [],
          },
        };
        outboundB.push(
          encodeBinaryFrame({
            flags: FRAME_FLAGS.RELIABLE | FRAME_FLAGS.ACK_REQUIRED,
            messageType: "CrdtUpdate",
            messageId: 2n,
            correlationId: 0n,
            branchSequence: 2n,
            payload: enc.encode(JSON.stringify(evt)),
          })
        );
      },
    });

    const flush = (frames: Uint8Array[], target: YjsSceneBinding) => {
      while (frames.length > 0) {
        const wire = frames.shift()!;
        const decoded = decodeBinaryFrame(wire);
        const evt = JSON.parse(dec.decode(decoded.payload)) as WsEvent;
        if (evt.event === "CrdtUpdate") {
          target.applyRemoteUpdate(base64ToUint8(evt.data.update_bytes));
        }
      }
    };

    // Both clients bootstrap from the same server INITIAL snapshot before editing concurrently
    clientA.seedNodes([]);
    const initialServerState = clientA.encodeFullStateV1();
    clientB.applyRemoteUpdate(initialServerState);

    // Client A creates node A and moves it
    const nodeA = clientA.addPrimitiveNode("box", { name: "Box A", position: [0, 0, 0] });
    clientA.stopCapturing();
    clientA.updateNodePosition(nodeA, [5, 0, 0]);
    flush(outboundA, clientB);

    // Client B creates node B concurrently
    const nodeB = clientB.addPrimitiveNode("cylinder", { name: "Cyl B", position: [0, 1, 0] });
    flush(outboundB, clientA);

    expect(clientA.getNodesSnapshot()).toHaveLength(2);
    expect(clientB.getNodesSnapshot()).toHaveLength(2);

    // Client A undoes ONLY its move of node A -> node B from Client B MUST remain untouched
    expect(clientA.undo()).toBe(true);
    flush(outboundA, clientB);

    const aAfter = clientA.getNodesSnapshot();
    const bAfter = clientB.getNodesSnapshot();
    expect(aAfter.find((n) => n.id === nodeA)?.transform[0]).toBe(0);
    expect(bAfter.find((n) => n.id === nodeA)?.transform[0]).toBe(0);
    expect(aAfter.find((n) => n.id === nodeB)?.name).toBe("Cyl B");
    expect(bAfter.find((n) => n.id === nodeB)?.name).toBe("Cyl B");

    // Redo restores node A's move across both peers
    expect(clientA.redo()).toBe(true);
    flush(outboundA, clientB);
    expect(clientB.getNodesSnapshot().find((n) => n.id === nodeA)?.transform[0]).toBe(5);

    clientA.destroy();
    clientB.destroy();
  });

  it("tracks held fencing locks accurately in LiveBranchWsClient", () => {
    const client = new LiveBranchWsClient();
    client.trackHeldLock("node/hero_box", 42);
    client.trackHeldLock("node/wheel_fl", 43);

    expect(client.getHeldLockToken("node/hero_box")).toBe(42);
    expect(client.getHeldLocksSnapshot()).toEqual([
      { node_uuid_path: "node/hero_box", fencing_token: 42 },
      { node_uuid_path: "node/wheel_fl", fencing_token: 43 },
    ]);

    client.untrackHeldLock("node/hero_box");
    expect(client.getHeldLockToken("node/hero_box")).toBeUndefined();
    expect(client.getHeldLocksSnapshot()).toHaveLength(1);

    client.disconnect();
    expect(client.getHeldLocksSnapshot()).toHaveLength(0);
  });
});
