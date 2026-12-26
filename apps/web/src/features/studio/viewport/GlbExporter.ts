import * as THREE from "three";
import { GLTFExporter } from "three/examples/jsm/exporters/GLTFExporter.js";
import { clone as cloneWithSkeletons } from "three/examples/jsm/utils/SkeletonUtils.js";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import type {
  MaterialSpec,
  PrimitiveSpec,
  Transform9,
} from "../../../sync/yjsSceneBinding";
import {
  buildPrimitiveGeometry,
  evaluateCsgGeometry,
  getActiveSceneRegistry,
  disposeObjectSubtree,
  type CsgOperand,
  type StudioSceneRegistry,
} from "./SceneRegistry";

export interface CanonicalExportOptions {
  sceneName?: string;
  registry?: StudioSceneRegistry | null;
}

export interface BuiltCanonicalExportScene {
  root: THREE.Group;
  dispose: () => void;
}

export interface ExportCurrentStudioGlbOptions {
  registry?: StudioSceneRegistry;
  onError?: (error: Error) => void;
}

function toExportError(error: unknown): Error {
  if (error instanceof Error) return error;
  if (typeof error === "string" && error.trim().length > 0) {
    return new Error(error);
  }
  return new Error("GLB export failed.");
}

function isPlainJsonValue(value: unknown, depth = 0): boolean {
  if (value === null) return true;
  const valueType = typeof value;
  if (valueType === "string" || valueType === "number" || valueType === "boolean") {
    return valueType !== "number" || Number.isFinite(value);
  }
  if (valueType !== "object" || depth > 4) return false;
  if (
    value instanceof THREE.Texture ||
    value instanceof THREE.Material ||
    value instanceof THREE.Object3D ||
    value instanceof THREE.BufferGeometry
  ) {
    return false;
  }
  if (Array.isArray(value)) {
    return value.every((entry) => isPlainJsonValue(entry, depth + 1));
  }
  const proto = Object.getPrototypeOf(value);
  if (proto !== Object.prototype && proto !== null) return false;
  return Object.values(value as Record<string, unknown>).every((entry) =>
    isPlainJsonValue(entry, depth + 1)
  );
}

const INTERNAL_USER_DATA_KEYS = new Set([
  "isStudioHelper",
  "origMaterial",
  "originalMaterial",
  "backupMaterial",
  "gltfExtensions",
]);

function sanitizeUserData(raw: unknown, onlyTessera = true): Record<string, unknown> {
  const clean: Record<string, unknown> = {};
  if (!raw || typeof raw !== "object") return clean;
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    if (INTERNAL_USER_DATA_KEYS.has(key)) continue;
    if (onlyTessera && !key.startsWith("tessera")) continue;
    if (!isPlainJsonValue(value)) continue;
    clean[key] = value;
  }
  return clean;
}

function buildNodeMetadata(node: SceneGraphNode): Record<string, unknown> {
  const metadata: Record<string, unknown> = {
    tesseraNodeId: node.id,
    tesseraNodeKind: node.kind,
    tesseraNodeName: node.name,
  };
  if (node.parentId) metadata.tesseraParentId = node.parentId;
  if (node.material?.preset) metadata.tesseraMaterialPreset = node.material.preset;
  if (node.primitive?.type) metadata.tesseraPrimitiveType = node.primitive.type;
  if (node.csg?.op) metadata.tesseraCsgOp = node.csg.op;
  if (node.glbNodePath) metadata.tesseraGlbNodePath = node.glbNodePath;
  if (node.meshOps && node.meshOps.length > 0) {
    metadata.tesseraMeshOpCount = node.meshOps.length;
  }
  return metadata;
}

