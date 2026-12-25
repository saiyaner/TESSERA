import { useThree } from "@react-three/fiber";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import * as THREE from "three";
import { GLTFLoader, type GLTF } from "three/examples/jsm/loaders/GLTFLoader.js";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import type { EditorMode, EditSubMode, ShadingMode } from "../../../store/useViewportStore";
import { meshKernelClient } from "../../../sync/meshKernelClient";
import { getVertexIdsForSelection, type EvaluatedMeshData } from "../../../sync/meshKernelTs";
import {
  DEFAULT_PRIMITIVE_PARAMS,
  type MaterialSpec,
  type PrimitiveSpec,
} from "../../../sync/yjsSceneBinding";
import { EditModeOverlay } from "./EditModeOverlay";
import {
  getStudioMatcapTexture,
  releaseMaterialTextures,
  releaseStudioMatcapTexture,
  retainMaterialTextures,
  retainStudioMatcapTexture,
  type ProceduralMaterialMaps,
} from "./ProceduralTextures";
import {
  activateSceneRegistry,
  evaluateCsgGeometry,
  geometryCacheKey,
  installBvhAcceleration,
  useSceneRegistry,
  type CsgOperand,
} from "./SceneRegistry";

const EMPTY_NODES: SceneGraphNode[] = [];
const EMPTY_MESH_OPS: NonNullable<SceneGraphNode["meshOps"]> = [];
const CSG_DEBOUNCE_MS = 120;
const GLB_FETCH_CACHE_TTL_MS = 2_000;

/**
 * In-flight/short-lived URL fetch cache for GLB assets. Guest share tickets are
 * single-use (`GETDEL` on Redis), so React StrictMode's mount/unmount/remount
 * cycle must never issue a second GET for the same URL within the same mount.
 */
const glbFetchCache = new Map<string, Promise<ArrayBuffer>>();

function fetchGlbArrayBuffer(url: string): Promise<ArrayBuffer> {
  const cached = glbFetchCache.get(url);
  if (cached) return cached;

  const promise = fetch(url).then(async (response) => {
    if (!response.ok) {
      throw new Error(`Failed to fetch GLB asset (${response.status})`);
    }
    return response.arrayBuffer();
  });
  glbFetchCache.set(url, promise);

  const evict = () => {
    if (glbFetchCache.get(url) === promise) {
      glbFetchCache.delete(url);
    }
  };
  promise.then(
    () => {
      // Retain resolved bytes briefly for StrictMode remounts, then evict.
      setTimeout(evict, GLB_FETCH_CACHE_TTL_MS);
    },
    () => {
      evict();
    }
  );
  return promise;
}

function disposeMaterialValue(mat: THREE.Material | THREE.Material[] | undefined): void {
  if (!mat) return;
  const list = Array.isArray(mat) ? mat : [mat];
  for (const entry of list) {
    if (entry) entry.dispose();
  }
}

export function applyShadingToObject(root: THREE.Object3D, shadingMode: ShadingMode): void {
  const isWire = shadingMode === "Wireframe";
  const isNormals = shadingMode === "Normals";
  const isClay = shadingMode === "Clay";
  const isMatCap = shadingMode === "MatCap";

  root.traverse((obj) => {
    if (!(obj instanceof THREE.Mesh)) return;
    if (obj.userData.origMaterial && (isNormals || isClay || isMatCap)) {
      const prevTemp = obj.material;
      if (prevTemp !== obj.userData.origMaterial) {
        disposeMaterialValue(prevTemp as THREE.Material | THREE.Material[]);
      }
    }
    if (isNormals) {
      obj.userData.origMaterial ??= obj.material;
      obj.material = new THREE.MeshNormalMaterial({ wireframe: false });
    } else if (isMatCap) {
      obj.userData.origMaterial ??= obj.material;
      const matcapTex = getStudioMatcapTexture();
      obj.material = matcapTex
        ? new THREE.MeshMatcapMaterial({ matcap: matcapTex, color: "#ECEAE6" })
        : new THREE.MeshPhysicalMaterial({ color: "#C8C4BE", metalness: 0.04, roughness: 0.85 });
    } else if (isClay) {
      obj.userData.origMaterial ??= obj.material;
      obj.material = new THREE.MeshPhysicalMaterial({
        color: "#C8C4BE",
        metalness: 0,
        roughness: 0.82,
        sheen: 0.35,
        sheenRoughness: 0.6,
        sheenColor: "#E8E2DC",
        envMapIntensity: 0.75,
      });
    } else {
      if (obj.userData.origMaterial) {
        const currentMat = obj.material;
        obj.material = obj.userData.origMaterial as THREE.Material | THREE.Material[];
        if (currentMat !== obj.userData.origMaterial) {
          disposeMaterialValue(currentMat as THREE.Material | THREE.Material[]);
        }
      }
      const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
      for (const m of mats) {
        if (m && "wireframe" in m) {
          (m as THREE.MeshStandardMaterial).wireframe = isWire;
        }
      }
    }
  });
}

