import { useThree } from "@react-three/fiber";
import { useEffect, useMemo, useRef } from "react";
import * as THREE from "three";
import type { EditSubMode } from "../../../store/useViewportStore";
import type { EvaluatedMeshData } from "../../../sync/meshKernelTs";
import { useSceneRegistry } from "./SceneRegistry";

export const EDIT_SUB_ANCHOR_ID = "__edit_sub_anchor__";

const COLOR_NORMAL = new THREE.Color("#22D3EE");
const COLOR_SELECTED = new THREE.Color("#F2542D");
const UP_VEC = new THREE.Vector3(0, 1, 0);

// Hoisted scratch objects reused across effect runs (never allocated inside render loops).
const VERTEX_DUMMY = new THREE.Object3D();
const EDGE_A = new THREE.Vector3();
const EDGE_B = new THREE.Vector3();
const EDGE_DIR = new THREE.Vector3();
const EDGE_MID = new THREE.Vector3();
const EDGE_QUAT = new THREE.Quaternion();
const EDGE_SCALE = new THREE.Vector3();
const EDGE_MATRIX = new THREE.Matrix4();

export interface EditModeOverlayProps {
  meshData: EvaluatedMeshData;
  editSubMode: EditSubMode;
  selectedVertexIds: number[];
  selectedEdgeIds: number[];
  selectedFaceIds: number[];
  selectionCentroid: [number, number, number] | null;
  onSelectElement: (kind: EditSubMode, id: number, additive?: boolean) => void;
}