function createCanonicalMaterial(spec: MaterialSpec | null): THREE.MeshPhysicalMaterial {
  const opacity = spec?.opacity ?? 1;
  const transmission = spec?.transmission ?? 0;
  const transparent = opacity < 0.99 || transmission > 0;
  const material = new THREE.MeshPhysicalMaterial({
    color: spec?.color ?? "#B4B4BC",
    metalness: spec?.metalness ?? 0.15,
    roughness: spec?.roughness ?? 0.55,
    envMapIntensity: spec?.envMapIntensity ?? 1.15,
    clearcoat: spec?.clearcoat ?? 0,
    clearcoatRoughness: spec?.clearcoatRoughness ?? 0.08,
    ior: spec?.ior ?? 1.5,
    specularIntensity: spec?.specularIntensity ?? 1,
    transmission,
    thickness: spec?.thickness ?? 0,
    attenuationColor: spec?.attenuationColor ?? "#ffffff",
    attenuationDistance: spec?.attenuationDistance ?? Infinity,
    sheen: spec?.sheen ?? 0,
    sheenRoughness: spec?.sheenRoughness ?? 0.5,
    sheenColor: spec?.sheenColor ?? "#ffffff",
    anisotropy: spec?.anisotropy ?? 0,
    iridescence: spec?.iridescence ?? 0,
    opacity,
    transparent,
    emissive: spec?.emissive ?? "#000000",
    emissiveIntensity: spec?.emissiveIntensity ?? 0,
    wireframe: false,
  });
  material.name = spec?.preset ? `tessera_${spec.preset}` : "tessera_material";
  material.userData = {
    tesseraSchemaVersion: 1,
    ...(spec?.preset ? { tesseraMaterialPreset: spec.preset } : {}),
  };
  return material;
}

function cloneExportTexture(texture: THREE.Texture): THREE.Texture {
  const cloned = texture.clone();
  cloned.userData = sanitizeUserData(cloned.userData, true);
  return cloned;
}

function cloneExportMaterialSingle(material: THREE.Material): THREE.Material {
  const cloned = material.clone();
  const record = cloned as unknown as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    const value = record[key];
    if (value instanceof THREE.Texture) {
      record[key] = cloneExportTexture(value);
    }
  }
  const uniforms = (cloned as THREE.ShaderMaterial).uniforms;
  if (uniforms && typeof uniforms === "object") {
    for (const uniform of Object.values(uniforms)) {
      if (
        uniform &&
        typeof uniform === "object" &&
        "value" in uniform &&
        (uniform as { value?: unknown }).value instanceof THREE.Texture
      ) {
        (uniform as { value: THREE.Texture }).value = cloneExportTexture(
          (uniform as { value: THREE.Texture }).value
        );
      }
    }
  }
  cloned.userData = sanitizeUserData(cloned.userData, true);
  return cloned;
}

function cloneExportMaterialValue(
  material: THREE.Material | THREE.Material[]
): THREE.Material | THREE.Material[] {
  if (Array.isArray(material)) {
    return material.map((entry) => cloneExportMaterialSingle(entry));
  }
  return cloneExportMaterialSingle(material);
}

function asMaterialValue(
  value: unknown
): THREE.Material | THREE.Material[] | null {
  if (value instanceof THREE.Material) return value;
  if (
    Array.isArray(value) &&
    value.length > 0 &&
    value.every((entry) => entry instanceof THREE.Material)
  ) {
    return value as THREE.Material[];
  }
  return null;
}

function pruneHelperSubtree(root: THREE.Object3D): void {
  for (let i = root.children.length - 1; i >= 0; i -= 1) {
    const child = root.children[i];
    if (!child) continue;
    if (child.userData?.isStudioHelper === true) {
      root.remove(child);
      continue;
    }
    pruneHelperSubtree(child);
  }
}

function collectCloneSourcePairs(
  source: THREE.Object3D,
  clone: THREE.Object3D
): Map<THREE.Object3D, THREE.Object3D> {
  const pairs = new Map<THREE.Object3D, THREE.Object3D>();
  const walk = (src: THREE.Object3D, dst: THREE.Object3D) => {
    pairs.set(dst, src);
    const count = Math.min(src.children.length, dst.children.length);
    for (let i = 0; i < count; i += 1) {
      const srcChild = src.children[i];
      const dstChild = dst.children[i];
      if (srcChild && dstChild) walk(srcChild, dstChild);
    }
  };
  walk(source, clone);
  return pairs;
}

