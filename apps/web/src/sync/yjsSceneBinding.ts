import * as Y from "yjs";

/** Shared CRDT root keys mirrored 1:1 with `crates/sync-server/src/merge/engine.rs`. */
export const SCENE_ROOT_KEY = "scene";
export const SCENE_NODES_KEY = "nodes";
export const SCENE_ACTIVE_ASSET_KEY = "active_asset_version_id";
export const SCENE_ENV_KEY = "environment";

export const LOCAL_ORIGIN = "local";
export const REMOTE_ORIGIN = "remote";
export const SEED_ORIGIN = "seed";

/** Hard cap on retained per-user undo/redo entries to bound memory (`SA7-21`). */
export const MAX_UNDO_STACK = 100;

/** Position (3), Rotation Euler radians (3), Scale (3). */
export type Transform9 = [
  number,
  number,
  number,
  number,
  number,
  number,
  number,
  number,
  number,
];

export type NodeKind =
  | "primitive"
  | "csg"
  | "glb_part"
  | "group"
  | "light"
  | "editable_mesh";

export type PrimitiveType =
  | "box"
  | "sphere"
  | "cylinder"
  | "cone"
  | "torus"
  | "plane"
  | "capsule";

export interface PrimitiveSpec {
  type: PrimitiveType;
  params: Record<string, number>;
}

export interface MaterialSpec {
  preset?: string;
  color: string;
  metalness: number;
  roughness: number;
  clearcoat?: number;
  clearcoatRoughness?: number;
  /** Index of refraction (glass ≈ 1.5, diamond ≈ 2.4). Default 1.5. */
  ior?: number;
  /** Dielectric specular intensity multiplier. Default 1. */
  specularIntensity?: number;
  /** 0 = opaque, 1 = full transmission (glass-like). Default 0. */
  transmission?: number;
  /** Refraction volume thickness for transmission. Default 0. */
  thickness?: number;
  attenuationColor?: string;
  attenuationDistance?: number;
  /** Fabric-like retro-reflection sheen amount (0..1). Default 0. */
  sheen?: number;
  sheenRoughness?: number;
  sheenColor?: string;
  /** Anisotropic highlight stretch for brushed metal (0..1). Default 0. */
  anisotropy?: number;
  /** Thin-film iridescence (0..1). Default 0. */
  iridescence?: number;
  /** Environment map brightness multiplier. Default 1.15. */
  envMapIntensity?: number;
  opacity?: number;
  emissive?: string;
  emissiveIntensity?: number;
}

export interface LightSpec {
  lightType: "point" | "spot" | "directional";
  color: string;
  intensity: number;
  distance?: number;
  angle?: number;
  castShadow?: boolean;
}

export interface CsgSpec {
  op: "union" | "subtract" | "intersect";
  childOrder: string[];
}

export interface MeshEditOp {
  op: string;
  [key: string]: unknown;
}

export interface SceneEnvironmentData {
  preset: "studio_softbox" | "automotive_rim" | "daylight" | "dark_clay";
  exposure: number;
  gridVisible: boolean;
  snapSize: number;
  angleSnapDeg: number;
}

export interface SceneNodeData {
  id: string;
  parent_id: string | null;
  name: string;
  kind: NodeKind;
  transform: Transform9;
  material: MaterialSpec | null;
  lighting: LightSpec | null;
  primitive: PrimitiveSpec | null;
  csg: CsgSpec | null;
  glb_node_path: string | null;
  mesh_ops: MeshEditOp[] | null;
  visible: boolean;
  deleted: boolean;
}

export interface LocalYjsUpdateEvent {
  update: Uint8Array;
  touchedNodeIds: string[];
  /** Root-level CRDT keys changed directly (`environment`, `active_asset_version_id`, `nodes`). */
  touchedRootKeys: string[];
  isUndoRedo: boolean;
  /** Branch this update was authored against, captured at emit time. */
  branchId: string;
}

export interface YjsSceneBindingOptions {
  branchId?: string;
  onLocalUpdate?: (evt: LocalYjsUpdateEvent) => void;
  onChange?: (nodes: SceneNodeData[], env: SceneEnvironmentData) => void;
}

export const DEFAULT_TRANSFORM: Transform9 = [0, 0, 0, 0, 0, 0, 1, 1, 1];

