import { Canvas, useFrame } from "@react-three/fiber";
import { useRef } from "react";
import * as THREE from "three";
import type {
  GizmoAxis,
  RemoteCursor,
  SceneGraphNode,
  ShadingMode,
} from "../../store/useStudioStore";
import type { SpatialAnnotationDto } from "../../types/protocol";

interface ViewportCanvasProps {
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  shadingMode: ShadingMode;
  activeGizmoAxis: GizmoAxis;
  remoteCursors?: RemoteCursor[];
  annotations?: SpatialAnnotationDto[];
  activePinId?: string | null;
  onSelectPin?: (id: string) => void;
  hotSwapped?: boolean;
  tintAccent?: string;
}

function TransformGizmo3Axis({
  position,
  activeAxis,
}: {
  position: [number, number, number];
  activeAxis: GizmoAxis;
}) {
  return (
    <group position={position}>
      {/* X Axis */}
      <mesh position={[0.45, 0, 0]} rotation={[0, 0, -Math.PI / 2]}>
        <cylinderGeometry args={[0.02, 0.02, 0.9, 8]} />
        <meshBasicMaterial color={activeAxis === "X" ? "#F2542D" : "#F87171"} />
      </mesh>
      <mesh position={[0.95, 0, 0]} rotation={[0, 0, -Math.PI / 2]}>
        <coneGeometry args={[0.06, 0.16, 12]} />
        <meshBasicMaterial color={activeAxis === "X" ? "#F2542D" : "#F87171"} />
      </mesh>

      {/* Y Axis */}
      <mesh position={[0, 0.45, 0]}>
        <cylinderGeometry args={[0.02, 0.02, 0.9, 8]} />
        <meshBasicMaterial color={activeAxis === "Y" ? "#F2542D" : "#34D399"} />
      </mesh>
      <mesh position={[0, 0.95, 0]}>
        <coneGeometry args={[0.06, 0.16, 12]} />
        <meshBasicMaterial color={activeAxis === "Y" ? "#F2542D" : "#34D399"} />
      </mesh>

      {/* Z Axis */}
      <mesh position={[0, 0, 0.45]} rotation={[Math.PI / 2, 0, 0]}>
        <cylinderGeometry args={[0.02, 0.02, 0.9, 8]} />
        <meshBasicMaterial color={activeAxis === "Z" ? "#F2542D" : "#22D3EE"} />
      </mesh>
      <mesh position={[0, 0, 0.95]} rotation={[Math.PI / 2, 0, 0]}>
        <coneGeometry args={[0.06, 0.16, 12]} />
        <meshBasicMaterial color={activeAxis === "Z" ? "#F2542D" : "#22D3EE"} />
      </mesh>
    </group>
  );
}

function StudioAssembly({
  nodes,
  selectedNodeId,
  shadingMode,
  activeGizmoAxis,
  remoteCursors = [],
  annotations = [],
  activePinId,
  onSelectPin,
  hotSwapped,
  tintAccent = "#2A2A32",
}: ViewportCanvasProps) {
  const groupRef = useRef<THREE.Group>(null);
  const cursorPhase = useRef(0);

  useFrame((_state, delta) => {
    cursorPhase.current += delta;
    if (groupRef.current) {
      groupRef.current.rotation.y += delta * 0.08;
    }
  });

  const isWire = shadingMode === "Wireframe";
  const isNormals = shadingMode === "Normals";
  const lodSegments = shadingMode === "LOD2" ? 8 : shadingMode === "LOD1" ? 16 : 32;
  const selectedNode = nodes.find((n) => n.id === selectedNodeId);

  return (
    <group ref={groupRef}>
      {/* Main Monocoque Chassis Body */}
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

      {/* Rear Aero Spoiler (driven by live selected node position) */}
      {nodes
        .filter((n) => n.id === "root/chassis/spoiler_rear")
        .map((spoiler) => (
          <mesh key={spoiler.id} position={spoiler.position}>
            <boxGeometry args={[1.85, 0.08, 0.36]} />
            <meshStandardMaterial
              color={spoiler.id === selectedNodeId ? "#F2542D" : "#3A3A44"}
              metalness={0.5}
              roughness={0.35}
              wireframe={isWire}
            />
          </mesh>
        ))}

      {/* 4 Wheels with LOD segment fidelity */}
      {[
        [-1.05, -0.35, 0.95],
        [1.05, -0.35, 0.95],
        [-1.05, -0.35, -0.95],
        [1.05, -0.35, -0.95],
      ].map((pos, idx) => (
        <mesh
          key={idx}
          position={pos as [number, number, number]}
          rotation={[0, 0, Math.PI / 2]}
        >
          <cylinderGeometry args={[0.36, 0.36, 0.28, lodSegments]} />
          <meshStandardMaterial
            color={idx === 0 ? "#22D3EE" : "#1B1B20"}
            metalness={0.6}
            roughness={0.4}
            wireframe={isWire}
          />
        </mesh>
      ))}

      {/* 3-Axis Transform Gizmo anchored on selected node */}
      {selectedNode ? (
        <TransformGizmo3Axis position={selectedNode.position} activeAxis={activeGizmoAxis} />
      ) : null}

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
      <ambientLight intensity={0.65} />
      <directionalLight position={[5, 8, 5]} intensity={1.35} />
      <directionalLight position={[-4, 3, -4]} intensity={0.5} color="#22D3EE" />
      <gridHelper args={[14, 14, "#242429", "#1A1A1E"]} position={[0, -0.72, 0]} />
      <StudioAssembly {...props} />
    </Canvas>
  );
}
