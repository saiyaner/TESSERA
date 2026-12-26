import { useFrame, useThree } from "@react-three/fiber";
import { useEffect, useMemo, useRef } from "react";
import * as THREE from "three";
import type { RemoteCursor } from "../../../sandbox/fixtures";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import { useSceneRegistry } from "./SceneRegistry";

// Hoisted scratch objects reused by outline rebuilds (never allocated in render loops).
const OUTLINE_POS = new THREE.Vector3();
const OUTLINE_QUAT = new THREE.Quaternion();
const OUTLINE_SCL = new THREE.Vector3();

const OUTLINE_VERT = /* glsl */ `
  uniform float uThickness;
  void main() {
    vec4 wp = modelMatrix * vec4(position, 1.0);
    float dist = length(cameraPosition - wp.xyz);
    float scaled = uThickness * clamp(dist * 0.16, 0.55, 1.85);
    float nLen = length(normal);
    vec3 dir = nLen > 0.0001 ? normal / nLen : vec3(0.0);
    vec3 displaced = position + dir * scaled;
    gl_Position = projectionMatrix * modelViewMatrix * vec4(displaced, 1.0);
  }
`;

const OUTLINE_FRAG = /* glsl */ `
  uniform vec3 uColor;
  uniform float uOpacity;
  void main() {
    gl_FragColor = vec4(uColor, uOpacity);
  }
`;

function LerpedCursorMarker({ cursor }: { cursor: RemoteCursor }) {
  const groupRef = useRef<THREE.Group | null>(null);
  const targetVec = useMemo(
    () => new THREE.Vector3(cursor.position[0], cursor.position[1], cursor.position[2]),
    [cursor.position]
  );
  const { invalidate } = useThree();

  useEffect(() => {
    invalidate();
  }, [cursor.position, invalidate]);

  useFrame((_state, delta) => {
    const grp = groupRef.current;
    if (!grp) return;
    const dist = grp.position.distanceTo(targetVec);
    if (dist > 0.002) {
      const alpha = Math.min(1, delta * 14);
      grp.position.lerp(targetVec, alpha);
      invalidate();
    }
  });

  return (
    <group
      ref={groupRef}
      position={[cursor.position[0], cursor.position[1], cursor.position[2]]}
      userData={{ isStudioHelper: true }}
    >
      <mesh userData={{ isStudioHelper: true }}>
        <octahedronGeometry args={[0.068, 0]} />
        <meshBasicMaterial color={cursor.color} />
      </mesh>
      <mesh
        rotation={[-Math.PI / 2, 0, 0]}
        position={[0, -0.075, 0]}
        userData={{ isStudioHelper: true }}
      >
        <ringGeometry args={[0.095, 0.125, 24]} />
        <meshBasicMaterial
          color={cursor.color}
          transparent
          opacity={0.7}
          side={THREE.DoubleSide}
        />
      </mesh>
    </group>
  );
}

function collectOwnedMeshes(targetObj: THREE.Object3D): THREE.Mesh[] {
  const directMeshes: THREE.Mesh[] = [];
  for (const child of targetObj.children) {
    if (child instanceof THREE.Mesh && child.userData.isStudioHelper !== true && child.geometry) {
      directMeshes.push(child);
    }
  }
  if (directMeshes.length > 0) return directMeshes;

  const fallback: THREE.Mesh[] = [];
  targetObj.traverse((child) => {
    if (child instanceof THREE.Mesh && child.userData.isStudioHelper !== true && child.geometry) {
      fallback.push(child);
    }
  });
  return fallback;
}

/**
 * Blender-style silhouette selection / lock outline using a BackSide normal-extrusion
 * ShaderMaterial that shares the target mesh's geometry (never disposing shared caches).
 */