function sanitizeClonedResources(
  root: THREE.Object3D,
  sourceByClone: Map<THREE.Object3D, THREE.Object3D>
): void {
  root.traverse((child) => {
    const resource = child as THREE.Object3D & {
      geometry?: THREE.BufferGeometry;
      material?: THREE.Material | THREE.Material[];
    };
    const sourceChild = sourceByClone.get(child);
    const sourceResource = sourceChild as
      | (THREE.Object3D & {
          geometry?: THREE.BufferGeometry;
          material?: THREE.Material | THREE.Material[];
        })
      | undefined;
    // `Object3D.clone()` JSON-serializes userData, so live materials must be read
    // from the source node rather than the clone's userData copy.
    const rawSourceData = (sourceChild?.userData ?? {}) as Record<string, unknown>;
    const originalMaterial = asMaterialValue(rawSourceData.origMaterial);

    if (resource.geometry instanceof THREE.BufferGeometry) {
      const geometryClone = resource.geometry.clone();
      geometryClone.userData = sanitizeUserData(geometryClone.userData, true);
      resource.geometry = geometryClone;
    }
    if (resource.material) {
      const materialSource =
        originalMaterial ?? asMaterialValue(sourceResource?.material) ?? asMaterialValue(resource.material);
      if (materialSource) {
        resource.material = cloneExportMaterialValue(materialSource);
      }
    }
    child.userData = sanitizeUserData(
      sourceChild ? rawSourceData : child.userData,
      true
    );
  });
}

function cloneAndSanitizeExportObject(source: THREE.Object3D): THREE.Object3D {
  const clone = cloneWithSkeletons(source) as THREE.Object3D;
  const sourceByClone = collectCloneSourcePairs(source, clone);
  pruneHelperSubtree(clone);
  sanitizeClonedResources(clone, sourceByClone);
  return clone;
}

function createLightObject(node: SceneGraphNode): THREE.Light | null {
  const lighting = node.lighting;
  if (!lighting) return null;
  let light: THREE.Light;
  if (lighting.lightType === "point") {
    const point = new THREE.PointLight(
      lighting.color,
      lighting.intensity,
      lighting.distance ?? 18
    );
    point.castShadow = lighting.castShadow ?? false;
    light = point;
  } else if (lighting.lightType === "spot") {
    const spot = new THREE.SpotLight(
      lighting.color,
      lighting.intensity,
      lighting.distance ?? 18,
      lighting.angle ?? Math.PI / 5,
      0.35
    );
    spot.castShadow = lighting.castShadow ?? false;
    light = spot;
  } else {
    const directional = new THREE.DirectionalLight(lighting.color, lighting.intensity);
    directional.castShadow = lighting.castShadow ?? false;
    light = directional;
  }
  light.name = node.name;
  light.userData = buildNodeMetadata(node);
  return light;
}

function applyTransform(object: THREE.Object3D, transform: Transform9): void {
  object.position.set(transform[0], transform[1], transform[2]);
  object.rotation.set(transform[3], transform[4], transform[5]);
  object.scale.set(transform[6], transform[7], transform[8]);
}

function resolveCsgOperands(
  node: SceneGraphNode,
  children: SceneGraphNode[]
): CsgOperand[] {
  const order = node.csg?.childOrder ?? [];
  const byId = new Map(children.map((child) => [child.id, child]));
  const ordered: SceneGraphNode[] = [];
  for (const childId of order) {
    const found = byId.get(childId);
    if (found) ordered.push(found);
  }
  for (const child of children) {
    if (!ordered.some((entry) => entry.id === child.id)) ordered.push(child);
  }
  return ordered
    .filter((child) => child.visible && child.primitive !== null)
    .map((child) => ({
      spec: child.primitive as PrimitiveSpec,
      transform: child.transform,
    }));
}

function disposeRootLater(root: THREE.Object3D): () => void {
  let disposed = false;
  return () => {
    if (disposed) return;
    disposed = true;
    disposeObjectSubtree(root);
  };
}

/**
 * Builds a renderer-independent canonical Three.js scene from the CRDT graph:
 * full-resolution geometry, canonical PBR materials, clean serializable `tessera*`
 * metadata, and no viewport helpers/overlays/ghosts/preview shading overrides.
 */
