import { Canvas, useFrame, useThree } from "@react-three/fiber";
import {
  Component,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ErrorInfo,
  type ReactNode,
} from "react";
import * as THREE from "three";
import { EffectComposer, SSAO, Bloom, Vignette } from "@react-three/postprocessing";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { TransformControls } from "three/examples/jsm/controls/TransformControls.js";
import type { RemoteCursor } from "../../../sandbox/fixtures";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import type {
  EditorMode,
  EditSubMode,
  GizmoAxis,
  LiveViewportStats,
  ShadingMode,
  StudioTool,
  TransformSpace,
} from "../../../store/useViewportStore";
import {
  DEFAULT_ENVIRONMENT,
  type SceneEnvironmentData,
  type Transform9,
} from "../../../sync/yjsSceneBinding";
import type { SpatialAnnotationDto } from "../../../types/protocol";
import { CollaboratorOverlay } from "./CollaboratorOverlay";
import { EDIT_SUB_ANCHOR_ID } from "./EditModeOverlay";
import {
  EnvironmentRig,
  invalidateRoomEnvironmentPmrem,
} from "./EnvironmentRig";
import { SceneEnvironmentProbe } from "./SceneEnvironmentProbe";
import { LoadedGlbModel, SceneNodeRenderer } from "./SceneNodeRenderer";
import {
  installBvhAcceleration,
  SceneRegistryProvider,
  useSceneRegistry,
  type StudioSceneRegistry,
} from "./SceneRegistry";
import { ViewCubeGizmo, type CameraPresetView } from "./ViewCubeGizmo";

export interface StudioViewportProps {
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  selectedNodeIds?: string[];
  shadingMode: ShadingMode;
  activeGizmoAxis: GizmoAxis;
  activeTool?: StudioTool;
  transformSpace?: TransformSpace;
  editorMode?: EditorMode;
  editSubMode?: EditSubMode;
  selectedVertexIds?: number[];
  selectedEdgeIds?: number[];
  selectedFaceIds?: number[];
  snapEnabled?: boolean;
  gridSnapSize?: number;
  angleSnapDeg?: number;
  environment?: SceneEnvironmentData;
  glbUrl?: string | null;
  remoteCursors?: RemoteCursor[];
  followUserId?: string | null;
  annotations?: SpatialAnnotationDto[];
  activePinId?: string | null;
  showViewCube?: boolean;
  onSelectNode?: (id: string, additive?: boolean) => void;
  onSelectEditElement?: (kind: EditSubMode, id: number, additive?: boolean) => void;
  onClearEditSelection?: () => void;
  onCommitSubObjectMove?: (delta: [number, number, number]) => void;
  onSelectPin?: (id: string) => void;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
  onTransformNodeFull?: (nodeId: string, transform: Transform9) => void;
  onDragStart?: (nodeId: string) => void;
  onDragEnd?: () => void;
  onPointerMove3D?: (position: [number, number, number]) => void;
  onStatsChange?: (stats: LiveViewportStats) => void;
  onRegisterCameraActions?: (actions: {
    focusSelected: () => void;
    setCameraView: (view: CameraPresetView) => void;
  }) => void;
  hotSwapped?: boolean;
  tintAccent?: string;
}

export const STUDIO_VIEWPORT_DPR: [number, number] = [1, 2];

/** Minimum interval between live scene-graph stat scans during interaction (`SA8-17`). */
export const VIEWPORT_STATS_THROTTLE_MS = 250;

/**
 * Returns `0` when a live scene-stats scan may run immediately, otherwise the
 * milliseconds until the throttle window elapsed. Pure helper shared by the
 * `SceneInner` stat scheduler so throttle behavior is directly testable.
 */
export function resolveStatsThrottleDelay(
  elapsedMs: number,
  throttleMs: number = VIEWPORT_STATS_THROTTLE_MS
): number {
  if (!Number.isFinite(elapsedMs) || elapsedMs >= throttleMs) return 0;
  return Math.max(1, throttleMs - elapsedMs);
}

export const STUDIO_VIEWPORT_GL_OPTIONS = {
  antialias: true,
  powerPreference: "high-performance" as const,
  toneMapping: THREE.AgXToneMapping,
  shadowMapType: THREE.PCFSoftShadowMap,
};

class ViewportErrorBoundary extends Component<
  { children: ReactNode },
  { hasError: boolean; message: string }
