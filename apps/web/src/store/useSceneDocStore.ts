import { create } from "zustand";
import { apiClient } from "../api/client";
import {
  SANDBOX_ASSET_VER_ID,
  SANDBOX_INITIAL_LOCKS,
  SANDBOX_OFFLINE_OPS,
  SANDBOX_REMOTE_CURSORS,
  SANDBOX_SCENE_NODES,
  type NodeLockBadge,
  type OfflineOpItem,
  type RemoteCursor,
} from "../sandbox/fixtures";
import { generateUuidV7, OfflineSyncDb, sha256Hex } from "../sync/indexedDb";
import {
  base64ToUint8,
  LiveBranchWsClient,
  type LiveWsConnectionState,
  type SelectiveRollbackNotice,
} from "../sync/wsClient";
import {
  DEFAULT_ENVIRONMENT,
  YjsSceneBinding,
  type CsgSpec,
  type LightSpec,
  type MaterialSpec,
  type MeshEditOp,
  type NodeKind,
  type PrimitiveSpec,
  type PrimitiveType,
  type SceneEnvironmentData,
  type SceneNodeData,
  type Transform9,
} from "../sync/yjsSceneBinding";
import type { NodeLockProof } from "../types/protocol";
import { useAuthStore } from "./useAuthStore";
import { useGovernanceStore } from "./useGovernanceStore";

export interface SceneGraphNode {
  id: string;
  name: string;
  depth: number;
  parentId: string | null;
  kind: NodeKind;
  position: [number, number, number];
  rotation: [number, number, number];
  scale: [number, number, number];
  transform: Transform9;
  material: MaterialSpec | null;
  lighting: LightSpec | null;
  primitive: PrimitiveSpec | null;
  csg: CsgSpec | null;
  glbNodePath: string | null;
  meshOps: MeshEditOp[] | null;
  visible: boolean;
  lockedBy: NodeLockBadge | null;
}

export interface CollaboratorPresence {
  userId: string;
  sessionId: string;
  displayName: string;
  color: string;
}

const COLLAB_COLORS = ["#22D3EE", "#FBBF24", "#34D399", "#A78BFA", "#F472B6"];

function colorForUser(userId: string): string {
  let hash = 0;
  for (let i = 0; i < userId.length; i += 1) {
    hash = (hash * 31 + userId.charCodeAt(i)) | 0;
  }
  return COLLAB_COLORS[Math.abs(hash) % COLLAB_COLORS.length] ?? "#22D3EE";
}

function materializeTree(
  rawNodes: SceneNodeData[],
  locks: Record<string, NodeLockBadge>
): SceneGraphNode[] {
  const byId = new Map<string, SceneNodeData>();
  const childrenByParent = new Map<string | null, SceneNodeData[]>();

  for (const n of rawNodes) {
    byId.set(n.id, n);
  }
  for (const n of rawNodes) {
    const parentKey = n.parent_id && byId.has(n.parent_id) ? n.parent_id : null;
    const list = childrenByParent.get(parentKey);
    if (list) list.push(n);
    else childrenByParent.set(parentKey, [n]);
  }

  const ordered: SceneGraphNode[] = [];
  const visited = new Set<string>();

  const walk = (parentKey: string | null, depth: number) => {
    const children = childrenByParent.get(parentKey);
    if (!children) return;
    for (const child of children) {
      if (visited.has(child.id)) continue;
      visited.add(child.id);
      ordered.push({
        id: child.id,
        name: child.name,
        depth,
        parentId: child.parent_id,
        kind: child.kind,
        position: [child.transform[0], child.transform[1], child.transform[2]],
        rotation: [child.transform[3], child.transform[4], child.transform[5]],
        scale: [child.transform[6], child.transform[7], child.transform[8]],
        transform: child.transform,
        material: child.material,
        lighting: child.lighting,
        primitive: child.primitive,
        csg: child.csg,
        glbNodePath: child.glb_node_path,
        meshOps: child.mesh_ops,
        visible: child.visible,
        lockedBy: locks[child.id] ?? null,
      });
      walk(child.id, depth + 1);
    }
  };

  walk(null, 0);
  // Fallback in case a remote update temporarily referenced a cyclic/missing parent
  for (const n of rawNodes) {
    if (!visited.has(n.id)) {
      ordered.push({
        id: n.id,
        name: n.name,
        depth: 0,
        parentId: n.parent_id,
        kind: n.kind,
        position: [n.transform[0], n.transform[1], n.transform[2]],
        rotation: [n.transform[3], n.transform[4], n.transform[5]],
        scale: [n.transform[6], n.transform[7], n.transform[8]],
        transform: n.transform,
        material: n.material,
        lighting: n.lighting,
        primitive: n.primitive,
        csg: n.csg,
        glbNodePath: n.glb_node_path,
        meshOps: n.mesh_ops,
        visible: n.visible,
        lockedBy: locks[n.id] ?? null,
      });
    }
  }
  return ordered;
}