export function buildCanonicalExportScene(
  nodes: SceneGraphNode[],
  options: CanonicalExportOptions = {}
): BuiltCanonicalExportScene {
  const sceneName = options.sceneName ?? "tessera-scene";
  const registry = options.registry ?? null;
  const root = new THREE.Group();
  root.name = "tessera_export_root";
  root.userData = {
    tesseraExport: true,
    tesseraSceneName: sceneName,
    tesseraSchemaVersion: 1,
  };

  const dispose = disposeRootLater(root);

  try {
    const loadedRoot = registry?.getLoadedGlbRoot() ?? null;
    const hasLoadedGlb = Boolean(loadedRoot && loadedRoot.userData?.isStudioHelper !== true);
    if (hasLoadedGlb && loadedRoot) {
      root.add(cloneAndSanitizeExportObject(loadedRoot));
    }

    const byId = new Map(nodes.map((node) => [node.id, node]));
    const childrenByParent = new Map<string | null, SceneGraphNode[]>();
    for (const node of nodes) {
      const parentKey = node.parentId && byId.has(node.parentId) ? node.parentId : null;
      const list = childrenByParent.get(parentKey);
      if (list) list.push(node);
      else childrenByParent.set(parentKey, [node]);
    }

    const visited = new Set<string>();

    const buildNode = (node: SceneGraphNode): THREE.Object3D | null => {
      if (!node.visible || visited.has(node.id)) return null;
      // Mirror the viewport's `hideSandboxChassis={Boolean(glbUrl)}` behavior:
      // when a loaded GLB preview is the primary visual, fixture chassis nodes
      // are hidden in the editor and must not be duplicated in exports.
      const hiddenFixtureChassis =
        hasLoadedGlb &&
        (node.id === "root/chassis" || node.id.startsWith("root/chassis/"));
      visited.add(node.id);
      if (hiddenFixtureChassis) return null;

      const metadata = buildNodeMetadata(node);
      const children = childrenByParent.get(node.id) ?? [];

      if (node.kind === "light") {
        const light = createLightObject(node);
        if (!light) return null;
        applyTransform(light, node.transform);
        return light;
      }

      if (node.kind === "csg") {
        let geometry: THREE.BufferGeometry | null = null;
        try {
          const evaluated = registry?.getEvaluatedGeometry(node.id) ?? null;
          geometry = evaluated
            ? evaluated.clone()
            : evaluateCsgGeometry(node.csg?.op ?? "union", resolveCsgOperands(node, children));
        } catch {
          geometry = null;
        }
        if (!geometry) {
          const group = new THREE.Group();
          group.name = node.name;
          group.userData = metadata;
          applyTransform(group, node.transform);
          return group;
        }
        const mesh = new THREE.Mesh(geometry, createCanonicalMaterial(node.material));
        mesh.name = node.name;
        mesh.userData = metadata;
        applyTransform(mesh, node.transform);
        return mesh;
      }

      if (
        node.kind === "primitive" ||
        node.kind === "editable_mesh" ||
        node.kind === "glb_part"
      ) {
        let geometry: THREE.BufferGeometry | null = null;
        if (node.kind === "primitive" && node.primitive) {
          geometry = buildPrimitiveGeometry(node.primitive);
        } else if (node.kind === "editable_mesh" || node.kind === "glb_part") {
          const evaluated = registry?.getEvaluatedGeometry(node.id) ?? null;
          if (evaluated) {
            geometry = evaluated.clone();
          } else if (node.primitive) {
            geometry = buildPrimitiveGeometry(node.primitive);
          } else if (node.kind === "editable_mesh") {
            geometry = buildPrimitiveGeometry({
              type: "box",
              params: { width: 1, height: 1, depth: 1 },
            });
          }
        }

        if (!geometry) {
          const group = new THREE.Group();
          group.name = node.name;
          group.userData = metadata;
          applyTransform(group, node.transform);
          return group;
        }

        const mesh = new THREE.Mesh(geometry, createCanonicalMaterial(node.material));
        mesh.name = node.name;
        mesh.userData = metadata;
        applyTransform(mesh, node.transform);
        return mesh;
      }

      const group = new THREE.Group();
      group.name = node.name;
      group.userData = metadata;
      applyTransform(group, node.transform);
      return group;
    };

    const attachChildren = (parentObject: THREE.Object3D, parentId: string | null) => {
      const children = childrenByParent.get(parentId) ?? [];
      for (const child of children) {
        const childObject = buildNode(child);
        if (!childObject) continue;
        parentObject.add(childObject);
        if (child.kind !== "csg") {
          attachChildren(childObject, child.id);
        }
      }
    };

    attachChildren(root, null);
  } catch (error) {
    dispose();
    throw error;
  }

  return { root, dispose };
}