export const DEFAULT_MATERIAL: MaterialSpec = {
  preset: "matte_clay",
  color: "#B4B4BC",
  metalness: 0.15,
  roughness: 0.55,
  clearcoat: 0,
  opacity: 1,
  emissive: "#000000",
  emissiveIntensity: 0,
};

export const DEFAULT_ENVIRONMENT: SceneEnvironmentData = {
  preset: "studio_softbox",
  exposure: 1.0,
  gridVisible: true,
  snapSize: 0.25,
  angleSnapDeg: 15,
};

export const DEFAULT_PRIMITIVE_PARAMS: Record<PrimitiveType, Record<string, number>> = {
  box: { width: 1, height: 1, depth: 1, widthSegments: 1, heightSegments: 1, depthSegments: 1 },
  sphere: { radius: 0.6, widthSegments: 32, heightSegments: 24 },
  cylinder: { radiusTop: 0.5, radiusBottom: 0.5, height: 1.2, radialSegments: 32 },
  cone: { radius: 0.55, height: 1.2, radialSegments: 32 },
  torus: { radius: 0.55, tube: 0.18, radialSegments: 20, tubularSegments: 48 },
  plane: { width: 2, height: 2, widthSegments: 1, heightSegments: 1 },
  capsule: { radius: 0.35, length: 0.8, capSegments: 8, radialSegments: 20 },
};

function makeNodeId(prefix: string): string {
  const short =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(16).slice(2, 10);
  return `node/${prefix}_${short}`;
}

function roundNum(v: number): number {
  return Math.round(v * 10000) / 10000;
}

function sanitizeTransform(raw: unknown): Transform9 {
  if (!Array.isArray(raw) || raw.length !== 9) return [...DEFAULT_TRANSFORM];
  return [
    typeof raw[0] === "number" ? raw[0] : 0,
    typeof raw[1] === "number" ? raw[1] : 0,
    typeof raw[2] === "number" ? raw[2] : 0,
    typeof raw[3] === "number" ? raw[3] : 0,
    typeof raw[4] === "number" ? raw[4] : 0,
    typeof raw[5] === "number" ? raw[5] : 0,
    typeof raw[6] === "number" ? raw[6] : 1,
    typeof raw[7] === "number" ? raw[7] : 1,
    typeof raw[8] === "number" ? raw[8] : 1,
  ];
}

function readNodeEntry(id: string, entry: Y.Map<unknown>): SceneNodeData {
  const parentRaw = entry.get("parent_id");
  const nameRaw = entry.get("name");
  const kindRaw = entry.get("kind");
  const matRaw = entry.get("material");
  const lightRaw = entry.get("lighting");
  const primRaw = entry.get("primitive");
  const csgRaw = entry.get("csg");
  const glbRaw = entry.get("glb_node_path");
  const meshOpsRaw = entry.get("mesh_ops");
  const visibleRaw = entry.get("visible");
  const deletedRaw = entry.get("deleted");

  return {
    id,
    parent_id: typeof parentRaw === "string" ? parentRaw : null,
    name: typeof nameRaw === "string" ? nameRaw : id,
    kind:
      kindRaw === "primitive" ||
      kindRaw === "csg" ||
      kindRaw === "glb_part" ||
      kindRaw === "group" ||
      kindRaw === "light" ||
      kindRaw === "editable_mesh"
        ? kindRaw
        : "group",
    transform: sanitizeTransform(entry.get("transform")),
    material:
      matRaw && typeof matRaw === "object" && !Array.isArray(matRaw)
        ? ({ ...(matRaw as MaterialSpec) })
        : null,
    lighting:
      lightRaw && typeof lightRaw === "object" && !Array.isArray(lightRaw)
        ? ({ ...(lightRaw as LightSpec) })
        : null,
    primitive:
      primRaw && typeof primRaw === "object" && !Array.isArray(primRaw)
        ? {
            type: (primRaw as PrimitiveSpec).type,
            params: { ...(primRaw as PrimitiveSpec).params },
          }
        : null,
    csg:
      csgRaw && typeof csgRaw === "object" && !Array.isArray(csgRaw)
        ? {
            op: (csgRaw as CsgSpec).op,
            childOrder: [...((csgRaw as CsgSpec).childOrder ?? [])],
          }
        : null,
    glb_node_path: typeof glbRaw === "string" ? glbRaw : null,
    mesh_ops: Array.isArray(meshOpsRaw)
      ? (meshOpsRaw.map((op) => ({ ...(op as MeshEditOp) })) as MeshEditOp[])
      : null,
    visible: typeof visibleRaw === "boolean" ? visibleRaw : true,
    deleted: typeof deletedRaw === "boolean" ? deletedRaw : false,
  };
}