const offlineDb = new OfflineSyncDb();
const LIVE_SESSION_ID = crypto.randomUUID();
let liveWsClientInstance: LiveBranchWsClient | null = null;
let locksMap: Record<string, NodeLockBadge> = { ...SANDBOX_INITIAL_LOCKS };

let storeReady = false;

const sceneBinding = new YjsSceneBinding({
  onChange: (rawNodes, env) => {
    if (!storeReady) return;
    useSceneDocStore.setState({
      nodes: materializeTree(rawNodes, locksMap),
      environment: env,
      canUndo: sceneBinding.canUndo(),
      canRedo: sceneBinding.canRedo(),
    });
  },
  onLocalUpdate: ({ update, touchedNodeIds }) => {
    if (!storeReady) return;
    const state = useSceneDocStore.getState();
    const branchId = useGovernanceStore.getState().activeBranchId;

    void sha256Hex(update)
      .then(async (payloadHash) => {
        const clientOpId = generateUuidV7();
        const lockProofs: NodeLockProof[] = [];
        for (const nodeId of touchedNodeIds) {
          const token = liveWsClientInstance?.getHeldLockToken(nodeId);
          if (token !== undefined) {
            lockProofs.push({ node_uuid_path: nodeId, fencing_token: token });
          }
        }

        if (state.isOffline) {
          const firstNode = touchedNodeIds[0] ?? "scene";
          const firstToken = liveWsClientInstance?.getHeldLockToken(firstNode) ?? 0;
          try {
            await offlineDb.enqueuePendingOp({
              branch_id: branchId,
              node_uuid_path: firstNode,
              last_known_fencing_token: firstToken,
              update_bytes: update,
              client_op_id: clientOpId,
            });
          } catch {
            // Restricted environments without IndexedDB
          }
          const queued: OfflineOpItem = {
            clientOpId,
            nodeUuidPath: firstNode,
            fencingToken: firstToken,
            payloadHash: `${payloadHash.slice(0, 8)}...${payloadHash.slice(-4)}`,
            status: "PENDING",
            reason: null,
            createdAt: new Date().toISOString().slice(11, 19),
          };
          useSceneDocStore.setState((s) => ({ offlineOps: [...s.offlineOps, queued] }));
          return;
        }

        if (liveWsClientInstance && useSceneDocStore.getState().liveWsState === "CONNECTED") {
          liveWsClientInstance.sendCrdtUpdate(clientOpId, payloadHash, update, lockProofs);
        } else {
          useSceneDocStore.setState((s) => ({ serverAckCursor: s.serverAckCursor + 1 }));
        }
      })
      .catch(() => {
        // Ignore SubtleCrypto failure in non-secure contexts
      });
  },
});

// Seed initial sandbox graph so Landing / Preview / Sandbox renders cleanly without emitting WS updates
sceneBinding.seedNodes(SANDBOX_SCENE_NODES, SANDBOX_ASSET_VER_ID);

export function getActiveYjsBinding(): YjsSceneBinding {
  return sceneBinding;
}

export interface SceneDocState {
  liveWsState: LiveWsConnectionState;
  activeGlbUrl: string | null;
  activeGlbFileName: string | null;
  nodes: SceneGraphNode[];
  environment: SceneEnvironmentData;
  selectedNodeId: string;
  selectedNodeIds: string[];
  canUndo: boolean;
  canRedo: boolean;
  nextFencingToken: number;
  remoteCursors: RemoteCursor[];
  collaborators: CollaboratorPresence[];
  isOffline: boolean;
  serverAckCursor: number;
  offlineOps: OfflineOpItem[];
  rollbackBanner: SelectiveRollbackNotice | null;

