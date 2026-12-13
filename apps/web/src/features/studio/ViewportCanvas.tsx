import { Canvas, useFrame, useThree } from "@react-three/fiber";
import { useEffect, useRef, useState } from "react";
import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { TransformControls } from "three/examples/jsm/controls/TransformControls.js";
import { GLTFLoader, type GLTF } from "three/examples/jsm/loaders/GLTFLoader.js";
import type {
  GizmoAxis,
  RemoteCursor,
  SceneGraphNode,
  ShadingMode,
} from "../../store/useStudioStore";
import type { SpatialAnnotationDto } from "../../types/protocol";

export interface ViewportCanvasProps {
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  shadingMode: ShadingMode;
  activeGizmoAxis: GizmoAxis;
  glbUrl?: string | null;
  remoteCursors?: RemoteCursor[];
  annotations?: SpatialAnnotationDto[];
  activePinId?: string | null;
  onSelectPin?: (id: string) => void;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
  onPointerMove3D?: (position: [number, number, number]) => void;
  hotSwapped?: boolean;
  tintAccent?: string;
}

/**
 * Loads a real `.glb` / `.gltf` asset from a local Object URL or Presigned S3 URL
 * via Three.js `GLTFLoader`, auto-normalizes its bounding box into the studio stage,
 * and applies interactive shading overrides (`Wireframe`, `Normals`).
 */
function LoadedGlbModel({
  url,
  shadingMode,
}: {
  url: string;
  shadingMode: ShadingMode;
}) {
  const [loadedScene, setLoadedScene] = useState<THREE.Group | null>(null);

  useEffect(() => {
    let cancelled = false;
    const loader = new GLTFLoader();
    loader.load(
      url,
      (gltf: GLTF) => {
        if (cancelled) return;
        const root = gltf.scene;
        // Auto-center and normalize scale so arbitrary `.glb` uploads fit the 3D stage cleanly
        const box = new THREE.Box3().setFromObject(root);
        if (!box.isEmpty()) {
          const size = new THREE.Vector3();
          const center = new THREE.Vector3();
          box.getSize(size);
          box.getCenter(center);
          const maxDim = Math.max(size.x, size.y, size.z, 0.001);
          const scale = 2.6 / maxDim;
          root.scale.setScalar(scale);
          root.position.set(-center.x * scale, -box.min.y * scale - 0.65, -center.z * scale);
        }
        setLoadedScene(root);
      },
      undefined,
      () => {
        if (!cancelled) setLoadedScene(null);
      }
    );

    return () => {
      cancelled = true;
    };
  }, [url]);

  useEffect(() => {
    if (!loadedScene) return;
    const isWire = shadingMode === "Wireframe";
    const isNormals = shadingMode === "Normals";
    loadedScene.traverse((obj) => {
      if (!(obj instanceof THREE.Mesh)) return;
      if (isNormals) {
        obj.userData.origMaterial ??= obj.material;
        obj.material = new THREE.MeshNormalMaterial({ wireframe: isWire });
      } else {
        if (obj.userData.origMaterial) {
          obj.material = obj.userData.origMaterial as THREE.Material | THREE.Material[];
        }
        const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
        for (const m of mats) {
          if (m && "wireframe" in m) {
            (m as THREE.MeshStandardMaterial).wireframe = isWire;
          }
        }
      }
    });
  }, [loadedScene, shadingMode]);

  if (!loadedScene) return null;
  return <primitive object={loadedScene} />;
}

/**
 * Interactive Three.js `OrbitControls` + `TransformControls` controller.
 * Automatically disables orbiting while dragging the 3D transform gizmo and emits
 * updated `[x, y, z]` coordinates back to the store / live CRDT WebSocket.
 */