function writeNodeEntry(entry: Y.Map<unknown>, node: Omit<SceneNodeData, "id">): void {
  entry.set("parent_id", node.parent_id);
  entry.set("name", node.name);
  entry.set("kind", node.kind);
  entry.set("transform", [...node.transform]);
  entry.set("material", node.material ? { ...node.material } : null);
  entry.set("lighting", node.lighting ? { ...node.lighting } : null);
  entry.set(
    "primitive",
    node.primitive ? { type: node.primitive.type, params: { ...node.primitive.params } } : null
  );
  entry.set(
    "csg",
    node.csg ? { op: node.csg.op, childOrder: [...node.csg.childOrder] } : null
  );
  entry.set("glb_node_path", node.glb_node_path);
  entry.set("mesh_ops", node.mesh_ops ? node.mesh_ops.map((o) => ({ ...o })) : null);
  entry.set("visible", node.visible);
  entry.set("deleted", node.deleted);
}

/**
 * Granular `Yjs` CRDT binding mirroring `crates/sync-server/src/merge/engine.rs` 1:1.
 *
 * Isolates local undo/redo per user via `Y.UndoManager` (`trackedOrigins = { LOCAL_ORIGIN }`)
 * so calling `undo()` never reverts edits made by remote collaborators.
 */
export class YjsSceneBinding {
  doc: Y.Doc;
  rootMap: Y.Map<unknown>;
  undoManager: Y.UndoManager;

  private readonly onLocalUpdate?: (evt: LocalYjsUpdateEvent) => void;
  private readonly onChange?: (nodes: SceneNodeData[], env: SceneEnvironmentData) => void;
  private currentTouchedIds = new Set<string>();
  /** Branch this binding is currently attached to; captured on emitted local updates. */
  branchId: string;
  private readonly nodeIdByMap = new WeakMap<object, string>();
  private readonly updateListener: (
    update: Uint8Array,
    origin: unknown,
    doc: Y.Doc,
    tr: Y.Transaction
  ) => void;
  private readonly stackItemAddedListener: (event: { type: "undo" | "redo" }) => void;

  // Gesture coalescing (`SA7-21`): drag loops can wrap mutations in
  // beginGesture()/endGesture() so SHA-256 + WS emission happens once per gesture.
  private gestureDepth = 0;
  private pendingGestureUpdates: Uint8Array[] = [];
  private pendingGestureNodeIds = new Set<string>();
  private pendingGestureRootKeys = new Set<string>();
  private pendingGestureUndoRedo = false;

  constructor(options: YjsSceneBindingOptions = {}) {
    this.onLocalUpdate = options.onLocalUpdate;
    this.onChange = options.onChange;
    this.branchId = options.branchId ?? "";

    this.updateListener = (update, origin, _doc, tr) => {
      const nodesMap = this.peekNodesMap();
      if (nodesMap) {
        nodesMap.forEach((entry, key) => {
          if (entry instanceof Y.Map) {
            this.nodeIdByMap.set(entry, key);
          }
        });
      }

      const isUndoRedo = origin === this.undoManager;
      const isLocal = origin === LOCAL_ORIGIN || isUndoRedo;

      let touchedNodeIds: string[] = [];
      let touchedRootKeys: string[] = [];
      if (isLocal) {
        const ids = new Set<string>(this.currentTouchedIds);
        this.currentTouchedIds.clear();
        const rootKeys = new Set<string>();
        tr.changed.forEach((keys, target) => {
          if (nodesMap && (target as unknown) === nodesMap) {
            keys.forEach((k) => {
              if (typeof k === "string") ids.add(k);
            });
          } else if ((target as unknown) === this.rootMap) {
            keys.forEach((k) => {
              if (typeof k === "string") rootKeys.add(k);
            });
          } else {
            const mappedId = this.nodeIdByMap.get(target);
            if (mappedId) ids.add(mappedId);
          }
        });
        touchedNodeIds = Array.from(ids);
        touchedRootKeys = Array.from(rootKeys);
      }

      this.onChange?.(this.getNodesSnapshot(), this.getEnvironment());

      if (isLocal) {
        this.emitLocalUpdate(update, touchedNodeIds, touchedRootKeys, isUndoRedo);
      }
    };

    this.stackItemAddedListener = (event) => {
      const stack =
        event.type === "undo" ? this.undoManager.undoStack : this.undoManager.redoStack;
      while (stack.length > MAX_UNDO_STACK) {
        stack.shift();
      }
    };

    this.doc = new Y.Doc();
    this.rootMap = this.doc.getMap<unknown>(SCENE_ROOT_KEY);

    // Track `rootMap` so UndoManager remains valid even if a remote/server INITIAL
    // snapshot supplies the canonical nested `Y.Map("nodes")` instance.
    this.undoManager = new Y.UndoManager(this.rootMap, {
      trackedOrigins: new Set([LOCAL_ORIGIN]),
      captureTimeout: 300,
    });

    this.attachDocListeners();
  }