export function LoadedGlbModel({
  url,
  shadingMode,
  onLoaded,
}: {
  url: string;
  shadingMode: ShadingMode;
  onLoaded?: () => void;
}) {
  const registry = useSceneRegistry();
  const [loadedScene, setLoadedScene] = useState<THREE.Group | null>(null);
  const { invalidate } = useThree();
  const onLoadedRef = useRef(onLoaded);
  onLoadedRef.current = onLoaded;
  const committedRootRef = useRef<THREE.Group | null>(null);
  const disposedRootsRef = useRef<WeakSet<THREE.Object3D>>(new WeakSet());

  const releaseLoadedRoot = useCallback(
    (root: THREE.Group) => {
      if (disposedRootsRef.current.has(root)) return;
      disposedRootsRef.current.add(root);
      registry.clearLoadedGlbRoot(root);
      registry.disposeObjectSubtree(root);
    },
    [registry]
  );

  // Dispose only after React has detached/cleared the primitive from the scene.
  useEffect(() => {
    committedRootRef.current = loadedScene;
    if (!loadedScene) return;
    registry.setLoadedGlbRoot(loadedScene);
    return () => {
      if (committedRootRef.current === loadedScene) {
        committedRootRef.current = null;
      }
      releaseLoadedRoot(loadedScene);
    };
  }, [loadedScene, registry, releaseLoadedRoot]);

  useEffect(() => {
    installBvhAcceleration();
    let cancelled = false;
    let localRoot: THREE.Group | null = null;
    let handedOff = false;
    // Detach the previous model first; its disposal effect runs once state commits.
    setLoadedScene(null);

    void fetchGlbArrayBuffer(url)
      .then((buffer) => {
        if (cancelled) return;
        const loader = new GLTFLoader();
        try {
          // Parse a fresh copy of the bytes per mount so GPU disposal on unmount
          // stays isolated while the network fetch is deduplicated per URL.
          loader.parse(
            buffer.slice(0),
            "",
            (gltf: GLTF) => {
              if (cancelled) {
                releaseLoadedRoot(gltf.scene);
                return;
              }
              const root = gltf.scene;
              localRoot = root;

              root.traverse((obj) => {
                if (obj instanceof THREE.Mesh) {
                  obj.castShadow = true;
                  obj.receiveShadow = true;
                  if (obj.geometry && !obj.geometry.boundsTree) {
                    obj.geometry.computeBoundsTree();
                  }
                }
              });

              const box = new THREE.Box3().setFromObject(root);
              if (!box.isEmpty()) {
                const size = new THREE.Vector3();
                const center = new THREE.Vector3();
                box.getSize(size);
                box.getCenter(center);
                const maxDim = Math.max(size.x, size.y, size.z, 0.001);
                const scale = 2.6 / maxDim;
                root.scale.setScalar(scale);
                root.position.set(
                  -center.x * scale,
                  -box.min.y * scale - 0.72,
                  -center.z * scale
                );
              }

              handedOff = true;
              setLoadedScene(root);
              onLoadedRef.current?.();
              invalidate();
            },
            () => {
              if (!cancelled) {
                setLoadedScene(null);
                invalidate();
              }
            }
          );
        } catch {
          if (!cancelled) {
            setLoadedScene(null);
            invalidate();
          }
        }
      })
      .catch(() => {
        if (!cancelled) {
          setLoadedScene(null);
          invalidate();
        }
      });

    return () => {
      cancelled = true;
      // If the root was created but never committed to state/effect, release it here.
      if (localRoot && (committedRootRef.current !== localRoot || !handedOff)) {
        releaseLoadedRoot(localRoot);
      }
    };
  }, [url, registry, invalidate, releaseLoadedRoot]);

  useEffect(() => {
    if (!loadedScene) return;
    applyShadingToObject(loadedScene, shadingMode);
    invalidate();
  }, [loadedScene, shadingMode, invalidate]);

  // Keep the shared MatCap texture alive while this GLB model renders in MatCap mode.
  useEffect(() => {
    if (!loadedScene || shadingMode !== "MatCap") return;
    const retained = retainStudioMatcapTexture();
    if (!retained) return;
    return () => {
      releaseStudioMatcapTexture();
    };
  }, [loadedScene, shadingMode]);

  if (!loadedScene) return null;
  return <primitive object={loadedScene} />;
}