function InteractiveStudioControls({
  targetObject,
  selectedNodeId,
  activeAxis,
  onTransformNode,
}: {
  targetObject: THREE.Object3D | null;
  selectedNodeId: string;
  activeAxis: GizmoAxis;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
}) {
  const { camera, gl, scene } = useThree();
  const orbitRef = useRef<OrbitControls | null>(null);
  const transformRef = useRef<TransformControls | null>(null);

  useEffect(() => {
    const orbit = new OrbitControls(camera, gl.domElement);
    orbit.enableDamping = true;
    orbit.dampingFactor = 0.08;
    orbit.minDistance = 1.5;
    orbit.maxDistance = 24;
    orbit.target.set(0, 0.1, 0);
    orbit.update();
    orbitRef.current = orbit;

    const tc = new TransformControls(camera, gl.domElement);
    tc.setMode("translate");
    tc.setSize(0.75);
    const helper = tc.getHelper();
    scene.add(helper);
    transformRef.current = tc;

    const onDraggingChanged = (event: { value: unknown }) => {
      if (orbitRef.current) {
        orbitRef.current.enabled = !Boolean(event.value);
      }
    };

    const onObjectChange = () => {
      const obj = tc.object;
      if (obj && selectedNodeId && onTransformNode) {
        onTransformNode(selectedNodeId, [obj.position.x, obj.position.y, obj.position.z]);
      }
    };

    tc.addEventListener("dragging-changed", onDraggingChanged);
    tc.addEventListener("objectChange", onObjectChange);

    return () => {
      tc.removeEventListener("dragging-changed", onDraggingChanged);
      tc.removeEventListener("objectChange", onObjectChange);
      tc.detach();
      scene.remove(helper);
      tc.dispose();
      orbit.dispose();
      orbitRef.current = null;
      transformRef.current = null;
    };
  }, [camera, gl, scene, selectedNodeId, onTransformNode]);

  useEffect(() => {
    const tc = transformRef.current;
    if (!tc) return;
    if (targetObject && onTransformNode) {
      tc.attach(targetObject);
      tc.showX = activeAxis === null || activeAxis === "X";
      tc.showY = activeAxis === null || activeAxis === "Y";
      tc.showZ = activeAxis === null || activeAxis === "Z";
    } else {
      tc.detach();
    }
  }, [targetObject, activeAxis, onTransformNode]);

  useFrame(() => {
    orbitRef.current?.update();
  });

  return null;
}

