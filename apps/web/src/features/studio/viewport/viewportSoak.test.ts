import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import * as THREE from "three";
import type { Context } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import {
  DEFAULT_ENVIRONMENT,
  DEFAULT_PRIMITIVE_PARAMS,
  type MaterialSpec,
  type PrimitiveSpec,
  type PrimitiveType,
} from "../../../sync/yjsSceneBinding";
import { FloorReflection, type FloorReflectionProps } from "./FloorReflection";
import { buildCanonicalExportScene } from "./GlbExporter";
import {
  disposeAllProceduralTextures,
  isSharedCachedTexture,
  releaseMaterialTextures,
  releaseStudioMatcapTexture,
  retainMaterialTextures,
  retainStudioMatcapTexture,
} from "./ProceduralTextures";
import {
  geometryCacheKey,
  MATERIAL_PRESETS,
  StudioSceneRegistry,
} from "./SceneRegistry";
import { applyShadingToObject } from "./SceneNodeRenderer";
import {
  resolveStatsThrottleDelay,
  STUDIO_VIEWPORT_GL_OPTIONS,
  StudioViewport,
  VIEWPORT_STATS_THROTTLE_MS,
} from "./StudioViewport";

// ---------------------------------------------------------------------------
// Minimal hook harness (matches viewportLifecycle.test.ts) so the real
// viewport shell, WebGL context guard and FloorReflection effects run in Node.
// ---------------------------------------------------------------------------

interface HookSlot {
  value?: unknown;
  deps?: readonly unknown[];
  ref?: { current: unknown };
  cleanup?: (() => void) | undefined;
  effectFn?: () => unknown;
  effectDeps?: readonly unknown[];
  stateInitialized?: boolean;
  setState?: (updater: unknown) => void;
}

interface HookInstance {
  slots: HookSlot[];
}

interface PendingEffect {
  slot: HookSlot;
  fn: () => unknown;
  deps: readonly unknown[] | undefined;
}

const H = vi.hoisted(() => ({
  active: false,
  current: null as HookInstance | null,
  index: 0,
  pending: [] as PendingEffect[],
  threeState: { gl: null as unknown, invalidate: () => undefined },
  contextValue: null as unknown,
}));

function hookDepsChanged(
  prev: readonly unknown[] | undefined,
  next: readonly unknown[] | undefined
): boolean {
  if (!prev || !next) return true;
  if (prev.length !== next.length) return true;
  for (let i = 0; i < next.length; i += 1) {
    if (!Object.is(next[i], prev[i])) return true;
  }
  return false;
}

vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  return {
    ...actual,
    useMemo<T>(factory: () => T, deps?: readonly unknown[]): T {
      if (!H.active || !H.current) {
        return (actual.useMemo as (f: () => T, d?: readonly unknown[]) => T)(factory, deps);
      }
      const inst = H.current;
      const idx = H.index;
      H.index += 1;
      const slot = inst.slots[idx] ?? (inst.slots[idx] = {});
      if (hookDepsChanged(slot.deps, deps)) {
        slot.value = factory();
        slot.deps = deps ? [...deps] : undefined;
      }
      return slot.value as T;
    },
    useCallback<T>(callback: T, deps?: readonly unknown[]): T {
      if (!H.active || !H.current) {
        return (actual.useCallback as (f: T, d?: readonly unknown[]) => T)(callback, deps);
      }
      const inst = H.current;
      const idx = H.index;
      H.index += 1;
      const slot = inst.slots[idx] ?? (inst.slots[idx] = {});
      if (hookDepsChanged(slot.deps, deps)) {
        slot.value = callback;
        slot.deps = deps ? [...deps] : undefined;
      }
      return slot.value as T;
    },
    useRef<T>(initial: T): { current: T } {
      if (!H.active || !H.current) return actual.useRef(initial);
      const inst = H.current;
      const idx = H.index;
      H.index += 1;
      const slot = inst.slots[idx] ?? (inst.slots[idx] = {});
      if (!slot.ref) slot.ref = { current: initial };
      return slot.ref as { current: T };
    },
    useState<T>(
      initial: T | (() => T)
    ): [T, (next: T | ((previous: T) => T)) => void] {
      if (!H.active || !H.current) return actual.useState(initial as T);
      const inst = H.current;
      const idx = H.index;
      H.index += 1;
      const slot = inst.slots[idx] ?? (inst.slots[idx] = {});
      if (!slot.stateInitialized) {
        slot.value = typeof initial === "function" ? (initial as () => T)() : initial;
        slot.stateInitialized = true;
      }
      if (!slot.setState) {
        slot.setState = (updater: unknown) => {
          slot.value =
            typeof updater === "function"
              ? (updater as (previous: unknown) => unknown)(slot.value)
              : updater;
        };
      }
      return [slot.value as T, slot.setState as (next: T | ((previous: T) => T)) => void];
    },
    useEffect(effect: () => void | (() => void), deps?: readonly unknown[]): void {
      if (!H.active || !H.current) {
        (actual.useEffect as (e: () => void | (() => void), d?: readonly unknown[]) => void)(
          effect,
          deps
        );
        return;
      }
      const inst = H.current;
      const idx = H.index;
      H.index += 1;
      const slot = inst.slots[idx] ?? (inst.slots[idx] = {});
      if (hookDepsChanged(slot.effectDeps, deps)) {
        H.pending.push({ slot, fn: effect, deps: deps ? [...deps] : undefined });
      }
    },
    useContext<T>(context: Context<T>): T {
      if (!H.active) return actual.useContext(context);
      return H.contextValue as T;
    },
  };
});

vi.mock("@react-three/fiber", () => ({
  Canvas: () => null,
  useFrame: () => undefined,
  useThree: (selector?: (state: unknown) => unknown) =>
    typeof selector === "function" ? selector(H.threeState) : H.threeState,
}));

function createHookInstance(): HookInstance {
  return { slots: [] };
}

function runComponent<TProps, TResult>(
  inst: HookInstance,
  component: (props: TProps) => TResult,
  props: TProps,
  commitEffects = true
): TResult {
  H.current = inst;
  H.index = 0;
  H.pending = [];
  const result = component(props);
  const pending = H.pending;
  H.pending = [];
  if (commitEffects) {
    for (const item of pending) {
      const previous = item.slot.cleanup;
      item.slot.cleanup = undefined;
      if (typeof previous === "function") previous();
    }
    for (const item of pending) {
      const cleanup = item.fn();
      item.slot.cleanup = typeof cleanup === "function" ? (cleanup as () => void) : undefined;
      item.slot.effectFn = item.fn;
      item.slot.effectDeps = item.deps;
    }
  }
  H.current = null;
  return result;
}

function unmountComponent(inst: HookInstance): void {
  for (const slot of inst.slots) {
    if (typeof slot.cleanup === "function") {
      const cleanup = slot.cleanup;
      slot.cleanup = undefined;
      cleanup();
    }
  }
}

interface ReactElementLike {
  type?: unknown;
  props?: Record<string, unknown> & { children?: unknown };
}

function findElement(
  node: unknown,
  predicate: (element: ReactElementLike) => boolean
): ReactElementLike | null {
  if (!node || typeof node !== "object") return null;
  if (Array.isArray(node)) {
    for (const child of node) {
      const found = findElement(child, predicate);
      if (found) return found;
    }
    return null;
  }
  const element = node as ReactElementLike;
  if (element.props && (typeof element.type === "function" || typeof element.type === "string")) {
    if (predicate(element)) return element;
  }
  if (element.props && "children" in element.props) {
    return findElement(element.props.children, predicate);
  }
  return null;
}

function treeContainsText(node: unknown, text: string): boolean {
  if (typeof node === "string") return node.includes(text);
  if (!node || typeof node !== "object") return false;
  if (Array.isArray(node)) return node.some((child) => treeContainsText(child, text));
  const element = node as ReactElementLike;
  return treeContainsText(element.props?.children, text);
}