  private attachDocListeners(): void {
    this.doc.on("update", this.updateListener);
    this.undoManager.on("stack-item-added", this.stackItemAddedListener);
  }

  private detachDocListeners(): void {
    this.doc.off("update", this.updateListener);
    this.undoManager.off("stack-item-added", this.stackItemAddedListener);
  }

  private emitLocalUpdate(
    update: Uint8Array,
    touchedNodeIds: string[],
    touchedRootKeys: string[],
    isUndoRedo: boolean
  ): void {
    if (this.gestureDepth > 0) {
      this.pendingGestureUpdates.push(update);
      for (const id of touchedNodeIds) this.pendingGestureNodeIds.add(id);
      for (const k of touchedRootKeys) this.pendingGestureRootKeys.add(k);
      if (isUndoRedo) this.pendingGestureUndoRedo = true;
      return;
    }
    this.onLocalUpdate?.({
      update,
      touchedNodeIds,
      touchedRootKeys,
      isUndoRedo,
      branchId: this.branchId,
    });
  }

  private clearPendingGesture(): void {
    this.pendingGestureUpdates = [];
    this.pendingGestureNodeIds.clear();
    this.pendingGestureRootKeys.clear();
    this.pendingGestureUndoRedo = false;
  }

  getBranchId(): string {
    return this.branchId;
  }

  setBranchId(branchId: string): void {
    this.branchId = branchId;
  }

  /** Starts buffering local updates (e.g., during a pointer drag loop). */
  beginGesture(): void {
    if (this.gestureDepth === 0) {
      this.clearPendingGesture();
    }
    this.gestureDepth += 1;
  }

  /** Ends the gesture and flushes one coalesced update when the outermost ends. */
  endGesture(): void {
    if (this.gestureDepth === 0) return;
    this.gestureDepth -= 1;
    if (this.gestureDepth === 0) {
      this.flush();
    }
  }

  /** Flushes any buffered gesture updates as a single merged Yrs update. */
  flush(): boolean {
    if (this.pendingGestureUpdates.length === 0) return false;
    const updates = this.pendingGestureUpdates;
    const touchedNodeIds = Array.from(this.pendingGestureNodeIds);
    const touchedRootKeys = Array.from(this.pendingGestureRootKeys);
    const isUndoRedo = this.pendingGestureUndoRedo;
    this.clearPendingGesture();

    const merged = updates.length === 1 ? updates[0]! : Y.mergeUpdates(updates);
    this.onLocalUpdate?.({
      update: merged,
      touchedNodeIds,
      touchedRootKeys,
      isUndoRedo,
      branchId: this.branchId,
    });
    return true;
  }

  /** Returns the current nested `Y.Map("nodes")` if already initialized (read-only). */
  private peekNodesMap(): Y.Map<Y.Map<unknown>> | null {
    const val = this.rootMap.get(SCENE_NODES_KEY);
    return val instanceof Y.Map ? (val as Y.Map<Y.Map<unknown>>) : null;
  }

  /** Returns (or lazily initializes inside the active transaction) `Y.Map("nodes")`. */
  private ensureNodesMap(): Y.Map<Y.Map<unknown>> {
    const existing = this.peekNodesMap();
    if (existing) return existing;
    const created = new Y.Map<Y.Map<unknown>>();
    this.rootMap.set(SCENE_NODES_KEY, created);
    return created;
  }

  get nodesMap(): Y.Map<Y.Map<unknown>> {
    const existing = this.peekNodesMap();
    if (existing) return existing;
    let created!: Y.Map<Y.Map<unknown>>;
    this.doc.transact(() => {
      created = this.ensureNodesMap();
    }, SEED_ORIGIN);
    return created;
  }

