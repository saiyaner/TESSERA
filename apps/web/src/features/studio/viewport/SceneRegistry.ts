import * as THREE from "three";
import {
  createContext,
  createElement,
  useContext,
  useMemo,
  type ReactNode,
} from "react";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import {
  ADDITION,
  Brush,
  Evaluator,
  INTERSECTION,
  SUBTRACTION,
  type CSGOperation,
} from "three-bvh-csg";
import {
  acceleratedRaycast,
  computeBoundsTree,
  disposeBoundsTree,
} from "three-mesh-bvh";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import type { LiveViewportStats } from "../../../store/useViewportStore";
import type {
  CsgSpec,
  MaterialSpec,
  PrimitiveSpec,
  Transform9,
} from "../../../sync/yjsSceneBinding";
import { isSharedCachedTexture } from "./ProceduralTextures";

export interface MaterialPreset {
  id: string;
  label: string;
  swatch: string;
  spec: MaterialSpec;
}

export const MATERIAL_PRESETS: MaterialPreset[] = [
  {
    id: "matte_clay",
    label: "Matte Clay",
    swatch: "#B4B4BC",
    spec: {
      preset: "matte_clay",
      color: "#B4B4BC",
      metalness: 0.05,
      roughness: 0.85,
      clearcoat: 0,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "brushed_aluminum",
    label: "Brushed Alu",
    swatch: "#C8CDD4",
    spec: {
      preset: "brushed_aluminum",
      color: "#C8CDD4",
      metalness: 0.92,
      roughness: 0.28,
      clearcoat: 0.15,
      clearcoatRoughness: 0.25,
      anisotropy: 0.7,
      envMapIntensity: 1.25,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "anodized_aluminum",
    label: "Anodized Cyan",
    swatch: "#22D3EE",
    spec: {
      preset: "anodized_aluminum",
      color: "#22D3EE",
      metalness: 0.78,
      roughness: 0.3,
      clearcoat: 0.3,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "carbon_weave",
    label: "Carbon Weave",
    swatch: "#2A2A32",
    spec: {
      preset: "carbon_weave",
      color: "#2A2A32",
      metalness: 0.45,
      roughness: 0.46,
      clearcoat: 0.45,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "frosted_glass",
    label: "Frosted Glass",
    swatch: "#9FD3E8",
    spec: {
      preset: "frosted_glass",
      color: "#9FD3E8",
      metalness: 0,
      roughness: 0.12,
      clearcoat: 1,
      clearcoatRoughness: 0.12,
      ior: 1.5,
      transmission: 0.92,
      thickness: 0.6,
      attenuationColor: "#D9F1F7",
      attenuationDistance: 2.5,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "car_paint",
    label: "Car Paint",
    swatch: "#F2542D",
    spec: {
      preset: "car_paint",
      color: "#F2542D",
      metalness: 0.25,
      roughness: 0.32,
      clearcoat: 1,
      clearcoatRoughness: 0.06,
      ior: 1.46,
      envMapIntensity: 1.3,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "matte_rubber",
    label: "Matte Rubber",
    swatch: "#1E1E24",
    spec: {
      preset: "matte_rubber",
      color: "#1E1E24",
      metalness: 0.04,
      roughness: 0.9,
      clearcoat: 0,
      opacity: 1,
      emissive: "#000000",
      emissiveIntensity: 0,
    },
  },
  {
    id: "emissive_neon",
    label: "Emissive Neon",
    swatch: "#34D399",
    spec: {
      preset: "emissive_neon",
      color: "#183B2E",
      metalness: 0.1,
      roughness: 0.25,
      clearcoat: 0.4,
      opacity: 1,
      emissive: "#34D399",
      emissiveIntensity: 1.8,
    },
  },
];

let bvhInstalled = false;

/**
 * Idempotently patches Three.js `BufferGeometry` and `Mesh` prototypes with
 * `three-mesh-bvh` accelerated raycasting and bounds tree lifecycle methods.
 */
export function installBvhAcceleration(): void {
  if (bvhInstalled) return;
  THREE.BufferGeometry.prototype.computeBoundsTree = computeBoundsTree;
  THREE.BufferGeometry.prototype.disposeBoundsTree = disposeBoundsTree;
  THREE.Mesh.prototype.raycast = acceleratedRaycast;
  bvhInstalled = true;
}

export function isBvhInstalled(): boolean {
  return bvhInstalled;
}

function posNum(params: Record<string, number>, key: string, fallback: number, min = 0.01): number {
  const raw = params[key];
  if (typeof raw !== "number" || !Number.isFinite(raw)) return fallback;
  return Math.max(min, raw);
}

/** Hard upper bound for every primitive segment/radial resolution (WASM/TS parity). */
export const MAX_SEGMENTS = 256;

function segNum(params: Record<string, number>, key: string, fallback: number, min = 1): number {
  const raw = params[key];
  const safeFallback = Math.min(MAX_SEGMENTS, Math.max(min, Math.round(fallback)));
  if (typeof raw !== "number" || !Number.isFinite(raw)) return safeFallback;
  return Math.min(MAX_SEGMENTS, Math.max(min, Math.round(raw)));
}

export function geometryCacheKey(spec: PrimitiveSpec): string {
  const sortedEntries = Object.keys(spec.params)
    .sort()
    .map((k) => [k, spec.params[k]]);
  return `${spec.type}:${JSON.stringify(sortedEntries)}`;
}

/**
 * Builds a Three.js primitive `BufferGeometry` from a `PrimitiveSpec` and
 * computes its BVH bounds tree immediately for O(log N) raycasting.
 */
export function buildPrimitiveGeometry(spec: PrimitiveSpec): THREE.BufferGeometry {
  installBvhAcceleration();
  const p = spec.params;
  let geometry: THREE.BufferGeometry;

  switch (spec.type) {
    case "box": {
      const w = posNum(p, "width", 1);
      const h = posNum(p, "height", 1);
      const d = posNum(p, "depth", 1);
      const bevelRaw = p.bevel ?? 0;
      if (typeof bevelRaw === "number" && Number.isFinite(bevelRaw) && bevelRaw > 0.001) {
        const maxBevel = Math.min(w, h, d) * 0.45;
        const radius = Math.min(bevelRaw, maxBevel);
        geometry = new RoundedBoxGeometry(
          w,
          h,
          d,
          segNum(p, "bevelSegments", 3, 1),
          radius
        );
      } else {
        geometry = new THREE.BoxGeometry(
          w,
          h,
          d,
          segNum(p, "widthSegments", 1, 1),
          segNum(p, "heightSegments", 1, 1),
          segNum(p, "depthSegments", 1, 1)
        );
      }
      break;
    }
    case "sphere":
      geometry = new THREE.SphereGeometry(
        posNum(p, "radius", 0.6),
        segNum(p, "widthSegments", 32, 6),
        segNum(p, "heightSegments", 24, 4)
      );
      break;
    case "cylinder":
      geometry = new THREE.CylinderGeometry(
        posNum(p, "radiusTop", 0.5, 0.001),
        posNum(p, "radiusBottom", 0.5, 0.001),
        posNum(p, "height", 1.2),
        segNum(p, "radialSegments", 32, 6)
      );
      break;
    case "cone":
      geometry = new THREE.ConeGeometry(
        posNum(p, "radius", 0.55),
        posNum(p, "height", 1.2),
        segNum(p, "radialSegments", 32, 6)
      );
      break;
    case "torus":
      geometry = new THREE.TorusGeometry(
        posNum(p, "radius", 0.55),
        posNum(p, "tube", 0.18),
        segNum(p, "radialSegments", 20, 6),
        segNum(p, "tubularSegments", 48, 8)
      );
      break;
    case "plane":
      geometry = new THREE.PlaneGeometry(
        posNum(p, "width", 2),
        posNum(p, "height", 2),
        segNum(p, "widthSegments", 1, 1),
        segNum(p, "heightSegments", 1, 1)
      );
      break;
    case "capsule":
      geometry = new THREE.CapsuleGeometry(
        posNum(p, "radius", 0.35),
        posNum(p, "length", 0.8),
        segNum(p, "capSegments", 8, 2),
        segNum(p, "radialSegments", 20, 6)
      );
      break;
  }

  geometry.computeBoundsTree();
  return geometry;
}

export interface CsgOperand {
  spec: PrimitiveSpec;
  transform: Transform9;
}

function mapCsgOp(op: CsgSpec["op"]): CSGOperation {
  switch (op) {
    case "union":
      return ADDITION;
    case "subtract":
      return SUBTRACTION;
    case "intersect":
      return INTERSECTION;
  }
}

function ensureCsgAttributes(geom: THREE.BufferGeometry): THREE.BufferGeometry {
  if (!geom.getAttribute("normal")) {
    geom.computeVertexNormals();
  }
  const posAttr = geom.getAttribute("position");
  if (!geom.getAttribute("uv") && posAttr) {
    geom.setAttribute("uv", new THREE.BufferAttribute(new Float32Array(posAttr.count * 2), 2));
  }
  return geom;
}

/**
 * Evaluates a multi-operand Boolean CSG tree via `three-bvh-csg`, disposes all
 * intermediate geometries and brushes, and builds a BVH on the resulting mesh.
 */
export function evaluateCsgGeometry(
  op: CsgSpec["op"],
  operands: CsgOperand[]
): THREE.BufferGeometry {
  installBvhAcceleration();
  if (operands.length === 0) {
    return buildPrimitiveGeometry({
      type: "box",
      params: { width: 0.2, height: 0.2, depth: 0.2 },
    });
  }

  const first = operands[0];
  if (!first) {
    return buildPrimitiveGeometry({
      type: "box",
      params: { width: 0.2, height: 0.2, depth: 0.2 },
    });
  }

  if (operands.length === 1) {
    const single = buildPrimitiveGeometry(first.spec);
    const matrix = new THREE.Matrix4().compose(
      new THREE.Vector3(first.transform[0], first.transform[1], first.transform[2]),
      new THREE.Quaternion().setFromEuler(
        new THREE.Euler(first.transform[3], first.transform[4], first.transform[5])
      ),
      new THREE.Vector3(first.transform[6], first.transform[7], first.transform[8])
    );
    single.applyMatrix4(matrix);
    single.disposeBoundsTree?.();
    single.computeBoundsTree();
    return single;
  }

  const evaluator = new Evaluator();
  evaluator.useGroups = false;
  const csgOp = mapCsgOp(op);

  const toDispose: THREE.BufferGeometry[] = [];
  const makeBrush = (operand: CsgOperand): Brush => {
    const geom = ensureCsgAttributes(buildPrimitiveGeometry(operand.spec));
    toDispose.push(geom);
    const brush = new Brush(geom);
    brush.position.set(operand.transform[0], operand.transform[1], operand.transform[2]);
    brush.rotation.set(operand.transform[3], operand.transform[4], operand.transform[5]);
    brush.scale.set(operand.transform[6], operand.transform[7], operand.transform[8]);
    brush.updateMatrixWorld(true);
    return brush;
  };

  let accumulator = makeBrush(first);
  const intermediateGeoms: THREE.BufferGeometry[] = [];

  try {
    for (let i = 1; i < operands.length; i += 1) {
      const operand = operands[i];
      if (!operand) continue;
      const right = makeBrush(operand);
      const target = new Brush(new THREE.BufferGeometry());
      const next = evaluator.evaluate(accumulator, right, csgOp, target);
      next.updateMatrixWorld(true);
      intermediateGeoms.push(next.geometry);
      accumulator = next;
    }

    const result = accumulator.geometry.clone();
    ensureCsgAttributes(result);
    result.computeBoundsTree();
    return result;
  } finally {
    for (const g of toDispose) {
      g.disposeBoundsTree?.();
      g.dispose();
    }
    for (const g of intermediateGeoms) {
      g.disposeBoundsTree?.();
      g.dispose();
    }
  }
}

interface CachedGeometryEntry {
  geometry: THREE.BufferGeometry;
  refs: number;
}

type MaterialOrArray = THREE.Material | THREE.Material[];

function isSharedTexture(tex: THREE.Texture): boolean {
  try {
    return isSharedCachedTexture(tex) === true;
  } catch {
    return false;
  }
}

/**
 * Disposes every GPU resource owned by an object subtree: geometries, materials
 * (including preview/backup `userData.origMaterial` references), line/point/sprite
 * resources, skeletons (`boneTexture`), and non-shared textures. Textures owned by
 * the procedural texture cache (`isSharedCachedTexture`) are never disposed.
 */
export function disposeObjectSubtree(root: THREE.Object3D): void {
  if (!root) return;

  const disposedGeometries = new Set<THREE.BufferGeometry>();
  const disposedMaterials = new Set<THREE.Material>();
  const disposedTextures = new Set<THREE.Texture>();
  const disposedSkeletons = new Set<THREE.Skeleton>();

  const disposeTexture = (tex: THREE.Texture | null | undefined): void => {
    if (!tex || disposedTextures.has(tex)) return;
    disposedTextures.add(tex);
    if (isSharedTexture(tex)) return;
    tex.dispose();
  };

  const disposeMaterial = (mat: THREE.Material | null | undefined): void => {
    if (!mat || disposedMaterials.has(mat)) return;
    disposedMaterials.add(mat);

    for (const value of Object.values(mat)) {
      if (value instanceof THREE.Texture) {
        disposeTexture(value);
      }
    }

    // Shader materials keep their maps inside `uniforms[].value`.
    const uniforms = (mat as THREE.ShaderMaterial).uniforms;
    if (uniforms && typeof uniforms === "object") {
      for (const uniform of Object.values(uniforms)) {
        if (
          uniform &&
          typeof uniform === "object" &&
          "value" in uniform &&
          (uniform as { value?: unknown }).value instanceof THREE.Texture
        ) {
          disposeTexture((uniform as { value: THREE.Texture }).value);
        }
      }
    }

    mat.dispose();
  };

  const disposeMaterialValue = (value: unknown): void => {
    if (!value) return;
    if (Array.isArray(value)) {
      for (const entry of value) {
        if (entry instanceof THREE.Material) disposeMaterial(entry);
      }
      return;
    }
    if (value instanceof THREE.Material) {
      disposeMaterial(value);
    }
  };

  root.traverse((child) => {
    const resource = child as THREE.Object3D & {
      geometry?: THREE.BufferGeometry;
      material?: MaterialOrArray;
      skeleton?: THREE.Skeleton;
    };

    if (resource.geometry instanceof THREE.BufferGeometry) {
      if (!disposedGeometries.has(resource.geometry)) {
        disposedGeometries.add(resource.geometry);
        resource.geometry.disposeBoundsTree?.();
        resource.geometry.dispose();
      }
    }

    if (resource.material) {
      disposeMaterialValue(resource.material);
    }

    const userData = child.userData;
    if (userData) {
      disposeMaterialValue(userData.origMaterial);
      disposeMaterialValue(userData.originalMaterial);
      disposeMaterialValue(userData.backupMaterial);
    }

    if (resource.skeleton instanceof THREE.Skeleton) {
      const skeleton = resource.skeleton;
      if (!disposedSkeletons.has(skeleton)) {
        disposedSkeletons.add(skeleton);
        const boneTexture = skeleton.boneTexture;
        if (boneTexture) {
          disposedTextures.add(boneTexture);
          if (isSharedTexture(boneTexture)) {
            skeleton.boneTexture = null;
          } else if (typeof skeleton.dispose === "function") {
            skeleton.dispose();
          } else {
            boneTexture.dispose();
            skeleton.boneTexture = null;
          }
        } else if (typeof skeleton.dispose === "function") {
          skeleton.dispose();
        }
      }
    }
  });
}

/**
 * Central imperative registry bridging React/CRDT state with live Three.js objects,
 * ref-counted BVH geometries, demand-rendering invalidation, and `.glb` export root.
 */
export class StudioSceneRegistry {
  private readonly geometryCache = new Map<string, CachedGeometryEntry>();
  private readonly objectMap = new Map<string, THREE.Object3D>();
  private readonly evaluatedGeometries = new Map<string, THREE.BufferGeometry>();
  private invalidateFn: (() => void) | null = null;
  private exportRoot: THREE.Object3D | null = null;
  private loadedGlbRoot: THREE.Object3D | null = null;
  private sceneNodes: SceneGraphNode[] | null = null;

  acquireGeometry(spec: PrimitiveSpec): THREE.BufferGeometry {
    const key = geometryCacheKey(spec);
    const existing = this.geometryCache.get(key);
    if (existing) {
      existing.refs += 1;
      return existing.geometry;
    }
    const geometry = buildPrimitiveGeometry(spec);
    this.geometryCache.set(key, { geometry, refs: 1 });
    return geometry;
  }

  releaseGeometry(spec: PrimitiveSpec): void {
    const key = geometryCacheKey(spec);
    const existing = this.geometryCache.get(key);
    if (!existing) return;
    existing.refs -= 1;
    if (existing.refs <= 0) {
      existing.geometry.disposeBoundsTree?.();
      existing.geometry.dispose();
      this.geometryCache.delete(key);
    }
  }

  getCachedGeometryCount(): number {
    return this.geometryCache.size;
  }

  registerObject(id: string, obj: THREE.Object3D): void {
    this.objectMap.set(id, obj);
  }

  unregisterObject(nodeId: string, expectedObject?: THREE.Object3D): void {
    const current = this.objectMap.get(nodeId);
    if (!current) return;
    if (expectedObject !== undefined && current !== expectedObject) return;
    this.objectMap.delete(nodeId);
  }

  getObject(id: string): THREE.Object3D | null {
    return this.objectMap.get(id) ?? null;
  }

  applyImperativeTransform(nodeId: string, transform: Transform9): boolean {
    const obj = this.objectMap.get(nodeId);
    if (!obj) return false;
    obj.position.set(transform[0], transform[1], transform[2]);
    obj.rotation.set(transform[3], transform[4], transform[5]);
    obj.scale.set(transform[6], transform[7], transform[8]);
    obj.updateMatrixWorld();
    this.requestRender();
    return true;
  }

  setInvalidateFn(fn: (() => void) | null): void {
    this.invalidateFn = fn;
  }

  requestRender(): void {
    this.invalidateFn?.();
  }

  setExportRoot(root: THREE.Object3D | null): void {
    this.exportRoot = root;
  }

  getExportRoot(): THREE.Object3D | null {
    return this.exportRoot;
  }

  setSceneNodes(nodes: SceneGraphNode[] | null): void {
    this.sceneNodes = nodes;
  }

  clearSceneNodes(expectedNodes?: SceneGraphNode[]): void {
    if (!expectedNodes || this.sceneNodes === expectedNodes) {
      this.sceneNodes = null;
    }
  }

  getSceneNodes(): SceneGraphNode[] | null {
    return this.sceneNodes;
  }

  setLoadedGlbRoot(root: THREE.Object3D | null): void {
    this.loadedGlbRoot = root;
  }

  clearLoadedGlbRoot(expectedRoot: THREE.Object3D): void {
    if (this.loadedGlbRoot === expectedRoot) {
      this.loadedGlbRoot = null;
    }
  }

  getLoadedGlbRoot(): THREE.Object3D | null {
    return this.loadedGlbRoot;
  }

  setEvaluatedGeometry(nodeId: string, geometry: THREE.BufferGeometry): void {
    this.evaluatedGeometries.set(nodeId, geometry);
  }

  clearEvaluatedGeometry(nodeId: string, expectedGeometry: THREE.BufferGeometry): void {
    if (this.evaluatedGeometries.get(nodeId) === expectedGeometry) {
      this.evaluatedGeometries.delete(nodeId);
    }
  }

  getEvaluatedGeometry(nodeId: string): THREE.BufferGeometry | null {
    return this.evaluatedGeometries.get(nodeId) ?? null;
  }

  computeLiveSceneStats(root: THREE.Object3D | null, drawCalls: number): LiveViewportStats {
    if (!root) {
      return {
        triangles: 0,
        vertices: 0,
        drawCalls,
        meshes: 0,
        estimatedVramMb: 0,
      };
    }

    let triangles = 0;
    let vertices = 0;
    let meshes = 0;
    const seenGeoms = new Set<THREE.BufferGeometry>();
    const seenTextures = new Set<THREE.Texture>();
    let totalBytes = 0;

    // Manual traversal so invisible/helper subtrees are skipped completely
    // (including their descendants) instead of only skipping the node itself.
    const stack: THREE.Object3D[] = [root];
    while (stack.length > 0) {
      const obj = stack.pop();
      if (!obj) continue;
      if (!obj.visible || obj.userData?.isStudioHelper === true) continue;

      if (obj instanceof THREE.Mesh) {
        const geom = obj.geometry;
        if (geom) {
          meshes += 1;
          const posAttr = geom.getAttribute("position");
          const vertCount = posAttr ? posAttr.count : 0;
          const triCount = geom.index ? geom.index.count / 3 : vertCount / 3;
          triangles += triCount;
          vertices += vertCount;

          if (!seenGeoms.has(geom)) {
            seenGeoms.add(geom);
            if (geom.index) {
              totalBytes += geom.index.array.byteLength;
            }
            for (const attr of Object.values(geom.attributes)) {
              if (attr && typeof attr === "object" && "array" in attr) {
                const arr = (attr as { array?: { byteLength?: number } }).array;
                if (typeof arr?.byteLength === "number") {
                  totalBytes += arr.byteLength;
                }
              }
            }
          }

          const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
          for (const mat of mats) {
            if (!mat) continue;
            for (const value of Object.values(mat)) {
              if (value instanceof THREE.Texture && !seenTextures.has(value)) {
                seenTextures.add(value);
                const img = value.image as { width?: number; height?: number } | undefined;
                if (img?.width && img?.height) {
                  totalBytes += img.width * img.height * 4;
                }
              }
            }
          }
        }
      }

      for (let i = obj.children.length - 1; i >= 0; i -= 1) {
        const child = obj.children[i];
        if (child) stack.push(child);
      }
    }

    const estimatedVramMb = Math.round((totalBytes / (1024 * 1024)) * 100) / 100;
    return {
      triangles: Math.round(triangles),
      vertices: Math.round(vertices),
      drawCalls,
      meshes,
      estimatedVramMb,
    };
  }

  disposeObjectSubtree(obj: THREE.Object3D): void {
    disposeObjectSubtree(obj);
  }
}

export const studioSceneRegistry = new StudioSceneRegistry();
/** Alias kept for legacy callers/tests that refer to the default module registry. */
export const sceneRegistry = studioSceneRegistry;

let activeSceneRegistry: StudioSceneRegistry | null = null;

/**
 * Marks a per-canvas registry as the active one for imperative/export callers.
 * Returns a cleanup callback that only clears the pointer if it still matches.
 */
export function activateSceneRegistry(registry: StudioSceneRegistry): () => void {
  activeSceneRegistry = registry;
  return () => {
    if (activeSceneRegistry === registry) {
      activeSceneRegistry = null;
    }
  };
}

export function getActiveSceneRegistry(): StudioSceneRegistry {
  return activeSceneRegistry ?? studioSceneRegistry;
}

const SceneRegistryContext = createContext<StudioSceneRegistry | null>(null);

export interface SceneRegistryProviderProps {
  registry?: StudioSceneRegistry;
  children: ReactNode;
}

/**
 * Provides one isolated `StudioSceneRegistry` instance per mounted `<Canvas>`.
 * Without an explicit `registry` prop a fresh registry is created for the subtree.
 */
export function SceneRegistryProvider({
  registry,
  children,
}: SceneRegistryProviderProps) {
  const value = useMemo(() => registry ?? new StudioSceneRegistry(), [registry]);
  return createElement(SceneRegistryContext.Provider, { value }, children);
}

/** Returns the nearest per-canvas registry, or the module singleton outside providers. */
export function useSceneRegistry(): StudioSceneRegistry {
  return useContext(SceneRegistryContext) ?? studioSceneRegistry;
}