function createFakeCanvas() {
  const listeners = new Map<string, Set<(event: unknown) => void>>();
  return {
    addEventListener(type: string, fn: (event: unknown) => void) {
      const set = listeners.get(type) ?? new Set();
      set.add(fn);
      listeners.set(type, set);
    },
    removeEventListener(type: string, fn: (event: unknown) => void) {
      listeners.get(type)?.delete(fn);
    },
    listenerCount(type: string) {
      return listeners.get(type)?.size ?? 0;
    },
    dispatch(type: string, event: unknown) {
      for (const fn of Array.from(listeners.get(type) ?? [])) fn(event);
    },
  };
}

function stubFakeCanvasDocument(): void {
  const fakeDocument = {
    createElement: () => ({
      width: 0,
      height: 0,
      getContext: (kind: string) => {
        if (kind !== "2d") return null;
        return {
          createImageData: (width: number, height: number) => ({
            width,
            height,
            data: new Uint8ClampedArray(width * height * 4),
          }),
          putImageData: () => undefined,
          getImageData: (_x: number, _y: number, width: number, height: number) => ({
            width,
            height,
            data: new Uint8ClampedArray(width * height * 4),
          }),
        };
      },
    }),
  };
  vi.stubGlobal("document", fakeDocument);
}

afterEach(() => {
  H.active = false;
  H.current = null;
  H.index = 0;
  H.pending = [];
  H.threeState = { gl: null, invalidate: () => undefined };
  H.contextValue = null;
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  disposeAllProceduralTextures();
});

// ---------------------------------------------------------------------------
// Fixtures & benchmark helpers (SYNTHETIC Node/Vitest timings only — these
// never measure GPU command submission, shader cost, or real 60 FPS).
// ---------------------------------------------------------------------------

function makeNode(
  overrides: Partial<SceneGraphNode> & Pick<SceneGraphNode, "id" | "kind" | "name">
): SceneGraphNode {
  const transform = overrides.transform ?? [0, 0, 0, 0, 0, 0, 1, 1, 1];
  return {
    depth: 0,
    parentId: null,
    position: [transform[0], transform[1], transform[2]],
    rotation: [transform[3], transform[4], transform[5]],
    scale: [transform[6], transform[7], transform[8]],
    transform,
    material: null,
    lighting: null,
    primitive: null,
    csg: null,
    glbNodePath: null,
    meshOps: null,
    visible: true,
    lockedBy: null,
    ...overrides,
  };
}

function makeMaterialSpec(index: number): MaterialSpec {
  const preset = MATERIAL_PRESETS[index % MATERIAL_PRESETS.length]!;
  return { ...preset.spec };
}

function makePrimitiveSpec(type: PrimitiveType, index: number): PrimitiveSpec {
  const params = { ...DEFAULT_PRIMITIVE_PARAMS[type] };
  if (type === "box") {
    params.width = 0.8 + (index % 4) * 0.15;
  } else if (type === "sphere") {
    params.widthSegments = 16;
    params.heightSegments = 12;
  } else if (type === "cylinder") {
    params.radialSegments = 16;
  } else if (type === "cone") {
    params.radialSegments = 16;
  } else if (type === "torus") {
    params.radialSegments = 12;
    params.tubularSegments = 24;
  } else if (type === "capsule") {
    params.radialSegments = 12;
  }
  return { type, params };
}

const PRIMITIVE_TYPES: PrimitiveType[] = [
  "box",
  "sphere",
  "cylinder",
  "cone",
  "torus",
  "plane",
  "capsule",
];

interface SceneFixture {
  nodes: SceneGraphNode[];
  hiddenSubtreeIds: Set<string>;
  csgOperandIds: Set<string>;
  editableIds: string[];
}

function build200NodeFixture(): SceneFixture {
  const nodes: SceneGraphNode[] = [];
  const hiddenSubtreeIds = new Set<string>();
  const csgOperandIds = new Set<string>();
  const editableIds: string[] = [];

  const rootGroupIds: string[] = [];
  for (let i = 0; i < 8; i += 1) {
    const id = `group/root-${i}`;
    rootGroupIds.push(id);
    nodes.push(
      makeNode({
        id,
        kind: "group",
        name: `Root Group ${i}`,
        transform: [i * 1.4 - 4.9, 0, 0, 0, 0, 0, 1, 1, 1],
      })
    );
  }

  const subgroupIds: string[] = [];
  for (let i = 0; i < 8; i += 1) {
    const id = `group/sub-${i}`;
    subgroupIds.push(id);
    const parentId = rootGroupIds[i % rootGroupIds.length]!;
    nodes.push(
      makeNode({
        id,
        parentId,
        depth: 1,
        kind: "group",
        name: `Nested Group ${i}`,
        transform: [0, 1 + (i % 3) * 0.4, 0, 0, 0, 0, 1, 1, 1],
      })
    );
  }

  // Hidden subtree: parent group is invisible, all descendants must be skipped.
  const hiddenGroupId = "group/hidden";
  hiddenSubtreeIds.add(hiddenGroupId);
  nodes.push(
    makeNode({
      id: hiddenGroupId,
      kind: "group",
      name: "Hidden Subtree Root",
      visible: false,
      transform: [0, -4, 0, 0, 0, 0, 1, 1, 1],
    })
  );
  for (let i = 0; i < 10; i += 1) {
    const id = `prim/hidden-${i}`;
    hiddenSubtreeIds.add(id);
    const type = PRIMITIVE_TYPES[i % PRIMITIVE_TYPES.length]!;
    nodes.push(
      makeNode({
        id,
        parentId: hiddenGroupId,
        depth: 1,
        kind: "primitive",
        name: `Hidden Primitive ${i}`,
        primitive: makePrimitiveSpec(type, i),
        material: makeMaterialSpec(i),
      })
    );
  }
  const hiddenSubGroupId = "group/hidden-sub";
  hiddenSubtreeIds.add(hiddenSubGroupId);
  nodes.push(
    makeNode({
      id: hiddenSubGroupId,
      parentId: hiddenGroupId,
      depth: 1,
      kind: "group",
      name: "Hidden Nested Group",
    })
  );
  for (let i = 0; i < 2; i += 1) {
    const id = `prim/hidden-sub-${i}`;
    hiddenSubtreeIds.add(id);
    nodes.push(
      makeNode({
        id,
        parentId: hiddenSubGroupId,
        depth: 2,
        kind: "primitive",
        name: `Hidden Nested Primitive ${i}`,
        primitive: makePrimitiveSpec("box", i),
        material: makeMaterialSpec(i + 2),
      })
    );
  }

  // Individually hidden primitives under visible groups.
  for (let i = 0; i < 4; i += 1) {
    nodes.push(
      makeNode({
        id: `prim/independently-hidden-${i}`,
        parentId: rootGroupIds[i % rootGroupIds.length]!,
        depth: 1,
        kind: "primitive",
        name: `Individually Hidden ${i}`,
        visible: false,
        primitive: makePrimitiveSpec("box", i),
        material: makeMaterialSpec(i),
      })
    );
  }

  // Two CSG nodes with two operands each.
  for (let i = 0; i < 2; i += 1) {
    const csgId = `csg/boolean-${i}`;
    const opAId = `csg/boolean-${i}/a`;
    const opBId = `csg/boolean-${i}/b`;
    csgOperandIds.add(opAId);
    csgOperandIds.add(opBId);
    nodes.push(
      makeNode({
        id: csgId,
        parentId: rootGroupIds[i % rootGroupIds.length]!,
        depth: 1,
        kind: "csg",
        name: `Boolean Result ${i}`,
        transform: [0, 0.8 + i * 0.6, 0, 0, 0, 0, 1, 1, 1],
        material: makeMaterialSpec(i + 1),
        csg: { op: i === 0 ? "union" : "subtract", childOrder: [opAId, opBId] },
      })
    );
    nodes.push(
      makeNode({
        id: opAId,
        parentId: csgId,
        depth: 2,
        kind: "primitive",
        name: `Boolean ${i} A`,
        primitive: { type: "box", params: { width: 1.2, height: 1.2, depth: 1.2 } },
        material: makeMaterialSpec(i + 1),
      })
    );
    nodes.push(
      makeNode({
        id: opBId,
        parentId: csgId,
        depth: 2,
        kind: "primitive",
        name: `Boolean ${i} B`,
        transform: [0.45, 0.2, 0.15, 0, 0, 0, 1, 1, 1],
        primitive: { type: "box", params: { width: 1.1, height: 1.1, depth: 1.1 } },
        material: makeMaterialSpec(i + 1),
      })
    );
  }

  // Editable meshes in edit mode (with mesh edit ops).
  for (let i = 0; i < 14; i += 1) {
    const id = `edit/mesh-${i}`;
    editableIds.push(id);
    const type = PRIMITIVE_TYPES[(i + 2) % PRIMITIVE_TYPES.length]!;
    nodes.push(
      makeNode({
        id,
        parentId: (i % 2 === 0 ? subgroupIds : rootGroupIds)[i % 8]!,
        depth: i % 2 === 0 ? 2 : 1,
        kind: "editable_mesh",
        name: `Editable Mesh ${i}`,
        transform: [i * 0.35 - 2.3, 1.2, (i % 3) * 0.4, 0, 0, 0, 1, 1, 1],
        primitive: makePrimitiveSpec(type, i),
        material: makeMaterialSpec(i + 3),
        meshOps: [
          { op: "inset", amount: 0.04 },
          { op: "extrude", distance: 0.1 + (i % 3) * 0.05 },
        ],
      })
    );
  }

  // Lights & GLB-imported parts.
  const lightKinds = ["point", "spot", "directional", "point"] as const;
  for (let i = 0; i < 4; i += 1) {
    nodes.push(
      makeNode({
        id: `light/${i}`,
        parentId: rootGroupIds[(i + 3) % rootGroupIds.length]!,
        depth: 1,
        kind: "light",
        name: `Scene Light ${i}`,
        transform: [i - 1.5, 2.5, 1, 0, 0, 0, 1, 1, 1],
        lighting: {
          lightType: lightKinds[i]!,
          color: "#FFF3E0",
          intensity: 1.4,
          castShadow: i < 2,
        },
      })
    );
  }
  for (let i = 0; i < 4; i += 1) {
    nodes.push(
      makeNode({
        id: `glb/part-${i}`,
        parentId: rootGroupIds[(i + 5) % rootGroupIds.length]!,
        depth: 1,
        kind: "glb_part",
        name: `GLB Part ${i}`,
        transform: [i * 0.5 - 0.8, 0.4, 0, 0, 0, 0, 1, 1, 1],
        glbNodePath: `Root/Chassis/Part_${i}`,
      })
    );
  }

  // Fill remaining nodes with mixed primitives until exactly 200 nodes.
  let cursor = 0;
  while (nodes.length < 200) {
    const index = nodes.length;
    const type = PRIMITIVE_TYPES[cursor % PRIMITIVE_TYPES.length]!;
    const parentId = (cursor % 2 === 0 ? subgroupIds : rootGroupIds)[cursor % 8]!;
    const depth = cursor % 2 === 0 ? 2 : 1;
    nodes.push(
      makeNode({
        id: `prim/node-${index}`,
        parentId,
        depth,
        kind: "primitive",
        name: `Primitive ${index} ${type}`,
        transform: [
          ((cursor % 7) - 3) * 0.55,
          0.45 + ((cursor % 5) * 0.35),
          ((cursor % 4) - 1.5) * 0.6,
          0,
          (cursor % 9) * 0.05,
          0,
          1,
          1,
          1,
        ],
        primitive: makePrimitiveSpec(type, index),
        material: makeMaterialSpec(cursor),
      })
    );
    cursor += 1;
  }

  expect(nodes).toHaveLength(200);
  return { nodes, hiddenSubtreeIds, csgOperandIds, editableIds };
}

