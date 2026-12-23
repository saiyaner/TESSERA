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
import { useSceneDocStore } from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";
import { meshKernelClient } from "../../sync/meshKernelClient";
import { getVertexIdsForSelection } from "../../sync/meshKernelTs";
import { DEFAULT_PRIMITIVE_PARAMS } from "../../sync/yjsSceneBinding";
import { CommandPalette } from "./CommandPalette";
import { ContextualInspector } from "./ContextualInspector";
import { FloatingToolDock } from "./FloatingToolDock";
import { HierarchyOutliner } from "./HierarchyOutliner";
import { useStudioShortcuts } from "./ShortcutManager";
import { StudioViewport } from "./viewport/StudioViewport";
import type { CameraPresetView } from "./viewport/ViewCubeGizmo";

/**
 * Screens 02 (Desktop Studio IDE), 03 (Tablet Glass Drawer),
 * & 04 (Mobile 56%/44% Draggable Bottom Sheet + FAB).
 */
export function StudioWorkspacePage({
  forcedMode,
}: {
  forcedMode: "desktop" | "tablet" | "mobile";
}) {
  const { showToast } = useAuthStore();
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
  const [quickAddOpen, setQuickAddOpen] = useState(false);
  const [mobileTab, setMobileTab] = useState<"Pins" | "Budget" | "Release">("Pins");
  const [mobileSheetExpanded, setMobileSheetExpanded] = useState(false);

  const cameraActionsRef = useRef<{
    focusSelected: () => void;
    setCameraView: (view: CameraPresetView) => void;
  } | null>(null);

  const selectedNode = nodes.find((n) => n.id === selectedNodeId) ?? null;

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
    vp.setEditorMode("edit");
  }, [showToast]);

  const handleExtrude = useCallback(
    (distance: number) => {
      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const target = doc.nodes.find((n) => n.id === doc.selectedNodeId);
      if (!target || (target.kind !== "primitive" && target.kind !== "editable_mesh")) return;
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
      <div className="flex items-center justify-between gap-3 border-b border-[#F87171]/40 bg-[#1E1E22] px-3 py-2 font-telemetry text-[11px] text-[#F87171]">
        <span className="inline-flex items-center gap-2">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <strong>{rollbackBanner.errorCode}:</strong> {rollbackBanner.message}
        </span>
        <button
          type="button"
          onClick={dismissRollbackBanner}
          className="text-[#9898A0] hover:text-[#EDEDEC]"
        >
          <X className="h-3.5 w-3.5" />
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
    onTransformNodeFull: setNodeTransform,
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
          <div className="flex h-[44px] items-center justify-between border-b border-[#242429] bg-[#161619] px-3">
            <span className="text-[12px] font-semibold text-[#EDEDEC]">
              {activeScene?.name ?? "EV-09"} &bull; main
            </span>
            <StatusDot tone="sage" label="Screen 04 Mobile" />
          </div>

          <div
            className={`relative ${mobileSheetExpanded ? "h-[34%]" : "h-[56%]"} transition-all duration-200`}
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
              className="flex h-[24px] w-full items-center justify-center"
            >
              <span className="h-[3px] w-10 rounded-full bg-[#323238]" />
            </button>
            <div className="grid grid-cols-3 border-b border-[#242429]">
              {(["Pins", "Budget", "Release"] as const).map((tab) => (
                <button
                  key={tab}
                  type="button"
                  onClick={() => setMobileTab(tab)}
                  className={`h-[44px] text-[12px] font-medium ${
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
                    <div key={p.id} className="px-3 py-3">
                      <div className="flex items-center justify-between">
                        <span className="font-telemetry text-[12px] text-[#EDEDEC]">
                          #{String(p.pin_number).padStart(2, "0")} {p.title}
                        </span>
                        <StatusDot tone={p.severity === "BLOCKER" ? "crimson" : "ochre"} />
                      </div>
                      <p className="mt-1 text-[12px] text-[#9898A0]">{p.body}</p>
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
                <div className="space-y-2 p-3">
                  <div className="font-telemetry text-[12px] text-[#EDEDEC]">
                    Release Gate Readiness: {passedGates}/6
                  </div>
                  <PrimaryButton
                    className="h-[44px] w-full"
                    onClick={() => setActiveScreen("13_release_signoff")}
                  >
                    Open 6-Gate Release Sign-Off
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

          {tabletDrawerOpen ? (
            <aside className="absolute top-3 right-3 bottom-16 z-20 w-[304px] overflow-hidden rounded-[6px] border border-[#323238] bg-[#161619]/90 backdrop-blur-md">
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

          <div className="absolute bottom-3 left-1/2 z-20 flex h-[46px] -translate-x-1/2 items-center gap-2 rounded-[6px] border border-[#323238] bg-[#1A1A1E]/90 px-3 backdrop-blur-md">
            <span className="font-telemetry text-[11px] text-[#5C5C64]">Screen 03 Tablet</span>
            <GhostButton onClick={() => setTabletDrawerOpen((v) => !v)} className="h-[34px]">
              <SlidersHorizontal className="h-3.5 w-3.5" />
              {tabletDrawerOpen ? "Hide Drawer" : "Inspector"}
            </GhostButton>
            <GhostButton onClick={triggerHotSwap} className="h-[34px]">
              <Zap className="h-3.5 w-3.5 text-[#34D399]" />
              Hot-Swap
            </GhostButton>
            <PrimaryButton
              onClick={() => dropPin("Tablet field pin", "INFO")}
              className="h-[34px]"
            >
              <MapPin className="h-3.5 w-3.5" />
              Drop Pin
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
      <div className="flex min-h-0 flex-1">
        {leftPanelOpen ? (
          <aside className="hidden w-[248px] shrink-0 border-r border-[#242429] lg:block">
            <HierarchyOutliner onQuickAdd={() => setQuickAddOpen(true)} />
          </aside>
        ) : null}

        <main className="relative min-w-0 flex-1 bg-[#111113]">
          <StudioViewport {...sharedViewportProps} />

          {/* Top-Left Panel Expand / Edit Pill / Live Stream Badge / Rollback Test */}
          <div className="pointer-events-none absolute top-3 left-3 z-20 flex flex-wrap items-center gap-2">
            {!leftPanelOpen ? (
              <button
                type="button"
                title="Open Outliner ([)"
                onClick={toggleLeftPanel}
                className="pointer-events-auto inline-flex h-[28px] items-center gap-1 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2 font-telemetry text-[10px] text-[#EDEDEC] backdrop-blur-sm hover:border-[#F2542D]"
              >
                <PanelLeftOpen className="h-3.5 w-3.5 text-[#F2542D]" />
                Outliner
              </button>
            ) : null}

            {editorMode === "edit" ? (
              <button
                type="button"
                onClick={handleToggleEditMode}
                className="pointer-events-auto inline-flex items-center gap-1.5 rounded-[4px] bg-[#F2542D] px-2.5 py-1 font-telemetry text-[11px] font-semibold text-[#111113] shadow-lg"
              >
                <Hexagon className="h-3 w-3" />
                EDIT MODE &bull; {editSubMode.charAt(0).toUpperCase() + editSubMode.slice(1)} (Tab to exit)
              </button>
            ) : null}

            <div className="pointer-events-auto inline-flex items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2.5 py-1 font-telemetry text-[11px] backdrop-blur-sm">
              <Layers className="h-3 w-3 text-[#9898A0]" />
              <StatusDot
                tone={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "sage" : "ochre"}
                label={
                  activeGlbFileName
                    ? `GLB LOADED: ${activeGlbFileName}`
                    : assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
                      ? "MESHOPT / KTX2 HOT-SWAPPED"
                      : `${liveStats.triangles.toLocaleString()} tris • ${liveStats.meshes} meshes`
                }
              />
            </div>

            <GhostButton
              onClick={simulateStaleLockRollback}
              className="pointer-events-auto bg-[#161619]/90 text-[11px] backdrop-blur-sm"
            >
              <Crosshair className="h-3 w-3" />
              Test Selective Rollback
            </GhostButton>
          </div>

          {!rightPanelOpen ? (
            <button
              type="button"
              title="Open Inspector (])"
              onClick={toggleRightPanel}
              className="absolute right-3 bottom-20 z-20 inline-flex h-[28px] items-center gap-1 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2 font-telemetry text-[10px] text-[#EDEDEC] backdrop-blur-sm hover:border-[#F2542D]"
            >
              <PanelRightOpen className="h-3.5 w-3.5 text-[#F2542D]" />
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
          <aside className="hidden w-[304px] shrink-0 border-l border-[#242429] xl:block">
            <ContextualInspector
              onToggleEditMode={handleToggleEditMode}
              onExtrude={handleExtrude}
              onInset={handleInset}
              onBevel={handleBevel}
              onSubdivide={handleSubdivide}
              onMoveSelection={handleCommitSubObjectMove}
            />
          </aside>
        ) : null}
      </div>
    </div>
  );
}