export function EditModeOverlay({
  meshData,
  editSubMode,
  selectedVertexIds,
  selectedEdgeIds,
  selectedFaceIds,
  selectionCentroid,
  onSelectElement,
}: EditModeOverlayProps) {
  const { invalidate } = useThree();
  const registry = useSceneRegistry();
  const vertexMeshRef = useRef<THREE.InstancedMesh | null>(null);
  const edgeMeshRef = useRef<THREE.InstancedMesh | null>(null);
  const anchorRef = useRef<THREE.Group | null>(null);

  // Register/unregister transient sub-object TransformControls anchor
  useEffect(() => {
    const grp = anchorRef.current;
    if (!grp) return undefined;
    if (selectionCentroid) {
      grp.position.set(selectionCentroid[0], selectionCentroid[1], selectionCentroid[2]);
      grp.updateMatrixWorld();
      registry.registerObject(EDIT_SUB_ANCHOR_ID, grp);
      invalidate();
      return () => {
        registry.unregisterObject(EDIT_SUB_ANCHOR_ID, grp);
      };
    }
    registry.unregisterObject(EDIT_SUB_ANCHOR_ID, grp);
    invalidate();
    return undefined;
  }, [selectionCentroid, invalidate, registry]);

  // Base wireframe edge lines
  const baseEdgeGeom = useMemo(() => {
    const g = new THREE.BufferGeometry();
    g.setAttribute("position", new THREE.BufferAttribute(meshData.edgeSegments.slice(), 3));
    return g;
  }, [meshData]);

  useEffect(() => {
    return () => baseEdgeGeom.dispose();
  }, [baseEdgeGeom]);

  // Highlighted selected edge lines
  const selectedEdgeGeom = useMemo(() => {
    if (selectedEdgeIds.length === 0) return null;
    const valid = selectedEdgeIds.filter((eid) => eid >= 0 && eid < meshData.edgeCount);
    if (valid.length === 0) return null;
    const arr = new Float32Array(valid.length * 6);
    for (let i = 0; i < valid.length; i += 1) {
      const eid = valid[i] ?? 0;
      arr[i * 6] = meshData.edgeSegments[eid * 6] ?? 0;
      arr[i * 6 + 1] = meshData.edgeSegments[eid * 6 + 1] ?? 0;
      arr[i * 6 + 2] = meshData.edgeSegments[eid * 6 + 2] ?? 0;
      arr[i * 6 + 3] = meshData.edgeSegments[eid * 6 + 3] ?? 0;
      arr[i * 6 + 4] = meshData.edgeSegments[eid * 6 + 4] ?? 0;
      arr[i * 6 + 5] = meshData.edgeSegments[eid * 6 + 5] ?? 0;
    }
    const g = new THREE.BufferGeometry();
    g.setAttribute("position", new THREE.BufferAttribute(arr, 3));
    return g;
  }, [meshData, selectedEdgeIds]);

  useEffect(() => {
    return () => selectedEdgeGeom?.dispose();
  }, [selectedEdgeGeom]);

  // Highlighted selected face overlay mesh
  const selectedFaceGeom = useMemo(() => {
    if (selectedFaceIds.length === 0) return null;
    const faceSet = new Set(selectedFaceIds);
    const verts: number[] = [];
    for (let t = 0; t < meshData.triangleCount; t += 1) {
      const fid = meshData.triFaceIds[t];
      if (fid === undefined || !faceSet.has(fid)) continue;
      for (let c = 0; c < 3; c += 1) {
        const idx = meshData.indices[t * 3 + c] ?? 0;
        verts.push(
          meshData.positions[idx * 3] ?? 0,
          meshData.positions[idx * 3 + 1] ?? 0,
          meshData.positions[idx * 3 + 2] ?? 0
        );
      }
    }
    if (verts.length === 0) return null;
    const g = new THREE.BufferGeometry();
    g.setAttribute("position", new THREE.Float32BufferAttribute(verts, 3));
    return g;
  }, [meshData, selectedFaceIds]);

  useEffect(() => {
    return () => selectedFaceGeom?.dispose();
  }, [selectedFaceGeom]);

  // Shared geometries for InstancedMesh handles
  const vertexHandleGeom = useMemo(() => new THREE.BoxGeometry(0.06, 0.06, 0.06), []);
  const edgeHandleGeom = useMemo(() => new THREE.CylinderGeometry(0.022, 0.022, 1, 6), []);

  useEffect(() => {
    return () => {
      vertexHandleGeom.dispose();
      edgeHandleGeom.dispose();
    };
  }, [vertexHandleGeom, edgeHandleGeom]);

  // Populate Vertex InstancedMesh
  useEffect(() => {
    if (editSubMode !== "vertex") return;
    const mesh = vertexMeshRef.current;
    if (!mesh) return;
    const selectedSet = new Set(selectedVertexIds);
    const dummy = VERTEX_DUMMY;

    for (let i = 0; i < meshData.vertexCount; i += 1) {
      const x = meshData.controlVertices[i * 3] ?? 0;
      const y = meshData.controlVertices[i * 3 + 1] ?? 0;
      const z = meshData.controlVertices[i * 3 + 2] ?? 0;
      dummy.position.set(x, y, z);
      const isSel = selectedSet.has(i);
      dummy.scale.setScalar(isSel ? 1.45 : 1);
      dummy.updateMatrix();
      mesh.setMatrixAt(i, dummy.matrix);
      mesh.setColorAt(i, isSel ? COLOR_SELECTED : COLOR_NORMAL);
    }
    mesh.instanceMatrix.needsUpdate = true;
    if (mesh.instanceColor) mesh.instanceColor.needsUpdate = true;
    mesh.computeBoundingSphere();
    invalidate();
  }, [editSubMode, meshData, selectedVertexIds, invalidate]);

  // Populate Edge InstancedMesh
  useEffect(() => {
    if (editSubMode !== "edge") return;
    const mesh = edgeMeshRef.current;
    if (!mesh) return;
    const selectedSet = new Set(selectedEdgeIds);
    const a = EDGE_A;
    const b = EDGE_B;
    const dir = EDGE_DIR;
    const mid = EDGE_MID;
    const quat = EDGE_QUAT;
    const scale = EDGE_SCALE;
    const mat = EDGE_MATRIX;

    for (let i = 0; i < meshData.edgeCount; i += 1) {
      a.set(
        meshData.edgeSegments[i * 6] ?? 0,
        meshData.edgeSegments[i * 6 + 1] ?? 0,
        meshData.edgeSegments[i * 6 + 2] ?? 0
      );
      b.set(
        meshData.edgeSegments[i * 6 + 3] ?? 0,
        meshData.edgeSegments[i * 6 + 4] ?? 0,
        meshData.edgeSegments[i * 6 + 5] ?? 0
      );
      dir.subVectors(b, a);
      const len = Math.max(0.001, dir.length());
      mid.addVectors(a, b).multiplyScalar(0.5);
      dir.divideScalar(len);
      quat.setFromUnitVectors(UP_VEC, dir);
      const isSel = selectedSet.has(i);
      scale.set(isSel ? 1.65 : 1, len, isSel ? 1.65 : 1);
      mat.compose(mid, quat, scale);
      mesh.setMatrixAt(i, mat);
      mesh.setColorAt(i, isSel ? COLOR_SELECTED : COLOR_NORMAL);
    }
    mesh.instanceMatrix.needsUpdate = true;
    if (mesh.instanceColor) mesh.instanceColor.needsUpdate = true;
    mesh.computeBoundingSphere();
    invalidate();
  }, [editSubMode, meshData, selectedEdgeIds, invalidate]);

  return (
    <group userData={{ isStudioHelper: true }}>
      {/* Base topological edge wireframe */}
      <lineSegments geometry={baseEdgeGeom} userData={{ isStudioHelper: true }}>
        <lineBasicMaterial color="#70707C" transparent opacity={0.68} />
      </lineSegments>

      {/* Highlighted selected edges */}
      {selectedEdgeGeom ? (
        <lineSegments geometry={selectedEdgeGeom} userData={{ isStudioHelper: true }}>
          <lineBasicMaterial color="#F2542D" depthTest={false} />
        </lineSegments>
      ) : null}

      {/* Vertex picking handles */}
      {editSubMode === "vertex" && meshData.vertexCount > 0 ? (
        <instancedMesh
          key={`verts-${meshData.vertexCount}`}
          ref={vertexMeshRef}
          args={[vertexHandleGeom, undefined, meshData.vertexCount]}
          userData={{ isStudioHelper: true }}
          onClick={(e) => {
            e.stopPropagation();
            if (typeof e.instanceId === "number") {
              onSelectElement("vertex", e.instanceId, e.shiftKey);
            }
          }}
        >
          <meshBasicMaterial depthTest={false} />
        </instancedMesh>
      ) : null}

      {/* Edge picking handles */}
      {editSubMode === "edge" && meshData.edgeCount > 0 ? (
        <instancedMesh
          key={`edges-${meshData.edgeCount}`}
          ref={edgeMeshRef}
          args={[edgeHandleGeom, undefined, meshData.edgeCount]}
          userData={{ isStudioHelper: true }}
          onClick={(e) => {
            e.stopPropagation();
            if (typeof e.instanceId === "number") {
              onSelectElement("edge", e.instanceId, e.shiftKey);
            }
          }}
        >
          <meshBasicMaterial transparent opacity={0.65} depthTest={false} />
        </instancedMesh>
      ) : null}

      {/* Selected face translucent highlight */}
      {editSubMode === "face" && selectedFaceGeom ? (
        <mesh geometry={selectedFaceGeom} userData={{ isStudioHelper: true }}>
          <meshBasicMaterial
            color="#F2542D"
            transparent
            opacity={0.38}
            side={THREE.DoubleSide}
            depthWrite={false}
            polygonOffset
            polygonOffsetFactor={-2}
          />
        </mesh>
      ) : null}

      {/* Transient sub-object gizmo anchor */}
      <group
        ref={anchorRef}
        position={selectionCentroid ?? [0, 0, 0]}
        userData={{ isStudioHelper: true }}
      />
    </group>
  );
}
