import { create } from "zustand";
import { apiClient } from "../api/client";
import { getLoadedSandboxFixtures, isSandboxEnabled } from "../sandbox/runtime";
import type { NodeLockBadge, OfflineOpItem, RemoteCursor } from "../sandbox/types";
import {
  generateUuidV7,
  OfflineSyncDb,
  sha256Hex,
  TESSERA_IDB_NAME,
  type PendingOperationRecord,
} from "../sync/indexedDb";
import {
  base64ToUint8,
  isRootSceneKeyPath,
  LiveBranchWsClient,
  TesseraSyncEngine,
  type LiveWsConnectionState,
  type SelectiveRollbackNotice,
} from "../sync/wsClient";
import {
  DEFAULT_ENVIRONMENT,
  YjsSceneBinding,
  type CsgSpec,
  type LightSpec,
  type LocalYjsUpdateEvent,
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
import { getViewportBridge, registerSceneBridge } from "./storeBridge";

export type SceneNodeLock = NodeLockBadge & {
  pending?: boolean;
  holderUserId?: string;
};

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
  lockedBy: SceneNodeLock | null;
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
  locks: Record<string, SceneNodeLock>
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

// ---------------------------------------------------------------------------
// Module-level live sync state (isolated per branch via connectToken generation)
// ---------------------------------------------------------------------------

const LIVE_SESSION_ID = crypto.randomUUID();
let offlineDbUserId: string | null = null;
let offlineDb: OfflineSyncDb = new OfflineSyncDb(TESSERA_IDB_NAME, null);

function resolveOfflineDb(): OfflineSyncDb {
  const userId = useAuthStore.getState().currentUser?.id ?? null;
  if (userId !== offlineDbUserId) {
    offlineDbUserId = userId;
    offlineDb = new OfflineSyncDb(TESSERA_IDB_NAME, userId);
  }
  return offlineDb;
}

let liveWsClientInstance: LiveBranchWsClient | null = null;
let locksMap: Record<string, SceneNodeLock> = {};
let storeReady = false;
let connectToken = 0;
let reloadCounter = 0;
let stateVectorTimer: ReturnType<typeof setTimeout> | null = null;
let stateVectorTimerBranch: string | null = null;
let lastPersistToastMs = 0;

function showPersistError(message: string): void {
  const now = Date.now();
  if (now - lastPersistToastMs < 1000) return;
  lastPersistToastMs = now;
  useAuthStore.getState().showToast(message);
}

function clearStateVectorTimer(): void {
  if (stateVectorTimer !== null) {
    clearTimeout(stateVectorTimer);
    stateVectorTimer = null;
  }
  stateVectorTimerBranch = null;
}

function scheduleStateVectorPersist(branchId: string): void {
  if (!branchId) return;
  stateVectorTimerBranch = branchId;
  if (stateVectorTimer !== null) {
    clearTimeout(stateVectorTimer);
  }
  stateVectorTimer = setTimeout(() => {
    stateVectorTimer = null;
    const targetBranch = stateVectorTimerBranch;
    stateVectorTimerBranch = null;
    if (!targetBranch) return;
    const binding = sceneBinding;
    void resolveOfflineDb()
      .saveStateVector(targetBranch, binding.encodeStateVectorV1())
      .catch((err) => {
        showPersistError(
          err instanceof Error
            ? `Gagal menyimpan state vector ke IndexedDB: ${err.message}`
            : "Gagal menyimpan state vector ke IndexedDB."
        );
      });
  }, 250);
}

function pendingRecordToItem(op: PendingOperationRecord): OfflineOpItem {
  return {
    clientOpId: op.client_op_id,
    nodeUuidPath: op.node_uuid_path,
    fencingToken: op.last_known_fencing_token,
    payloadHash: `${op.payload_hash.slice(0, 8)}...${op.payload_hash.slice(-4)}`,
    status: op.status,
    reason: op.rollback_reason,
    createdAt: new Date(op.created_at_ms).toISOString().slice(11, 19),
  };
}

function lockProofsForRecord(op: PendingOperationRecord): NodeLockProof[] {
  if (op.lock_proofs && op.lock_proofs.length > 0) {
    return op.lock_proofs.map((p) => ({
      node_uuid_path: p.node_uuid_path,
      fencing_token: p.fencing_token,
    }));
  }
  if (op.last_known_fencing_token > 0 && !isRootSceneKeyPath(op.node_uuid_path)) {
    return [
      {
        node_uuid_path: op.node_uuid_path,
        fencing_token: op.last_known_fencing_token,
      },
    ];
  }
  return [];
}

function handleBindingChange(rawNodes: SceneNodeData[], env: SceneEnvironmentData): void {
  if (!storeReady) return;
  useSceneDocStore.setState({
    nodes: materializeTree(rawNodes, locksMap),
    environment: env,
    canUndo: sceneBinding.canUndo(),
    canRedo: sceneBinding.canRedo(),
  });
}

async function handleLocalUpdate(evt: LocalYjsUpdateEvent): Promise<void> {
  if (!storeReady) return;
  const auth = useAuthStore.getState();
  const docState = useSceneDocStore.getState();
  const isLiveMode = auth.connectionMode === "LIVE_BACKEND";
  const isLive = isLiveMode && Boolean(apiClient.getAccessToken());
  // Pure demo/online sandbox edits remain local-only; live edits and explicit
  // offline queues are persisted durably before any WS transmission.
  if (!isLiveMode && !docState.isOffline) return;

  const branchId = evt.branchId || useGovernanceStore.getState().activeBranchId;
  if (!branchId) return;

  const bindingAtEmit = sceneBinding;
  const tokenAtEmit = connectToken;

  const primaryNodeId = evt.touchedNodeIds[0] ?? null;
  const primaryRootKey = evt.touchedRootKeys[0] ?? null;
  const isRootOnly = primaryNodeId === null && primaryRootKey !== null;
  const primaryPath = primaryNodeId
    ? primaryNodeId
    : primaryRootKey
      ? `scene/${primaryRootKey}`
      : "scene";

  // Never fabricate optimistic fencing tokens: only include locks with an
  // authoritative server-delivered token (`SA7-09`). Root edits send no proofs.
  const lockProofs: NodeLockProof[] = [];
  if (!isRootOnly) {
    for (const nodeId of evt.touchedNodeIds) {
      const token = liveWsClientInstance?.getHeldLockToken(nodeId);
      if (typeof token === "number" && token > 0) {
        lockProofs.push({ node_uuid_path: nodeId, fencing_token: token });
      }
    }
  }
  const primaryToken = isRootOnly
    ? 0
    : primaryNodeId
      ? (liveWsClientInstance?.getHeldLockToken(primaryNodeId) ?? 0)
      : 0;

  const clientOpId = generateUuidV7();
  const db = resolveOfflineDb();

  let persisted: PendingOperationRecord | null = null;
  let persistError: string | null = null;
  try {
    persisted = await db.enqueuePendingOp({
      branch_id: branchId,
      node_uuid_path: primaryPath,
      last_known_fencing_token: primaryToken,
      update_bytes: evt.update,
      client_op_id: clientOpId,
      ...(lockProofs.length > 0 ? { lock_proofs: lockProofs } : {}),
    });
  } catch (err) {
    persistError = err instanceof Error ? err.message : String(err);
    showPersistError(`Gagal menyimpan edit ke IndexedDB: ${persistError}`);
  }

  // Abort silently if branch/binding switched or logout occurred mid-persist.
  if (sceneBinding !== bindingAtEmit || tokenAtEmit !== connectToken) {
    return;
  }
  if ((useGovernanceStore.getState().activeBranchId || branchId) !== branchId) {
    return;
  }

  let payloadHash = persisted?.payload_hash ?? "";
  if (!payloadHash) {
    try {
      payloadHash = await sha256Hex(evt.update);
    } catch {
      payloadHash = "";
    }
    if (sceneBinding !== bindingAtEmit || tokenAtEmit !== connectToken) return;
  }

  const queued: OfflineOpItem = {
    clientOpId,
    nodeUuidPath: primaryPath,
    fencingToken: primaryToken,
    payloadHash: payloadHash
      ? `${payloadHash.slice(0, 8)}...${payloadHash.slice(-4)}`
      : "(hash unavailable)",
    status: "PENDING",
    reason: persistError ? `IndexedDB error: ${persistError}` : null,
    createdAt: new Date().toISOString().slice(11, 19),
  };
  useSceneDocStore.setState((s) => ({
    offlineOps: [...s.offlineOps.filter((op) => op.clientOpId !== clientOpId), queued],
  }));

  const stateNow = useSceneDocStore.getState();
  const canSendNow =
    isLive &&
    !stateNow.isOffline &&
    Boolean(payloadHash) &&
    liveWsClientInstance !== null &&
    stateNow.liveWsState === "CONNECTED";

  if (canSendNow) {
    // Persist-then-send: remove from IDB/UI only when accepted CRDT ACK arrives.
    liveWsClientInstance!.sendCrdtUpdate(
      clientOpId,
      payloadHash,
      evt.update,
      lockProofs
    );
  }
  scheduleStateVectorPersist(branchId);
}

function createSceneBinding(branchId = ""): YjsSceneBinding {
  return new YjsSceneBinding({
    branchId,
    onChange: (rawNodes, env) => handleBindingChange(rawNodes, env),
    onLocalUpdate: (evt) => {
      void handleLocalUpdate(evt);
    },
  });
}

let sceneBinding: YjsSceneBinding = createSceneBinding();

export function getActiveYjsBinding(): YjsSceneBinding {
  return sceneBinding;
}

async function refreshPendingOpsFromDb(branchId: string, token: number): Promise<void> {
  try {
    const ops = await resolveOfflineDb().listPendingOps(branchId);
    if (token !== connectToken) return;
    useSceneDocStore.setState({ offlineOps: ops.map(pendingRecordToItem) });
  } catch (err) {
    if (token !== connectToken) return;
    showPersistError(
      err instanceof Error
        ? `Gagal membaca antrian IndexedDB: ${err.message}`
        : "Gagal membaca antrian IndexedDB."
    );
  }
}

/**
 * Fetches a fresh authoritative REST snapshot, replaces the local Y.Doc entirely
 * (`replaceWithRemoteState`), and replays only still-PENDING IndexedDB ops.
 * Used for selective rollback (`SA7-05`) and `BranchUpdated { requires_full_reload }`.
 */
async function reloadAuthoritativeState(branchId: string, token: number): Promise<void> {
  const reloadId = ++reloadCounter;
  const isStale = () => token !== connectToken || reloadId !== reloadCounter;
  try {
    const snapshot = await apiClient.getBranchSnapshot(branchId);
    if (isStale()) return;
    const binding = sceneBinding;
    binding.setBranchId(branchId);
    const updateBytes = snapshot.state_update_b64
      ? base64ToUint8(snapshot.state_update_b64)
      : new Uint8Array();
    binding.replaceWithRemoteState(updateBytes);

    const currentUser = useAuthStore.getState().currentUser;
    const nextLocks: Record<string, SceneNodeLock> = {};
    for (const lock of snapshot.active_locks) {
      const isMine = Boolean(currentUser && lock.holder_user_id === currentUser.id);
      nextLocks[lock.node_uuid_path] = {
        displayName: isMine
          ? (currentUser?.displayName.split(" ")[0] ?? "You")
          : lock.holder_user_id.slice(0, 6),
        fencingToken: lock.fencing_token,
        color: isMine ? "#F2542D" : colorForUser(lock.holder_user_id),
        pending: false,
        holderUserId: lock.holder_user_id,
      };
      if (isMine) {
        liveWsClientInstance?.trackHeldLock(lock.node_uuid_path, lock.fencing_token);
      }
    }
    locksMap = nextLocks;
    useSceneDocStore.setState({
      nodes: materializeTree(binding.getNodesSnapshot(), locksMap),
      environment: binding.getEnvironment(),
      serverAckCursor: snapshot.branch_sequence,
      canUndo: binding.canUndo(),
      canRedo: binding.canRedo(),
    });

    const db = resolveOfflineDb();
    await Promise.allSettled([
      db.saveLocalSnapshot({
        branch_id: branchId,
        snapshot_bytes: binding.encodeFullStateV1(),
        server_ack_cursor: snapshot.branch_sequence,
        updated_at_ms: Date.now(),
      }),
      db.saveStateVector(branchId, binding.encodeStateVectorV1()),
    ]);
    // A newer reload or branch/binding switch may have happened while awaiting
    // IndexedDB. A superseded reload must never re-apply its stale pending queue
    // (which can still contain operations rejected by later ACKs).
    if (isStale() || sceneBinding !== binding) return;

    const remaining = (await db.listPendingOps(branchId)).filter(
      (op) => op.status === "PENDING"
    );
    if (isStale() || sceneBinding !== binding) return;

    const client = liveWsClientInstance;
    for (const op of remaining) {
      if (isStale() || sceneBinding !== binding) break;
      // Re-apply surviving local pending edits on top of the authoritative snapshot.
      binding.applyRemoteUpdate(op.update_bytes);
      if (
        client &&
        useSceneDocStore.getState().liveWsState === "CONNECTED" &&
        !useSceneDocStore.getState().isOffline
      ) {
        client.sendCrdtUpdate(
          op.client_op_id,
          op.payload_hash,
          op.update_bytes,
          lockProofsForRecord(op)
        );
      }
    }
    if (isStale() || sceneBinding !== binding) return;
    scheduleStateVectorPersist(branchId);
  } catch (err) {
    if (isStale()) return;
    useAuthStore
      .getState()
      .showToast(
        err instanceof Error
          ? err.message
          : "Gagal memuat ulang snapshot authoritative dari server."
      );
  }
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
  remoteCursors: RemoteCursor[];
  collaborators: CollaboratorPresence[];
  isOffline: boolean;
  serverAckCursor: number;
  offlineOps: OfflineOpItem[];
  rollbackBanner: SelectiveRollbackNotice | null;

  connectLiveBranchWs: (branchId: string) => Promise<void>;
  disconnectLiveBranchWs: () => void;
  resetTenantSceneState: () => void;
  resetForLogout: () => void;
  hydrateSandboxScene: () => void;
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
  selectedNodeId: "",
  selectedNodeIds: [],
  canUndo: false,
  canRedo: false,
  remoteCursors: [],
  collaborators: [],
  isOffline: false,
  serverAckCursor: 0,
  offlineOps: [],
  rollbackBanner: null,

  connectLiveBranchWs: async (branchId) => {
    if (
      useAuthStore.getState().connectionMode !== "LIVE_BACKEND" ||
      !apiClient.getAccessToken()
    ) {
      return;
    }

    // Generation guard: any prior connect/disconnect becomes stale (`SA7-02`).
    const token = ++connectToken;
    clearStateVectorTimer();

    if (liveWsClientInstance) {
      const prevClient = liveWsClientInstance;
      liveWsClientInstance = null;
      prevClient.disconnect();
    }

    // Per-branch Y.Doc isolation: destroy the previous binding and create a fresh
    // one so branch A's nodes/undo history can never leak into branch B (`AUDIT-P1-26`).
    const prevBinding = sceneBinding;
    const nextBinding = createSceneBinding(branchId);
    sceneBinding = nextBinding;
    prevBinding.destroy();

    locksMap = {};
    useSceneDocStore.setState({
      liveWsState: "CONNECTING",
      nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap),
      environment: nextBinding.getEnvironment(),
      canUndo: false,
      canRedo: false,
      remoteCursors: [],
      collaborators: [],
      rollbackBanner: null,
      offlineOps: [],
      serverAckCursor: 0,
    });

    if (token !== connectToken) return;

    const db = resolveOfflineDb();
    const engine = new TesseraSyncEngine(db);
    let client: LiveBranchWsClient | null = null;

    const isCurrent = () => token === connectToken && sceneBinding === nextBinding;

    const applyActiveLock = (
      nodeUuidPath: string,
      holderUserId: string,
      fencingToken: number
    ) => {
      if (!isCurrent()) return;
      const currentUser = useAuthStore.getState().currentUser;
      const members = useGovernanceStore.getState().members;
      const memberName =
        currentUser?.id === holderUserId
          ? currentUser.displayName.split(" ")[0]
          : members.find((m) => m.user_id === holderUserId)?.displayName.split(" ")[0];
      const displayName = memberName ?? holderUserId.slice(0, 6);
      const isMine = holderUserId === currentUser?.id;
      locksMap = {
        ...locksMap,
        [nodeUuidPath]: {
          displayName,
          fencingToken,
          color: isMine ? "#F2542D" : colorForUser(holderUserId),
          pending: false,
          holderUserId,
        },
      };
      if (isMine) {
        client?.trackHeldLock(nodeUuidPath, fencingToken);
      }
      set({ nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap) });
    };

    const confirmOwnLock = (nodeUuidPath: string, fencingToken: number) => {
      if (!isCurrent()) return;
      const currentUser = useAuthStore.getState().currentUser;
      if (!currentUser) return;
      const me = currentUser.displayName.split(" ")[0] ?? "You";
      locksMap = {
        ...locksMap,
        [nodeUuidPath]: {
          displayName: me,
          fencingToken,
          color: "#F2542D",
          pending: false,
          holderUserId: currentUser.id,
        },
      };
      client?.trackHeldLock(nodeUuidPath, fencingToken);
      set({ nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap) });
    };

    const clearLock = (nodeUuidPath: string) => {
      if (!isCurrent()) return;
      if (!(nodeUuidPath in locksMap)) return;
      const next = { ...locksMap };
      delete next[nodeUuidPath];
      locksMap = next;
      client?.untrackHeldLock(nodeUuidPath);
      set({ nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap) });
    };

    client = new LiveBranchWsClient(
      {
        onStateChange: (liveWsState) => {
          if (!isCurrent()) return;
          set({ liveWsState });
        },
        onSnapshotBootstrap: (snapshot) => {
          if (!isCurrent()) return;
          const updateBytes = snapshot.state_update_b64
            ? base64ToUint8(snapshot.state_update_b64)
            : new Uint8Array();
          nextBinding.replaceWithRemoteState(updateBytes);

          const currentUser = useAuthStore.getState().currentUser;
          const nextLocks: Record<string, SceneNodeLock> = {};
          for (const lock of snapshot.active_locks) {
            const isMine = Boolean(currentUser && lock.holder_user_id === currentUser.id);
            nextLocks[lock.node_uuid_path] = {
              displayName: isMine
                ? (currentUser?.displayName.split(" ")[0] ?? "You")
                : lock.holder_user_id.slice(0, 6),
              fencingToken: lock.fencing_token,
              color: isMine ? "#F2542D" : colorForUser(lock.holder_user_id),
              pending: false,
              holderUserId: lock.holder_user_id,
            };
            if (isMine) {
              client?.trackHeldLock(lock.node_uuid_path, lock.fencing_token);
            }
          }
          locksMap = nextLocks;
          set({
            nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap),
            environment: nextBinding.getEnvironment(),
            serverAckCursor: snapshot.branch_sequence,
            canUndo: nextBinding.canUndo(),
            canRedo: nextBinding.canRedo(),
            remoteCursors: [],
          });
          set({ collaborators: [] });

          void db
            .saveLocalSnapshot({
              branch_id: branchId,
              snapshot_bytes: nextBinding.encodeFullStateV1(),
              server_ack_cursor: snapshot.branch_sequence,
              updated_at_ms: Date.now(),
            })
            .catch((err) => {
              showPersistError(
                err instanceof Error
                  ? `Gagal menyimpan snapshot lokal: ${err.message}`
                  : "Gagal menyimpan snapshot lokal."
              );
            });
          void db.saveStateVector(branchId, nextBinding.encodeStateVectorV1()).catch((err) => {
            showPersistError(
              err instanceof Error
                ? `Gagal menyimpan state vector: ${err.message}`
                : "Gagal menyimpan state vector."
            );
          });
          void refreshPendingOpsFromDb(branchId, token);
        },
        onEvent: (evt) => {
          if (!isCurrent()) return;
          if (evt.event === "NodeLockAcquired") {
            applyActiveLock(
              evt.data.node_uuid_path,
              evt.data.holder_user_id,
              evt.data.fencing_token
            );
          } else if (evt.event === "NodeLockRenewed") {
            const path = evt.data.node_uuid_path;
            const existing = locksMap[path];
            const currentUser = useAuthStore.getState().currentUser;
            if (existing) {
              locksMap = {
                ...locksMap,
                [path]: {
                  ...existing,
                  fencingToken: evt.data.fencing_token,
                  pending: false,
                },
              };
              if (
                existing.holderUserId === currentUser?.id ||
                existing.pending ||
                client?.getHeldLockToken(path) === evt.data.fencing_token
              ) {
                client?.trackHeldLock(path, evt.data.fencing_token);
              }
              set({ nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap) });
            } else if (client?.getHeldLockToken(path) === evt.data.fencing_token) {
              client?.trackHeldLock(path, evt.data.fencing_token);
            }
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
              nextBinding.applyRemoteUpdate(base64ToUint8(evt.data.update_bytes));
              scheduleStateVectorPersist(branchId);
            }
          } else if (evt.event === "BranchUpdated") {
            const data = evt.data as typeof evt.data & {
              requires_full_reload?: boolean;
              branch_sequence?: number;
            };
            if (data.branch_id && data.branch_id !== branchId) return;
            if (data.requires_full_reload === true) {
              // Merge / release epoch change: full authoritative reload (`AUDIT-P0-06`).
              void reloadAuthoritativeState(branchId, token);
            }
          }
        },
        onAck: (ack, _frame, kind, lockNodeUuidPath) => {
          if (!isCurrent()) return;
          const effectiveKind: "CrdtUpdate" | "Lock" | "Replay" | undefined =
            kind ??
            (ack.client_op_id
              ? "CrdtUpdate"
              : typeof ack.fencing_token === "number"
                ? "Lock"
                : undefined);

          if (effectiveKind === "Lock") {
            if (lockNodeUuidPath) {
              if (
                ack.accepted &&
                typeof ack.fencing_token === "number" &&
                ack.fencing_token > 0
              ) {
                confirmOwnLock(lockNodeUuidPath, ack.fencing_token);
              } else if (!ack.accepted) {
                const existing = locksMap[lockNodeUuidPath];
                if (existing?.pending) {
                  const next = { ...locksMap };
                  delete next[lockNodeUuidPath];
                  locksMap = next;
                  set({ nodes: materializeTree(nextBinding.getNodesSnapshot(), locksMap) });
                }
                useAuthStore
                  .getState()
                  .showToast(
                    `Permintaan lock ditolak server (${ack.error_code ?? "ERR_LOCK_REJECTED"}).`
                  );
              }
            }
            // NEVER advance server_ack_cursor from lock ACKs (`AUDIT-P1-17`).
            return;
          }

          if (!ack.accepted) return;

          if (ack.client_op_id) {
            set((s) => ({
              offlineOps: s.offlineOps.filter((op) => op.clientOpId !== ack.client_op_id),
            }));
          }
          if (
            (effectiveKind === "CrdtUpdate" || effectiveKind === "Replay") &&
            ack.branch_sequence > 0
          ) {
            set((s) => ({
              serverAckCursor: Math.max(s.serverAckCursor, ack.branch_sequence),
            }));
            scheduleStateVectorPersist(branchId);
          }
        },
        onSelectiveRollback: (notices) => {
          if (!isCurrent()) return;
          const first = notices[0];
          if (!first) return;
          set((s) => {
            const merged = new Map(s.offlineOps.map((op) => [op.clientOpId, op]));
            for (const n of notices) {
              const existing = merged.get(n.clientOpId);
              merged.set(n.clientOpId, {
                clientOpId: n.clientOpId,
                nodeUuidPath: n.nodeUuidPath,
                fencingToken: existing?.fencingToken ?? 0,
                payloadHash: existing?.payloadHash ?? n.errorCode,
                status:
                  n.errorCode === "ERR_IDEMPOTENCY_PAYLOAD_MISMATCH" ||
                  n.errorCode === "ERR_PAYLOAD_HASH_MISMATCH"
                    ? "PAYLOAD_MISMATCH"
                    : "ROLLED_BACK",
                reason: n.message,
                createdAt:
                  existing?.createdAt ?? new Date(n.occurredAtMs).toISOString().slice(11, 19),
              });
            }
            return {
              rollbackBanner: first,
              offlineOps: Array.from(merged.values()),
            };
          });
          void reloadAuthoritativeState(branchId, token);
        },
        onReconnected: () => {
          if (!isCurrent()) return;
          scheduleStateVectorPersist(branchId);
          void refreshPendingOpsFromDb(branchId, token);
        },
        onError: (reason) => {
          if (!isCurrent()) return;
          useAuthStore.getState().showToast(reason);
        },
      },
      engine
    );

    liveWsClientInstance = client;
    // Fetch REST snapshot bootstrap first so full scene state & active locks appear immediately
    await client.bootstrapFromRestSnapshot(branchId);
    if (token !== connectToken) {
      client.disconnect();
      return;
    }
    await client.connect(branchId);
    if (token !== connectToken) {
      client.disconnect();
    }
  },

  disconnectLiveBranchWs: () => {
    connectToken += 1;
    clearStateVectorTimer();
    const prevClient = liveWsClientInstance;
    liveWsClientInstance = null;
    prevClient?.disconnect();
    locksMap = {};
    set((s) => ({
      liveWsState: "DISCONNECTED",
      collaborators: [],
      remoteCursors: [],
      rollbackBanner: null,
      offlineOps: [],
      // Never re-materialize from `sceneBinding`: after a tenant reset the old
      // binding is empty/stale and must not resurrect previous-tenant nodes.
      nodes: s.nodes.map((n) => (n.lockedBy ? { ...n, lockedBy: null } : n)),
    }));
  },

  /**
   * Full tenant-scene isolation reset: disconnects live WS, clears nodes/locks/GLB,
   * resets org-scoped selection/annotations/branch IDs, and installs a fresh Y.Doc.
   * Does NOT touch IndexedDB (that is reserved for logoutAccount -> resetForLogout).
   */
  resetTenantSceneState: () => {
    connectToken += 1;
    clearStateVectorTimer();
    const prevClient = liveWsClientInstance;
    liveWsClientInstance = null;
    prevClient?.disconnect();

    const prevBinding = sceneBinding;
    const freshBinding = createSceneBinding("");
    sceneBinding = freshBinding;
    prevBinding.destroy();
    locksMap = {};

    const prevGlb = get().activeGlbUrl;
    if (prevGlb && prevGlb.startsWith("blob:")) {
      try {
        URL.revokeObjectURL(prevGlb);
      } catch {
        // ignore revoke errors
      }
    }

    set({
      liveWsState: "DISCONNECTED",
      activeGlbUrl: null,
      activeGlbFileName: null,
      nodes: materializeTree(freshBinding.getNodesSnapshot(), locksMap),
      environment: freshBinding.getEnvironment(),
      selectedNodeId: "",
      selectedNodeIds: [],
      canUndo: false,
      canRedo: false,
      remoteCursors: [],
      collaborators: [],
      isOffline: false,
      serverAckCursor: 0,
      offlineOps: [],
      rollbackBanner: null,
    });

    // Clear org-scoped annotations, active branch/scene IDs, selection, and
    // tenant-scoped viewport state (audit report, live stats, edit selections).
    useGovernanceStore.getState().resetForLogout();
    getViewportBridge().resetForLogout();
  },

  resetForLogout: () => {
    get().resetTenantSceneState();

    // Clear the last-active tenant DB and the current-user namespaced DB so logout
    // always purges offline queues even if auth state changed first (`SA7-06`).
    const dbsToClear = new Map<string, OfflineSyncDb>();
    dbsToClear.set(offlineDb.dbName, offlineDb);
    const currentUserId = useAuthStore.getState().currentUser?.id ?? null;
    if (currentUserId) {
      const userDb = new OfflineSyncDb(TESSERA_IDB_NAME, currentUserId);
      dbsToClear.set(userDb.dbName, userDb);
    }
    if (offlineDbUserId) {
      const trackedUserDb = new OfflineSyncDb(TESSERA_IDB_NAME, offlineDbUserId);
      dbsToClear.set(trackedUserDb.dbName, trackedUserDb);
    }
    offlineDbUserId = null;
    offlineDb = new OfflineSyncDb(TESSERA_IDB_NAME, null);
    for (const db of dbsToClear.values()) {
      void db.clearAll().catch((err) => {
        showPersistError(
          err instanceof Error
            ? `Gagal membersihkan IndexedDB offline saat logout: ${err.message}`
            : "Gagal membersihkan IndexedDB offline saat logout."
        );
      });
    }
  },

  hydrateSandboxScene: () => {
    connectToken += 1;
    clearStateVectorTimer();
    const prevClient = liveWsClientInstance;
    liveWsClientInstance = null;
    prevClient?.disconnect();

    const prevBinding = sceneBinding;
    const freshBinding = createSceneBinding("");
    sceneBinding = freshBinding;
    prevBinding.destroy();

    const fx = isSandboxEnabled() ? getLoadedSandboxFixtures() : null;
    if (!fx) {
      locksMap = {};
      set({
        liveWsState: "DISCONNECTED",
        activeGlbUrl: null,
        activeGlbFileName: null,
        nodes: materializeTree(freshBinding.getNodesSnapshot(), locksMap),
        environment: freshBinding.getEnvironment(),
        selectedNodeId: "",
        selectedNodeIds: [],
        canUndo: false,
        canRedo: false,
        remoteCursors: [],
        collaborators: [],
        isOffline: false,
        serverAckCursor: 0,
        offlineOps: [],
        rollbackBanner: null,
      });
      return;
    }

    freshBinding.seedNodes(fx.SANDBOX_SCENE_NODES, fx.SANDBOX_ASSET_VER_ID);
    locksMap = { ...fx.SANDBOX_INITIAL_LOCKS };
    set({
      liveWsState: "DISCONNECTED",
      activeGlbUrl: null,
      activeGlbFileName: null,
      nodes: materializeTree(freshBinding.getNodesSnapshot(), locksMap),
      environment: freshBinding.getEnvironment(),
      selectedNodeId: "root/chassis/spoiler_rear",
      selectedNodeIds: ["root/chassis/spoiler_rear"],
      canUndo: false,
      canRedo: false,
      remoteCursors: [...fx.SANDBOX_REMOTE_CURSORS],
      collaborators: [],
      isOffline: false,
      serverAckCursor: 1428,
      offlineOps: [...fx.SANDBOX_OFFLINE_OPS],
      rollbackBanner: null,
    });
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
    const auth = useAuthStore.getState();
    const currentUser = auth.currentUser;
    const me = currentUser?.displayName.split(" ")[0] ?? "You";
    const target = get().nodes.find((n) => n.id === id);
    if (!target) return;

    const existing = locksMap[id] ?? null;
    const isMine = existing
      ? existing.holderUserId
        ? existing.holderUserId === currentUser?.id
        : existing.displayName === me
      : false;

    if (existing && !isMine) {
      auth.showToast(
        `Node terkunci oleh ${existing.displayName} (fencing token #${existing.fencingToken}).`
      );
      return;
    }

    if (existing && isMine) {
      if (existing.pending) {
        const next = { ...locksMap };
        delete next[id];
        locksMap = next;
        set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
        auth.showToast(`Permintaan lock pada ${target.name} dibatalkan.`);
        return;
      }
      if (
        liveWsClientInstance &&
        get().liveWsState === "CONNECTED" &&
        existing.fencingToken > 0
      ) {
        liveWsClientInstance.sendReleaseNodeLock(id, existing.fencingToken);
        liveWsClientInstance.untrackHeldLock(id);
      }
      const next = { ...locksMap };
      delete next[id];
      locksMap = next;
      set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
      auth.showToast(`Lock pada ${target.name} dilepas.`);
      return;
    }

    if (!liveWsClientInstance || get().liveWsState !== "CONNECTED" || !currentUser) {
      auth.showToast(
        `Lock node memerlukan koneksi WebSocket live (${target.name}).`
      );
      return;
    }

    const acquireRequestId = crypto.randomUUID();
    const sent = liveWsClientInstance.sendAcquireNodeLock(id, acquireRequestId);
    if (!sent) {
      auth.showToast(`Gagal mengirim permintaan lock untuk ${target.name}.`);
      return;
    }
    locksMap = {
      ...locksMap,
      [id]: {
        displayName: me,
        fencingToken: 0,
        color: "#F2542D",
        pending: true,
        holderUserId: currentUser.id,
      },
    };
    set({ nodes: materializeTree(sceneBinding.getNodesSnapshot(), locksMap) });
    auth.showToast(
      `Meminta lock pada ${target.name} — menunggu fencing token dari server...`
    );
  },

  acquireLockIfFree: (id) => {
    const target = get().nodes.find((n) => n.id === id);
    if (!target || locksMap[id]) return;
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
    const branchId =
      sceneBinding.getBranchId() || useGovernanceStore.getState().activeBranchId;
    const client = liveWsClientInstance;
    if (!client || get().liveWsState !== "CONNECTED") {
      useAuthStore
        .getState()
        .showToast(
          "Tidak dapat flush antrian: WebSocket belum terhubung. Operasi tetap tersimpan di IndexedDB."
        );
      return;
    }
    if (!branchId) {
      useAuthStore.getState().showToast("Branch aktif belum tersedia untuk flush antrian.");
      return;
    }

    const token = connectToken;
    const db = resolveOfflineDb();
    void db
      .listPendingOps(branchId)
      .then((ops) => {
        if (token !== connectToken || liveWsClientInstance !== client) return;
        const pending = ops.filter((op) => op.status === "PENDING");
        let sent = 0;
        for (const op of pending) {
          if (get().liveWsState !== "CONNECTED") break;
          const ok = client.sendCrdtUpdate(
            op.client_op_id,
            op.payload_hash,
            op.update_bytes,
            lockProofsForRecord(op)
          );
          if (ok) sent += 1;
        }
        if (sent > 0) {
          set({ isOffline: false });
          useAuthStore
            .getState()
            .showToast(`Mengirim ${sent} operasi tertunda; menunggu ACK server.`);
        } else if (pending.length === 0) {
          set({ isOffline: false });
        } else {
          useAuthStore
            .getState()
            .showToast("Gagal mengirim antrian operasi (WebSocket tidak siap).");
        }
        // UI queue and server_ack_cursor are only cleared/advanced by accepted ACKs.
        scheduleStateVectorPersist(branchId);
      })
      .catch((err) => {
        showPersistError(
          err instanceof Error
            ? `Gagal membaca antrian IndexedDB: ${err.message}`
            : "Gagal membaca antrian IndexedDB."
        );
      });
  },
}));

registerSceneBridge({
  disconnectLiveBranchWs: () => useSceneDocStore.getState().disconnectLiveBranchWs(),
  resetTenantSceneState: () => useSceneDocStore.getState().resetTenantSceneState(),
  resetForLogout: () => useSceneDocStore.getState().resetForLogout(),
  hydrateSandboxScene: () => useSceneDocStore.getState().hydrateSandboxScene(),
});

// Keep initial environment reference typed & exported
storeReady = true;
export { DEFAULT_ENVIRONMENT };