> {
  state = { hasError: false, message: "" };

  static getDerivedStateFromError(error: Error): { hasError: boolean; message: string } {
    return {
      hasError: true,
      message: error.message || "Gagal menginisialisasi konteks WebGL.",
    };
  }

  componentDidCatch(_error: Error, _info: ErrorInfo): void {
    // Error is rendered inside fallback card for user recovery.
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="flex h-full w-full flex-col items-center justify-center bg-[#111113] p-6 text-center">
          <div className="text-[14px] font-semibold text-[#EDEDEC]">
            WebGL Viewport Unavailable
          </div>
          <p className="mt-1 max-w-xs text-label text-[#9898A0]">
            {this.state.message}
          </p>
          <button
            type="button"
            onClick={() => window.location.reload()}
            className="mt-4 rounded-[4px] bg-[#F2542D] px-3 py-1.5 text-label font-medium text-[#111113] hover:bg-[#D9431F]"
          >
            Reload Viewport
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

interface CameraGoal {
  position: THREE.Vector3;
  target: THREE.Vector3;
}

const PRESET_OFFSETS: Record<CameraPresetView, [number, number, number]> = {
  front: [0, 0.35, 5.2],
  back: [0, 0.35, -5.2],
  right: [5.2, 0.35, 0],
  left: [-5.2, 0.35, 0],
  top: [0, 6.2, 0.01],
  iso: [3.9, 1.95, 4.35],
};

const SELECTION_BOX_SCRATCH = new THREE.Box3();

function computeSelectionBox(
  registry: StudioSceneRegistry,
  selectedNodeId: string
): THREE.Box3 | null {
  const obj = registry.getObject(selectedNodeId) ?? registry.getExportRoot();
  if (!obj) return null;
  SELECTION_BOX_SCRATCH.setFromObject(obj);
  return SELECTION_BOX_SCRATCH.isEmpty() ? null : SELECTION_BOX_SCRATCH;
}

function StableControlsRig({
  selectedNodeId,
  activeTool,
  transformSpace,
  editorMode,
  activeGizmoAxis,
  snapEnabled,
  gridSnapSize,
  angleSnapDeg,
  editSelectionCount,
  sceneVersion,
  remoteCursors,
  followUserId,
  cameraRequest,
  onTransformNode,
  onTransformNodeFull,
  onCommitSubObjectMove,
  onDragStart,
  onDragEnd,
  onOrbitStart,
  onOrbitEnd,
}: {
  selectedNodeId: string;
  activeTool: StudioTool;
  transformSpace: TransformSpace;
  editorMode: EditorMode;
  activeGizmoAxis: GizmoAxis;
  snapEnabled: boolean;
  gridSnapSize: number;
  angleSnapDeg: number;
  editSelectionCount: number;
  sceneVersion: number;
  remoteCursors: RemoteCursor[];
  followUserId: string | null;
  cameraRequest: { kind: "view"; view: CameraPresetView; seq: number } | { kind: "focus"; seq: number } | null;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
  onTransformNodeFull?: (nodeId: string, transform: Transform9) => void;
  onCommitSubObjectMove?: (delta: [number, number, number]) => void;
  onDragStart?: (nodeId: string) => void;
  onDragEnd?: () => void;
  onOrbitStart?: () => void;
  onOrbitEnd?: () => void;
}) {
  const { camera, gl, scene, invalidate } = useThree();
  const registry = useSceneRegistry();
  const orbitRef = useRef<OrbitControls | null>(null);
  const transformRef = useRef<TransformControls | null>(null);
  const goalRef = useRef<CameraGoal | null>(null);
  const lastEmitMsRef = useRef(0);
  const editDragStartRef = useRef<THREE.Vector3 | null>(null);
  const processedCameraSeqRef = useRef(0);

  const selectedIdRef = useRef(selectedNodeId);
  selectedIdRef.current = selectedNodeId;
  const editorModeRef = useRef(editorMode);
  editorModeRef.current = editorMode;
  const onTransformNodeRef = useRef(onTransformNode);
  onTransformNodeRef.current = onTransformNode;
  const onTransformNodeFullRef = useRef(onTransformNodeFull);
  onTransformNodeFullRef.current = onTransformNodeFull;
  const onCommitSubObjectMoveRef = useRef(onCommitSubObjectMove);
  onCommitSubObjectMoveRef.current = onCommitSubObjectMove;
  const onDragStartRef = useRef(onDragStart);
  onDragStartRef.current = onDragStart;
  const onDragEndRef = useRef(onDragEnd);
  onDragEndRef.current = onDragEnd;
  const onOrbitStartRef = useRef(onOrbitStart);
  onOrbitStartRef.current = onOrbitStart;
  const onOrbitEndRef = useRef(onOrbitEnd);
  onOrbitEndRef.current = onOrbitEnd;

  const hasTransformCallback = Boolean(onTransformNode || onTransformNodeFull);

  // Build OrbitControls and TransformControls ONCE per renderer/camera lifecycle
  useEffect(() => {
    const orbit = new OrbitControls(camera, gl.domElement);
    orbit.enableDamping = true;
    orbit.dampingFactor = 0.09;
    orbit.minDistance = 1.1;
    orbit.maxDistance = 32;
    orbit.target.set(0, -0.05, 0);
    orbit.update();
    orbitRef.current = orbit;

    const onOrbitChange = () => invalidate();
    orbit.addEventListener("change", onOrbitChange);
    const handleOrbitStart = () => onOrbitStartRef.current?.();
    const handleOrbitEnd = () => onOrbitEndRef.current?.();
    orbit.addEventListener("start", handleOrbitStart);
    orbit.addEventListener("end", handleOrbitEnd);

    const tc = new TransformControls(camera, gl.domElement);
    tc.setMode("translate");
    tc.setSize(0.75);
    const helper = tc.getHelper();
    helper.userData.isStudioHelper = true;
    scene.add(helper);
    transformRef.current = tc;

    const readTransform9 = (obj: THREE.Object3D): Transform9 => [
      obj.position.x,
      obj.position.y,
      obj.position.z,
      obj.rotation.x,
      obj.rotation.y,
      obj.rotation.z,
      obj.scale.x,
      obj.scale.y,
      obj.scale.z,
    ];

    const commitTransform = (obj: THREE.Object3D, force: boolean) => {
      const id = selectedIdRef.current;
      if (!id) return;
      const now = performance.now();
      if (!force && now - lastEmitMsRef.current < 50) return;
      lastEmitMsRef.current = now;

      if (onTransformNodeFullRef.current) {
        onTransformNodeFullRef.current(id, readTransform9(obj));
      } else if (onTransformNodeRef.current) {
        onTransformNodeRef.current(id, [obj.position.x, obj.position.y, obj.position.z]);
      }
    };

    const onDraggingChanged = (event: { value: unknown }) => {
      const dragging = Boolean(event.value);
      if (orbitRef.current) {
        orbitRef.current.enabled = !dragging;
      }
      if (editorModeRef.current === "edit") {
        if (dragging) {
          goalRef.current = null;
          editDragStartRef.current = tc.object ? tc.object.position.clone() : null;
        } else {
          if (editDragStartRef.current && tc.object) {
            const delta = tc.object.position.clone().sub(editDragStartRef.current);
            if (delta.lengthSq() > 1e-6) {
              onCommitSubObjectMoveRef.current?.([delta.x, delta.y, delta.z]);
            }
            tc.object.position.copy(editDragStartRef.current);
          }
          editDragStartRef.current = null;
        }
        invalidate();
        return;
      }
      if (dragging) {
        goalRef.current = null;
        if (selectedIdRef.current) {
          onDragStartRef.current?.(selectedIdRef.current);
        }
      } else {
        if (tc.object) {
          commitTransform(tc.object, true);
        }
        onDragEndRef.current?.();
      }
      invalidate();
    };

    const onObjectChange = () => {
      invalidate();
      if (editorModeRef.current === "edit") return;
      if (tc.object) {
        commitTransform(tc.object, false);
      }
    };

    tc.addEventListener("dragging-changed", onDraggingChanged);
    tc.addEventListener("objectChange", onObjectChange);

    return () => {
      orbit.removeEventListener("change", onOrbitChange);
      orbit.removeEventListener("start", handleOrbitStart);
      orbit.removeEventListener("end", handleOrbitEnd);
      tc.removeEventListener("dragging-changed", onDraggingChanged);
      tc.removeEventListener("objectChange", onObjectChange);
      tc.detach();
      scene.remove(helper);
      tc.dispose();
      orbit.dispose();
      orbitRef.current = null;
      transformRef.current = null;
    };
  }, [camera, gl, scene, invalidate]);

  // Synchronize TransformControls attachment, tool mode, space, axis lock, and snapping
  useEffect(() => {
    const tc = transformRef.current;
    if (!tc) return;

    let rafId: number | null = null;

    const syncAttachment = (allowRetry: boolean) => {
      if (editorMode === "edit") {
        const subAnchor = registry.getObject(EDIT_SUB_ANCHOR_ID);
        if (activeTool === "translate" && subAnchor && onCommitSubObjectMove) {
          tc.setMode("translate");
          tc.setSpace(transformSpace);
          tc.showX = activeGizmoAxis === null || activeGizmoAxis === "X";
          tc.showY = activeGizmoAxis === null || activeGizmoAxis === "Y";
          tc.showZ = activeGizmoAxis === null || activeGizmoAxis === "Z";
          tc.setTranslationSnap(snapEnabled ? gridSnapSize : null);
          if (tc.object !== subAnchor) {
            tc.attach(subAnchor);
          }
        } else {
          tc.detach();
        }
        invalidate();
        return;
      }

      if (activeTool === "select" || !selectedNodeId || !hasTransformCallback) {
        tc.detach();
        invalidate();
        return;
      }

      const targetObj = registry.getObject(selectedNodeId);
      if (!targetObj) {
        tc.detach();
        if (allowRetry) {
          rafId = window.requestAnimationFrame(() => {
            rafId = null;
            syncAttachment(false);
          });
        }
        return;
      }

      tc.setMode(activeTool);
      tc.setSpace(transformSpace);
      tc.showX = activeGizmoAxis === null || activeGizmoAxis === "X";
      tc.showY = activeGizmoAxis === null || activeGizmoAxis === "Y";
      tc.showZ = activeGizmoAxis === null || activeGizmoAxis === "Z";
      tc.setTranslationSnap(snapEnabled ? gridSnapSize : null);
      tc.setRotationSnap(snapEnabled ? THREE.MathUtils.degToRad(angleSnapDeg) : null);
      tc.setScaleSnap(snapEnabled ? 0.1 : null);
      if (tc.object !== targetObj) {
        tc.attach(targetObj);
      }
      invalidate();
    };

    syncAttachment(true);
    return () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
    };
  }, [
    selectedNodeId,
    activeTool,
    transformSpace,
    editorMode,
    activeGizmoAxis,
    snapEnabled,
    gridSnapSize,
    angleSnapDeg,
    hasTransformCallback,
    onCommitSubObjectMove,
    editSelectionCount,
    sceneVersion,
    invalidate,
    registry,
  ]);

  // Handle ViewCube presets and Focus (F) requests exactly once per request seq
  useEffect(() => {
    const request = cameraRequest;
    const orbit = orbitRef.current;
    if (!request || !orbit) return;
    if (request.seq <= processedCameraSeqRef.current) return;
    processedCameraSeqRef.current = request.seq;

    if (request.kind === "view") {
      const offset = PRESET_OFFSETS[request.view];
      const box = computeSelectionBox(registry, selectedIdRef.current);
      const center = box ? box.getCenter(new THREE.Vector3()) : new THREE.Vector3(0, 0.1, 0);
      const position = new THREE.Vector3(offset[0], offset[1], offset[2]).add(center);
      goalRef.current = { target: center, position };
      invalidate();
    } else if (request.kind === "focus") {
      const box = computeSelectionBox(registry, selectedIdRef.current);
      if (!box) return;
      const center = box.getCenter(new THREE.Vector3());
      const size = box.getSize(new THREE.Vector3());
      const maxDim = Math.max(size.x, size.y, size.z, 0.6);
      const dir = camera.position.clone().sub(orbit.target).normalize();
      if (dir.lengthSq() < 0.001) dir.set(1, 0.6, 1).normalize();
      const distance = Math.max(1.8, maxDim * 2.4);
      goalRef.current = {
        target: center,
        position: center.clone().addScaledVector(dir, distance),
      };
      invalidate();
    }
  }, [cameraRequest, camera, invalidate, registry]);

  // Smoothly follow collaborator raycast cursor when follow mode is active
  useEffect(() => {
    if (!followUserId || !orbitRef.current) return;
    const cursor = remoteCursors.find((c) => c.userId === followUserId);
    if (!cursor) return;
    const target = new THREE.Vector3(cursor.position[0], cursor.position[1], cursor.position[2]);
    const offset = camera.position.clone().sub(orbitRef.current.target);
    if (offset.length() > 8) offset.setLength(5);
    goalRef.current = {
      target,
      position: target.clone().add(offset),
    };
    invalidate();
  }, [followUserId, remoteCursors, camera, invalidate]);

  useFrame((_state, delta) => {
    const orbit = orbitRef.current;
    if (!orbit) return;
    const goal = goalRef.current;
    if (goal) {
      const alpha = Math.min(1, delta * 10);
      camera.position.lerp(goal.position, alpha);
      orbit.target.lerp(goal.target, alpha);
      orbit.update();
      if (
        camera.position.distanceTo(goal.position) < 0.015 &&
        orbit.target.distanceTo(goal.target) < 0.015
      ) {
        camera.position.copy(goal.position);
        orbit.target.copy(goal.target);
        orbit.update();
        goalRef.current = null;
      } else {
        invalidate();
      }
      return;
    }
    orbit.update();
  });

  return null;
}

function SceneInner({
  nodes,
  selectedNodeId,
  selectedNodeIds,
  shadingMode,
  activeGizmoAxis,
  activeTool,
  transformSpace,
  editorMode,
  editSubMode,
  selectedVertexIds,
  selectedEdgeIds,
  selectedFaceIds,
  snapEnabled,
  gridSnapSize,
  angleSnapDeg,
  environment,
  glbUrl,
  remoteCursors,
  followUserId,
  annotations,
  activePinId,
  cameraRequest,
  contextEpoch,
  onSelectNode,
  onSelectEditElement,
  onCommitSubObjectMove,
  onSelectPin,
  onTransformNode,
  onTransformNodeFull,
  onDragStart,
  onDragEnd,
  onPointerMove3D,
  onStatsChange,
  onFirstFrame,
}: {
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  selectedNodeIds: string[];
  shadingMode: ShadingMode;
  activeGizmoAxis: GizmoAxis;
  activeTool: StudioTool;
  transformSpace: TransformSpace;
  editorMode: EditorMode;
  editSubMode: EditSubMode;
  selectedVertexIds: number[];
  selectedEdgeIds: number[];
  selectedFaceIds: number[];
  snapEnabled: boolean;
  gridSnapSize: number;
  angleSnapDeg: number;
  environment: SceneEnvironmentData;
  glbUrl?: string | null;
  remoteCursors: RemoteCursor[];
  followUserId: string | null;
  annotations: SpatialAnnotationDto[];
  activePinId?: string | null;
  cameraRequest: { kind: "view"; view: CameraPresetView; seq: number } | { kind: "focus"; seq: number } | null;
  contextEpoch: number;
  onSelectNode: (id: string, additive?: boolean) => void;
  onSelectEditElement?: (kind: EditSubMode, id: number, additive?: boolean) => void;
  onCommitSubObjectMove?: (delta: [number, number, number]) => void;
  onSelectPin?: (id: string) => void;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
  onTransformNodeFull?: (nodeId: string, transform: Transform9) => void;
  onDragStart?: (nodeId: string) => void;
  onDragEnd?: () => void;
  onPointerMove3D?: (position: [number, number, number]) => void;
  onStatsChange?: (stats: LiveViewportStats) => void;
  onFirstFrame?: () => void;
}) {
  const { gl, invalidate } = useThree();
  const registry = useSceneRegistry();
  const exportRootRef = useRef<THREE.Group | null>(null);
  const [glbLoadSeq, setGlbLoadSeq] = useState(0);
  const [meshEvalSeq, setMeshEvalSeq] = useState(0);
  const [isOrbiting, setIsOrbiting] = useState(false);
  const firstFrameRef = useRef(false);
  const onFirstFrameRef = useRef(onFirstFrame);
  onFirstFrameRef.current = onFirstFrame;
  const statsLastRunRef = useRef(Number.NEGATIVE_INFINITY);
  const statsTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const statsRafRef = useRef<number | null>(null);

  const handleOrbitStart = useCallback(() => setIsOrbiting(true), []);
  const handleOrbitEnd = useCallback(() => setIsOrbiting(false), []);

  useFrame(() => {
    if (!firstFrameRef.current) {
      firstFrameRef.current = true;
      onFirstFrameRef.current?.();
    }
  });

  useEffect(() => {
    installBvhAcceleration();
    registry.setInvalidateFn(invalidate);
    const raf = window.requestAnimationFrame(() => invalidate());
    return () => {
      window.cancelAnimationFrame(raf);
      registry.setInvalidateFn(null);
    };
  }, [invalidate, registry]);

  useEffect(() => {
    registry.setExportRoot(exportRootRef.current);
    return () => {
      registry.setExportRoot(null);
    };
  }, [registry]);

  useEffect(() => {
    invalidate();
    if (!onStatsChange) return;
    const run = () => {
      statsRafRef.current = null;
      statsLastRunRef.current = performance.now();
      const stats = registry.computeLiveSceneStats(
        exportRootRef.current,
        gl.info.render.calls
      );
      onStatsChange(stats);
    };
    const scheduleRun = () => {
      if (statsRafRef.current !== null) {
        window.cancelAnimationFrame(statsRafRef.current);
        statsRafRef.current = null;
      }
      statsRafRef.current = window.requestAnimationFrame(run);
    };
    // Throttle whole-graph stat scans to at most once per 250ms and coalesce
    // bursty drag updates into a single trailing recalculation (`SA8-17`).
    const throttleDelay = resolveStatsThrottleDelay(
      performance.now() - statsLastRunRef.current
    );
    if (throttleDelay === 0) {
      scheduleRun();
    } else {
      if (statsTimerRef.current !== null) clearTimeout(statsTimerRef.current);
      statsTimerRef.current = setTimeout(
        () => {
          statsTimerRef.current = null;
          scheduleRun();
        },
        throttleDelay
      );
    }
    return () => {
      if (statsTimerRef.current !== null) {
        clearTimeout(statsTimerRef.current);
        statsTimerRef.current = null;
      }
      if (statsRafRef.current !== null) {
        window.cancelAnimationFrame(statsRafRef.current);
        statsRafRef.current = null;
      }
    };
  }, [nodes, glbUrl, shadingMode, glbLoadSeq, meshEvalSeq, gl, invalidate, onStatsChange, registry]);

  const postEffectsEnabled = shadingMode !== "Wireframe" && shadingMode !== "Normals";

  return (
    <>
      <EnvironmentRig
        environment={environment}
        contextEpoch={contextEpoch}
        isOrbiting={isOrbiting}
      />
      <SceneEnvironmentProbe
        preset={environment.preset}
        sceneVersion={glbLoadSeq + meshEvalSeq}
        nodes={nodes}
        contextEpoch={contextEpoch}
        isOrbiting={isOrbiting}
      />

      <StableControlsRig
        selectedNodeId={selectedNodeId}
        activeTool={activeTool}
        transformSpace={transformSpace}
        editorMode={editorMode}
        activeGizmoAxis={activeGizmoAxis}
        snapEnabled={snapEnabled}
        gridSnapSize={gridSnapSize}
        angleSnapDeg={angleSnapDeg}
        editSelectionCount={
          selectedVertexIds.length + selectedEdgeIds.length + selectedFaceIds.length
        }
        sceneVersion={glbLoadSeq + meshEvalSeq}
        remoteCursors={remoteCursors}
        followUserId={followUserId}
        cameraRequest={cameraRequest}
        onTransformNode={onTransformNode}
        onTransformNodeFull={onTransformNodeFull}
        onCommitSubObjectMove={onCommitSubObjectMove}
        onDragStart={onDragStart}
        onDragEnd={onDragEnd}
        onOrbitStart={handleOrbitStart}
        onOrbitEnd={handleOrbitEnd}
      />

      {/* Interactive ground raycast plane for live collaborator cursor broadcast */}
      {onPointerMove3D ? (
        <mesh
          rotation={[-Math.PI / 2, 0, 0]}
          position={[0, -0.71, 0]}
          userData={{ isStudioHelper: true }}
          onPointerMove={(e) => {
            onPointerMove3D([e.point.x, e.point.y, e.point.z]);
          }}
        >
          <planeGeometry args={[24, 24]} />
          <meshBasicMaterial transparent opacity={0} depthWrite={false} />
        </mesh>
      ) : null}

      {/* Clean exportable scene root (excludes grid, lights rig, helpers, gizmos, cursors, pins) */}
      <group ref={exportRootRef} name="tessera_export_root">
        {glbUrl ? (
          <LoadedGlbModel
            url={glbUrl}
            shadingMode={shadingMode}
            onLoaded={() => setGlbLoadSeq((s) => s + 1)}
          />
        ) : null}

        <SceneNodeRenderer
          nodes={nodes}
          shadingMode={shadingMode}
          selectedNodeIds={selectedNodeIds}
          primarySelectedNodeId={selectedNodeId}
          editorMode={editorMode}
          editSubMode={editSubMode}
          selectedVertexIds={selectedVertexIds}
          selectedEdgeIds={selectedEdgeIds}
          selectedFaceIds={selectedFaceIds}
          onSelectNode={onSelectNode}
          onSelectEditElement={onSelectEditElement}
          onGeometryReady={() => setMeshEvalSeq((s) => s + 1)}
          hideSandboxChassis={Boolean(glbUrl)}
        />
      </group>

      {/* Collaborator cursors & selection/lock wireframe bounding boxes */}
      <CollaboratorOverlay
        remoteCursors={remoteCursors}
        nodes={nodes}
        selectedNodeIds={selectedNodeIds}
        sceneVersion={glbLoadSeq + meshEvalSeq}
      />

      {/* Spatial Annotation Pins */}
      <group userData={{ isStudioHelper: true }}>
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
              userData={{ isStudioHelper: true }}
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

      {/* Blender-Eevee-style post: SSAO grounding, gentle bloom on emissive/specular highlights, cinematic vignette.
          Kept mounted across shading changes to avoid FBO/EffectComposer reallocation churn; disabled in
          Wireframe/Normals modes where AO would be misleading. */}
      <EffectComposer enableNormalPass multisampling={4} enabled={postEffectsEnabled}>
        <SSAO
          samples={24}
          radius={0.18}
          distanceThreshold={0.55}
          distanceFalloff={0.35}
          rangeThreshold={0.012}
          rangeFalloff={0.01}
          luminanceInfluence={0.55}
          intensity={18}
          bias={0.012}
          fade={0.008}
        />
        <Bloom
          intensity={0.35}
          luminanceThreshold={1.05}
          luminanceSmoothing={0.28}
          mipmapBlur
          radius={0.72}
        />
        <Vignette eskil={false} offset={0.22} darkness={0.52} />
      </EffectComposer>
    </>
  );
}

function ViewportContextGuard({
  onContextLost,
  onContextRestored,
}: {
  onContextLost: () => void;
  onContextRestored: () => void;
}) {
  const gl = useThree((state) => state.gl);
  const registry = useSceneRegistry();

  useEffect(() => {
    const canvas = gl.domElement;
    const handleLost = (event: Event) => {
      event.preventDefault();
      invalidateRoomEnvironmentPmrem(gl);
      onContextLost();
    };
    const handleRestored = () => {
      onContextRestored();
      registry.requestRender();
    };
    canvas.addEventListener("webglcontextlost", handleLost);
    canvas.addEventListener("webglcontextrestored", handleRestored);
    return () => {
      canvas.removeEventListener("webglcontextlost", handleLost);
      canvas.removeEventListener("webglcontextrestored", handleRestored);
    };
  }, [gl, registry, onContextLost, onContextRestored]);

  return null;
}

export function StudioViewport(props: StudioViewportProps) {
  return (
    <SceneRegistryProvider>
      <StudioViewportShell {...props} />
    </SceneRegistryProvider>
  );
}

function StudioViewportShell({
  nodes,
  selectedNodeId,
  selectedNodeIds,
  shadingMode,
  activeGizmoAxis,
  activeTool = "translate",
  transformSpace = "world",
  editorMode = "object",
  editSubMode = "face",
  selectedVertexIds = [],
  selectedEdgeIds = [],
  selectedFaceIds = [],
  snapEnabled = false,
  gridSnapSize = 0.25,
  angleSnapDeg = 15,
  environment = DEFAULT_ENVIRONMENT,
  glbUrl,
  remoteCursors = [],
  followUserId = null,
  annotations = [],
  activePinId,
  showViewCube = false,
  onSelectNode,
  onSelectEditElement,
  onClearEditSelection,
  onCommitSubObjectMove,
  onSelectPin,
  onTransformNode,
  onTransformNodeFull,
  onDragStart,
  onDragEnd,
  onPointerMove3D,
  onStatsChange,
  onRegisterCameraActions,
}: StudioViewportProps) {
  const [contextLost, setContextLost] = useState(false);
  const [contextEpoch, setContextEpoch] = useState(0);
  const [viewportReady, setViewportReady] = useState(false);
  const [cameraRequest, setCameraRequest] = useState<
    | { kind: "view"; view: CameraPresetView; seq: number }
    | { kind: "focus"; seq: number }
    | null
  >(null);
  const seqRef = useRef(0);

  const handleFirstFrame = useCallback(() => {
    setViewportReady(true);
  }, []);

  const handleContextLost = useCallback(() => {
    setContextLost(true);
  }, []);

  const handleContextRestored = useCallback(() => {
    setContextLost(false);
    setContextEpoch((epoch) => epoch + 1);
  }, []);

  const effectiveSelectedIds = useMemo(
    () => selectedNodeIds ?? (selectedNodeId ? [selectedNodeId] : []),
    [selectedNodeIds, selectedNodeId]
  );

  const handleSelectNode = useCallback(
    (id: string, additive?: boolean) => {
      onSelectNode?.(id, additive);
    },
    [onSelectNode]
  );

  const handleSelectView = useCallback((view: CameraPresetView) => {
    seqRef.current += 1;
    setCameraRequest({ kind: "view", view, seq: seqRef.current });
  }, []);

  const handleFocusSelected = useCallback(() => {
    seqRef.current += 1;
    setCameraRequest({ kind: "focus", seq: seqRef.current });
  }, []);

  useEffect(() => {
    onRegisterCameraActions?.({
      focusSelected: handleFocusSelected,
      setCameraView: handleSelectView,
    });
  }, [onRegisterCameraActions, handleFocusSelected, handleSelectView]);

  return (
    <div
      className="relative h-full w-full overflow-hidden bg-[#111113]"
      data-viewport-ready={viewportReady ? "true" : "false"}
    >
      <ViewportErrorBoundary>
        <Canvas
          frameloop="demand"
          dpr={STUDIO_VIEWPORT_DPR}
          shadows
          camera={{ position: [3.9, 1.95, 4.35], fov: 40, near: 0.1, far: 120 }}
          gl={STUDIO_VIEWPORT_GL_OPTIONS}
          onPointerMissed={() => {
            if (editorMode === "edit") {
              onClearEditSelection?.();
            } else {
              onSelectNode?.("", false);
            }
          }}
        >
          <ViewportContextGuard
            onContextLost={handleContextLost}
            onContextRestored={handleContextRestored}
          />
          <SceneInner
            nodes={nodes}
            selectedNodeId={selectedNodeId}
            selectedNodeIds={effectiveSelectedIds}
            shadingMode={shadingMode}
            activeGizmoAxis={activeGizmoAxis}
            activeTool={activeTool}
            transformSpace={transformSpace}
            editorMode={editorMode}
            editSubMode={editSubMode}
            selectedVertexIds={selectedVertexIds}
            selectedEdgeIds={selectedEdgeIds}
            selectedFaceIds={selectedFaceIds}
            snapEnabled={snapEnabled}
            gridSnapSize={gridSnapSize}
            angleSnapDeg={angleSnapDeg}
            environment={environment}
            glbUrl={glbUrl}
            remoteCursors={remoteCursors}
            followUserId={followUserId}
            annotations={annotations}
            activePinId={activePinId}
            cameraRequest={cameraRequest}
            contextEpoch={contextEpoch}
            onSelectNode={handleSelectNode}
            onSelectEditElement={onSelectEditElement}
            onCommitSubObjectMove={onCommitSubObjectMove}
            onSelectPin={onSelectPin}
            onTransformNode={onTransformNode}
            onTransformNodeFull={onTransformNodeFull}
            onDragStart={onDragStart}
            onDragEnd={onDragEnd}
            onPointerMove3D={onPointerMove3D}
            onStatsChange={onStatsChange}
            onFirstFrame={handleFirstFrame}
          />
        </Canvas>
      </ViewportErrorBoundary>

      {showViewCube ? (
        <div className="pointer-events-none absolute top-3 right-3 z-20">
          <ViewCubeGizmo
            onSelectView={handleSelectView}
            onFocusSelected={handleFocusSelected}
          />
        </div>
      ) : null}

      {contextLost ? (
        <div className="absolute inset-0 z-40 flex flex-col items-center justify-center bg-[#111113]/92 p-6 text-center backdrop-blur-sm">
          <div className="text-[14px] font-semibold text-[#EDEDEC]">
            WebGL Context Lost
          </div>
          <p className="mt-1 max-w-xs text-label text-[#9898A0]">
            GPU context terputus sementara. State scene CRDT tetap aman dan akan dirender ulang begitu konteks pulih.
          </p>
          <button
            type="button"
            onClick={() => window.location.reload()}
            className="mt-4 rounded-[4px] bg-[#F2542D] px-3 py-1.5 text-label font-medium text-[#111113] hover:bg-[#D9431F]"
          >
            Reload Viewport
          </button>
        </div>
      ) : null}
    </div>
  );
}