  connectLiveBranchWs: (branchId: string) => Promise<void>;
  disconnectLiveBranchWs: () => void;
  sendLiveCursor: (pos: [number, number, number]) => void;
  setActiveGlb: (url: string | null, fileName: string | null) => void;
  selectNode: (id: string, additive?: boolean) => void;
  toggleNodeLock: (id: string) => void;
  acquireLockIfFree: (id: string) => void;

  addPrimitive: (
    type: PrimitiveType,
    opts?: { name?: string; position?: [number, number, number]; params?: Record<string, number> }
  ) => string;
  addLight: (lightType: LightSpec["lightType"]) => string;
  groupSelection: (name?: string) => string | null;
  createCsgFromSelection: (op: CsgSpec["op"]) => string | null;
  setNodeTransform: (id: string, transform: Transform9) => void;
  setNodePosition: (id: string, position: [number, number, number]) => void;
  updateNodePosition: (id: string, axis: "X" | "Y" | "Z", delta: number) => void;
  updateNodeMaterial: (id: string, partial: Partial<MaterialSpec>) => void;
  updateNodeLighting: (id: string, partial: Partial<LightSpec>) => void;
  updateNodePrimitiveParams: (id: string, params: Record<string, number>) => void;
  renameNode: (id: string, name: string) => void;
  toggleNodeVisibility: (id: string) => void;
  reparentNode: (id: string, newParentId: string | null) => boolean;
  duplicateSelected: () => void;
  deleteSelected: () => void;
  appendMeshOp: (id: string, op: MeshEditOp) => void;
  resetNodeToPrimitive: (id: string) => void;
  setEnvironment: (partial: Partial<SceneEnvironmentData>) => void;
  undo: () => void;
  redo: () => void;
  stopUndoCapturing: () => void;

  toggleOffline: () => void;
  dismissRollbackBanner: () => void;
  simulateStaleLockRollback: () => void;
  flushOfflineQueue: () => void;
}