function isEffectivelyVisibleMesh(
  node: SceneGraphNode,
  fixture: SceneFixture
): boolean {
  if (!node.visible) return false;
  if (fixture.hiddenSubtreeIds.has(node.id)) return false;
  if (fixture.csgOperandIds.has(node.id)) return false;
  return (
    node.kind === "primitive" || node.kind === "editable_mesh" || node.kind === "csg"
  );
}

interface BuiltLiveScene {
  root: THREE.Group;
  hiddenGroup: THREE.Group;
  expected: { meshes: number; triangles: number; vertices: number };
  hiddenExpected: { meshes: number; triangles: number; vertices: number };
  dispose: () => void;
}

function buildLiveSceneForStats(fixture: SceneFixture): BuiltLiveScene {
  const registry = new StudioSceneRegistry();
  const geometriesByKey = new Map<string, THREE.BufferGeometry>();
  const materialsByPreset = new Map<string, THREE.Material>();
  const objectsById = new Map<string, THREE.Object3D>();
  const childrenByParent = new Map<string | null, SceneGraphNode[]>();

  for (const node of fixture.nodes) {
    const parentKey = node.parentId ?? null;
    const list = childrenByParent.get(parentKey);
    if (list) list.push(node);
    else childrenByParent.set(parentKey, [node]);
  }

  const materialFor = (spec: MaterialSpec | null): THREE.Material => {
    if (!spec) return new THREE.MeshBasicMaterial();
    const key = spec.preset ?? spec.color;
    const cached = materialsByPreset.get(key);
    if (cached) return cached;
    const mat = new THREE.MeshPhysicalMaterial({
      color: spec.color,
      metalness: spec.metalness,
      roughness: spec.roughness,
    });
    materialsByPreset.set(key, mat);
    return mat;
  };

  const geometryFor = (spec: PrimitiveSpec): THREE.BufferGeometry => {
    const key = geometryCacheKey(spec);
    const cached = geometriesByKey.get(key);
    if (cached) return cached;
    const geometry = registry.acquireGeometry(spec);
    geometriesByKey.set(key, geometry);
    return geometry;
  };

  const expected = { meshes: 0, triangles: 0, vertices: 0 };
  const hiddenExpected = { meshes: 0, triangles: 0, vertices: 0 };
  const addMeshStats = (
    bucket: { meshes: number; triangles: number; vertices: number },
    geometry: THREE.BufferGeometry
  ) => {
    const pos = geometry.getAttribute("position");
    const vertCount = pos ? pos.count : 0;
    const triCount = geometry.index ? geometry.index.count / 3 : vertCount / 3;
    bucket.meshes += 1;
    bucket.vertices += vertCount;
    bucket.triangles += triCount;
  };

  const build = (node: SceneGraphNode, insideHiddenSubtree: boolean): THREE.Object3D => {
    const isHiddenSubtree = insideHiddenSubtree || fixture.hiddenSubtreeIds.has(node.id);
    if (node.kind === "light") {
      const group = new THREE.Group();
      group.add(new THREE.Object3D());
      const helper = new THREE.Mesh(
        new THREE.OctahedronGeometry(0.13, 0),
        new THREE.MeshBasicMaterial({ wireframe: true })
      );
      helper.userData.isStudioHelper = true;
      group.add(helper);
      objectsById.set(node.id, group);
      return group;
    }
    if (
      node.kind === "primitive" ||
      node.kind === "editable_mesh" ||
      node.kind === "csg"
    ) {
      if (fixture.csgOperandIds.has(node.id)) {
        // CSG operands are consumed by the boolean result, not rendered as meshes.
        const group = new THREE.Group();
        objectsById.set(node.id, group);
        return group;
      }
      const spec =
        node.primitive ?? ({ type: "box", params: { ...DEFAULT_PRIMITIVE_PARAMS.box } } as PrimitiveSpec);
      const geometry = geometryFor(spec);
      const mesh = new THREE.Mesh(geometry, materialFor(node.material));
      mesh.visible = node.visible;
      if (node.visible) {
        if (isHiddenSubtree) addMeshStats(hiddenExpected, geometry);
        else addMeshStats(expected, geometry);
      }
      objectsById.set(node.id, mesh);
      return mesh;
    }
    const group = new THREE.Group();
    group.visible = node.visible;
    objectsById.set(node.id, group);
    return group;
  };

  const root = new THREE.Group();
  const attach = (parentObject: THREE.Object3D, parentId: string | null, insideHidden: boolean) => {
    const children = childrenByParent.get(parentId) ?? [];
    for (const child of children) {
      const obj = build(child, insideHidden || fixture.hiddenSubtreeIds.has(child.id));
      parentObject.add(obj);
      // CSG operand children are consumed by boolean evaluation; don't nest them.
      if (child.kind === "csg") continue;
      attach(obj, child.id, insideHidden || fixture.hiddenSubtreeIds.has(child.id));
    }
  };
  attach(root, null, false);

  const hiddenGroup = objectsById.get("group/hidden");
  if (!(hiddenGroup instanceof THREE.Group)) {
    throw new Error("Hidden group not constructed");
  }

  // Include both shared cache entries and per-mesh resources (helper meshes too).
  const allMaterials = new Set<THREE.Material>(materialsByPreset.values());
  const allGeometries = new Set<THREE.BufferGeometry>(geometriesByKey.values());
  root.traverse((obj) => {
    if (obj instanceof THREE.Mesh) {
      allGeometries.add(obj.geometry);
      allMaterials.add(obj.material as THREE.Material);
    }
  });

  const dispose = () => {
    for (const geometry of allGeometries) {
      geometry.disposeBoundsTree?.();
      geometry.dispose();
    }
    for (const mat of allMaterials) {
      mat.dispose();
    }
    root.clear();
  };

  return { root, hiddenGroup, expected, hiddenExpected, dispose };
}