function StudioAssembly({
  nodes,
  selectedNodeId,
  shadingMode,
  activeGizmoAxis,
  glbUrl,
  remoteCursors = [],
  annotations = [],
  activePinId,
  onSelectPin,
  onTransformNode,
  onPointerMove3D,
  hotSwapped,
  tintAccent = "#2A2A32",
}: ViewportCanvasProps) {
  const [gizmoAnchor, setGizmoAnchor] = useState<THREE.Object3D | null>(null);
  const isWire = shadingMode === "Wireframe";
  const isNormals = shadingMode === "Normals";
  const lodSegments = shadingMode === "LOD2" ? 8 : shadingMode === "LOD1" ? 16 : 32;
  const selectedNode = nodes.find((n) => n.id === selectedNodeId);
  const spoilerNode = nodes.find((n) => n.id === "root/chassis/spoiler_rear");

  return (
    <group>
      <InteractiveStudioControls
        targetObject={gizmoAnchor}
        selectedNodeId={selectedNodeId}
        activeAxis={activeGizmoAxis}
        onTransformNode={onTransformNode}
      />

      {/* Interactive Ground Raycast Plane for Live 60Hz Cursor Broadcast */}
      {onPointerMove3D ? (
        <mesh
          rotation={[-Math.PI / 2, 0, 0]}
          position={[0, -0.71, 0]}
          visible={false}
          onPointerMove={(e) => {
            onPointerMove3D([e.point.x, e.point.y, e.point.z]);
          }}
        >
          <planeGeometry args={[20, 20]} />
          <meshBasicMaterial transparent opacity={0} />
        </mesh>
      ) : null}

      {/* Real Uploaded/Presigned `.glb` Asset via GLTFLoader, or Procedural Fallback Mesh */}
      {glbUrl ? (
        <group
          ref={(obj) => setGizmoAnchor(obj)}
          position={selectedNode ? selectedNode.position : [0, 0, 0]}
        >
          <LoadedGlbModel url={glbUrl} shadingMode={shadingMode} />
        </group>
      ) : (
        <group>
          {/* Procedural Monocoque Chassis Fallback (shown when scene has no uploaded `.glb` yet) */}
          <mesh position={[0, 0, 0]}>
            <boxGeometry args={[1.9, 0.52, 3.0]} />
            {isNormals ? (
              <meshNormalMaterial wireframe={isWire} />
            ) : (
              <meshStandardMaterial
                color={hotSwapped ? "#303038" : tintAccent}
                metalness={hotSwapped ? 0.72 : 0.4}
                roughness={hotSwapped ? 0.28 : 0.6}
                wireframe={isWire}
              />
            )}
          </mesh>

          {/* Cabin Canopy */}
          <mesh position={[0, 0.44, -0.15]}>
            <boxGeometry args={[1.3, 0.42, 1.45]} />
            {isNormals ? (
              <meshNormalMaterial wireframe={isWire} />
            ) : (
              <meshStandardMaterial
                color="#1E1E24"
                metalness={0.85}
                roughness={0.18}
                wireframe={isWire}
              />
            )}
          </mesh>

          {/* Rear Aero Spoiler (live TransformControls anchor) */}
          {spoilerNode ? (
            <mesh
              ref={(obj) => {
                if (selectedNodeId === spoilerNode.id) setGizmoAnchor(obj);
              }}
              position={spoilerNode.position}
            >
              <boxGeometry args={[1.85, 0.08, 0.36]} />
              <meshStandardMaterial
                color={spoilerNode.id === selectedNodeId ? "#F2542D" : "#3A3A44"}
                metalness={0.5}
                roughness={0.35}
                wireframe={isWire}
              />
            </mesh>
          ) : null}

          {/* Non-spoiler selected node anchor for TransformControls */}
          {selectedNode && selectedNode.id !== "root/chassis/spoiler_rear" ? (
            <group ref={(obj) => setGizmoAnchor(obj)} position={selectedNode.position} />
          ) : null}

          {/* 4 Wheels with LOD segment fidelity */}
          {(
            [
              [-1.05, -0.35, 0.95],
              [1.05, -0.35, 0.95],
              [-1.05, -0.35, -0.95],
              [1.05, -0.35, -0.95],
            ] as Array<[number, number, number]>
          ).map((pos, idx) => (
            <mesh key={idx} position={pos} rotation={[0, 0, Math.PI / 2]}>
              <cylinderGeometry args={[0.36, 0.36, 0.28, lodSegments]} />
              <meshStandardMaterial
                color={idx === 0 ? "#22D3EE" : "#1B1B20"}
                metalness={0.6}
                roughness={0.4}
                wireframe={isWire}
              />
            </mesh>
          ))}
        </group>
      )}

      {/* Floating 3D Raycast Collaborator Cursors (30-60 Hz) */}
      {remoteCursors.map((cursor) => (
        <mesh key={cursor.userId} position={cursor.position}>
          <octahedronGeometry args={[0.09, 0]} />
          <meshBasicMaterial color={cursor.color} />
        </mesh>
      ))}

      {/* Spatial Annotation Pins (`01`, `02`) */}
      {annotations.map((pin) => {
        const isActive = pin.id === activePinId;
        const pinColor =
          pin.severity === "BLOCKER"
            ? "#F87171"
            : pin.severity === "MINOR"
              ? "#FBBF24"
              : "#34D399";
        return (
          <mesh
            key={pin.id}
            position={[pin.position.x, pin.position.y + 0.15, pin.position.z]}
            onClick={(e) => {
              e.stopPropagation();
              onSelectPin?.(pin.id);
            }}
          >
            <sphereGeometry args={[isActive ? 0.12 : 0.085, 16, 16]} />
            <meshBasicMaterial color={isActive ? "#F2542D" : pinColor} />
          </mesh>
        );
      })}
    </group>
  );
}

export function ViewportCanvas(props: ViewportCanvasProps) {
  return (
    <Canvas camera={{ position: [4.0, 2.6, 4.4], fov: 42 }}>
      <color attach="background" args={["#111113"]} />
      <ambientLight intensity={0.75} />
      <directionalLight position={[5, 8, 5]} intensity={1.4} />
      <directionalLight position={[-4, 3, -4]} intensity={0.55} color="#22D3EE" />
      <gridHelper args={[14, 14, "#242429", "#1A1A1E"]} position={[0, -0.72, 0]} />
      <StudioAssembly {...props} />
    </Canvas>
  );
}
