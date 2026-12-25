import * as THREE from "three";
import { createElement, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  activateSceneRegistry,
  buildPrimitiveGeometry,
  getActiveSceneRegistry,
  SceneRegistryProvider,
  StudioSceneRegistry,
  studioSceneRegistry,
  useSceneRegistry,
} from "./SceneRegistry";
import {
  DEFAULT_TINT,
  FloorReflection,
  MAX_FLOOR_REFLECTION_RT_SIZE,
  resolveFloorReflectionRtSize,
  type FloorReflectionProps,
} from "./FloorReflection";
import {
  disposeAllProceduralTextures,
  getMaterialTextures,
  getStudioMatcapTexture,
  isSharedCachedTexture,
  releaseMaterialTextures,
  releaseStudioMatcapTexture,
  retainMaterialTextures,
  retainStudioMatcapTexture,
} from "./ProceduralTextures";
import { StudioViewport } from "./StudioViewport";

interface HookSlot {
  value?: unknown;
  deps?: readonly unknown[];
  ref?: { current: unknown };
  cleanup?: (() => void) | undefined;
  effectFn?: () => unknown;
  effectDeps?: readonly unknown[];
  effectMounted?: boolean;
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
      if (!slot.ref) {
        slot.ref = { current: initial };
      }
      return slot.ref as { current: T };
    },
    useState<T>(
      initial: T | (() => T)
    ): [T, (next: T | ((previous: T) => T)) => void] {
      if (!H.active || !H.current) {
        return actual.useState(initial as T);
      }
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
    useEffect(
      effect: () => void | (() => void),
      deps?: readonly unknown[]
    ): void {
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
        H.pending.push({
          slot,
          fn: effect,
          deps: deps ? [...deps] : undefined,
        });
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
      item.slot.effectMounted = true;
    }
  }
  H.current = null;
  return result;
}

function strictModeRemountCycle(inst: HookInstance): void {
  const effects = inst.slots.filter((slot) => slot.effectMounted && slot.effectFn);
  for (const slot of effects) {
    if (typeof slot.cleanup === "function") {
      const cleanup = slot.cleanup;
      slot.cleanup = undefined;
      cleanup();
    }
  }
  for (const slot of effects) {
    const effectFn = slot.effectFn;
    if (!effectFn) continue;
    const cleanup = effectFn();
    slot.cleanup = typeof cleanup === "function" ? (cleanup as () => void) : undefined;
  }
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

function enableFakeTimers(): void {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
  });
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
// 1. Dual-canvas StudioSceneRegistry isolation
// ---------------------------------------------------------------------------