function NodeSilhouetteOutline({
  nodeId,
  color,
  opacity,
  thickness,
  transformKey,
  sceneVersion,
}: {
  nodeId: string;
  color: string;
  opacity: number;
  thickness: number;
  transformKey: string;
  sceneVersion: number;
}) {
  const containerRef = useRef<THREE.Group | null>(null);
  const { invalidate } = useThree();
  const registry = useSceneRegistry();

  const outlineMaterial = useMemo(
    () =>
      new THREE.ShaderMaterial({
        vertexShader: OUTLINE_VERT,
        fragmentShader: OUTLINE_FRAG,
        uniforms: {
          uColor: { value: new THREE.Color(color) },
          uOpacity: { value: opacity },
          uThickness: { value: thickness },
        },
        side: THREE.BackSide,
        depthWrite: false,
        transparent: true,
      }),
    []
  );

  useEffect(() => {
    const uColor = outlineMaterial.uniforms.uColor;
    const uOpacity = outlineMaterial.uniforms.uOpacity;
    const uThickness = outlineMaterial.uniforms.uThickness;
    if (uColor) uColor.value.set(color);
    if (uOpacity) uOpacity.value = opacity;
    if (uThickness) uThickness.value = thickness;
    invalidate();
  }, [outlineMaterial, color, opacity, thickness, invalidate]);

  useEffect(() => {
    return () => {
      outlineMaterial.dispose();
    };
  }, [outlineMaterial]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    let rafId: number | null = null;
    let lightIndicatorGeom: THREE.BufferGeometry | null = null;
    let lightIndicatorMat: THREE.LineBasicMaterial | null = null;

    const clearContainer = () => {
      while (container.children.length > 0) {
        const child = container.children[0];
        if (child) container.remove(child);
      }
      if (lightIndicatorGeom) {
        lightIndicatorGeom.dispose();
        lightIndicatorGeom = null;
      }
      if (lightIndicatorMat) {
        lightIndicatorMat.dispose();
        lightIndicatorMat = null;
      }
    };

    const pos = OUTLINE_POS;
    const quat = OUTLINE_QUAT;
    const scl = OUTLINE_SCL;

    const rebuild = (allowRetry: boolean) => {
      clearContainer();
      const targetObj = registry.getObject(nodeId);
      if (!targetObj) {
        if (allowRetry) {
          rafId = window.requestAnimationFrame(() => {
            rafId = null;
            rebuild(false);
          });
        }
        return;
      }

      targetObj.updateWorldMatrix(true, true);
      const meshes = collectOwnedMeshes(targetObj);

      if (meshes.length === 0) {
        // Non-mesh nodes (e.g. light rigs / empty groups): clean diamond indicator
        const oct = new THREE.OctahedronGeometry(0.18, 0);
        lightIndicatorGeom = new THREE.EdgesGeometry(oct);
        oct.dispose();
        lightIndicatorMat = new THREE.LineBasicMaterial({
          color,
          transparent: true,
          opacity,
          depthTest: false,
        });
        const wire = new THREE.LineSegments(lightIndicatorGeom, lightIndicatorMat);
        targetObj.getWorldPosition(pos);
        wire.position.copy(pos);
        wire.userData.isStudioHelper = true;
        container.add(wire);
        invalidate();
        return;
      }

      for (const src of meshes) {
        // Share geometry ref without cloning buffers or disposing on cleanup
        const outlineMesh = new THREE.Mesh(src.geometry, outlineMaterial);
        src.matrixWorld.decompose(pos, quat, scl);
        outlineMesh.position.copy(pos);
        outlineMesh.quaternion.copy(quat);
        outlineMesh.scale.copy(scl);
        outlineMesh.renderOrder = 2;
        outlineMesh.userData.isStudioHelper = true;
        container.add(outlineMesh);
      }
      invalidate();
    };

    rebuild(true);

    return () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
      clearContainer();
    };
  }, [nodeId, transformKey, sceneVersion, color, opacity, outlineMaterial, invalidate, registry]);

  return <group ref={containerRef} userData={{ isStudioHelper: true }} />;
}

function buildNodeTransformKey(node: SceneGraphNode | undefined): string {
  if (!node) return "missing";
  return `${node.transform.join(",")}|${node.visible}|${node.meshOps?.length ?? 0}|${JSON.stringify(node.primitive?.params ?? null)}`;
}

export function CollaboratorOverlay({
  remoteCursors,
  nodes,
  selectedNodeIds,
  sceneVersion = 0,
}: {
  remoteCursors: RemoteCursor[];
  nodes: SceneGraphNode[];
  selectedNodeIds: string[];
  sceneVersion?: number;
}) {
  const nodesById = useMemo(() => {
    const map = new Map<string, SceneGraphNode>();
    for (const n of nodes) map.set(n.id, n);
    return map;
  }, [nodes]);

  const transformKeysById = useMemo(() => {
    const map = new Map<string, string>();
    for (const n of nodes) map.set(n.id, buildNodeTransformKey(n));
    return map;
  }, [nodes]);

  const lockedNodes = useMemo(
    () => nodes.filter((n) => n.visible && n.lockedBy !== null),
    [nodes]
  );

  const selectedVisibleIds = useMemo(
    () => selectedNodeIds.filter((id) => Boolean(nodesById.get(id)?.visible)),
    [selectedNodeIds, nodesById]
  );

  return (
    <group userData={{ isStudioHelper: true }}>
      {remoteCursors.map((cursor) => (
        <LerpedCursorMarker key={cursor.userId} cursor={cursor} />
      ))}

      {lockedNodes.map((node) => (
        <NodeSilhouetteOutline
          key={`lock-${node.id}`}
          nodeId={node.id}
          color={node.lockedBy?.color ?? "#22D3EE"}
          opacity={0.78}
          thickness={0.016}
          transformKey={transformKeysById.get(node.id) ?? "missing"}
          sceneVersion={sceneVersion}
        />
      ))}

      {selectedVisibleIds.map((id) => (
        <NodeSilhouetteOutline
          key={`sel-${id}`}
          nodeId={id}
          color="#F2542D"
          opacity={0.95}
          thickness={0.022}
          transformKey={transformKeysById.get(id) ?? "missing"}
          sceneVersion={sceneVersion}
        />
      ))}
    </group>
  );
}