function getEffectivePrimitiveSpec(spec: PrimitiveSpec, shadingMode: ShadingMode): PrimitiveSpec {
  if (shadingMode !== "LOD1" && shadingMode !== "LOD2") return spec;
  const factor = shadingMode === "LOD2" ? 0.3 : 0.55;
  const nextParams: Record<string, number> = { ...spec.params };
  for (const key of Object.keys(nextParams)) {
    if (key.toLowerCase().includes("segment")) {
      const val = nextParams[key] ?? 1;
      const minVal = key === "radialSegments" || key === "tubularSegments" ? 6 : 1;
      nextParams[key] = Math.max(minVal, Math.round(val * factor));
    }
  }
  return { type: spec.type, params: nextParams };
}

function NodeMaterial({
  material,
  shadingMode,
  isGhost = false,
}: {
  material: MaterialSpec | null;
  shadingMode: ShadingMode;
  isGhost?: boolean;
}) {
  const preset = material?.preset;
  const usesPbrMaps =
    !isGhost &&
    shadingMode !== "Normals" &&
    shadingMode !== "MatCap" &&
    shadingMode !== "Clay";
  const [texMaps, setTexMaps] = useState<ProceduralMaterialMaps | null>(null);
  const [matcapTex, setMatcapTex] = useState<THREE.CanvasTexture | null>(null);

  useEffect(() => {
    if (!usesPbrMaps || !preset) {
      setTexMaps(null);
      return;
    }
    const maps = retainMaterialTextures(preset);
    setTexMaps(maps);
    return () => {
      releaseMaterialTextures(preset);
    };
  }, [usesPbrMaps, preset]);

  useEffect(() => {
    if (isGhost || shadingMode !== "MatCap") {
      setMatcapTex(null);
      return;
    }
    const tex = retainStudioMatcapTexture();
    setMatcapTex(tex);
    return () => {
      releaseStudioMatcapTexture();
    };
  }, [isGhost, shadingMode]);

  const normalScale = useMemo(
    () =>
      texMaps ? new THREE.Vector2(texMaps.normalScale, texMaps.normalScale) : undefined,
    [texMaps]
  );

  if (isGhost) {
    return (
      <meshBasicMaterial
        color="#22D3EE"
        wireframe
        transparent
        opacity={0.45}
        depthWrite={false}
      />
    );
  }

  if (shadingMode === "Normals") {
    return <meshNormalMaterial />;
  }

  if (shadingMode === "MatCap") {
    return matcapTex ? (
      <meshMatcapMaterial matcap={matcapTex} color="#ECEAE6" />
    ) : (
      <meshPhysicalMaterial color="#C8C4BE" metalness={0.04} roughness={0.85} />
    );
  }

  if (shadingMode === "Clay") {
    return (
      <meshPhysicalMaterial
        color="#C8C4BE"
        metalness={0}
        roughness={0.82}
        sheen={0.35}
        sheenRoughness={0.6}
        sheenColor="#E8E2DC"
        envMapIntensity={0.75}
      />
    );
  }

  const isWire = shadingMode === "Wireframe";
  const opacity = material?.opacity ?? 1;
  const transparent = opacity < 0.99;

  const transmission = material?.transmission ?? 0;
  const physicalTransparent = transparent || transmission > 0;

  return (
    <meshPhysicalMaterial
      color={material?.color ?? "#B4B4BC"}
      metalness={material?.metalness ?? 0.15}
      roughness={material?.roughness ?? 0.55}
      roughnessMap={texMaps?.roughnessMap ?? null}
      normalMap={texMaps?.normalMap ?? null}
      normalScale={normalScale}
      envMapIntensity={material?.envMapIntensity ?? 1.15}
      clearcoat={material?.clearcoat ?? 0}
      clearcoatRoughness={material?.clearcoatRoughness ?? 0.08}
      ior={material?.ior ?? 1.5}
      specularIntensity={material?.specularIntensity ?? 1}
      transmission={transmission}
      thickness={material?.thickness ?? 0}
      attenuationColor={material?.attenuationColor ?? "#ffffff"}
      attenuationDistance={material?.attenuationDistance ?? Infinity}
      sheen={material?.sheen ?? 0}
      sheenRoughness={material?.sheenRoughness ?? 0.5}
      sheenColor={material?.sheenColor ?? "#ffffff"}
      anisotropy={material?.anisotropy ?? 0}
      iridescence={material?.iridescence ?? 0}
      opacity={opacity}
      transparent={physicalTransparent}
      emissive={material?.emissive ?? "#000000"}
      emissiveIntensity={material?.emissiveIntensity ?? 0}
      wireframe={isWire}
    />
  );
}