interface TimingSummary {
  samples: number;
  p50: number;
  p95: number;
  min: number;
  max: number;
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const index = Math.min(
    sorted.length - 1,
    Math.max(0, Math.ceil((p / 100) * sorted.length) - 1)
  );
  return sorted[index] ?? 0;
}

function summarize(samples: number[]): TimingSummary {
  const sorted = [...samples].sort((a, b) => a - b);
  return {
    samples: samples.length,
    p50: percentile(sorted, 50),
    p95: percentile(sorted, 95),
    min: sorted[0] ?? 0,
    max: sorted[sorted.length - 1] ?? 0,
  };
}

function measure(fn: () => void, iterations: number, warmup = 1): TimingSummary {
  for (let i = 0; i < warmup; i += 1) fn();
  const samples: number[] = [];
  for (let i = 0; i < iterations; i += 1) {
    const start = performance.now();
    fn();
    samples.push(performance.now() - start);
  }
  return summarize(samples);
}

// ---------------------------------------------------------------------------
// 1. 200-node synthetic harness benchmarks
// ---------------------------------------------------------------------------

describe("Wave 9 Viewport Soak — 200-node synthetic harness benchmarks", () => {
  it("benchmarks registration, computeLiveSceneStats (hidden-skip + throttle) and canonical GlbExporter scene construction", () => {
    const fixture = build200NodeFixture();
    const expectedVisibleMeshNodes = fixture.nodes.filter((node) =>
      isEffectivelyVisibleMesh(node, fixture)
    );
    expect(expectedVisibleMeshNodes.length).toBe(154);
    expect(fixture.hiddenSubtreeIds.size).toBe(14);

    // --- StudioSceneRegistry registration ---
    const registeredObjects = new Map<string, THREE.Object3D>();
    for (const node of fixture.nodes) {
      registeredObjects.set(node.id, new THREE.Group());
    }
    const sharedEvalGeometry = new THREE.BoxGeometry(1, 1, 1);
    const registration = measure(() => {
      const registry = new StudioSceneRegistry();
      for (const node of fixture.nodes) {
        registry.registerObject(node.id, registeredObjects.get(node.id)!);
      }
      registry.setSceneNodes(fixture.nodes);
      for (const editId of fixture.editableIds) {
        registry.setEvaluatedGeometry(editId, sharedEvalGeometry);
      }
    }, 40, 2);
    expect(registration.p50).toBeGreaterThanOrEqual(0);
    expect(registration.p95).toBeGreaterThanOrEqual(registration.p50);
    expect(registration.p95).toBeLessThan(100);
    sharedEvalGeometry.dispose();

    // --- computeLiveSceneStats ---
    const live = buildLiveSceneForStats(fixture);
    const registryForStats = new StudioSceneRegistry();
    const stats = registryForStats.computeLiveSceneStats(live.root, 42);
    expect(stats.meshes).toBe(live.expected.meshes);
    expect(stats.meshes).toBe(expectedVisibleMeshNodes.length);
    expect(stats.triangles).toBe(Math.round(live.expected.triangles));
    expect(stats.vertices).toBe(Math.round(live.expected.vertices));
    expect(stats.drawCalls).toBe(42);
    // Hidden subtree descendants must be skipped entirely, not just the group node.
    expect(stats.meshes).toBeLessThan(expectedVisibleMeshNodes.length + fixture.hiddenSubtreeIds.size);

    const hiddenBefore = live.hiddenExpected;
    expect(hiddenBefore.meshes).toBeGreaterThan(0);
    live.hiddenGroup.visible = true;
    const statsWithHidden = registryForStats.computeLiveSceneStats(live.root, 42);
    expect(statsWithHidden.meshes).toBe(stats.meshes + hiddenBefore.meshes);
    expect(statsWithHidden.triangles).toBe(
      Math.round(live.expected.triangles + hiddenBefore.triangles)
    );
    live.hiddenGroup.visible = false;
    expect(registryForStats.computeLiveSceneStats(live.root, 42).meshes).toBe(stats.meshes);

    // Stats throttle helper (used by SceneInner effect; 250ms window).
    expect(VIEWPORT_STATS_THROTTLE_MS).toBe(250);
    expect(resolveStatsThrottleDelay(0)).toBe(250);
    expect(resolveStatsThrottleDelay(100)).toBe(150);
    expect(resolveStatsThrottleDelay(249)).toBe(1);
    expect(resolveStatsThrottleDelay(249.5)).toBe(1);
    expect(resolveStatsThrottleDelay(250)).toBe(0);
    expect(resolveStatsThrottleDelay(5000)).toBe(0);
    expect(resolveStatsThrottleDelay(Number.POSITIVE_INFINITY)).toBe(0);
    expect(resolveStatsThrottleDelay(-5)).toBe(255);
    expect(resolveStatsThrottleDelay(40, 100)).toBe(60);

    const statsTiming = measure(() => {
      registryForStats.computeLiveSceneStats(live.root, 42);
    }, 80, 5);
    expect(statsTiming.p95).toBeGreaterThanOrEqual(statsTiming.p50);
    expect(statsTiming.p95).toBeLessThan(100);

    // --- Canonical GlbExporter scene construction ---
    const exportRegistry = new StudioSceneRegistry();
    const sharedEditGeometry = new THREE.BoxGeometry(1.25, 0.85, 1.05);
    for (const editId of fixture.editableIds) {
      exportRegistry.setEvaluatedGeometry(editId, sharedEditGeometry);
    }
    let exportedMeshCount = 0;
    let exportedNames: string[] = [];
    const exportBuild = buildCanonicalExportScene(fixture.nodes, {
      sceneName: "soak-200",
      registry: exportRegistry,
    });
    exportBuild.root.traverse((obj) => {
      if (obj instanceof THREE.Mesh) exportedMeshCount += 1;
      exportedNames.push(obj.name);
    });
    exportedNames = exportedNames.filter((name) => name.length > 0);
    expect(exportedMeshCount).toBe(live.expected.meshes);
    expect(exportedNames).not.toContain("Hidden Primitive 0");
    expect(exportedNames).not.toContain("Hidden Nested Primitive 0");
    expect(exportedNames).not.toContain("Boolean 0 A");
    exportBuild.dispose();

    const exportTiming = measure(() => {
      const built = buildCanonicalExportScene(fixture.nodes, {
        sceneName: "soak-200",
        registry: exportRegistry,
      });
      built.dispose();
    }, 12, 1);
    expect(exportTiming.p95).toBeGreaterThanOrEqual(exportTiming.p50);
    expect(exportTiming.p95).toBeLessThan(1500);

    sharedEditGeometry.dispose();
    live.dispose();

    // Explicitly synthetic metrics label: these are CPU-side Node/Vitest timings,
    // NOT real WebGL/GPU frame time and NOT hardware 60 FPS evidence.
    console.info(
      `[viewportSoak][SYNTHETIC Node/Vitest harness — NOT real GPU WebGL frame-time or FPS] ` +
        `200-node fixture: registration p50=${registration.p50.toFixed(3)}ms p95=${registration.p95.toFixed(3)}ms; ` +
        `computeLiveSceneStats p50=${statsTiming.p50.toFixed(3)}ms p95=${statsTiming.p95.toFixed(3)}ms; ` +
        `canonical GlbExporter scene construction p50=${exportTiming.p50.toFixed(3)}ms p95=${exportTiming.p95.toFixed(3)}ms`
    );
  });
});