/**
 * Produces a sanitized, export-owned clone of a live scene subtree. Helper/overlay
 * subtrees are pruned, preview override materials are replaced with cloned original
 * materials, textures are cloned, and `userData` is reduced to serializable `tessera*`
 * keys. All cloned GPU resources are released by `dispose()`.
 */
export function createSanitizedExportClone(source: THREE.Object3D): BuiltCanonicalExportScene {
  let root: THREE.Object3D;
  if (source.userData?.isStudioHelper === true) {
    const empty = new THREE.Group();
    empty.name = "tessera_export_root";
    root = empty;
  } else {
    root = cloneAndSanitizeExportObject(source);
  }
  if (!(root instanceof THREE.Group)) {
    const wrapper = new THREE.Group();
    wrapper.name = "tessera_export_root";
    wrapper.add(root);
    root = wrapper;
  }
  return { root: root as THREE.Group, dispose: disposeRootLater(root) };
}

/**
 * Exports a pre-built canonical Three.js subtree to a binary `.glb` `ArrayBuffer`.
 */
export async function exportObjectToGlb(root: THREE.Object3D): Promise<ArrayBuffer> {
  try {
    const exporter = new GLTFExporter();
    const result = await exporter.parseAsync(root, {
      binary: true,
      onlyVisible: true,
      embedImages: true,
      includeCustomExtensions: false,
    });
    if (result instanceof ArrayBuffer) {
      return result;
    }
    throw new Error("GLTFExporter did not return a binary ArrayBuffer.");
  } catch (error) {
    throw toExportError(error);
  }
}

/**
 * Builds and exports a canonical `.glb` directly from `SceneGraphNode[]`, disposing
 * all temporary geometry/material/texture resources in `finally`.
 */
export async function exportSceneNodesToGlb(
  nodes: SceneGraphNode[],
  options: CanonicalExportOptions = {}
): Promise<ArrayBuffer> {
  let built: BuiltCanonicalExportScene | null = null;
  try {
    built = buildCanonicalExportScene(nodes, options);
    return await exportObjectToGlb(built.root);
  } catch (error) {
    throw toExportError(error);
  } finally {
    built?.dispose();
  }
}

/**
 * Triggers a browser download for a binary `.glb` buffer and revokes the Object URL cleanly.
 */
export function downloadGlbBuffer(buffer: ArrayBuffer, filename = "tessera-scene.glb"): void {
  const safeName = filename.endsWith(".glb") ? filename : `${filename}.glb`;
  const blob = new Blob([buffer], { type: "model/gltf-binary" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = safeName;
  anchor.style.display = "none";
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
  window.setTimeout(() => {
    URL.revokeObjectURL(url);
  }, 1500);
}

/**
 * Exports the active studio scene to `.glb`. Prefers the canonical `SceneGraphNode[]`
 * snapshot (full-res geometry + PBR materials) and falls back to a sanitized clone of
 * the live export root. Errors are reported through `options.onError` when provided.
 */
export async function exportCurrentStudioGlb(
  sceneName = "tessera-scene",
  options: ExportCurrentStudioGlbOptions = {}
): Promise<boolean> {
  try {
    const registry = options.registry ?? getActiveSceneRegistry();
    const nodes = registry.getSceneNodes();
    let buffer: ArrayBuffer;

    if (nodes && nodes.length > 0) {
      buffer = await exportSceneNodesToGlb(nodes, { sceneName, registry });
    } else {
      const exportRoot = registry.getExportRoot();
      if (!exportRoot) return false;
      const sanitized = createSanitizedExportClone(exportRoot);
      try {
        buffer = await exportObjectToGlb(sanitized.root);
      } finally {
        sanitized.dispose();
      }
    }

    const slug = sceneName
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-|-$/g, "");
    downloadGlbBuffer(buffer, `${slug || "tessera-scene"}.glb`);
    return true;
  } catch (error) {
    const normalized = toExportError(error);
    if (options.onError) {
      options.onError(normalized);
      return false;
    }
    throw normalized;
  }
}
