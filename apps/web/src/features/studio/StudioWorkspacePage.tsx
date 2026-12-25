import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Crosshair,
  Hexagon,
  Layers,
  MapPin,
  PanelLeftOpen,
  PanelRightOpen,
  Plus,
  SlidersHorizontal,
  X,
  Zap,
} from "lucide-react";
import {
  GhostButton,
  HairlineKvRow,
  PrimaryButton,
  StatusDot,
} from "../../components/ui";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import {
  useSceneDocStore,
  type SceneNodeLock,
} from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";
import { meshKernelClient } from "../../sync/meshKernelClient";
import { getVertexIdsForSelection } from "../../sync/meshKernelTs";
import { DEFAULT_PRIMITIVE_PARAMS } from "../../sync/yjsSceneBinding";
import { CommandPalette } from "./CommandPalette";
import { ContextualInspector, isSupportedPrimitiveType } from "./ContextualInspector";
import { FloatingToolDock } from "./FloatingToolDock";
import { HierarchyOutliner } from "./HierarchyOutliner";
import { useStudioShortcuts } from "./ShortcutManager";
import { StudioViewport } from "./viewport/StudioViewport";
import type { CameraPresetView } from "./viewport/ViewCubeGizmo";

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState<boolean>(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
    return window.matchMedia(query).matches;
  });

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mediaQuery = window.matchMedia(query);
    const onChange = () => setMatches(mediaQuery.matches);
    onChange();
    if (typeof mediaQuery.addEventListener === "function") {
      mediaQuery.addEventListener("change", onChange);
      return () => mediaQuery.removeEventListener("change", onChange);
    }
    mediaQuery.addListener(onChange);
    return () => mediaQuery.removeListener(onChange);
  }, [query]);

  return matches;
}

function isLockedByOther(
  lock: SceneNodeLock | null,
  currentUser: { id?: string; displayName?: string } | null
): boolean {
  if (!lock) return false;
  if (lock.holderUserId) return lock.holderUserId !== currentUser?.id;
  const me = currentUser?.displayName?.split(" ")[0] ?? "You";
  return lock.displayName !== me;
}

/**
 * Screens 02 (Desktop Studio IDE), 03 (Tablet Glass Drawer),
 * & 04 (Mobile 56%/44% Draggable Bottom Sheet + FAB).
 */