describe("Wave 5 Viewport Lifecycle — Dual-Canvas Registry Isolation", () => {
  it("keeps two StudioSceneRegistry instances fully isolated for same node IDs and disposal", () => {
    const registryA = new StudioSceneRegistry();
    const registryB = new StudioSceneRegistry();
    const invalidateA = vi.fn();
    const invalidateB = vi.fn();
    registryA.setInvalidateFn(invalidateA);
    registryB.setInvalidateFn(invalidateB);

    const nodeId = "node/dual-canvas-shared";
    const objA = new THREE.Group();
    objA.name = "canvas-a-object";
    const objB = new THREE.Group();
    objB.name = "canvas-b-object";
    registryA.registerObject(nodeId, objA);
    registryB.registerObject(nodeId, objB);
    expect(registryA.getObject(nodeId)).toBe(objA);
    expect(registryB.getObject(nodeId)).toBe(objB);
    expect(studioSceneRegistry.getObject(nodeId)).toBeNull();

    expect(
      registryA.applyImperativeTransform(nodeId, [1, 2, 3, 0, 0, 0, 2, 2, 2])
    ).toBe(true);
    expect(objA.position.toArray()).toEqual([1, 2, 3]);
    expect(objA.scale.toArray()).toEqual([2, 2, 2]);
    expect(objB.position.toArray()).toEqual([0, 0, 0]);
    expect(objB.scale.toArray()).toEqual([1, 1, 1]);
    expect(invalidateA).toHaveBeenCalledTimes(1);
    expect(invalidateB).not.toHaveBeenCalled();

    // Geometry caches are per-registry and disposed independently.
    const spec = {
      type: "box" as const,
      params: { width: 1, height: 2, depth: 3 },
    };
    const geomA = registryA.acquireGeometry(spec);
    const geomB = registryB.acquireGeometry(spec);
    expect(geomA).not.toBe(geomB);
    const geomADispose = vi.spyOn(geomA, "dispose");
    const geomBDispose = vi.spyOn(geomB, "dispose");
    registryA.releaseGeometry(spec);
    registryA.releaseGeometry(spec);
    expect(registryA.getCachedGeometryCount()).toBe(0);
    expect(registryB.getCachedGeometryCount()).toBe(1);
    expect(geomADispose).toHaveBeenCalledTimes(1);
    expect(geomBDispose).not.toHaveBeenCalled();
    registryB.releaseGeometry(spec);
    expect(geomBDispose).toHaveBeenCalledTimes(1);

    // Evaluated geometry / GLB root / scene nodes / export root guards are isolated.
    const evalA = new THREE.BoxGeometry(1, 1, 1);
    const evalB = new THREE.BoxGeometry(2, 2, 2);
    registryA.setEvaluatedGeometry(nodeId, evalA);
    registryB.setEvaluatedGeometry(nodeId, evalB);
    registryA.clearEvaluatedGeometry(nodeId, evalB);
    expect(registryA.getEvaluatedGeometry(nodeId)).toBe(evalA);
    registryB.clearEvaluatedGeometry(nodeId, evalB);
    expect(registryB.getEvaluatedGeometry(nodeId)).toBeNull();
    expect(registryA.getEvaluatedGeometry(nodeId)).toBe(evalA);

    const glbA = new THREE.Group();
    const glbB = new THREE.Group();
    registryA.setLoadedGlbRoot(glbA);
    registryB.setLoadedGlbRoot(glbB);
    registryA.clearLoadedGlbRoot(glbB);
    expect(registryA.getLoadedGlbRoot()).toBe(glbA);
    registryB.clearLoadedGlbRoot(glbB);
    expect(registryB.getLoadedGlbRoot()).toBeNull();

    const nodesA = [] as never[];
    const nodesB = [] as never[];
    registryA.setSceneNodes(nodesA);
    registryB.setSceneNodes(nodesB);
    registryA.clearSceneNodes(nodesB);
    expect(registryA.getSceneNodes()).toBe(nodesA);
    registryB.clearSceneNodes(nodesB);
    expect(registryB.getSceneNodes()).toBeNull();

    registryA.setExportRoot(objA);
    registryB.setExportRoot(objB);
    expect(registryA.getExportRoot()).toBe(objA);
    expect(registryB.getExportRoot()).toBe(objB);

    // Independent subtree disposal: disposing canvas A never touches canvas B resources.
    const meshGeomA = new THREE.BoxGeometry(1, 1, 1);
    const matA = new THREE.MeshBasicMaterial();
    const meshGeomB = new THREE.BoxGeometry(1, 1, 1);
    const matB = new THREE.MeshBasicMaterial();
    const rootA = new THREE.Group().add(new THREE.Mesh(meshGeomA, matA));
    const rootB = new THREE.Group().add(new THREE.Mesh(meshGeomB, matB));
    const geomASpy = vi.spyOn(meshGeomA, "dispose");
    const matASpy = vi.spyOn(matA, "dispose");
    const geomBSpy = vi.spyOn(meshGeomB, "dispose");
    const matBSpy = vi.spyOn(matB, "dispose");
    registryA.disposeObjectSubtree(rootA);
    expect(geomASpy).toHaveBeenCalledTimes(1);
    expect(matASpy).toHaveBeenCalledTimes(1);
    expect(geomBSpy).not.toHaveBeenCalled();
    expect(matBSpy).not.toHaveBeenCalled();
    expect(rootB.children).toHaveLength(1);

    // Active registry pointer cleanup is generation-guarded across canvases.
    const cleanupA = activateSceneRegistry(registryA);
    expect(getActiveSceneRegistry()).toBe(registryA);
    const cleanupB = activateSceneRegistry(registryB);
    expect(getActiveSceneRegistry()).toBe(registryB);
    cleanupA();
    expect(getActiveSceneRegistry()).toBe(registryB);
    cleanupB();
    expect(getActiveSceneRegistry()).toBe(studioSceneRegistry);
    cleanupA();
    cleanupB();
    expect(getActiveSceneRegistry()).toBe(studioSceneRegistry);
  });

  it("creates isolated per-provider registries for simultaneous canvases without cross-contamination", () => {
    H.active = false;
    const seen: StudioSceneRegistry[] = [];
    const objects = [new THREE.Group(), new THREE.Group()];
    objects[0]!.name = "provider-canvas-0";
    objects[1]!.name = "provider-canvas-1";

    function RegistryProbe({ obj }: { obj: THREE.Object3D }) {
      const registry = useSceneRegistry();
      registry.registerObject("node/provider-shared", obj);
      seen.push(registry);
      return null;
    }

    renderToStaticMarkup(
      createElement(
        "div",
        null,
        createElement(
          SceneRegistryProvider,
          null,
          createElement(RegistryProbe, { obj: objects[0]! })
        ),
        createElement(
          SceneRegistryProvider,
          null,
          createElement(RegistryProbe, { obj: objects[1]! })
        )
      )
    );

    expect(seen).toHaveLength(2);
    const [registryA, registryB] = seen as [StudioSceneRegistry, StudioSceneRegistry];
    expect(registryA).not.toBe(registryB);
    expect(registryA).not.toBe(studioSceneRegistry);
    expect(registryB).not.toBe(studioSceneRegistry);
    expect(registryA.getObject("node/provider-shared")).toBe(objects[0]);
    expect(registryB.getObject("node/provider-shared")).toBe(objects[1]);
    expect(studioSceneRegistry.getObject("node/provider-shared")).toBeNull();

    // Explicit registry prop wins for nested providers; each stays isolated.
    const explicit = new StudioSceneRegistry();
    let nestedSeen: StudioSceneRegistry | null = null;
    function NestedProbe() {
      nestedSeen = useSceneRegistry();
      return null;
    }
    renderToStaticMarkup(
      createElement(SceneRegistryProvider, {
        registry: explicit,
        children: createElement(SceneRegistryProvider, {
          registry: explicit,
          children: createElement(NestedProbe),
        }),
      })
    );
    expect(nestedSeen).toBe(explicit);
  });
});