// ---------------------------------------------------------------------------
// 2. 50x mount/unmount lifecycle soak (synthetic resources, real viewport code)
// ---------------------------------------------------------------------------

type DisposeSpy = ReturnType<typeof vi.spyOn>;

interface TrackedResource {
  label: string;
  spy: DisposeSpy;
}

interface ReflectorLike extends THREE.Mesh {
  geometry: THREE.BufferGeometry;
  material: THREE.ShaderMaterial;
  dispose: () => void;
  getRenderTarget: () => THREE.WebGLRenderTarget;
}

function renderFloorReflection(
  inst: HookInstance,
  props: FloorReflectionProps
): ReflectorLike {
  const element = runComponent(
    inst,
    FloorReflection as unknown as (p: FloorReflectionProps) => unknown,
    props,
    true
  );
  const primitive = findElement(
    element,
    (el) =>
      el.type === "primitive" &&
      typeof (el.props as { object?: unknown }).object === "object"
  );
  expect(primitive).not.toBeNull();
  return (primitive!.props as { object: ReflectorLike }).object;
}

describe("Wave 9 Viewport Soak — 50x mount/unmount lifecycle", () => {
  it("disposes every geometry/material/origMaterial/private texture/render target across 50 context-epoch cycles without touching shared procedural textures early", () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
    });
    stubFakeCanvasDocument();
    disposeAllProceduralTextures();

    // Retain one outer hold on the shared procedural caches so per-cycle
    // mounts/unmounts prove the cache survives repeated single-mesh teardown.
    const sharedMaps = retainMaterialTextures("brushed_aluminum");
    expect(sharedMaps).not.toBeNull();
    if (!sharedMaps) throw new Error("Failed to generate brushed_aluminum procedural maps");
    const sharedMatcap = retainStudioMatcapTexture();
    expect(sharedMatcap).not.toBeNull();
    if (!sharedMatcap) throw new Error("Failed to generate studio matcap texture");
    expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMatcap)).toBe(true);

    const sharedRoughnessSpy = vi.spyOn(sharedMaps.roughnessMap, "dispose");
    const sharedNormalSpy = vi.spyOn(sharedMaps.normalMap, "dispose");
    const sharedMatcapSpy = vi.spyOn(sharedMatcap, "dispose");
    const sharedDisposeCalls = () =>
      sharedRoughnessSpy.mock.calls.length +
      sharedNormalSpy.mock.calls.length +
      sharedMatcapSpy.mock.calls.length;

    const tracker = {
      geometries: [] as TrackedResource[],
      materials: [] as TrackedResource[],
      origMaterials: [] as TrackedResource[],
      textures: [] as TrackedResource[],
      renderTargets: [] as TrackedResource[],
    };
    const seenGeometries = new WeakSet<object>();
    const seenMaterials = new WeakSet<object>();
    const materialSpies = new WeakMap<object, DisposeSpy>();
    const seenOrigMaterials = new WeakSet<object>();
    const seenTextures = new WeakSet<object>();
    const seenRenderTargets = new WeakSet<object>();

    const snapshotCounts = () => ({
      geometries: tracker.geometries.length,
      materials: tracker.materials.length,
      origMaterials: tracker.origMaterials.length,
      textures: tracker.textures.length,
      renderTargets: tracker.renderTargets.length,
    });
    type TrackerCounts = ReturnType<typeof snapshotCounts>;

    const trackGeometry = (geometry: THREE.BufferGeometry, label: string) => {
      if (!seenGeometries.has(geometry)) {
        seenGeometries.add(geometry);
        const spy = vi.spyOn(geometry, "dispose");
        tracker.geometries.push({ label, spy });
      }
      return geometry;
    };
    const trackMaterial = (material: THREE.Material, label: string): DisposeSpy => {
      if (!seenMaterials.has(material)) {
        seenMaterials.add(material);
        const spy = vi.spyOn(material, "dispose");
        materialSpies.set(material, spy);
        tracker.materials.push({ label, spy });
      }
      const spy = materialSpies.get(material);
      if (!spy) throw new Error(`Missing material spy for ${label}`);
      return spy;
    };
    const markOrigMaterial = (material: THREE.Material, label: string) => {
      trackMaterial(material, label);
      if (!seenOrigMaterials.has(material)) {
        seenOrigMaterials.add(material);
        const spy = materialSpies.get(material)!;
        tracker.origMaterials.push({ label, spy });
      }
    };
    const trackTexture = (texture: THREE.Texture, label: string) => {
      if (!seenTextures.has(texture)) {
        seenTextures.add(texture);
        const spy = vi.spyOn(texture, "dispose");
        tracker.textures.push({ label, spy });
      }
      return texture;
    };
    const trackRenderTarget = (target: THREE.WebGLRenderTarget, label: string) => {
      if (!seenRenderTargets.has(target)) {
        seenRenderTargets.add(target);
        const spy = vi.spyOn(target, "dispose");
        tracker.renderTargets.push({ label, spy });
      }
      return target;
    };

    const disposalFailures = (entries: TrackedResource[]): string[] =>
      entries
        .map((entry) => ({ label: entry.label, calls: entry.spy.mock.calls.length }))
        .filter((entry) => entry.calls !== 1)
        .map((entry) => `${entry.label}: dispose called ${entry.calls}x`);

    const sliceFailures = (counts: TrackerCounts): string[] => [
      ...disposalFailures(tracker.geometries.slice(counts.geometries)),
      ...disposalFailures(tracker.materials.slice(counts.materials)),
      ...disposalFailures(tracker.origMaterials.slice(counts.origMaterials)),
      ...disposalFailures(tracker.textures.slice(counts.textures)),
      ...disposalFailures(tracker.renderTargets.slice(counts.renderTargets)),
    ];

    const trackRootMaterials = (root: THREE.Object3D, label: string) => {
      root.traverse((obj) => {
        if (!(obj instanceof THREE.Mesh)) return;
        const materials = Array.isArray(obj.material) ? obj.material : [obj.material];
        for (const mat of materials) {
          if (mat instanceof THREE.Material) trackMaterial(mat, `${label}:meshMaterial`);
        }
        const orig = obj.userData.origMaterial;
        if (orig instanceof THREE.Material) {
          markOrigMaterial(orig, `${label}:userData.origMaterial`);
        } else if (Array.isArray(orig)) {
          for (const entry of orig) {
            if (entry instanceof THREE.Material) {
              markOrigMaterial(entry, `${label}:userData.origMaterial[]`);
            }
          }
        }
      });
    };

    // ------------------------------------------------------------------
    // Persistent viewport shell + WebGL context guard (contextEpoch 0 -> 50)
    // ------------------------------------------------------------------
    const fakeCanvas = createFakeCanvas();
    const fakeGl = {
      domElement: fakeCanvas,
      getPixelRatio: () => 1,
      toneMapping: THREE.AgXToneMapping as THREE.ToneMapping,
      toneMappingExposure: DEFAULT_ENVIRONMENT.exposure,
    };
    const shellRegistry = new StudioSceneRegistry();
    const requestRenderSpy = vi.spyOn(shellRegistry, "requestRender");
    H.active = true;
    H.threeState = { gl: fakeGl, invalidate: vi.fn() };
    H.contextValue = shellRegistry;

    const shellRoot = StudioViewport({
      nodes: [],
      selectedNodeId: "",
      shadingMode: "Lit PBR",
      activeGizmoAxis: null,
    });
    const shellElement = findElement(
      shellRoot,
      (el) =>
        typeof el.type === "function" &&
        (el.type.name === "StudioViewportShell" ||
          ("shadingMode" in (el.props ?? {}) &&
            "nodes" in (el.props ?? {}) &&
            !("contextEpoch" in (el.props ?? {}))))
    );
    expect(shellElement).not.toBeNull();
    const ShellComponent = shellElement!.type as (props: Record<string, unknown>) => unknown;
    const baseShellProps = shellElement!.props!;
    const shellInst = createHookInstance();
    let shellTree = runComponent(shellInst, ShellComponent, baseShellProps, true);

    const guardElement = findElement(
      shellTree,
      (el) =>
        typeof el.props?.onContextLost === "function" &&
        typeof el.props?.onContextRestored === "function"
    );
    expect(guardElement).not.toBeNull();
    const GuardComponent = guardElement!.type as (props: Record<string, unknown>) => unknown;
    const guardInst = createHookInstance();
    runComponent(guardInst, GuardComponent, guardElement!.props!, true);
    expect(fakeCanvas.listenerCount("webglcontextlost")).toBe(1);
    expect(fakeCanvas.listenerCount("webglcontextrestored")).toBe(1);

    const findContextEpoch = (tree: unknown): number => {
      const sceneInner = findElement(
        tree,
        (el) => "contextEpoch" in (el.props ?? {}) && typeof el.props?.contextEpoch === "number"
      );
      expect(sceneInner).not.toBeNull();
      return sceneInner!.props!.contextEpoch as number;
    };
    expect(findContextEpoch(shellTree)).toBe(0);

    // FloorReflection persists across the soak and rebuilds its Reflector + RT
    // on every contextEpoch bump (planned disposal is flushed with fake timers).
    const floorInst = createHookInstance();
    const trackReflector = (reflector: ReflectorLike, label: string) => {
      trackRenderTarget(reflector.getRenderTarget(), `${label}:renderTarget`);
      trackGeometry(reflector.geometry, `${label}:geometry`);
      trackMaterial(reflector.material, `${label}:material`);
    };
    let previousReflector = renderFloorReflection(floorInst, { contextEpoch: 0 });
    trackReflector(previousReflector, "floor-epoch-0");
    let reflectorCount = 1;

    const environmentPresets = [
      "studio_softbox",
      "automotive_rim",
      "daylight",
      "dark_clay",
    ] as const;

    try {
      for (let cycle = 1; cycle <= 50; cycle += 1) {
        const cycleLabel = `cycle-${cycle}`;
        const sceneStart = snapshotCounts();
        const cycleShadingMode =
          cycle % 2 === 0 ? ("Lit PBR" as const) : ("MatCap" as const);

        // --- Build & register scene resources for this mount ---
        const registry = new StudioSceneRegistry();
        const boxSpec: PrimitiveSpec = {
          type: "box",
          params: { width: 1 + (cycle % 3) * 0.1, height: 1, depth: 1 },
        };
        const sphereSpec: PrimitiveSpec = {
          type: "sphere",
          params: { radius: 0.45, widthSegments: 12, heightSegments: 8 },
        };
        const cachedBoxGeometry = trackGeometry(
          registry.acquireGeometry(boxSpec),
          `${cycleLabel}:cachedBoxGeometry`
        );
        expect(registry.acquireGeometry(boxSpec)).toBe(cachedBoxGeometry);
        const cachedSphereGeometry = trackGeometry(
          registry.acquireGeometry(sphereSpec),
          `${cycleLabel}:cachedSphereGeometry`
        );

        const primBoxMaterial = new THREE.MeshPhysicalMaterial({
          color: "#B4B4BC",
          roughnessMap: sharedMaps.roughnessMap,
          normalMap: sharedMaps.normalMap,
        });
        trackMaterial(primBoxMaterial, `${cycleLabel}:primBoxMaterial`);
        const primSphereMaterial = new THREE.MeshPhysicalMaterial({
          color: "#22D3EE",
          roughnessMap: sharedMaps.roughnessMap,
          normalMap: sharedMaps.normalMap,
        });
        trackMaterial(primSphereMaterial, `${cycleLabel}:primSphereMaterial`);

        const exportRoot = new THREE.Group();
        exportRoot.name = `soak-export-${cycle}`;
        const primMeshA = new THREE.Mesh(cachedBoxGeometry, primBoxMaterial);
        const primMeshB = new THREE.Mesh(cachedBoxGeometry, primBoxMaterial);
        const primMeshC = new THREE.Mesh(cachedSphereGeometry, primSphereMaterial);
        exportRoot.add(primMeshA, primMeshB, primMeshC);
        registry.setExportRoot(exportRoot);
        registry.registerObject("node/prim-box", primMeshA);
        registry.registerObject("node/prim-sphere", primMeshC);

        // GLB-like subtree with private geometry/materials/textures and preview overrides.
        const glbRoot = new THREE.Group();
        glbRoot.name = `soak-glb-${cycle}`;
        const privateMapTexture = trackTexture(
          new THREE.Texture(),
          `${cycleLabel}:privateMapTexture`
        );
        const privateUniformTexture = trackTexture(
          new THREE.Texture(),
          `${cycleLabel}:privateUniformTexture`
        );
        const backupMapTexture = trackTexture(
          new THREE.Texture(),
          `${cycleLabel}:backupMapTexture`
        );

        const originalMaterial = new THREE.MeshPhysicalMaterial({
          color: "#88AACC",
          roughnessMap: sharedMaps.roughnessMap,
          normalMap: sharedMaps.normalMap,
          map: privateMapTexture,
        });
        trackMaterial(originalMaterial, `${cycleLabel}:originalMaterial`);
        const backupMaterial = new THREE.MeshPhysicalMaterial({
          color: "#CCAA88",
          map: backupMapTexture,
        });
        markOrigMaterial(backupMaterial, `${cycleLabel}:backupOrigMaterial`);
        const previewMaterial = new THREE.MeshNormalMaterial();
        trackMaterial(previewMaterial, `${cycleLabel}:previewMaterial`);
        const shaderMaterial = new THREE.ShaderMaterial({
          uniforms: {
            uPrivate: { value: privateUniformTexture },
            uSharedRoughness: { value: sharedMaps.roughnessMap },
          },
        });
        trackMaterial(shaderMaterial, `${cycleLabel}:shaderMaterial`);

        const sharedGlbGeometry = trackGeometry(
          new THREE.BoxGeometry(1.2, 0.8, 1),
          `${cycleLabel}:glbSharedGeometry`
        );
        const previewGlbGeometry = trackGeometry(
          new THREE.BoxGeometry(0.7, 0.7, 0.7),
          `${cycleLabel}:glbPreviewGeometry`
        );
        const shaderGlbGeometry = trackGeometry(
          new THREE.BoxGeometry(0.9, 0.6, 0.9),
          `${cycleLabel}:glbShaderGeometry`
        );
        const glbMeshA = new THREE.Mesh(sharedGlbGeometry, originalMaterial);
        const glbMeshB = new THREE.Mesh(sharedGlbGeometry, originalMaterial);
        const glbMeshC = new THREE.Mesh(previewGlbGeometry, previewMaterial);
        glbMeshC.userData.origMaterial = backupMaterial;
        const glbMeshD = new THREE.Mesh(shaderGlbGeometry, shaderMaterial);
        glbRoot.add(glbMeshA, glbMeshB, glbMeshC, glbMeshD);
        registry.setLoadedGlbRoot(glbRoot);

        // Evaluated edit geometry with swap + stale clear race.
        const editId = `node/edit-${cycle}`;
        const evaluatedGeometry = trackGeometry(
          new THREE.BoxGeometry(1.4, 0.9, 1.1),
          `${cycleLabel}:evaluatedGeometry`
        );
        const evaluatedSwapGeometry = trackGeometry(
          new THREE.BoxGeometry(1.1, 1.3, 0.8),
          `${cycleLabel}:evaluatedSwapGeometry`
        );
        registry.setEvaluatedGeometry(editId, evaluatedGeometry);
        registry.setEvaluatedGeometry(editId, evaluatedSwapGeometry);
        registry.clearEvaluatedGeometry(editId, evaluatedGeometry);
        expect(registry.getEvaluatedGeometry(editId)).toBe(evaluatedSwapGeometry);

        // Guarded object swap: stale cleanup must not remove replacement.
        const staleId = `node/stale-${cycle}`;
        const staleOld = new THREE.Group();
        const staleNew = new THREE.Group();
        registry.registerObject(staleId, staleOld);
        registry.registerObject(staleId, staleNew);
        registry.unregisterObject(staleId, staleOld);
        expect(registry.getObject(staleId)).toBe(staleNew);

        const cycleNodes: SceneGraphNode[] = [
          makeNode({
            id: "node/prim-box",
            kind: "primitive",
            name: "soak_box",
            primitive: boxSpec,
            material: makeMaterialSpec(cycle),
          }),
          makeNode({
            id: editId,
            kind: "editable_mesh",
            name: "soak_edit",
            primitive: boxSpec,
            meshOps: [{ op: "inset", amount: 0.02 }],
          }),
        ];
        registry.setSceneNodes(cycleNodes);

        // Retain shared procedural caches for this mount (NodeMaterial-like).
        retainMaterialTextures("brushed_aluminum");
        let matcapRetained = false;
        let matcapReleased = false;
        const releaseCycleMatcapIfHeld = () => {
          if (matcapRetained && !matcapReleased) {
            expect(releaseStudioMatcapTexture()).toBe(false);
            matcapRetained = false;
            matcapReleased = true;
          }
        };

        // --- LookDev ("Lit PBR") <-> MatCap <-> Clay <-> Normals preset switching ---
        const applyMode = (mode: "Lit PBR" | "MatCap" | "Clay" | "Normals" | "Wireframe") => {
          if (mode === "MatCap" && !matcapRetained) {
            expect(retainStudioMatcapTexture()).toBe(sharedMatcap);
            matcapRetained = true;
            matcapReleased = false;
          } else if (mode !== "MatCap") {
            releaseCycleMatcapIfHeld();
          }
          applyShadingToObject(glbRoot, mode);
          // Track every temp preview material the switch just created; the next
          // switch or final disposeObjectSubtree must dispose it exactly once.
          trackRootMaterials(glbRoot, `${cycleLabel}:${mode}`);
        };

        expect(sharedDisposeCalls()).toBe(0);
        applyMode("MatCap");
        applyMode("Clay");
        applyMode("Normals");
        applyMode("Wireframe");
        applyMode("Lit PBR");
        if (cycleShadingMode === "MatCap") {
          applyMode("MatCap");
        }
        // AgX tone mapping + environment exposure preset cycling.
        expect(STUDIO_VIEWPORT_GL_OPTIONS.toneMapping).toBe(THREE.AgXToneMapping);
        fakeGl.toneMapping = THREE.AgXToneMapping;
        fakeGl.toneMappingExposure = 0.85 + (cycle % 4) * 0.1;
        expect(fakeGl.toneMapping).toBe(THREE.AgXToneMapping);
        expect(fakeGl.toneMappingExposure).toBeGreaterThan(0.8);

        // --- Individual mesh unmount must never dispose shared cached textures ---
        const individualPrivateTexture = trackTexture(
          new THREE.Texture(),
          `${cycleLabel}:individualPrivateTexture`
        );
        const individualGeometry = trackGeometry(
          new THREE.BoxGeometry(0.5, 0.5, 0.5),
          `${cycleLabel}:individualGeometry`
        );
        const individualMatcapGeometry = trackGeometry(
          new THREE.BoxGeometry(0.3, 0.3, 0.3),
          `${cycleLabel}:individualMatcapGeometry`
        );
        const individualOriginal = new THREE.MeshPhysicalMaterial({
          map: individualPrivateTexture,
          roughnessMap: sharedMaps.roughnessMap,
          normalMap: sharedMaps.normalMap,
        });
        markOrigMaterial(individualOriginal, `${cycleLabel}:individualOrigMaterial`);
        const individualMatcap = new THREE.MeshMatcapMaterial({ matcap: sharedMatcap });
        trackMaterial(individualMatcap, `${cycleLabel}:individualMatcap`);
        const individualPreview = new THREE.MeshBasicMaterial({ wireframe: true });
        trackMaterial(individualPreview, `${cycleLabel}:individualPreview`);
        const individualRoot = new THREE.Group();
        const individualMesh = new THREE.Mesh(individualGeometry, individualPreview);
        individualMesh.userData.origMaterial = individualOriginal;
        individualRoot.add(
          individualMesh,
          new THREE.Mesh(individualMatcapGeometry, individualMatcap)
        );
        registry.disposeObjectSubtree(individualRoot);
        expect(sharedDisposeCalls()).toBe(0);
        expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(true);
        expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(true);
        expect(isSharedCachedTexture(sharedMatcap)).toBe(true);
        expect(
          tracker.origMaterials.find(
            (entry) => entry.label === `${cycleLabel}:individualOrigMaterial`
          )?.spy.mock.calls.length
        ).toBe(1);
        expect(
          tracker.textures.find(
            (entry) => entry.label === `${cycleLabel}:individualPrivateTexture`
          )?.spy.mock.calls.length
        ).toBe(1);

        // --- webglcontextlost -> webglcontextrestored increments contextEpoch ---
        const lostEvent = {
          defaultPrevented: false,
          preventDefault() {
            this.defaultPrevented = true;
          },
        };
        fakeCanvas.dispatch("webglcontextlost", lostEvent);
        expect(lostEvent.defaultPrevented).toBe(true);
        const environment = {
          ...DEFAULT_ENVIRONMENT,
          preset: environmentPresets[(cycle - 1) % environmentPresets.length]!,
          exposure: 0.85 + (cycle % 4) * 0.1,
        };
        const shellProps = {
          ...baseShellProps,
          environment,
          shadingMode: cycleShadingMode,
        };
        shellTree = runComponent(shellInst, ShellComponent, shellProps, true);
        expect(findContextEpoch(shellTree)).toBe(cycle - 1);
        expect(treeContainsText(shellTree, "WebGL Context Lost")).toBe(true);

        fakeCanvas.dispatch("webglcontextrestored", {});
        expect(requestRenderSpy).toHaveBeenCalledTimes(cycle);
        shellTree = runComponent(shellInst, ShellComponent, shellProps, true);
        expect(findContextEpoch(shellTree)).toBe(cycle);
        expect(treeContainsText(shellTree, "WebGL Context Lost")).toBe(false);
        expect(fakeCanvas.listenerCount("webglcontextlost")).toBe(1);
        expect(fakeCanvas.listenerCount("webglcontextrestored")).toBe(1);

        // --- FloorReflection rebuilds RT on the new contextEpoch ---
        const nextReflector = renderFloorReflection(floorInst, {
          contextEpoch: cycle,
          opacity: Math.min(0.42, 0.25 + (cycle % 5) * 0.02),
        });
        reflectorCount += 1;
        trackReflector(nextReflector, `floor-epoch-${cycle}`);
        expect(nextReflector).not.toBe(previousReflector);
        // Old reflector disposal is deferred one tick for StrictMode safety.
        expect(vi.getTimerCount()).toBe(1);
        vi.advanceTimersByTime(1);
        expect(vi.getTimerCount()).toBe(0);
        const previousRtSpy = tracker.renderTargets.find(
          (entry) => entry.label === `floor-epoch-${cycle - 1}:renderTarget`
        )?.spy;
        expect(previousRtSpy).toBeDefined();
        expect(previousRtSpy!.mock.calls.length).toBe(1);
        previousReflector = nextReflector;

        // --- Unmount/dispose scene resources for this cycle ---
        registry.clearSceneNodes(cycleNodes);
        registry.clearLoadedGlbRoot(glbRoot);
        registry.disposeObjectSubtree(glbRoot);
        // Primitive subtree: NodeMaterial unmounts dispose materials; geometry
        // cache releases ref-counted geometries to zero.
        primBoxMaterial.dispose();
        primSphereMaterial.dispose();
        registry.releaseGeometry(boxSpec);
        registry.releaseGeometry(boxSpec);
        registry.releaseGeometry(sphereSpec);
        expect(registry.getCachedGeometryCount()).toBe(0);
        registry.clearEvaluatedGeometry(editId, evaluatedSwapGeometry);
        evaluatedGeometry.dispose();
        evaluatedSwapGeometry.dispose();
        registry.unregisterObject("node/prim-box", primMeshA);
        registry.unregisterObject("node/prim-sphere", primMeshC);
        registry.unregisterObject(staleId, staleNew);
        registry.setExportRoot(null);
        releaseCycleMatcapIfHeld();
        expect(releaseMaterialTextures("brushed_aluminum")).toBe(false);
        expect(registry.getObject("node/prim-box")).toBeNull();
        expect(registry.getLoadedGlbRoot()).toBeNull();
        expect(registry.getEvaluatedGeometry(editId)).toBeNull();
        expect(registry.getExportRoot()).toBeNull();
        expect(registry.getSceneNodes()).toBeNull();

        // Every scene resource created during this cycle disposed exactly once
        // (new floor reflector resources stay alive until the next epoch bump).
        expect(sliceFailures(sceneStart).filter((f) => !f.startsWith("floor-epoch-"))).toEqual(
          []
        );
        // Shared procedural caches are still alive and never disposed mid-soak.
        expect(sharedDisposeCalls()).toBe(0);
        expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(true);
        expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(true);
        expect(isSharedCachedTexture(sharedMatcap)).toBe(true);
      }

      // Unmount persistent FloorReflection -> last deferred RT/material/geometry disposal.
      unmountComponent(floorInst);
      expect(vi.getTimerCount()).toBe(1);
      vi.advanceTimersByTime(1);
      expect(vi.getTimerCount()).toBe(0);

      // Unmount viewport guard/shell -> context listeners cleaned up.
      unmountComponent(guardInst);
      unmountComponent(shellInst);
      expect(fakeCanvas.listenerCount("webglcontextlost")).toBe(0);
      expect(fakeCanvas.listenerCount("webglcontextrestored")).toBe(0);
      fakeCanvas.dispatch("webglcontextrestored", {});
      expect(requestRenderSpy).toHaveBeenCalledTimes(50);

      // No leaks or double-disposes across all 50 cycles.
      expect(disposalFailures(tracker.geometries)).toEqual([]);
      expect(disposalFailures(tracker.materials)).toEqual([]);
      expect(disposalFailures(tracker.origMaterials)).toEqual([]);
      expect(disposalFailures(tracker.textures)).toEqual([]);
      expect(disposalFailures(tracker.renderTargets)).toEqual([]);
      expect(sharedDisposeCalls()).toBe(0);
      expect(reflectorCount).toBe(51);
      expect(tracker.renderTargets.length).toBe(51);

      // Full teardown: releasing the outer procedural holds cleanly disposes
      // shared roughness/normal maps and matcap exactly once.
      expect(releaseMaterialTextures("brushed_aluminum")).toBe(true);
      expect(sharedRoughnessSpy).toHaveBeenCalledTimes(1);
      expect(sharedNormalSpy).toHaveBeenCalledTimes(1);
      expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(false);
      expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(false);
      expect(releaseMaterialTextures("brushed_aluminum")).toBe(false);

      expect(sharedMatcapSpy).not.toHaveBeenCalled();
      expect(releaseStudioMatcapTexture()).toBe(true);
      expect(sharedMatcapSpy).toHaveBeenCalledTimes(1);
      expect(isSharedCachedTexture(sharedMatcap)).toBe(false);
      expect(releaseStudioMatcapTexture()).toBe(false);

      console.info(
        `[viewportSoak] 50x lifecycle soak (synthetic Node/Vitest, NOT real GPU): ` +
          `disposed geometries=${tracker.geometries.length}, materials=${tracker.materials.length} ` +
          `(origMaterial=${tracker.origMaterials.length}), private textures=${tracker.textures.length}, ` +
          `renderTargets=${tracker.renderTargets.length}; shared roughness/normal/matcap ` +
          `mid-soak disposals=0, teardown disposals=1/1/1`
      );
    } finally {
      unmountComponent(floorInst);
      unmountComponent(guardInst);
      unmountComponent(shellInst);
      vi.advanceTimersByTime(1);
      releaseMaterialTextures("brushed_aluminum");
      releaseStudioMatcapTexture();
      disposeAllProceduralTextures();
    }
  });
});