export const useSceneDocStore = create<SceneDocState>((set, get) => ({
  liveWsState: "DISCONNECTED",
  activeGlbUrl: null,
  activeGlbFileName: null,
  nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap),
  environment: sceneBinding.getEnvironment(),
  selectedNodeId: "root/chassis/spoiler_rear",
  selectedNodeIds: ["root/chassis/spoiler_rear"],
  canUndo: false,
  canRedo: false,
  nextFencingToken: 49,
  remoteCursors: SANDBOX_REMOTE_CURSORS,
  collaborators: [],
  isOffline: false,
  serverAckCursor: 1428,
  offlineOps: SANDBOX_OFFLINE_OPS,
  rollbackBanner: null,

  connectLiveBranchWs: async (branchId) => {
    if (
      useAuthStore.getState().connectionMode !== "LIVE_BACKEND" ||
      !apiClient.getAccessToken()
    ) {
      return;
    }
    liveWsClientInstance?.disconnect();

    const applyActiveLock = (
      nodeUuidPath: string,
      holderUserId: string,
      fencingToken: number
    ) => {
      const currentUser = useAuthStore.getState().currentUser;
      const members = useGovernanceStore.getState().members;
      const memberName =
        currentUser?.id === holderUserId
          ? currentUser.displayName.split(" ")[0]
          : members.find((m) => m.user_id === holderUserId)?.displayName.split(" ")[0];
      const displayName = memberName ?? holderUserId.slice(0, 6);
      const color = holderUserId === currentUser?.id ? "#F2542D" : colorForUser(holderUserId);
      locksMap = {
        ...locksMap,
        [nodeUuidPath]: { displayName, fencingToken, color },
      };
      if (holderUserId === currentUser?.id) {
        liveWsClientInstance?.trackHeldLock(nodeUuidPath, fencingToken);
      }
      set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
    };

    const clearLock = (nodeUuidPath: string) => {
      const next = { ...locksMap };
      delete next[nodeUuidPath];
      locksMap = next;
      liveWsClientInstance?.untrackHeldLock(nodeUuidPath);
      set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
    };

    const client = new LiveBranchWsClient(
      {
        onStateChange: (liveWsState) => set({ liveWsState }),
        onSnapshotBootstrap: (snapshot) => {
          locksMap = {};
          for (const lock of snapshot.active_locks) {
            const currentUser = useAuthStore.getState().currentUser;
            const displayName =
              currentUser?.id === lock.holder_user_id
                ? (currentUser.displayName.split(" ")[0] ?? "You")
                : lock.holder_user_id.slice(0, 6);
            locksMap[lock.node_uuid_path] = {
              displayName,
              fencingToken: lock.fencing_token,
              color:
                lock.holder_user_id === currentUser?.id
                  ? "#F2542D"
                  : colorForUser(lock.holder_user_id),
            };
          }
          if (snapshot.state_update_b64) {
            sceneBinding.applyRemoteUpdate(base64ToUint8(snapshot.state_update_b64));
          }
          set({
            serverAckCursor: snapshot.branch_sequence,
            remoteCursors: [],
            nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap),
          });
        },
        onEvent: (evt) => {
          if (evt.event === "NodeLockAcquired") {
            applyActiveLock(
              evt.data.node_uuid_path,
              evt.data.holder_user_id,
              evt.data.fencing_token
            );
          } else if (evt.event === "NodeLockReleased" || evt.event === "NodeLockExpired") {
            clearLock(evt.data.node_uuid_path);
          } else if (evt.event === "UserJoined") {
            set((s) => {
              const filtered = s.collaborators.filter(
                (c) => c.sessionId !== evt.data.session_id
              );
              return {
                collaborators: [
                  ...filtered,
                  {
                    userId: evt.data.user_id,
                    sessionId: evt.data.session_id,
                    displayName: evt.data.display_name,
                    color: colorForUser(evt.data.user_id),
                  },
                ],
              };
            });
          } else if (evt.event === "UserLeft") {
            set((s) => ({
              collaborators: s.collaborators.filter(
                (c) => c.sessionId !== evt.data.session_id
              ),
              remoteCursors: s.remoteCursors.filter((c) => c.userId !== evt.data.user_id),
            }));
          } else if (evt.event === "CursorMovement") {
            const { user_id, position } = evt.data;
            set((s) => {
              const nextPos: [number, number, number] = [position.x, position.y, position.z];
              const exists = s.remoteCursors.some((c) => c.userId === user_id);
              if (exists) {
                return {
                  remoteCursors: s.remoteCursors.map((c) =>
                    c.userId === user_id ? { ...c, position: nextPos } : c
                  ),
                };
              }
              return {
                remoteCursors: [
                  ...s.remoteCursors,
                  {
                    userId: user_id,
                    displayName:
                      s.collaborators.find((c) => c.userId === user_id)?.displayName ??
                      user_id.slice(0, 6),
                    color: colorForUser(user_id),
                    position: nextPos,
                  },
                ],
              };
            });
          } else if (evt.event === "CrdtUpdate") {
            if (evt.data.update_bytes) {
              sceneBinding.applyRemoteUpdate(base64ToUint8(evt.data.update_bytes));
            }
            set((s) => ({ serverAckCursor: s.serverAckCursor + 1 }));
          }
        },
        onAck: (ack) => {
          if (ack.accepted && ack.branch_sequence > 0) {
            set((s) => ({
              serverAckCursor: Math.max(s.serverAckCursor, ack.branch_sequence),
            }));
          }
        },
        onSelectiveRollback: (notices) => {
          const first = notices[0];
          if (!first) return;
          set((s) => ({
            rollbackBanner: first,
            offlineOps: [
              ...s.offlineOps,
              ...notices.map((n) => ({
                clientOpId: n.clientOpId,
                nodeUuidPath: n.nodeUuidPath,
                fencingToken: 0,
                payloadHash: n.errorCode,
                status: "ROLLED_BACK" as const,
                reason: n.message,
                createdAt: new Date(n.occurredAtMs).toISOString().slice(11, 19),
              })),
            ],
          }));
        },
      },
      undefined
    );

    liveWsClientInstance = client;
    // Fetch REST snapshot bootstrap first so full scene state & active locks appear immediately
    await client.bootstrapFromRestSnapshot(branchId);
    await client.connect(branchId);
  },

  disconnectLiveBranchWs: () => {
    liveWsClientInstance?.disconnect();
    liveWsClientInstance = null;
    set({ liveWsState: "DISCONNECTED", collaborators: [] });
  },

  sendLiveCursor: (pos) => {
    const user = useAuthStore.getState().currentUser;
    if (!user || !liveWsClientInstance || get().liveWsState !== "CONNECTED") return;
    liveWsClientInstance.sendCursorMovement(
      user.id,
      LIVE_SESSION_ID,
      { x: pos[0], y: pos[1], z: pos[2] },
      { x: 0, y: 0, z: 0 }
    );
  },

  setActiveGlb: (activeGlbUrl, activeGlbFileName) => {
    const prev = get().activeGlbUrl;
    if (prev && prev !== activeGlbUrl && prev.startsWith("blob:")) {
      try {
        URL.revokeObjectURL(prev);
      } catch {
        // ignore revoke error
      }
    }
    set({ activeGlbUrl, activeGlbFileName });
  },

  selectNode: (id, additive = false) =>
    set((s) => {
      if (!additive) {
        return { selectedNodeId: id, selectedNodeIds: id ? [id] : [] };
      }
      if (!id) return s;
      const exists = s.selectedNodeIds.includes(id);
      const nextIds = exists
        ? s.selectedNodeIds.filter((x) => x !== id)
        : [...s.selectedNodeIds, id];
      return {
        selectedNodeIds: nextIds,
        selectedNodeId: nextIds[nextIds.length - 1] ?? "",
      };
    }),

  toggleNodeLock: (id) => {
    const me = useAuthStore.getState().currentUser?.displayName.split(" ")[0] ?? "You";
    const target = get().nodes.find((n) => n.id === id);
    if (!target) return;
    if (target.lockedBy && target.lockedBy.displayName !== me) {
      useAuthStore
        .getState()
        .showToast(
          `Node terkunci oleh ${target.lockedBy.displayName} (fencing token #${target.lockedBy.fencingToken}).`
        );
      return;
    }
    if (target.lockedBy && target.lockedBy.displayName === me) {
      if (liveWsClientInstance && get().liveWsState === "CONNECTED") {
        liveWsClientInstance.sendReleaseNodeLock(id, target.lockedBy.fencingToken);
        liveWsClientInstance.untrackHeldLock(id);
      }
      const next = { ...locksMap };
      delete next[id];
      locksMap = next;
      set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
      useAuthStore.getState().showToast(`Lock pada ${target.name} dilepas.`);
      return;
    }
    const token = get().nextFencingToken;
    if (liveWsClientInstance && get().liveWsState === "CONNECTED") {
      liveWsClientInstance.sendAcquireNodeLock(id, crypto.randomUUID());
    }
    locksMap = {
      ...locksMap,
      [id]: { displayName: me, fencingToken: token, color: "#F2542D" },
    };
    set({
      nextFencingToken: token + 1,
      nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap),
    });
    useAuthStore.getState().showToast(`Lock diperoleh pada ${target.name} (token #${token}).`);
  },

  acquireLockIfFree: (id) => {
    const target = get().nodes.find((n) => n.id === id);
    if (!target || target.lockedBy) return;
    get().toggleNodeLock(id);
  },

  addPrimitive: (type, opts) => {
    const id = sceneBinding.addPrimitiveNode(type, opts);
    set({ selectedNodeId: id, selectedNodeIds: [id] });
    return id;
  },

  addLight: (lightType) => {
    const id = sceneBinding.addLightNode(lightType);
    set({ selectedNodeId: id, selectedNodeIds: [id] });
    return id;
  },

  groupSelection: (name) => {
    const ids = get().selectedNodeIds;
    if (ids.length === 0) return null;
    const id = sceneBinding.addGroupNode(ids, name);
    set({ selectedNodeId: id, selectedNodeIds: [id] });
    return id;
  },

  createCsgFromSelection: (op) => {
    const ids = get().selectedNodeIds;
    const id = sceneBinding.createCsgNode(op, ids);
    if (!id) {
      useAuthStore.getState().showToast("Pilih minimal 2 objek untuk operasi Boolean CSG.");
      return null;
    }
    set({ selectedNodeId: id, selectedNodeIds: [id] });
    return id;
  },

  setNodeTransform: (id, transform) => {
    sceneBinding.updateNodeTransform(id, transform);
  },

  setNodePosition: (id, position) => {
    sceneBinding.updateNodePosition(id, position);
  },

  updateNodePosition: (id, axis, delta) => {
    const target = get().nodes.find((n) => n.id === id);
    if (!target) return;
    const next: [number, number, number] = [...target.position];
    const idx = axis === "X" ? 0 : axis === "Y" ? 1 : 2;
    next[idx] = Math.round((next[idx] + delta) * 100) / 100;
    sceneBinding.updateNodePosition(id, next);
  },

  updateNodeMaterial: (id, partial) => {
    sceneBinding.updateNodeMaterial(id, partial);
  },

  updateNodeLighting: (id, partial) => {
    sceneBinding.updateNodeLighting(id, partial);
  },

  updateNodePrimitiveParams: (id, params) => {
    sceneBinding.updateNodePrimitiveParams(id, params);
  },

  renameNode: (id, name) => {
    sceneBinding.renameNode(id, name);
  },

  toggleNodeVisibility: (id) => {
    const target = get().nodes.find((n) => n.id === id);
    if (!target) return;
    sceneBinding.setNodeVisibility(id, !target.visible);
  },

  reparentNode: (id, newParentId) => {
    const ok = sceneBinding.reparentNode(id, newParentId);
    if (!ok) {
      useAuthStore
        .getState()
        .showToast("Tidak dapat memindahkan node ke dalam dirinya sendiri (cycle terdeteksi).");
    }
    return ok;
  },

  duplicateSelected: () => {
    const ids = get().selectedNodeIds;
    if (ids.length === 0) return;
    const created = sceneBinding.duplicateNodes(ids);
    if (created.length > 0) {
      set({
        selectedNodeIds: created,
        selectedNodeId: created[created.length - 1] ?? "",
      });
    }
  },

  deleteSelected: () => {
    const ids = get().selectedNodeIds;
    if (ids.length === 0) return;
    if (sceneBinding.softDeleteNodes(ids)) {
      const remaining = get().nodes;
      const nextId = remaining[0]?.id ?? "";
      set({
        selectedNodeId: nextId,
        selectedNodeIds: nextId ? [nextId] : [],
      });
    }
  },

  appendMeshOp: (id, op) => {
    sceneBinding.appendMeshOp(id, op);
  },

  resetNodeToPrimitive: (id) => {
    sceneBinding.resetNodeToPrimitive(id);
  },

  setEnvironment: (partial) => {
    sceneBinding.setEnvironment(partial);
  },

  undo: () => {
    sceneBinding.undo();
  },

  redo: () => {
    sceneBinding.redo();
  },

  stopUndoCapturing: () => {
    sceneBinding.stopCapturing();
  },

  toggleOffline: () => set((s) => ({ isOffline: !s.isOffline })),
  dismissRollbackBanner: () => set({ rollbackBanner: null }),

  simulateStaleLockRollback: () =>
    set((s) => ({
      rollbackBanner: {
        clientOpId: "019b12a0-4f82-7b11-8c04-9e2a1f44b901",
        nodeUuidPath: "root/chassis/wheel_fl",
        errorCode: "ERR_STALE_FENCING_TOKEN",
        message:
          "Selective rollback applied to 'root/chassis/wheel_fl' — lock #41 expired and Raka holds #42. Other offline ops preserved.",
        occurredAtMs: Date.now(),
      },
      offlineOps: [
        ...s.offlineOps,
        {
          clientOpId: "019b12a0-9d01-7e22-a311-5b91e0aa1102",
          nodeUuidPath: "root/chassis/wheel_fl",
          fencingToken: 41,
          payloadHash: "3b19a0f4...8d2e",
          status: "ROLLED_BACK",
          reason: "ERR_STALE_FENCING_TOKEN (active holder: Raka • #42)",
          createdAt: "18:25:04",
        },
      ],
    })),

  flushOfflineQueue: () => {
    const branchId = useGovernanceStore.getState().activeBranchId;
    if (liveWsClientInstance && get().liveWsState === "CONNECTED") {
      void offlineDb
        .listPendingOps(branchId)
        .then((ops) => {
          for (const op of ops) {
            if (op.status !== "PENDING") continue;
            liveWsClientInstance?.sendCrdtUpdate(
              op.client_op_id,
              op.payload_hash,
              op.update_bytes,
              [
                {
                  node_uuid_path: op.node_uuid_path,
                  fencing_token: op.last_known_fencing_token,
                },
              ]
            );
          }
        })
        .catch(() => {
          // ignore IDB errors
        });
    }
    set((s) => {
      const pendingCount = s.offlineOps.filter((o) => o.status === "PENDING").length;
      return {
        isOffline: false,
        serverAckCursor: s.serverAckCursor + pendingCount,
        offlineOps: s.offlineOps.filter((o) => o.status !== "PENDING"),
      };
    });
  },
}));

// Keep initial environment reference typed & exported
storeReady = true;
export { DEFAULT_ENVIRONMENT };