// ---------------------------------------------------------------------------
// 2. Guarded unregisterObject race stress
// ---------------------------------------------------------------------------

describe("Wave 5 Viewport Lifecycle — Guarded Unregister Races", () => {
  it("never deletes a replacement mesh when a stale unmount cleanup runs late", () => {
    const registry = new StudioSceneRegistry();
    const nodeId = "node/race-stress";
    const generations: THREE.Object3D[] = [];

    for (let i = 0; i < 30; i += 1) {
      const previous = generations[generations.length - 1];
      const next = new THREE.Group();
      next.name = `replacement-${i}`;
      // Mount replacement BEFORE old cleanup runs.
      registry.registerObject(nodeId, next);
      generations.push(next);
      expect(registry.getObject(nodeId)).toBe(next);

      if (previous) {
        registry.unregisterObject(nodeId, previous);
        expect(registry.getObject(nodeId)).toBe(next);
      }

      // Same guarded pattern for evaluated geometry / GLB root / scene nodes.
      const previousEval = registry.getEvaluatedGeometry(nodeId);
      const nextEval = new THREE.BoxGeometry(1, 1, 1);
      registry.setEvaluatedGeometry(nodeId, nextEval);
      if (previousEval) {
        registry.clearEvaluatedGeometry(nodeId, previousEval);
        expect(registry.getEvaluatedGeometry(nodeId)).toBe(nextEval);
      }

      const previousRoot = registry.getLoadedGlbRoot();
      const nextRoot = new THREE.Group();
      nextRoot.name = `glb-${i}`;
      registry.setLoadedGlbRoot(nextRoot);
      if (previousRoot) {
        registry.clearLoadedGlbRoot(previousRoot);
        expect(registry.getLoadedGlbRoot()).toBe(nextRoot);
      }
    }

    const newest = generations[generations.length - 1]!;
    // Simulate all old component cleanups firing in reverse and out of order.
    for (let i = generations.length - 2; i >= 0; i -= 1) {
      registry.unregisterObject(nodeId, generations[i]!);
      expect(registry.getObject(nodeId)).toBe(newest);
    }
    expect(registry.unregisterObject(nodeId, generations[0]!)).toBeUndefined();
    expect(registry.getObject(nodeId)).toBe(newest);

    // Unconditional unregister still clears; repeated expected cleanup is a no-op.
    registry.unregisterObject(nodeId, newest);
    expect(registry.getObject(nodeId)).toBeNull();
    registry.unregisterObject(nodeId, newest);
    expect(registry.getObject(nodeId)).toBeNull();

    // Stale expected cleanup on empty map cannot remove a later registration.
    const late = new THREE.Group();
    registry.registerObject(nodeId, late);
    registry.unregisterObject(nodeId, newest);
    expect(registry.getObject(nodeId)).toBe(late);

    const sceneNodes = [] as never[];
    registry.setSceneNodes(sceneNodes);
    registry.clearSceneNodes([] as never[]);
    expect(registry.getSceneNodes()).toBe(sceneNodes);
    registry.clearSceneNodes(sceneNodes);
    expect(registry.getSceneNodes()).toBeNull();
    registry.clearSceneNodes(sceneNodes);
    expect(registry.getSceneNodes()).toBeNull();
  });
});