// ---------------------------------------------------------------------------
// 3. Static/structural useFrame zero-allocation verification
// ---------------------------------------------------------------------------

function extractUseFrameCallbacks(source: string): string[] {
  const bodies: string[] = [];
  const marker = "useFrame";
  let searchFrom = 0;
  while (searchFrom < source.length) {
    const idx = source.indexOf(marker, searchFrom);
    if (idx === -1) break;
    const before = idx > 0 ? source[idx - 1] ?? "" : "";
    if (/[A-Za-z0-9_$]/.test(before)) {
      searchFrom = idx + marker.length;
      continue;
    }
    let j = idx + marker.length;
    while (j < source.length && /\s/.test(source[j] ?? "")) j += 1;
    if (source[j] !== "(") {
      searchFrom = j;
      continue;
    }
    let depth = 0;
    let k = j;
    let quote: string | null = null;
    let inLineComment = false;
    let inBlockComment = false;
    for (; k < source.length; k += 1) {
      const ch = source[k] ?? "";
      const next = source[k + 1] ?? "";
      if (inLineComment) {
        if (ch === "\n") inLineComment = false;
        continue;
      }
      if (inBlockComment) {
        if (ch === "*" && next === "/") {
          inBlockComment = false;
          k += 1;
        }
        continue;
      }
      if (quote) {
        if (ch === "\\") {
          k += 1;
          continue;
        }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === "/" && next === "/") {
        inLineComment = true;
        k += 1;
        continue;
      }
      if (ch === "/" && next === "*") {
        inBlockComment = true;
        k += 1;
        continue;
      }
      if (ch === '"' || ch === "'" || ch === "`") {
        quote = ch;
        continue;
      }
      if (ch === "(") depth += 1;
      else if (ch === ")") {
        depth -= 1;
        if (depth === 0) break;
      }
    }
    bodies.push(source.slice(j + 1, k));
    searchFrom = k + 1;
  }
  return bodies;
}