export function StudioWorkspacePage({
  forcedMode,
}: {
  forcedMode: "desktop" | "tablet" | "mobile";
}) {
  const { showToast, currentUser } = useAuthStore();
  const isCompactViewport = useMediaQuery("(max-width: 1279px)");
  const isNarrowViewport = useMediaQuery("(max-width: 1023px)");
  const {
    activeGlbUrl,
    activeGlbFileName,
    nodes,
    environment,
    selectedNodeId,
    selectedNodeIds,
    selectNode,
    setNodeTransform,
    appendMeshOp,
    acquireLockIfFree,
    stopUndoCapturing,
    sendLiveCursor,
    remoteCursors,
    rollbackBanner,
    dismissRollbackBanner,
    simulateStaleLockRollback,
  } = useSceneDocStore();
  const {
    activeTool,
    transformSpace,
    editorMode,
    editSubMode,
    selectedVertexIds,
    selectedEdgeIds,
    selectedFaceIds,
    editToolParam,
    setEditorMode,
    selectEditElement,
    clearEditSelection,
    shadingMode,
    activeGizmoAxis,
    snapEnabled,
    gridSnapSize,
    angleSnapDeg,
    followUserId,
    leftPanelOpen,
    rightPanelOpen,
    toggleLeftPanel,
    toggleRightPanel,
    assetStreamStage,
    triggerHotSwap,
    liveStats,
    lastAuditReport,
    setLiveStats,
    setActiveScreen,
  } = useViewportStore();
  const {
    scenes,
    activeSceneId,
    annotations,
    activePinId,
    setActivePinId,
    dropPin,
    releaseGates,
  } = useGovernanceStore();

  const [tabletDrawerOpen, setTabletDrawerOpen] = useState(true);
  const [tabletOutlinerOpen, setTabletOutlinerOpen] = useState(false);
  const [quickAddOpen, setQuickAddOpen] = useState(false);
  const [mobileTab, setMobileTab] = useState<"Pins" | "Budget" | "Release">("Pins");
  const [mobileSheetExpanded, setMobileSheetExpanded] = useState(false);

  const cameraActionsRef = useRef<{
    focusSelected: () => void;
    setCameraView: (view: CameraPresetView) => void;
  } | null>(null);

  const selectedNode = nodes.find((n) => n.id === selectedNodeId) ?? null;

  const guardLockedNode = (node: (typeof nodes)[number] | null | undefined): boolean => {
    const auth = useAuthStore.getState();
    if (!node || !isLockedByOther(node.lockedBy, auth.currentUser)) return false;
    auth.showToast(
      `Node "${node.name}" terkunci oleh ${node.lockedBy?.displayName ?? "pengguna lain"} — edit dinonaktifkan.`
    );
    return true;
  };

  const guardUnsupportedPrimitive = (
    node: (typeof nodes)[number] | null | undefined
  ): boolean => {
    if (!node?.primitive || isSupportedPrimitiveType(node.primitive.type)) return false;
    useAuthStore
      .getState()
      .showToast(
        `Primitive type "${String(node.primitive.type)}" tidak didukung — operasi edit dibatalkan.`
      );
    return true;
  };

  // Auto-exit Edit Mode if user switches to a non-editable node
  useEffect(() => {
    if (editorMode !== "edit") return;
    if (!selectedNode || (selectedNode.kind !== "primitive" && selectedNode.kind !== "editable_mesh")) {
      setEditorMode("object");
    }
  }, [editorMode, selectedNode, setEditorMode]);

  const handleRegisterCameraActions = useCallback(
    (actions: { focusSelected: () => void; setCameraView: (view: CameraPresetView) => void }) => {
      cameraActionsRef.current = actions;
    },
    []
  );

  const handleFocusSelected = useCallback(() => {
    cameraActionsRef.current?.focusSelected();
  }, []);

  const handleToggleQuickAdd = useCallback(() => {
    setQuickAddOpen((v) => !v);
  }, []);

  const handleToggleEditMode = useCallback(() => {
    const vp = useViewportStore.getState();
    if (vp.editorMode === "edit") {
      vp.setEditorMode("object");
      return;
    }
    const doc = useSceneDocStore.getState();
    const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
    if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) {
      showToast("Pilih node primitive atau editable_mesh untuk masuk ke Edit Mode.");
      return;
    }
    if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
    vp.setEditorMode("edit");
  }, [showToast, currentUser]);

  const handleExtrude = useCallback(
    (distance: number) => {
      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
      if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
      if (vp.selectedFaceIds.length === 0) {
        showToast("Pilih minimal 1 face (mode Face / 3) sebelum Extrude.");
        return;
      }
      doc.appendMeshOp(target.id, {
        op: "extrude_faces",
        face_ids: [...vp.selectedFaceIds],
        distance,
      });
      doc.stopUndoCapturing();
    },
    [showToast]
  );

  const handleInset = useCallback(
    (amount: number, depth = 0) => {
      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
      if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
      if (vp.selectedFaceIds.length === 0) {
        showToast("Pilih minimal 1 face (mode Face / 3) sebelum Inset.");
        return;
      }
      doc.appendMeshOp(target.id, {
        op: "inset_faces",
        face_ids: [...vp.selectedFaceIds],
        amount,
        depth,
      });
      doc.stopUndoCapturing();
    },
    [showToast]
  );

  const handleBevel = useCallback(
    (offset: number) => {
      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
      if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
      if (vp.selectedEdgeIds.length === 0) {
        showToast("Pilih minimal 1 edge (mode Edge / 2) sebelum Bevel.");
        return;
      }
      doc.appendMeshOp(target.id, {
        op: "bevel_edges",
        edge_ids: [...vp.selectedEdgeIds],
        offset,
      });
      doc.stopUndoCapturing();
    },
    [showToast]
  );

  const handleSubdivide = useCallback(
    (levels = 1, smooth = true) => {
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
      if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
      doc.appendMeshOp(target.id, {
        op: "subdivide",
        levels,
        smooth,
      });
      useViewportStore.getState().clearEditSelection();
      doc.stopUndoCapturing();
    },
    []
  );

  const handleCommitSubObjectMove = useCallback(
    (delta: [number, number, number]) => {
      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
      if (guardUnsupportedPrimitive(target) || guardLockedNode(target)) return;
      const activeIds =
        vp.editSubMode === "vertex"
          ? vp.selectedVertexIds
          : vp.editSubMode === "edge"
            ? vp.selectedEdgeIds
            : vp.selectedFaceIds;
      if (activeIds.length === 0) {
        showToast("Pilih vertex, edge, atau face terlebih dahulu.");
        return;
      }
      const baseSpec = target.primitive ?? {
        type: "box" as const,
        params: { ...DEFAULT_PRIMITIVE_PARAMS.box },
      };
      void meshKernelClient.evaluate(baseSpec, target.meshOps ?? []).then((data) => {
        const vertIds = getVertexIdsForSelection(data, vp.editSubMode, activeIds);
        if (vertIds.length === 0) return;
        appendMeshOp(target.id, {
          op: "move_vertices",
          vertex_ids: vertIds,
          delta: [
            Math.round(delta[0] * 10000) / 10000,
            Math.round(delta[1] * 10000) / 10000,
            Math.round(delta[2] * 10000) / 10000,
          ],
        });
        stopUndoCapturing();
      });
    },
    [appendMeshOp, showToast, stopUndoCapturing]
  );

  const handleQuickExtrude = useCallback(() => handleExtrude(editToolParam), [handleExtrude, editToolParam]);
  const handleQuickInset = useCallback(
    () => handleInset(Math.min(0.9, editToolParam), 0),
    [handleInset, editToolParam]
  );
  const handleQuickBevel = useCallback(
    () => handleBevel(Math.min(0.45, editToolParam)),
    [handleBevel, editToolParam]
  );
  const handleQuickSubdivide = useCallback(() => handleSubdivide(1, true), [handleSubdivide]);

  useStudioShortcuts({
    onFocusSelected: handleFocusSelected,
    onToggleQuickAdd: handleToggleQuickAdd,
    onToggleEditMode: handleToggleEditMode,
    onQuickExtrude: handleQuickExtrude,
    onQuickInset: handleQuickInset,
    onQuickBevel: handleQuickBevel,
  });

  const activeScene = scenes.find((s) => s.id === activeSceneId) ?? scenes[0];
  const gates = releaseGates();
  const passedGates = gates.filter((g) => g.passed).length;

  const effectiveTriangles =
    lastAuditReport && liveStats.triangles === 0
      ? lastAuditReport.triangle_count
      : liveStats.triangles;
  const effectiveVramMb =
    lastAuditReport && liveStats.estimatedVramMb === 0
      ? lastAuditReport.estimated_vram_mb
      : liveStats.estimatedVramMb;
  const effectiveDrawCalls =
    lastAuditReport && liveStats.drawCalls === 0
      ? lastAuditReport.draw_calls
      : liveStats.drawCalls;

  const maxTris = activeScene?.budget.max_poly_budget ?? 150000;
  const maxVram = activeScene?.budget.max_vram_mb ?? 128;
  const maxDraws = activeScene?.budget.max_draw_calls ?? 120;

  const renderRollbackBanner = () =>
    rollbackBanner ? (
      <div
        role="status"
        className="flex items-center justify-between gap-3 border-b border-[#F87171]/40 bg-[#1E1E22] px-4 py-2.5 font-telemetry text-caption text-[#F87171]"
      >
        <span className="inline-flex items-center gap-2">
          <AlertTriangle className="h-4 w-4 shrink-0" />
          <strong>{rollbackBanner.errorCode}:</strong> {rollbackBanner.message}
        </span>
        <button
          type="button"
          onClick={dismissRollbackBanner}
          aria-label="Dismiss rollback notice"
          className="text-[#9898A0] hover:text-[#EDEDEC]"
        >
          <X className="h-4 w-4" />
        </button>
      </div>
    ) : null;

  const sharedViewportProps = {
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
    glbUrl: activeGlbUrl,
    remoteCursors,
    followUserId,
    annotations,
    activePinId,
    showViewCube: forcedMode !== "mobile",
    onSelectNode: selectNode,
    onSelectEditElement: selectEditElement,
    onClearEditSelection: clearEditSelection,
    onCommitSubObjectMove: handleCommitSubObjectMove,
    onSelectPin: setActivePinId,
    onTransformNodeFull: (nodeId: string, transform: Parameters<typeof setNodeTransform>[1]) => {
      const doc = useSceneDocStore.getState();
      const targetNode = doc.nodes.find((n) => n.id === nodeId);
      if (guardLockedNode(targetNode)) return;
      setNodeTransform(nodeId, transform);
    },
    onDragStart: acquireLockIfFree,
    onDragEnd: stopUndoCapturing,
    onPointerMove3D: sendLiveCursor,
    onStatsChange: setLiveStats,
    onRegisterCameraActions: handleRegisterCameraActions,
  };

  const renderCommandPalette = () => (
    <CommandPalette
      sceneId={activeSceneId}
      onFocusSelected={handleFocusSelected}
      onToggleEditMode={handleToggleEditMode}
      onQuickExtrude={handleQuickExtrude}
      onQuickInset={handleQuickInset}
      onQuickBevel={handleQuickBevel}
      onSubdivide={handleQuickSubdivide}
    />
  );

  // ===========================================================================
  // Screen 04 — Mobile Studio Companion (`390×844` layout)
  // ===========================================================================
  if (forcedMode === "mobile") {
    return (
      <div className="flex h-full items-center justify-center bg-[#0B0B0D] p-2">
        {renderCommandPalette()}
        <div className="flex h-full max-h-[844px] w-full max-w-[390px] flex-col overflow-hidden border border-[#242429] bg-[#111113]">
          {renderRollbackBanner()}
          <div className="flex h-12 items-center justify-between border-b border-[#242429] bg-[#161619] px-3">
            <span className="text-label font-semibold text-[#EDEDEC]">
              {activeScene?.name ?? "EV-09"} &bull; main
            </span>
            <StatusDot tone="sage" label="Screen 04 Mobile" />
          </div>

          <div
            className={`relative ${mobileSheetExpanded ? "h-[34%]" : "h-[56%]"} transition-all duration-200 motion-reduce:transition-none`}
          >
            <StudioViewport {...sharedViewportProps} />
            <button
              type="button"
              onClick={() => dropPin("Field mobile pin", "MINOR")}
              aria-label="Drop Spatial Pin"
              className="absolute right-3 bottom-3 flex h-[44px] w-[44px] items-center justify-center rounded-full bg-[#F2542D] text-[#111113] shadow-lg"
            >
              <Plus className="h-5 w-5" />
            </button>
          </div>

          <div className="flex min-h-0 flex-1 flex-col rounded-t-[12px] border-t border-[#323238] bg-[#161619]">
          <button
            type="button"
            onClick={() => setMobileSheetExpanded((v) => !v)}
            aria-label={mobileSheetExpanded ? "Collapse review sheet" : "Expand review sheet"}
            aria-expanded={mobileSheetExpanded}
            className="flex h-7 w-full items-center justify-center"
          >
            <span className="h-[3px] w-10 rounded-full bg-[#323238]" />
          </button>
          <div role="tablist" aria-label="Mobile review panels" className="grid grid-cols-3 border-b border-[#242429]">
            {(["Pins", "Budget", "Release"] as const).map((tab) => (
              <button
                key={tab}
                type="button"
                role="tab"
                aria-selected={mobileTab === tab}
                onClick={() => setMobileTab(tab)}
                className={`h-12 text-label font-medium ${
                  mobileTab === tab
                    ? "border-b-2 border-[#F2542D] text-[#EDEDEC]"
                    : "text-[#9898A0]"
                }`}
              >
                {tab}
              </button>
            ))}
          </div>
          <div className="flex-1 overflow-y-auto">
            {mobileTab === "Pins" ? (
              <div className="divide-y divide-[#242429]">
                {annotations.map((p) => (
                  <div key={p.id} className="px-3 py-3.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-telemetry text-label text-[#EDEDEC]">
                        #{String(p.pin_number).padStart(2, "0")} {p.title}
                      </span>
                      <StatusDot tone={p.severity === "BLOCKER" ? "crimson" : "ochre"} />
                    </div>
                    <p className="mt-1.5 text-caption text-[#9898A0]">{p.body}</p>
                  </div>
                ))}
              </div>
            ) : mobileTab === "Budget" ? (
                <div>
                  <HairlineKvRow
                    label="Triangles"
                    value={`${effectiveTriangles.toLocaleString()} / ${maxTris.toLocaleString()}`}
                    progressPct={Math.min(100, (effectiveTriangles / maxTris) * 100)}
                  />
                  <HairlineKvRow
                    label="VRAM"
                    value={`${effectiveVramMb.toFixed(2)} / ${maxVram} MB`}
                    progressPct={Math.min(100, (effectiveVramMb / maxVram) * 100)}
                  />
                  <HairlineKvRow
                    label="Draw Calls"
                    value={`${effectiveDrawCalls} / ${maxDraws}`}
                    progressPct={Math.min(100, (effectiveDrawCalls / maxDraws) * 100)}
                  />
                </div>
              ) : (
                <div className="space-y-3 p-4">
                  <div className="font-telemetry text-label text-[#EDEDEC]">
                    Release Gate Readiness: {passedGates}/6
                  </div>
                  <PrimaryButton
                    className="h-11 w-full"
                    onClick={() => setActiveScreen("13_release_signoff")}
                  >
                    Open release sign-off
                  </PrimaryButton>
                </div>
              )}
            </div>
          </div>
        </div>
      </div>
    );
  }

  // ===========================================================================
  // Screen 03 — Tablet Field Review (`1024×768` Full Viewport + Glass Drawer)
  // ===========================================================================
  if (forcedMode === "tablet") {
    return (
      <div className="relative flex h-full flex-col overflow-hidden bg-[#111113]">
        {renderCommandPalette()}
        {renderRollbackBanner()}
        <div className="relative min-h-0 flex-1">
          <StudioViewport {...sharedViewportProps} />

          {tabletOutlinerOpen ? (
            <aside
              id="tablet-outliner-drawer"
              aria-label="Scene outliner"
              className="absolute top-4 left-4 bottom-20 z-20 w-[300px] overflow-hidden rounded-[6px] border border-[#323238] bg-[#161619]/95 shadow-2xl backdrop-blur-md"
            >
              <HierarchyOutliner />
            </aside>
          ) : null}

          {tabletDrawerOpen ? (
            <aside
              id="tablet-inspector-drawer"
              aria-label="Contextual inspector"
              className="absolute top-4 right-4 bottom-20 z-20 w-[340px] overflow-hidden rounded-[6px] border border-[#323238] bg-[#161619]/90 backdrop-blur-md"
            >
              <ContextualInspector
                compact
                onToggleEditMode={handleToggleEditMode}
                onExtrude={handleExtrude}
                onInset={handleInset}
                onBevel={handleBevel}
                onSubdivide={handleSubdivide}
                onMoveSelection={handleCommitSubObjectMove}
              />
            </aside>
          ) : null}

          <div
            role="toolbar"
            aria-label="Tablet review controls"
            className="absolute bottom-4 left-1/2 z-20 flex h-14 -translate-x-1/2 items-center gap-2 rounded-[8px] border border-[#323238] bg-[#1A1A1E]/90 px-3 backdrop-blur-md"
          >
            <GhostButton
              onClick={() => setTabletOutlinerOpen((v) => !v)}
              className="h-10"
              active={tabletOutlinerOpen}
              aria-expanded={tabletOutlinerOpen}
              aria-controls="tablet-outliner-drawer"
            >
              <PanelLeftOpen className="h-4 w-4" />
              {tabletOutlinerOpen ? "Hide outliner" : "Outliner"}
            </GhostButton>
            <GhostButton
              onClick={() => setTabletDrawerOpen((v) => !v)}
              className="h-10"
              active={tabletDrawerOpen}
              aria-expanded={tabletDrawerOpen}
              aria-controls="tablet-inspector-drawer"
            >
              <SlidersHorizontal className="h-4 w-4" />
              {tabletDrawerOpen ? "Hide inspector" : "Inspector"}
            </GhostButton>
            <GhostButton onClick={triggerHotSwap} className="h-10">
              <Zap className="h-4 w-4 text-[#34D399]" />
              Hot-swap
            </GhostButton>
            <PrimaryButton
              onClick={() => dropPin("Tablet field pin", "INFO")}
              className="h-10"
            >
              <MapPin className="h-4 w-4" />
              Drop pin
            </PrimaryButton>
          </div>
        </div>
      </div>
    );
  }

  // ===========================================================================
  // Screen 02 — Desktop 3D Studio IDE (Collapsible 248px + Canvas + 304px)
  // ===========================================================================
  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      {renderCommandPalette()}
      {renderRollbackBanner()}
      <div className="relative flex min-h-0 flex-1">
        {leftPanelOpen ? (
          <aside
            id="studio-outliner-panel"
            aria-label="Scene outliner"
            className={
              isNarrowViewport
                ? "absolute top-0 bottom-0 left-0 z-30 w-[288px] border-r border-[#242429] bg-[#161619] shadow-2xl"
                : "w-[288px] shrink-0 border-r border-[#242429]"
            }
          >
            <HierarchyOutliner onQuickAdd={() => setQuickAddOpen(true)} />
          </aside>
        ) : null}

        <main className="relative min-w-0 flex-1 bg-[#111113]">
          <StudioViewport {...sharedViewportProps} />

          {/* Top-Left Panel Expand / Edit Pill / Live Stream Badge / Rollback Test */}
          <div className="pointer-events-none absolute top-4 left-4 z-20 flex flex-wrap items-center gap-2.5">
            {!leftPanelOpen ? (
              <button
                type="button"
                title="Open Outliner ([)"
                aria-label="Open outliner"
                aria-expanded={false}
                aria-controls="studio-outliner-panel"
                onClick={toggleLeftPanel}
                className="pointer-events-auto inline-flex h-9 items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-3 text-label text-[#EDEDEC] backdrop-blur-sm hover:border-[#F2542D]"
              >
                <PanelLeftOpen className="h-4 w-4 text-[#F2542D]" />
                Outliner
              </button>
            ) : null}

            {editorMode === "edit" ? (
              <button
                type="button"
                onClick={handleToggleEditMode}
                title="Exit edit mode (Tab)"
                className="pointer-events-auto inline-flex h-9 items-center gap-2 rounded-[4px] bg-[#F2542D] px-3 text-label font-semibold text-[#111113] shadow-lg"
              >
                <Hexagon className="h-4 w-4" />
                Edit · {editSubMode.charAt(0).toUpperCase() + editSubMode.slice(1)}
              </button>
            ) : null}

            <div className="pointer-events-auto inline-flex h-9 max-w-[260px] items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-3 backdrop-blur-sm">
              <Layers className="h-4 w-4 shrink-0 text-[#9898A0]" />
              <StatusDot
                tone={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "sage" : "ochre"}
                label={
                  activeGlbFileName
                    ? activeGlbFileName
                    : assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
                      ? "Meshopt + KTX2"
                      : `${liveStats.triangles.toLocaleString()} tris • ${liveStats.meshes} meshes`
                }
              />
            </div>

            <GhostButton
              onClick={simulateStaleLockRollback}
              className="pointer-events-auto bg-[#161619]/90 backdrop-blur-sm"
              title="Simulate a stale lock and selective rollback"
            >
              <Crosshair className="h-4 w-4" />
              Simulate rollback
            </GhostButton>
          </div>

          {!rightPanelOpen ? (
            <button
              type="button"
              title="Open Inspector (])"
              aria-label="Open inspector"
              aria-expanded={false}
              aria-controls="studio-inspector-panel"
              onClick={toggleRightPanel}
              className="absolute right-4 bottom-24 z-20 inline-flex h-9 items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-3 text-label text-[#EDEDEC] backdrop-blur-sm hover:border-[#F2542D]"
            >
              <PanelRightOpen className="h-4 w-4 text-[#F2542D]" />
              Inspector
            </button>
          ) : null}

          <FloatingToolDock
            quickAddOpen={quickAddOpen}
            onQuickAddOpenChange={setQuickAddOpen}
            onDropPin={() => dropPin("Raycast pin #" + (annotations.length + 1), "MINOR")}
            onToggleEditMode={handleToggleEditMode}
            onQuickExtrude={handleQuickExtrude}
            onQuickInset={handleQuickInset}
            onQuickBevel={handleQuickBevel}
            onSubdivide={handleQuickSubdivide}
          />
        </main>

        {rightPanelOpen ? (
          <aside
            id="studio-inspector-panel"
            aria-label="Contextual inspector"
            className={
              isCompactViewport
                ? "absolute top-4 right-4 bottom-20 z-30 w-[340px] overflow-hidden rounded-[6px] border border-[#323238] bg-[#161619]/95 shadow-2xl backdrop-blur-md"
                : "w-[344px] shrink-0 border-l border-[#242429]"
            }
          >
            <ContextualInspector
              compact={isCompactViewport}
              onToggleEditMode={handleToggleEditMode}
              onExtrude={handleExtrude}
              onInset={handleInset}
              onBevel={handleBevel}
              onSubdivide={handleSubdivide}
              onMoveSelection={handleCommitSubObjectMove}
            />
            {isCompactViewport ? (
              <button
                type="button"
                onClick={toggleRightPanel}
                aria-label="Close inspector"
                title="Close inspector (])"
                className="absolute top-2 right-2 z-10 flex h-8 w-8 items-center justify-center rounded-[4px] bg-[#111113] text-[#9898A0] hover:text-[#EDEDEC]"
              >
                <X className="h-4 w-4" />
              </button>
            ) : null}
          </aside>
        ) : null}
      </div>
    </div>
  );
}