  private getEntry(id: string): Y.Map<unknown> | null {
    const nodesMap = this.peekNodesMap();
    if (!nodesMap) return null;
    const val = nodesMap.get(id);
    if (val instanceof Y.Map) {
      this.nodeIdByMap.set(val, id);
      return val;
    }
    return null;
  }

  private wouldCreateCycle(id: string, newParentId: string | null): boolean {
    if (newParentId === null) return false;
    if (newParentId === id) return true;
    let cursor: string | null = newParentId;
    const visited = new Set<string>();
    while (cursor !== null) {
      if (cursor === id) return true;
      if (visited.has(cursor)) return true;
      visited.add(cursor);
      const entry = this.getEntry(cursor);
      if (!entry || entry.get("deleted") === true) break;
      const parentVal = entry.get("parent_id");
      cursor = typeof parentVal === "string" ? parentVal : null;
    }
    return false;
  }

  /** Seeds initial scene nodes without emitting outbound WS deltas or filling the undo stack. */
  seedNodes(nodes: SceneNodeData[], activeAssetVersionId?: string | null): void {
    this.doc.transact(() => {
      const nodesMap = this.ensureNodesMap();
      if (activeAssetVersionId !== undefined) {
        this.rootMap.set(SCENE_ACTIVE_ASSET_KEY, activeAssetVersionId);
      }
      // Remove any existing entries from previous branch/scene seed
      const existingKeys: string[] = [];
      nodesMap.forEach((_v, k) => existingKeys.push(k));
      for (const k of existingKeys) {
        nodesMap.delete(k);
      }
      for (const node of nodes) {
        const entry = new Y.Map<unknown>();
        const { id, ...rest } = node;
        writeNodeEntry(entry, rest);
        nodesMap.set(id, entry);
        this.nodeIdByMap.set(entry, id);
      }
      if (!this.rootMap.has(SCENE_ENV_KEY)) {
        this.rootMap.set(SCENE_ENV_KEY, { ...DEFAULT_ENVIRONMENT });
      }
    }, SEED_ORIGIN);
    this.undoManager.clear();
  }