function PrimitiveMesh({
  spec,
  material,
  shadingMode,
  isGhost = false,
  onClick,
  onGeometryReady,
}: {
  spec: PrimitiveSpec;
  material: MaterialSpec | null;
  shadingMode: ShadingMode;
  isGhost?: boolean;
  onClick: (shiftKey: boolean) => void;
  onGeometryReady?: () => void;
}) {
  const { invalidate } = useThree();
  const registry = useSceneRegistry();
  const effectiveSpec = useMemo(
    () => getEffectivePrimitiveSpec(spec, shadingMode),
    [spec, shadingMode]
  );
  const specKey = useMemo(() => geometryCacheKey(effectiveSpec), [effectiveSpec]);
  const [geometry, setGeometry] = useState<THREE.BufferGeometry | null>(null);
  const onGeometryReadyRef = useRef(onGeometryReady);
  onGeometryReadyRef.current = onGeometryReady;

  useEffect(() => {
    const acquired = registry.acquireGeometry(effectiveSpec);
    setGeometry(acquired);
    onGeometryReadyRef.current?.();
    invalidate();
    return () => {
      registry.releaseGeometry(effectiveSpec);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [specKey, registry, invalidate]);

  if (!geometry) return null;

  return (
    <mesh
      geometry={geometry}
      castShadow={!isGhost}
      receiveShadow={!isGhost}
      userData={isGhost ? { isStudioHelper: true } : undefined}
      onClick={(e) => {
        e.stopPropagation();
        onClick(e.shiftKey);
      }}
    >
      <NodeMaterial material={material} shadingMode={shadingMode} isGhost={isGhost} />
    </mesh>
  );
}

function CsgResultMesh({
  node,
  childrenNodes,
  shadingMode,
  onClick,
  onGeometryReady,
}: {
  node: SceneGraphNode;
  childrenNodes: SceneGraphNode[];
  shadingMode: ShadingMode;
  onClick: (shiftKey: boolean) => void;
  onGeometryReady?: () => void;
}) {
  const { invalidate } = useThree();
  const registry = useSceneRegistry();
  const [geometry, setGeometry] = useState<THREE.BufferGeometry | null>(null);
  const onGeometryReadyRef = useRef(onGeometryReady);
  onGeometryReadyRef.current = onGeometryReady;

  const op = node.csg?.op ?? "union";
  const orderedOperands = useMemo<CsgOperand[]>(() => {
    const order = node.csg?.childOrder ?? [];
    const byId = new Map(childrenNodes.map((c) => [c.id, c]));
    const ordered: SceneGraphNode[] = [];
    for (const cid of order) {
      const found = byId.get(cid);
      if (found) ordered.push(found);
    }
    for (const c of childrenNodes) {
      if (!ordered.some((o) => o.id === c.id)) ordered.push(c);
    }
    return ordered
      .filter((c) => c.visible && c.primitive !== null)
      .map((c) => ({
        spec: c.primitive as PrimitiveSpec,
        transform: c.transform,
      }));
  }, [node.csg?.childOrder, childrenNodes]);

  const csgKey = useMemo(() => JSON.stringify({ op, orderedOperands }), [op, orderedOperands]);

  // Debounced CSG recomputation; old geometry stays alive until the new one commits.
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const compute = () => {
      timer = null;
      if (cancelled) return;
      let nextGeom: THREE.BufferGeometry | null = null;
      try {
        nextGeom = evaluateCsgGeometry(op, orderedOperands);
      } catch {
        setGeometry(null);
        invalidate();
        return;
      }
      if (cancelled) {
        nextGeom.disposeBoundsTree?.();
        nextGeom.dispose();
        return;
      }
      setGeometry(nextGeom);
      onGeometryReadyRef.current?.();
      invalidate();
    };

    timer = setTimeout(compute, CSG_DEBOUNCE_MS);
    return () => {
      cancelled = true;
      if (timer !== null) clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [csgKey, invalidate]);

  // Dispose the previous geometry only after the new geometry prop has committed.
  useEffect(() => {
    if (!geometry) return;
    registry.setEvaluatedGeometry(node.id, geometry);
    return () => {
      registry.clearEvaluatedGeometry(node.id, geometry);
      geometry.disposeBoundsTree?.();
      geometry.dispose();
    };
  }, [geometry, node.id, registry]);

  if (!geometry) return null;

  return (
    <mesh
      geometry={geometry}
      castShadow
      receiveShadow
      onClick={(e) => {
        e.stopPropagation();
        onClick(e.shiftKey);
      }}
    >
      <NodeMaterial material={node.material} shadingMode={shadingMode} />
    </mesh>
  );
}

function EditableMeshView({
  node,
  shadingMode,
  isEditTarget,
  editSubMode,
  selectedVertexIds,
  selectedEdgeIds,
  selectedFaceIds,
  onSelectNode,
  onSelectEditElement,
  onGeometryReady,
}: {
  node: SceneGraphNode;
  shadingMode: ShadingMode;
  isEditTarget: boolean;
  editSubMode: EditSubMode;
  selectedVertexIds: number[];
  selectedEdgeIds: number[];
  selectedFaceIds: number[];
  onSelectNode: (shiftKey: boolean) => void;
  onSelectEditElement?: (kind: EditSubMode, id: number, additive?: boolean) => void;
  onGeometryReady?: () => void;
}) {
  const { invalidate } = useThree();
  const registry = useSceneRegistry();
  const [meshData, setMeshData] = useState<EvaluatedMeshData | null>(null);
  const [geometry, setGeometry] = useState<THREE.BufferGeometry | null>(null);
  const onGeometryReadyRef = useRef(onGeometryReady);
  onGeometryReadyRef.current = onGeometryReady;

  const baseSpec = useMemo<PrimitiveSpec>(
    () =>
      node.primitive ?? {
        type: "box",
        params: { ...DEFAULT_PRIMITIVE_PARAMS.box },
      },
    [node.primitive]
  );
  const opsKey = useMemo(
    () => JSON.stringify({ baseSpec, ops: node.meshOps ?? EMPTY_MESH_OPS }),
    [baseSpec, node.meshOps]
  );

  useEffect(() => {
    installBvhAcceleration();
    let cancelled = false;

    void meshKernelClient
      .evaluate(baseSpec, node.meshOps ?? EMPTY_MESH_OPS)
      .then((data) => {
        if (cancelled) return;
        const g = new THREE.BufferGeometry();
        g.setAttribute("position", new THREE.BufferAttribute(data.positions.slice(), 3));
        g.setAttribute("normal", new THREE.BufferAttribute(data.normals.slice(), 3));
        g.setAttribute("uv", new THREE.BufferAttribute(data.uvs.slice(), 2));
        g.setIndex(new THREE.BufferAttribute(data.indices.slice(), 1));
        g.computeBoundingSphere();
        g.computeBoundsTree();
        setMeshData(data);
        setGeometry(g);
        onGeometryReadyRef.current?.();
        invalidate();
      })
      .catch(() => {
        if (cancelled) return;
        setMeshData(null);
        setGeometry(null);
        invalidate();
      });

    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opsKey, invalidate]);

  // Swap-then-dispose: previous geometry is released only after the new one commits.
  useEffect(() => {
    if (!geometry) return;
    registry.setEvaluatedGeometry(node.id, geometry);
    return () => {
      registry.clearEvaluatedGeometry(node.id, geometry);
      geometry.disposeBoundsTree?.();
      geometry.dispose();
    };
  }, [geometry, node.id, registry]);

  const selectionCentroid = useMemo<[number, number, number] | null>(() => {
    if (!isEditTarget || !meshData) return null;
    const ids =
      editSubMode === "vertex"
        ? selectedVertexIds
        : editSubMode === "edge"
          ? selectedEdgeIds
          : selectedFaceIds;
    if (ids.length === 0) return null;
    const vertIds = getVertexIdsForSelection(meshData, editSubMode, ids);
    if (vertIds.length === 0) return null;
    let cx = 0;
    let cy = 0;
    let cz = 0;
    for (const vi of vertIds) {
      cx += meshData.controlVertices[vi * 3] ?? 0;
      cy += meshData.controlVertices[vi * 3 + 1] ?? 0;
      cz += meshData.controlVertices[vi * 3 + 2] ?? 0;
    }
    const inv = 1 / vertIds.length;
    return [cx * inv, cy * inv, cz * inv];
  }, [isEditTarget, meshData, editSubMode, selectedVertexIds, selectedEdgeIds, selectedFaceIds]);

  if (!geometry || !meshData) return null;

  return (
    <>
      <mesh
        geometry={geometry}
        castShadow
        receiveShadow
        onClick={(e) => {
          e.stopPropagation();
          if (isEditTarget) {
            if (editSubMode === "face" && typeof e.faceIndex === "number") {
              const faceId = meshData.triFaceIds[e.faceIndex];
              if (faceId !== undefined) {
                onSelectEditElement?.("face", faceId, e.shiftKey);
              }
            }
            return;
          }
          onSelectNode(e.shiftKey);
        }}
      >
        <NodeMaterial material={node.material} shadingMode={shadingMode} />
      </mesh>

      {isEditTarget ? (
        <EditModeOverlay
          meshData={meshData}
          editSubMode={editSubMode}
          selectedVertexIds={selectedVertexIds}
          selectedEdgeIds={selectedEdgeIds}
          selectedFaceIds={selectedFaceIds}
          selectionCentroid={selectionCentroid}
          onSelectElement={(kind, id, additive) =>
            onSelectEditElement?.(kind, id, additive)
          }
        />
      ) : null}
    </>
  );
}

interface NodeItemProps {
  node: SceneGraphNode;
  childrenByParent: Map<string | null, SceneGraphNode[]>;
  shadingMode: ShadingMode;
  selectedNodeIds: string[];
  primarySelectedNodeId: string;
  editorMode: EditorMode;
  editSubMode: EditSubMode;
  selectedVertexIds: number[];
  selectedEdgeIds: number[];
  selectedFaceIds: number[];
  onSelectNode: (id: string, additive?: boolean) => void;
  onSelectEditElement?: (kind: EditSubMode, id: number, additive?: boolean) => void;
  onGeometryReady?: () => void;
  hideSandboxChassis: boolean;
  isCsgGhost?: boolean;
}

function SceneNodeItem({
  node,
  childrenByParent,
  shadingMode,
  selectedNodeIds,
  primarySelectedNodeId,
  editorMode,
  editSubMode,
  selectedVertexIds,
  selectedEdgeIds,
  selectedFaceIds,
  onSelectNode,
  onSelectEditElement,
  onGeometryReady,
  hideSandboxChassis,
  isCsgGhost = false,
}: NodeItemProps) {
  const registry = useSceneRegistry();
  const groupRef = useRef<THREE.Group | null>(null);
  const children = childrenByParent.get(node.id) ?? EMPTY_NODES;

  const isSandboxChassisNode =
    hideSandboxChassis && (node.id === "root/chassis" || node.id.startsWith("root/chassis/"));

  useEffect(() => {
    if (isSandboxChassisNode) return;
    const grp = groupRef.current;
    if (!grp) return;
    registry.registerObject(node.id, grp);
    return () => {
      registry.unregisterObject(node.id, grp);
    };
  }, [node.id, registry, isSandboxChassisNode]);

  if (isSandboxChassisNode) {
    return null;
  }

  const isSelected = selectedNodeIds.includes(node.id);
  const isEditTarget =
    editorMode === "edit" &&
    !isCsgGhost &&
    node.id === primarySelectedNodeId &&
    (node.kind === "primitive" || node.kind === "editable_mesh");
  const childSelected = children.some((c) => selectedNodeIds.includes(c.id));
  const showCsgGhosts = node.kind === "csg" && (isSelected || childSelected);

  const handleSelect = (shiftKey: boolean) => {
    onSelectNode(node.id, shiftKey);
  };

  return (
    <group
      ref={groupRef}
      name={node.name}
      position={node.position}
      rotation={node.rotation}
      scale={node.scale}
      visible={node.visible}
    >
      {node.kind === "editable_mesh" || (isEditTarget && node.kind === "primitive") ? (
        <EditableMeshView
          node={node}
          shadingMode={shadingMode}
          isEditTarget={isEditTarget}
          editSubMode={editSubMode}
          selectedVertexIds={selectedVertexIds}
          selectedEdgeIds={selectedEdgeIds}
          selectedFaceIds={selectedFaceIds}
          onSelectNode={handleSelect}
          onSelectEditElement={onSelectEditElement}
          onGeometryReady={onGeometryReady}
        />
      ) : node.kind === "primitive" && node.primitive ? (
        <PrimitiveMesh
          spec={node.primitive}
          material={node.material}
          shadingMode={shadingMode}
          isGhost={isCsgGhost}
          onClick={handleSelect}
          onGeometryReady={onGeometryReady}
        />
      ) : null}

      {node.kind === "csg" ? (
        <CsgResultMesh
          node={node}
          childrenNodes={children}
          shadingMode={shadingMode}
          onClick={handleSelect}
          onGeometryReady={onGeometryReady}
        />
      ) : null}

      {node.kind === "light" && node.lighting ? (
        <group>
          {node.lighting.lightType === "point" ? (
            <pointLight
              color={node.lighting.color}
              intensity={node.lighting.intensity}
              distance={node.lighting.distance ?? 18}
              castShadow={node.lighting.castShadow ?? false}
            />
          ) : node.lighting.lightType === "spot" ? (
            <spotLight
              color={node.lighting.color}
              intensity={node.lighting.intensity}
              distance={node.lighting.distance ?? 18}
              angle={node.lighting.angle ?? Math.PI / 5}
              penumbra={0.35}
              castShadow={node.lighting.castShadow ?? false}
            />
          ) : (
            <directionalLight
              color={node.lighting.color}
              intensity={node.lighting.intensity}
              castShadow={node.lighting.castShadow ?? false}
            />
          )}
          <mesh
            userData={{ isStudioHelper: true }}
            onClick={(e) => {
              e.stopPropagation();
              handleSelect(e.shiftKey);
            }}
          >
            <octahedronGeometry args={[0.13, 0]} />
            <meshBasicMaterial
              color={isSelected ? "#F2542D" : node.lighting.color}
              wireframe
            />
          </mesh>
        </group>
      ) : null}

      {/* For CSG nodes, operand children are consumed by Boolean result; only render translucent ghosts when selected */}
      {node.kind === "csg"
        ? showCsgGhosts
          ? children.map((child) => (
              <SceneNodeItem
                key={child.id}
                node={child}
                childrenByParent={childrenByParent}
                shadingMode={shadingMode}
                selectedNodeIds={selectedNodeIds}
                primarySelectedNodeId={primarySelectedNodeId}
                editorMode={editorMode}
                editSubMode={editSubMode}
                selectedVertexIds={selectedVertexIds}
                selectedEdgeIds={selectedEdgeIds}
                selectedFaceIds={selectedFaceIds}
                onSelectNode={onSelectNode}
                onSelectEditElement={onSelectEditElement}
                onGeometryReady={onGeometryReady}
                hideSandboxChassis={hideSandboxChassis}
                isCsgGhost
              />
            ))
          : null
        : children.map((child) => (
            <SceneNodeItem
              key={child.id}
              node={child}
              childrenByParent={childrenByParent}
              shadingMode={shadingMode}
              selectedNodeIds={selectedNodeIds}
              primarySelectedNodeId={primarySelectedNodeId}
              editorMode={editorMode}
              editSubMode={editSubMode}
              selectedVertexIds={selectedVertexIds}
              selectedEdgeIds={selectedEdgeIds}
              selectedFaceIds={selectedFaceIds}
              onSelectNode={onSelectNode}
              onSelectEditElement={onSelectEditElement}
              onGeometryReady={onGeometryReady}
              hideSandboxChassis={hideSandboxChassis}
              isCsgGhost={isCsgGhost}
            />
          ))}
    </group>
  );
}

export function SceneNodeRenderer({
  nodes,
  shadingMode,
  selectedNodeIds,
  primarySelectedNodeId = "",
  editorMode = "object",
  editSubMode = "face",
  selectedVertexIds = [],
  selectedEdgeIds = [],
  selectedFaceIds = [],
  onSelectNode,
  onSelectEditElement,
  onGeometryReady,
  hideSandboxChassis = false,
}: {
  nodes: SceneGraphNode[];
  shadingMode: ShadingMode;
  selectedNodeIds: string[];
  primarySelectedNodeId?: string;
  editorMode?: EditorMode;
  editSubMode?: EditSubMode;
  selectedVertexIds?: number[];
  selectedEdgeIds?: number[];
  selectedFaceIds?: number[];
  onSelectNode: (id: string, additive?: boolean) => void;
  onSelectEditElement?: (kind: EditSubMode, id: number, additive?: boolean) => void;
  onGeometryReady?: () => void;
  hideSandboxChassis?: boolean;
}) {
  const registry = useSceneRegistry();

  useEffect(() => {
    registry.setSceneNodes(nodes);
    return () => {
      registry.clearSceneNodes(nodes);
    };
  }, [nodes, registry]);

  useEffect(() => activateSceneRegistry(registry), [registry]);

  const { rootNodes, childrenByParent } = useMemo(() => {
    const idSet = new Set(nodes.map((n) => n.id));
    const map = new Map<string | null, SceneGraphNode[]>();
    for (const node of nodes) {
      const parentKey = node.parentId && idSet.has(node.parentId) ? node.parentId : null;
      const list = map.get(parentKey);
      if (list) list.push(node);
      else map.set(parentKey, [node]);
    }
    return {
      rootNodes: map.get(null) ?? [],
      childrenByParent: map,
    };
  }, [nodes]);

  return (
    <group name="tessera_scene_nodes">
      {rootNodes.map((node) => (
        <SceneNodeItem
          key={node.id}
          node={node}
          childrenByParent={childrenByParent}
          shadingMode={shadingMode}
          selectedNodeIds={selectedNodeIds}
          primarySelectedNodeId={primarySelectedNodeId}
          editorMode={editorMode}
          editSubMode={editSubMode}
          selectedVertexIds={selectedVertexIds}
          selectedEdgeIds={selectedEdgeIds}
          selectedFaceIds={selectedFaceIds}
          onSelectNode={onSelectNode}
          onSelectEditElement={onSelectEditElement}
          onGeometryReady={onGeometryReady}
          hideSandboxChassis={hideSandboxChassis}
        />
      ))}
    </group>
  );
}
