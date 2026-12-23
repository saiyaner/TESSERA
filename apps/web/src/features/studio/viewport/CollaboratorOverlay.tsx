import { useFrame, useThree } from "@react-three/fiber";
import { useEffect, useMemo, useRef } from "react";
import * as THREE from "three";
import type { RemoteCursor } from "../../../sandbox/fixtures";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import { studioSceneRegistry } from "./SceneRegistry";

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
        <octahedronGeometry args={[0.085, 0]} />
        <meshBasicMaterial color={cursor.color} />
      </mesh>
      <mesh rotation={[-Math.PI / 2, 0, 0]} position={[0, -0.09, 0]} userData={{ isStudioHelper: true }}>
        <ringGeometry args={[0.11, 0.145, 24]} />
        <meshBasicMaterial color={cursor.color} transparent opacity={0.65} side={THREE.DoubleSide} />
      </mesh>
    </group>
  );
}

function NodeSelectionBox({
  nodeId,
  color,
  opacity,
}: {
  nodeId: string;
  color: string;
  opacity: number;
}) {
  const boxRef = useRef<THREE.LineSegments | null>(null);
  const { invalidate } = useThree();

  useEffect(() => {
    const helper = boxRef.current;
    if (!helper) return;
    const targetObj = studioSceneRegistry.getObject(nodeId);
    if (!targetObj) {
      helper.visible = false;
      return;
    }

    const box = new THREE.Box3().setFromObject(targetObj);
    if (box.isEmpty()) {
      helper.visible = false;
      return;
    }

    const size = new THREE.Vector3();
    const center = new THREE.Vector3();
    box.getSize(size);
    box.getCenter(center);

    const pad = 0.04;
    const unitBox = new THREE.BoxGeometry(
      Math.max(0.08, size.x + pad),
      Math.max(0.08, size.y + pad),
      Math.max(0.08, size.z + pad)
    );
    const edges = new THREE.EdgesGeometry(unitBox);
    unitBox.dispose();

    const oldGeom = helper.geometry;
    helper.geometry = edges;
    oldGeom.dispose();
    helper.position.copy(center);
    helper.visible = true;
    invalidate();
  });

  useEffect(() => {
    const helper = boxRef.current;
    return () => {
      helper?.geometry.dispose();
    };
  }, []);

  return (
    <lineSegments ref={boxRef} userData={{ isStudioHelper: true }}>
      <bufferGeometry />
      <lineBasicMaterial color={color} transparent opacity={opacity} depthTest={false} />
    </lineSegments>
  );
}

export function CollaboratorOverlay({
  remoteCursors,
  nodes,
  selectedNodeIds,
}: {
  remoteCursors: RemoteCursor[];
  nodes: SceneGraphNode[];
  selectedNodeIds: string[];
}) {
  const lockedNodes = nodes.filter((n) => n.visible && n.lockedBy !== null);
  const selectedVisibleIds = selectedNodeIds.filter((id) => {
    const n = nodes.find((item) => item.id === id);
    return Boolean(n && n.visible);
  });

  return (
    <group userData={{ isStudioHelper: true }}>
      {remoteCursors.map((cursor) => (
        <LerpedCursorMarker key={cursor.userId} cursor={cursor} />
      ))}

      {lockedNodes.map((node) => (
        <NodeSelectionBox
          key={`lock-${node.id}`}
          nodeId={node.id}
          color={node.lockedBy?.color ?? "#22D3EE"}
          opacity={0.75}
        />
      ))}

      {selectedVisibleIds.map((id) => (
        <NodeSelectionBox key={`sel-${id}`} nodeId={id} color="#F2542D" opacity={0.9} />
      ))}
    </group>
  );
}