  addPrimitiveNode(
    type: PrimitiveType,
    opts: {
      id?: string;
      name?: string;
      parentId?: string | null;
      position?: [number, number, number];
      params?: Record<string, number>;
      material?: Partial<MaterialSpec>;
    } = {}
  ): string {
    const id = opts.id ?? makeNodeId(type);
    const pos = opts.position ?? [0, 0.5, 0];
    const transform: Transform9 = [
      roundNum(pos[0]),
      roundNum(pos[1]),
      roundNum(pos[2]),
      0,
      0,
      0,
      1,
      1,
      1,
    ];
    const defaultLabel = type.charAt(0).toUpperCase() + type.slice(1);
    const params: Record<string, number> = {
      ...DEFAULT_PRIMITIVE_PARAMS[type],
      ...(opts.params ?? {}),
    };
    const material: MaterialSpec = {
      ...DEFAULT_MATERIAL,
      ...(opts.material ?? {}),
    };

    this.doc.transact(() => {
      const nodesMap = this.ensureNodesMap();
      const entry = new Y.Map<unknown>();
      writeNodeEntry(entry, {
        parent_id: opts.parentId ?? null,
        name: opts.name ?? defaultLabel,
        kind: "primitive",
        transform,
        material,
        lighting: null,
        primitive: { type, params },
        csg: null,
        glb_node_path: null,
        mesh_ops: null,
        visible: true,
        deleted: false,
      });
      nodesMap.set(id, entry);
      this.nodeIdByMap.set(entry, id);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);

    return id;
  }

  addLightNode(
    lightType: LightSpec["lightType"],
    opts: {
      id?: string;
      name?: string;
      parentId?: string | null;
      position?: [number, number, number];
      lighting?: Partial<LightSpec>;
    } = {}
  ): string {
    const id = opts.id ?? makeNodeId(`light_${lightType}`);
    const pos = opts.position ?? [2.5, 3.5, 2.5];
    const transform: Transform9 = [
      roundNum(pos[0]),
      roundNum(pos[1]),
      roundNum(pos[2]),
      0,
      0,
      0,
      1,
      1,
      1,
    ];
    const label =
      lightType === "directional"
        ? "Directional Light"
        : lightType === "spot"
          ? "Spot Light"
          : "Point Light";

    this.doc.transact(() => {
      const nodesMap = this.ensureNodesMap();
      const entry = new Y.Map<unknown>();
      writeNodeEntry(entry, {
        parent_id: opts.parentId ?? null,
        name: opts.name ?? label,
        kind: "light",
        transform,
        material: null,
        lighting: {
          lightType,
          color: "#FFFFFF",
          intensity: lightType === "point" ? 18 : 2.2,
          distance: lightType === "directional" ? 0 : 18,
          angle: lightType === "spot" ? Math.PI / 5 : undefined,
          castShadow: true,
          ...(opts.lighting ?? {}),
        },
        primitive: null,
        csg: null,
        glb_node_path: null,
        mesh_ops: null,
        visible: true,
        deleted: false,
      });
      nodesMap.set(id, entry);
      this.nodeIdByMap.set(entry, id);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);

    return id;
  }

  addGroupNode(childIds: string[], name = "Group"): string {
    const id = makeNodeId("group");
    this.doc.transact(() => {
      const nodesMap = this.ensureNodesMap();
      const groupEntry = new Y.Map<unknown>();
      writeNodeEntry(groupEntry, {
        parent_id: null,
        name,
        kind: "group",
        transform: [...DEFAULT_TRANSFORM],
        material: null,
        lighting: null,
        primitive: null,
        csg: null,
        glb_node_path: null,
        mesh_ops: null,
        visible: true,
        deleted: false,
      });
      nodesMap.set(id, groupEntry);
      this.nodeIdByMap.set(groupEntry, id);
      this.currentTouchedIds.add(id);

      for (const childId of childIds) {
        const child = this.getEntry(childId);
        if (!child || child.get("deleted") === true) continue;
        if (!this.wouldCreateCycle(childId, id)) {
          child.set("parent_id", id);
          this.currentTouchedIds.add(childId);
        }
      }
    }, LOCAL_ORIGIN);

    return id;
  }

  createCsgNode(
    op: CsgSpec["op"],
    childIds: string[],
    name?: string
  ): string | null {
    const validChildren = childIds.filter((cid) => {
      const e = this.getEntry(cid);
      return Boolean(e && e.get("deleted") !== true);
    });
    if (validChildren.length < 2) return null;

    const id = makeNodeId(`csg_${op}`);
    const label =
      name ?? `CSG ${op.charAt(0).toUpperCase() + op.slice(1)}`;

    this.doc.transact(() => {
      const nodesMap = this.ensureNodesMap();
      const entry = new Y.Map<unknown>();
      writeNodeEntry(entry, {
        parent_id: null,
        name: label,
        kind: "csg",
        transform: [...DEFAULT_TRANSFORM],
        material: { ...DEFAULT_MATERIAL },
        lighting: null,
        primitive: null,
        csg: { op, childOrder: [...validChildren] },
        glb_node_path: null,
        mesh_ops: null,
        visible: true,
        deleted: false,
      });
      nodesMap.set(id, entry);
      this.nodeIdByMap.set(entry, id);
      this.currentTouchedIds.add(id);

      for (const cid of validChildren) {
        const child = this.getEntry(cid);
        if (!child) continue;
        child.set("parent_id", id);
        this.currentTouchedIds.add(cid);
      }
    }, LOCAL_ORIGIN);

    return id;
  }

  updateNodeTransform(id: string, transform: Transform9): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const rounded: Transform9 = [
      roundNum(transform[0]),
      roundNum(transform[1]),
      roundNum(transform[2]),
      roundNum(transform[3]),
      roundNum(transform[4]),
      roundNum(transform[5]),
      roundNum(transform[6]),
      roundNum(transform[7]),
      roundNum(transform[8]),
    ];
    this.doc.transact(() => {
      entry.set("transform", rounded);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  updateNodePosition(id: string, pos: [number, number, number]): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const cur = sanitizeTransform(entry.get("transform"));
    return this.updateNodeTransform(id, [
      pos[0],
      pos[1],
      pos[2],
      cur[3],
      cur[4],
      cur[5],
      cur[6],
      cur[7],
      cur[8],
    ]);
  }

  updateNodeMaterial(id: string, partial: Partial<MaterialSpec>): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const current = entry.get("material");
    const base: MaterialSpec =
      current && typeof current === "object" && !Array.isArray(current)
        ? { ...(current as MaterialSpec) }
        : { ...DEFAULT_MATERIAL };
    this.doc.transact(() => {
      entry.set("material", { ...base, ...partial });
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  updateNodeLighting(id: string, partial: Partial<LightSpec>): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const current = entry.get("lighting");
    const base: LightSpec =
      current && typeof current === "object" && !Array.isArray(current)
        ? { ...(current as LightSpec) }
        : { lightType: "point", color: "#FFFFFF", intensity: 10, castShadow: true };
    this.doc.transact(() => {
      entry.set("lighting", { ...base, ...partial });
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  updateNodePrimitiveParams(id: string, params: Record<string, number>): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const current = entry.get("primitive");
    if (!current || typeof current !== "object" || Array.isArray(current)) return false;
    const spec = current as PrimitiveSpec;
    this.doc.transact(() => {
      entry.set("primitive", {
        type: spec.type,
        params: { ...spec.params, ...params },
      });
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  renameNode(id: string, name: string): boolean {
    const trimmed = name.trim();
    if (!trimmed) return false;
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    this.doc.transact(() => {
      entry.set("name", trimmed);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  setNodeVisibility(id: string, visible: boolean): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    this.doc.transact(() => {
      entry.set("visible", visible);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  reparentNode(id: string, newParentId: string | null): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    if (newParentId !== null) {
      const parentEntry = this.getEntry(newParentId);
      if (!parentEntry || parentEntry.get("deleted") === true) return false;
    }
    if (this.wouldCreateCycle(id, newParentId)) return false;
    this.doc.transact(() => {
      entry.set("parent_id", newParentId);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  duplicateNodes(
    ids: string[],
    offset: [number, number, number] = [0.6, 0, 0.6]
  ): string[] {
    const created: string[] = [];
    this.doc.transact(() => {
      for (const id of ids) {
        const entry = this.getEntry(id);
        if (!entry || entry.get("deleted") === true) continue;
        const data = readNodeEntry(id, entry);
        const newId = makeNodeId(data.kind);
        const nextTransform: Transform9 = [
          roundNum(data.transform[0] + offset[0]),
          roundNum(data.transform[1] + offset[1]),
          roundNum(data.transform[2] + offset[2]),
          data.transform[3],
          data.transform[4],
          data.transform[5],
          data.transform[6],
          data.transform[7],
          data.transform[8],
        ];
        const copyEntry = new Y.Map<unknown>();
        writeNodeEntry(copyEntry, {
          ...data,
          name: `${data.name} Copy`,
          transform: nextTransform,
          deleted: false,
        });
        this.ensureNodesMap().set(newId, copyEntry);
        this.nodeIdByMap.set(copyEntry, newId);
        this.currentTouchedIds.add(newId);
        created.push(newId);
      }
    }, LOCAL_ORIGIN);
    return created;
  }

  softDeleteNodes(ids: string[]): boolean {
    if (ids.length === 0) return false;
    const toDelete = new Set<string>(ids);

    // Collect descendants transitively so no orphaned children remain visible
    const nodesMap = this.peekNodesMap();
    if (!nodesMap) return false;
    let expanded = true;
    while (expanded) {
      expanded = false;
      nodesMap.forEach((entry, key) => {
        if (toDelete.has(key)) return;
        const p = entry.get("parent_id");
        if (typeof p === "string" && toDelete.has(p) && entry.get("deleted") !== true) {
          toDelete.add(key);
          expanded = true;
        }
      });
    }

    let deletedAny = false;
    this.doc.transact(() => {
      for (const id of toDelete) {
        const entry = this.getEntry(id);
        if (!entry || entry.get("deleted") === true) continue;
        entry.set("deleted", true);
        this.currentTouchedIds.add(id);
        deletedAny = true;
      }
    }, LOCAL_ORIGIN);
    return deletedAny;
  }

  /** Phase 2 hook: appends a deterministic compact edit-mode operation log entry. */
  appendMeshOp(id: string, op: MeshEditOp): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const existing = entry.get("mesh_ops");
    const nextOps: MeshEditOp[] = Array.isArray(existing)
      ? existing.map((item) => ({ ...(item as MeshEditOp) }))
      : [];
    nextOps.push({ ...op });
    this.doc.transact(() => {
      entry.set("kind", "editable_mesh");
      entry.set("mesh_ops", nextOps);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  /** Reverts an `editable_mesh` back to its procedural base primitive. */
  resetNodeToPrimitive(id: string): boolean {
    const entry = this.getEntry(id);
    if (!entry || entry.get("deleted") === true) return false;
    const prim = entry.get("primitive");
    if (!prim || typeof prim !== "object" || Array.isArray(prim)) return false;
    this.doc.transact(() => {
      entry.set("kind", "primitive");
      entry.set("mesh_ops", null);
      this.currentTouchedIds.add(id);
    }, LOCAL_ORIGIN);
    return true;
  }

  setEnvironment(partial: Partial<SceneEnvironmentData>): void {
    const current = this.getEnvironment();
    this.doc.transact(() => {
      this.rootMap.set(SCENE_ENV_KEY, { ...current, ...partial });
    }, LOCAL_ORIGIN);
  }

  setActiveAssetVersionId(id: string | null): void {
    this.doc.transact(() => {
      this.rootMap.set(SCENE_ACTIVE_ASSET_KEY, id);
    }, LOCAL_ORIGIN);
  }

  applyRemoteUpdate(update: Uint8Array): void {
    if (update.byteLength === 0) return;
    Y.applyUpdate(this.doc, update, REMOTE_ORIGIN);
  }

  /**
   * Replaces the entire document with an authoritative server snapshot
   * (`AUDIT-P0-06` epoch reload / selective rollback). Creates a fresh internal
   * `Y.Doc`, re-attaches observers + `Y.UndoManager`, applies under `REMOTE_ORIGIN`,
   * resets undo/redo history, and emits `onChange`.
   */
  replaceWithRemoteState(stateUpdateV1: Uint8Array): void {
    this.detachDocListeners();
    this.undoManager.destroy();
    this.doc.destroy();

    this.clearPendingGesture();
    this.currentTouchedIds.clear();

    const nextDoc = new Y.Doc();
    if (stateUpdateV1.byteLength > 0) {
      Y.applyUpdate(nextDoc, stateUpdateV1, REMOTE_ORIGIN);
    }
    const nextRootMap = nextDoc.getMap<unknown>(SCENE_ROOT_KEY);
    const nextUndoManager = new Y.UndoManager(nextRootMap, {
      trackedOrigins: new Set([LOCAL_ORIGIN]),
      captureTimeout: 300,
    });

    this.doc = nextDoc;
    this.rootMap = nextRootMap;
    this.undoManager = nextUndoManager;

    const nodesMap = this.peekNodesMap();
    if (nodesMap) {
      nodesMap.forEach((entry, key) => {
        if (entry instanceof Y.Map) {
          this.nodeIdByMap.set(entry, key);
        }
      });
    }

    this.attachDocListeners();
    this.undoManager.clear();
    this.onChange?.(this.getNodesSnapshot(), this.getEnvironment());
  }

  encodeFullStateV1(): Uint8Array {
    return Y.encodeStateAsUpdate(this.doc);
  }

  encodeStateVectorV1(): Uint8Array {
    return Y.encodeStateVector(this.doc);
  }

  getActiveAssetVersionId(): string | null {
    const val = this.rootMap.get(SCENE_ACTIVE_ASSET_KEY);
    return typeof val === "string" ? val : null;
  }

  getEnvironment(): SceneEnvironmentData {
    const raw = this.rootMap.get(SCENE_ENV_KEY);
    if (raw && typeof raw === "object" && !Array.isArray(raw)) {
      return { ...DEFAULT_ENVIRONMENT, ...(raw as Partial<SceneEnvironmentData>) };
    }
    return { ...DEFAULT_ENVIRONMENT };
  }

  getNodesSnapshot(): SceneNodeData[] {
    const result: SceneNodeData[] = [];
    const nodesMap = this.peekNodesMap();
    if (!nodesMap) return result;
    nodesMap.forEach((entry, key) => {
      if (!(entry instanceof Y.Map)) return;
      const node = readNodeEntry(key, entry);
      if (!node.deleted) {
        result.push(node);
      }
    });
    result.sort((a, b) => a.id.localeCompare(b.id));
    return result;
  }

  undo(): boolean {
    if (!this.canUndo()) return false;
    this.undoManager.undo();
    return true;
  }

  redo(): boolean {
    if (!this.canRedo()) return false;
    this.undoManager.redo();
    return true;
  }

  canUndo(): boolean {
    return this.undoManager.undoStack.length > 0;
  }

  canRedo(): boolean {
    return this.undoManager.redoStack.length > 0;
  }

  stopCapturing(): void {
    this.undoManager.stopCapturing();
  }

  destroy(): void {
    this.detachDocListeners();
    this.clearPendingGesture();
    this.undoManager.destroy();
    this.doc.destroy();
  }
}