// ---------------------------------------------------------------------------
// 3. FloorReflection re-render stability & uniform-vs-RT lifecycle
// ---------------------------------------------------------------------------

type ReflectorLike = THREE.Mesh & {
  dispose: () => void;
  material: THREE.ShaderMaterial;
};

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

function floorUniforms(reflector: ReflectorLike): {
  opacity: number;
  color: THREE.Color;
  tDiffuse: THREE.Texture;
} {
  const uniforms = reflector.material.uniforms;
  return {
    opacity: uniforms.uOpacity!.value as number,
    color: uniforms.color!.value as THREE.Color,
    tDiffuse: uniforms.tDiffuse!.value as THREE.Texture,
  };
}

describe("Wave 5 Viewport Lifecycle — FloorReflection", () => {
  it("keeps stable DEFAULT_TINT and updates uniforms without recreating or leaking RTs", () => {
    enableFakeTimers();
    H.active = true;
    const invalidate = vi.fn();
    H.threeState = {
      gl: { getPixelRatio: () => 2 },
      invalidate,
    };

    expect(DEFAULT_TINT).toEqual([0.92, 0.94, 0.98]);
    const defaultTintRef = DEFAULT_TINT;
    expect(resolveFloorReflectionRtSize(1)).toBe(MAX_FLOOR_REFLECTION_RT_SIZE);
    expect(resolveFloorReflectionRtSize(2)).toBe(MAX_FLOOR_REFLECTION_RT_SIZE);
    expect(resolveFloorReflectionRtSize(0.5)).toBe(256);
    expect(resolveFloorReflectionRtSize(0.3)).toBe(256);
    expect(resolveFloorReflectionRtSize(Number.NaN)).toBe(MAX_FLOOR_REFLECTION_RT_SIZE);
    expect(resolveFloorReflectionRtSize(0)).toBe(MAX_FLOOR_REFLECTION_RT_SIZE);

    const inst = createHookInstance();
    const reflector1 = renderFloorReflection(inst, {});
    const mat1 = reflector1.material;
    const geometry1 = reflector1.geometry;
    const disposeReflector1 = vi.spyOn(reflector1, "dispose");
    const disposeMaterial1 = vi.spyOn(mat1, "dispose");
    const disposeGeometry1 = vi.spyOn(geometry1, "dispose");
    const initialUniforms = floorUniforms(reflector1);
    expect(initialUniforms.opacity).toBeCloseTo(0.34, 5);
    expect(initialUniforms.color.r).toBeCloseTo(DEFAULT_TINT[0], 5);
    expect(initialUniforms.color.g).toBeCloseTo(DEFAULT_TINT[1], 5);
    expect(initialUniforms.color.b).toBeCloseTo(DEFAULT_TINT[2], 5);
    expect(invalidate).toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
    const initialInvalidateCalls = invalidate.mock.calls.length;

    // Fresh-but-equal tint arrays from parent render must be a complete no-op.
    const reflectorAgain = renderFloorReflection(inst, {
      tint: [0.92, 0.94, 0.98],
      opacity: 0.34,
    });
    expect(reflectorAgain).toBe(reflector1);
    expect(reflectorAgain.material).toBe(mat1);
    expect(reflectorAgain.geometry).toBe(geometry1);
    expect(invalidate.mock.calls.length).toBe(initialInvalidateCalls);
    expect(vi.getTimerCount()).toBe(0);
    expect(disposeReflector1).not.toHaveBeenCalled();

    // Opacity + tint changes update uniforms only; RT/reflector identity stays stable.
    const reflectorTinted = renderFloorReflection(inst, {
      tint: [0.8, 0.85, 0.9],
      opacity: 0.42,
    });
    expect(reflectorTinted).toBe(reflector1);
    expect(floorUniforms(reflectorTinted).opacity).toBeCloseTo(0.42, 5);
    expect(floorUniforms(reflectorTinted).color.r).toBeCloseTo(0.8, 5);
    expect(floorUniforms(reflectorTinted).color.g).toBeCloseTo(0.85, 5);
    expect(floorUniforms(reflectorTinted).color.b).toBeCloseTo(0.9, 5);
    expect(floorUniforms(reflectorTinted).tDiffuse).toBe(initialUniforms.tDiffuse);
    expect(invalidate.mock.calls.length).toBe(initialInvalidateCalls + 1);
    expect(vi.getTimerCount()).toBe(0);
    expect(disposeReflector1).not.toHaveBeenCalled();
    expect(disposeMaterial1).not.toHaveBeenCalled();
    expect(disposeGeometry1).not.toHaveBeenCalled();

    // Stress 40 re-renders alternating opacity/tint and fresh default-equal tints.
    for (let i = 0; i < 40; i += 1) {
      const nextOpacity = 0.2 + (i % 5) * 0.1;
      const nextTint: [number, number, number] =
        i % 2 === 0 ? [0.92, 0.94, 0.98] : [0.7, 0.8, 0.95];
      const current = renderFloorReflection(inst, {
        tint: nextTint,
        opacity: nextOpacity,
      });
      expect(current).toBe(reflector1);
      expect(floorUniforms(current).opacity).toBeCloseTo(nextOpacity, 5);
      expect(floorUniforms(current).color.r).toBeCloseTo(nextTint[0], 5);
    }
    expect(vi.getTimerCount()).toBe(0);
    expect(disposeReflector1).not.toHaveBeenCalled();
    expect(disposeMaterial1).not.toHaveBeenCalled();
    expect(disposeGeometry1).not.toHaveBeenCalled();
    expect(DEFAULT_TINT).toBe(defaultTintRef);
    expect(DEFAULT_TINT).toEqual([0.92, 0.94, 0.98]);

    // isOrbiting toggles never recreate the RT.
    const orbiting = renderFloorReflection(inst, {
      tint: [0.8, 0.85, 0.9],
      opacity: 0.42,
      isOrbiting: true,
    });
    expect(orbiting).toBe(reflector1);
    const notOrbiting = renderFloorReflection(inst, {
      tint: [0.8, 0.85, 0.9],
      opacity: 0.42,
      isOrbiting: false,
    });
    expect(notOrbiting).toBe(reflector1);
    expect(vi.getTimerCount()).toBe(0);

    // contextEpoch change rebuilds the reflector and disposes old RT/material/geometry.
    const reflector2 = renderFloorReflection(inst, {
      tint: [0.8, 0.85, 0.9],
      opacity: 0.42,
      contextEpoch: 1,
    });
    expect(reflector2).not.toBe(reflector1);
    expect(reflector2.geometry).not.toBe(geometry1);
    expect(floorUniforms(reflector2).opacity).toBeCloseTo(0.42, 5);
    expect(floorUniforms(reflector2).color.r).toBeCloseTo(0.8, 5);
    expect(floorUniforms(reflector2).tDiffuse).not.toBe(initialUniforms.tDiffuse);
    const disposeReflector2 = vi.spyOn(reflector2, "dispose");
    const disposeMaterial2 = vi.spyOn(reflector2.material, "dispose");
    const disposeGeometry2 = vi.spyOn(reflector2.geometry, "dispose");
    // Disposal of the old reflector is deferred one tick for StrictMode safety.
    expect(disposeReflector1).not.toHaveBeenCalled();
    expect(disposeGeometry1).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(1);
    expect(disposeReflector1).toHaveBeenCalledTimes(1);
    expect(disposeMaterial1).toHaveBeenCalledTimes(1);
    expect(disposeGeometry1).toHaveBeenCalledTimes(1);
    expect(disposeReflector2).not.toHaveBeenCalled();
    expect(disposeMaterial2).not.toHaveBeenCalled();
    expect(disposeGeometry2).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    // Rapid epoch churn before timers fire disposes every superseded RT once.
    let latest = reflector2;
    const superseded: Array<{
      reflector: ReflectorLike;
      dispose: ReturnType<typeof vi.spyOn>;
      geometryDispose: ReturnType<typeof vi.spyOn>;
    }> = [
      { reflector: reflector2, dispose: disposeReflector2, geometryDispose: disposeGeometry2 },
    ];
    for (let epoch = 2; epoch <= 5; epoch += 1) {
      const next = renderFloorReflection(inst, {
        tint: [0.8, 0.85, 0.9],
        opacity: 0.42,
        contextEpoch: epoch,
      });
      expect(next).not.toBe(latest);
      latest = next;
      superseded.push({
        reflector: next,
        dispose: vi.spyOn(next, "dispose"),
        geometryDispose: vi.spyOn(next.geometry, "dispose"),
      });
    }
    expect(vi.getTimerCount()).toBe(superseded.length - 1);
    vi.advanceTimersByTime(1);
    for (let i = 0; i < superseded.length - 1; i += 1) {
      expect(superseded[i]!.dispose).toHaveBeenCalledTimes(1);
      expect(superseded[i]!.geometryDispose).toHaveBeenCalledTimes(1);
    }
    expect(superseded[superseded.length - 1]!.dispose).not.toHaveBeenCalled();
    expect(latest).toBe(superseded[superseded.length - 1]!.reflector);
    expect(vi.getTimerCount()).toBe(0);

    // StrictMode mount/unmount/remount cycles cancel pending disposal repeatedly.
    const latestBeforeStrict = latest;
    const latestMaterialDispose = vi.spyOn(latest.material, "dispose");
    const latestGeometryDispose = vi.spyOn(latest.geometry, "dispose");
    for (let i = 0; i < 30; i += 1) {
      strictModeRemountCycle(inst);
      expect(vi.getTimerCount()).toBe(0);
    }
    expect(superseded[superseded.length - 1]!.dispose).not.toHaveBeenCalled();
    expect(latestMaterialDispose).not.toHaveBeenCalled();
    expect(latestGeometryDispose).not.toHaveBeenCalled();

    // Real unmount schedules disposal once; a second unmount never double-disposes.
    unmountComponent(inst);
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(1);
    expect(superseded[superseded.length - 1]!.dispose).toHaveBeenCalledTimes(1);
    expect(latestMaterialDispose).toHaveBeenCalledTimes(1);
    expect(latestGeometryDispose).toHaveBeenCalledTimes(1);
    expect(latest).toBe(latestBeforeStrict);
    unmountComponent(inst);
    vi.advanceTimersByTime(1);
    expect(superseded[superseded.length - 1]!.dispose).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// 4. WebGL context lost/restored lifecycle + shared procedural texture disposal
// ---------------------------------------------------------------------------

describe("Wave 5 Viewport Lifecycle — WebGL Context Epoch & Texture Disposal", () => {
  it("increments contextEpoch on webglcontextrestored and cleans up canvas listeners", () => {
    H.active = true;
    const listeners = new Map<string, Set<(event: unknown) => void>>();
    const canvas = {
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
    const fakeGl = {
      domElement: canvas,
      getPixelRatio: () => 1,
    };
    const registry = new StudioSceneRegistry();
    const requestRenderSpy = vi.spyOn(registry, "requestRender");
    H.threeState = { gl: fakeGl, invalidate: vi.fn() };
    H.contextValue = registry;

    const root = StudioViewport({
      nodes: [],
      selectedNodeId: "",
      shadingMode: "Lit PBR",
      activeGizmoAxis: null,
    });
    const shellElement = findElement(
      root,
      (el) =>
        typeof el.type === "function" &&
        (el.type.name === "StudioViewportShell" ||
          ("shadingMode" in (el.props ?? {}) &&
            "nodes" in (el.props ?? {}) &&
            !("contextEpoch" in (el.props ?? {}))))
    );
    expect(shellElement).not.toBeNull();
    const ShellComponent = shellElement!.type as (props: Record<string, unknown>) => unknown;
    const shellProps = shellElement!.props!;

    const shellInst = createHookInstance();
    let shellTree = runComponent(shellInst, ShellComponent, shellProps, true);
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
    expect(canvas.listenerCount("webglcontextlost")).toBe(1);
    expect(canvas.listenerCount("webglcontextrestored")).toBe(1);

    const findContextEpoch = (tree: unknown): number => {
      const sceneInner = findElement(
        tree,
        (el) =>
          "contextEpoch" in (el.props ?? {}) && typeof el.props?.contextEpoch === "number"
      );
      expect(sceneInner).not.toBeNull();
      return sceneInner!.props!.contextEpoch as number;
    };

    expect(findContextEpoch(shellTree)).toBe(0);
    expect(treeContainsText(shellTree, "WebGL Context Lost")).toBe(false);

    for (let cycle = 1; cycle <= 5; cycle += 1) {
      const lostEvent = {
        defaultPrevented: false,
        preventDefault() {
          this.defaultPrevented = true;
        },
      };
      canvas.dispatch("webglcontextlost", lostEvent);
      expect(lostEvent.defaultPrevented).toBe(true);
      shellTree = runComponent(shellInst, ShellComponent, shellProps, true);
      expect(findContextEpoch(shellTree)).toBe(cycle - 1);
      expect(treeContainsText(shellTree, "WebGL Context Lost")).toBe(true);

      const restoredEvent = {};
      canvas.dispatch("webglcontextrestored", restoredEvent);
      expect(requestRenderSpy).toHaveBeenCalledTimes(cycle);
      shellTree = runComponent(shellInst, ShellComponent, shellProps, true);
      expect(findContextEpoch(shellTree)).toBe(cycle);
      expect(treeContainsText(shellTree, "WebGL Context Lost")).toBe(false);

      // Re-running guard on re-render with stable callbacks must not duplicate listeners.
      const refreshedGuard = findElement(
        shellTree,
        (el) =>
          typeof el.props?.onContextLost === "function" &&
          typeof el.props?.onContextRestored === "function"
      );
      expect(refreshedGuard).not.toBeNull();
      runComponent(guardInst, GuardComponent, refreshedGuard!.props!, true);
      expect(canvas.listenerCount("webglcontextlost")).toBe(1);
      expect(canvas.listenerCount("webglcontextrestored")).toBe(1);
    }

    unmountComponent(guardInst);
    unmountComponent(shellInst);
    expect(canvas.listenerCount("webglcontextlost")).toBe(0);
    expect(canvas.listenerCount("webglcontextrestored")).toBe(0);
    canvas.dispatch("webglcontextrestored", {});
    expect(requestRenderSpy).toHaveBeenCalledTimes(5);
  });

  it("disposes private geometries, materials, origMaterial and textures but never shared procedural caches", () => {
    H.active = false;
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
    disposeAllProceduralTextures();

    const sharedMaps = retainMaterialTextures("brushed_aluminum");
    expect(sharedMaps).not.toBeNull();
    if (!sharedMaps) throw new Error("Failed to generate brushed_aluminum procedural maps");
    const sharedMatcap = retainStudioMatcapTexture();
    expect(sharedMatcap).not.toBeNull();
    if (!sharedMatcap) throw new Error("Failed to generate studio matcap texture");
    expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMatcap)).toBe(true);

    const sharedRoughnessDispose = vi.spyOn(sharedMaps.roughnessMap, "dispose");
    const sharedNormalDispose = vi.spyOn(sharedMaps.normalMap, "dispose");
    const sharedMatcapDispose = vi.spyOn(sharedMatcap, "dispose");

    const privateTexture = new THREE.Texture();
    const privateUniformTexture = new THREE.Texture();
    const privateTextureDispose = vi.spyOn(privateTexture, "dispose");
    const privateUniformDispose = vi.spyOn(privateUniformTexture, "dispose");

    const registry = new StudioSceneRegistry();
    const root = new THREE.Group();
    const trackedMaterials: Array<{ material: THREE.Material; dispose: ReturnType<typeof vi.spyOn> }> = [];
    const trackedGeometries: Array<{
      geometry: THREE.BufferGeometry;
      dispose: ReturnType<typeof vi.spyOn>;
      boundsDispose: ReturnType<typeof vi.spyOn>;
    }> = [];

    for (let i = 0; i < 6; i += 1) {
      const geometry = buildPrimitiveGeometry({
        type: "box",
        params: { width: 1 + i * 0.1, height: 1, depth: 1 },
      });
      trackedGeometries.push({
        geometry,
        dispose: vi.spyOn(geometry, "dispose"),
        boundsDispose: vi.spyOn(geometry, "disposeBoundsTree"),
      });
      const previewMaterial = new THREE.MeshNormalMaterial();
      trackedMaterials.push({
        material: previewMaterial,
        dispose: vi.spyOn(previewMaterial, "dispose"),
      });
      const origMaterial = new THREE.MeshPhysicalMaterial({
        roughnessMap: sharedMaps.roughnessMap,
        normalMap: sharedMaps.normalMap,
        map: privateTexture,
      });
      trackedMaterials.push({
        material: origMaterial,
        dispose: vi.spyOn(origMaterial, "dispose"),
      });
      const mesh = new THREE.Mesh(geometry, previewMaterial);
      mesh.userData.origMaterial = origMaterial;
      if (i === 0) {
        const backupMaterial = new THREE.MeshStandardMaterial({ map: privateTexture });
        trackedMaterials.push({
          material: backupMaterial,
          dispose: vi.spyOn(backupMaterial, "dispose"),
        });
        mesh.userData.backupMaterial = backupMaterial;
      }
      root.add(mesh);
    }

    // Direct material referencing shared maps + private map (no preview override).
    const directGeometry = new THREE.BoxGeometry(1, 1, 1);
    trackedGeometries.push({
      geometry: directGeometry,
      dispose: vi.spyOn(directGeometry, "dispose"),
      boundsDispose: vi.spyOn(directGeometry, "disposeBoundsTree"),
    });
    const directMaterial = new THREE.MeshPhysicalMaterial({
      roughnessMap: sharedMaps.roughnessMap,
      normalMap: sharedMaps.normalMap,
      map: privateTexture,
    });
    trackedMaterials.push({
      material: directMaterial,
      dispose: vi.spyOn(directMaterial, "dispose"),
    });
    root.add(new THREE.Mesh(directGeometry, directMaterial));

    // ShaderMaterial with shared + private textures inside uniforms.
    const shaderGeometry = new THREE.BoxGeometry(1, 1, 1);
    trackedGeometries.push({
      geometry: shaderGeometry,
      dispose: vi.spyOn(shaderGeometry, "dispose"),
      boundsDispose: vi.spyOn(shaderGeometry, "disposeBoundsTree"),
    });
    const shaderMaterial = new THREE.ShaderMaterial({
      uniforms: {
        uSharedRoughness: { value: sharedMaps.roughnessMap },
        uSharedMatcap: { value: sharedMatcap },
        uPrivate: { value: privateUniformTexture },
      },
    });
    trackedMaterials.push({
      material: shaderMaterial,
      dispose: vi.spyOn(shaderMaterial, "dispose"),
    });
    root.add(new THREE.Mesh(shaderGeometry, shaderMaterial));

    // MeshMatcapMaterial referencing the shared procedural matcap.
    const matcapGeometry = new THREE.BoxGeometry(1, 1, 1);
    trackedGeometries.push({
      geometry: matcapGeometry,
      dispose: vi.spyOn(matcapGeometry, "dispose"),
      boundsDispose: vi.spyOn(matcapGeometry, "disposeBoundsTree"),
    });
    const matcapMaterial = new THREE.MeshMatcapMaterial({ matcap: sharedMatcap });
    trackedMaterials.push({
      material: matcapMaterial,
      dispose: vi.spyOn(matcapMaterial, "dispose"),
    });
    root.add(new THREE.Mesh(matcapGeometry, matcapMaterial));

    registry.disposeObjectSubtree(root);

    for (const entry of trackedGeometries) {
      expect(entry.dispose).toHaveBeenCalledTimes(1);
      if (entry.geometry.boundsTree) {
        expect(entry.boundsDispose).toHaveBeenCalledTimes(1);
      }
    }
    for (const entry of trackedMaterials) {
      expect(entry.dispose).toHaveBeenCalledTimes(1);
    }
    expect(privateTextureDispose).toHaveBeenCalledTimes(1);
    expect(privateUniformDispose).toHaveBeenCalledTimes(1);

    // Shared procedural textures are never disposed by per-node subtree disposal.
    expect(sharedRoughnessDispose).not.toHaveBeenCalled();
    expect(sharedNormalDispose).not.toHaveBeenCalled();
    expect(sharedMatcapDispose).not.toHaveBeenCalled();
    expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(true);
    expect(isSharedCachedTexture(sharedMatcap)).toBe(true);
    expect(getMaterialTextures("brushed_aluminum")).toBe(sharedMaps);
    expect(getStudioMatcapTexture()).toBe(sharedMatcap);

    // Releasing the owning ref-count is what finally disposes the shared textures.
    expect(releaseMaterialTextures("brushed_aluminum")).toBe(true);
    expect(sharedRoughnessDispose).toHaveBeenCalledTimes(1);
    expect(sharedNormalDispose).toHaveBeenCalledTimes(1);
    expect(isSharedCachedTexture(sharedMaps.roughnessMap)).toBe(false);
    expect(isSharedCachedTexture(sharedMaps.normalMap)).toBe(false);
    expect(releaseMaterialTextures("brushed_aluminum")).toBe(false);

    expect(sharedMatcapDispose).not.toHaveBeenCalled();
    expect(releaseStudioMatcapTexture()).toBe(true);
    expect(sharedMatcapDispose).toHaveBeenCalledTimes(1);
    expect(isSharedCachedTexture(sharedMatcap)).toBe(false);
    expect(releaseStudioMatcapTexture()).toBe(false);
  });
});