describe("Wave 9 Viewport Soak — useFrame zero-allocation verification", () => {
  it("static structural scan finds no per-tick object allocations inside useFrame callbacks across viewport/*.tsx", () => {
    const viewportDir = dirname(fileURLToPath(import.meta.url));
    const tsxFiles = readdirSync(viewportDir)
      .filter((file) => file.endsWith(".tsx"))
      .sort();
    expect(tsxFiles).toContain("StudioViewport.tsx");
    expect(tsxFiles).toContain("CollaboratorOverlay.tsx");

    const allocationPattern =
      /\bnew\s+(?:[A-Za-z_$][\w$]*\.)?(?:Vector2|Vector3|Vector4|Quaternion|Matrix3|Matrix4|Euler|Box3|Color|Map|Set|WeakMap|WeakSet|Object3D|Float32Array)\b/;
    const anyConstructorPattern = /\bnew\s+[A-Za-z_$]/;
    const allocatingCallPattern =
      /\.clone\s*\(|\.map\s*\(|\.filter\s*\(|\.slice\s*\(|\.concat\s*\(|Array\.from\s*\(|Object\.(?:values|keys|entries)\s*\(/;
    const findings: string[] = [];
    let callbackCount = 0;
    const perFile: Record<string, number> = {};

    for (const file of tsxFiles) {
      const source = readFileSync(join(viewportDir, file), "utf8");
      const callbacks = extractUseFrameCallbacks(source);
      perFile[file] = callbacks.length;
      for (const [index, body] of callbacks.entries()) {
        callbackCount += 1;
        if (body.trim().length === 0) {
          findings.push(`${file} useFrame#${index}: empty callback body`);
        }
        if (allocationPattern.test(body)) {
          findings.push(`${file} useFrame#${index}: allocates vector/quaternion/matrix/collection`);
        }
        if (anyConstructorPattern.test(body)) {
          findings.push(`${file} useFrame#${index}: constructs an object with \`new\``);
        }
        if (allocatingCallPattern.test(body)) {
          findings.push(`${file} useFrame#${index}: allocates via clone/array/object helper`);
        }
      }
    }

    // Guard against a vacuous pass if callbacks are renamed/moved.
    expect(callbackCount).toBeGreaterThanOrEqual(3);
    expect(perFile["StudioViewport.tsx"]).toBeGreaterThanOrEqual(2);
    expect(perFile["CollaboratorOverlay.tsx"]).toBeGreaterThanOrEqual(1);
    expect(findings).toEqual([]);
  });
});
