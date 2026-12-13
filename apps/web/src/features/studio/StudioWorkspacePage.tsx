import { useState } from "react";
import {
  AlertTriangle,
  Crosshair,
  Layers,
  Lock,
  MapPin,
  Move3d,
  Plus,
  SlidersHorizontal,
  X,
  Zap,
} from "lucide-react";
import {
  GhostButton,
  HairlineKvRow,
  PrimaryButton,
  SectionHeader,
  StatusDot,
} from "../../components/ui";
import {
  useStudioStore,
  type CameraMode,
  type ShadingMode,
} from "../../store/useStudioStore";
import { ViewportCanvas } from "./ViewportCanvas";

const SHADING_MODES: ShadingMode[] = ["Lit PBR", "Wireframe", "Normals", "LOD0", "LOD1", "LOD2"];

/**
 * Screens 02 (Desktop 1440px Studio IDE), 03 (Tablet 1024px Glass Drawer),
 * & 04 (Mobile 390px 56%/44% Draggable Bottom Sheet + FAB).
 */
export function StudioWorkspacePage({
  forcedMode,
}: {
  forcedMode: "desktop" | "tablet" | "mobile";
}) {
  const {
    scenes,
    activeSceneId,
    activeGlbUrl,
    activeGlbFileName,
    nodes,
    selectedNodeId,
    selectNode,
    toggleNodeLock,
    updateNodePosition,
    setNodePosition,
    sendLiveCursor,
    shadingMode,
    setShadingMode,
    cameraMode,
    setCameraMode,
    activeGizmoAxis,
    setActiveGizmoAxis,
    assetStreamStage,
    triggerHotSwap,
    remoteCursors,
    annotations,
    activePinId,
    setActivePinId,
    dropPin,
    resolvePin,
    rollbackBanner,
    dismissRollbackBanner,
    simulateStaleLockRollback,
    releaseGates,
    setActiveScreen,
  } = useStudioStore();

  const [tabletDrawerOpen, setTabletDrawerOpen] = useState(true);
  const [mobileTab, setMobileTab] = useState<"Pins" | "Budget" | "Release">("Pins");
  const [mobileSheetExpanded, setMobileSheetExpanded] = useState(false);

  const activeScene = scenes.find((s) => s.id === activeSceneId) ?? scenes[0];
  const selectedNode = nodes.find((n) => n.id === selectedNodeId) ?? nodes[0];
  const gates = releaseGates();
  const passedGates = gates.filter((g) => g.passed).length;

  const renderOutliner = () => (
    <div className="flex h-full flex-col bg-[#161619]">
      <SectionHeader
        title="Scene Outliner"
        right={<span className="font-telemetry text-[10px] text-[#5C5C64]">{nodes.length} nodes</span>}
      />
      <div className="flex-1 overflow-y-auto py-1">
        {nodes.map((node) => {
          const isSelected = node.id === selectedNodeId;
          return (
            <button
              key={node.id}
              type="button"
              onClick={() => selectNode(node.id)}
              style={{ paddingLeft: `${12 + node.depth * 12}px` }}
              className={`flex h-[34px] w-full items-center justify-between pr-2.5 text-left text-[12px] transition-colors ${
                isSelected
                  ? "bg-[#1E1E22] text-[#EDEDEC]"
                  : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              }`}
            >
              <span className="truncate font-telemetry text-[12px]">{node.name}</span>
              {node.lockedBy ? (
                <span
                  className="ml-2 inline-flex shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 font-telemetry text-[10px]"
                  style={{ color: node.lockedBy.color }}
                >
                  <Lock className="h-2.5 w-2.5" />
                  {node.lockedBy.displayName} &bull; #{node.lockedBy.fencingToken}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>

      {/* Collaborator Raycast Cursor Telemetry */}
      <div className="border-t border-[#242429] p-3">
        <div className="mb-1.5 font-telemetry text-[10px] text-[#5C5C64] uppercase">
          Live Raycast Cursors (60 Hz)
        </div>
        <div className="space-y-1 font-telemetry text-[11px]">
          {remoteCursors.map((c) => (
            <div key={c.userId} className="flex items-center justify-between text-[#9898A0]">
              <span style={{ color: c.color }}>{c.displayName}</span>
              <span>
                [{c.position.map((v) => v.toFixed(1)).join(", ")}]
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );

  const renderInspector = () => (
    <div className="flex h-full flex-col overflow-y-auto bg-[#161619]">
      <SectionHeader
        title="Transform Gizmo & Telemetry"
        right={<Move3d className="h-3.5 w-3.5 text-[#F2542D]" />}
      />

      {/* Selected Node Gizmo Axis Controls */}
      {selectedNode ? (
        <div className="border-b border-[#242429] p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="truncate font-telemetry text-[12px] text-[#EDEDEC]">
              {selectedNode.name}
            </span>
            <button
              type="button"
              onClick={() => toggleNodeLock(selectedNode.id)}
              className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-0.5 font-telemetry text-[10px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              <Lock className="h-2.5 w-2.5 text-[#F2542D]" />
              {selectedNode.lockedBy ? `Locked (${selectedNode.lockedBy.displayName})` : "Acquire Lock"}
            </button>
          </div>
          <div className="mt-2 grid grid-cols-3 gap-1.5">
            {(["X", "Y", "Z"] as const).map((axis, idx) => (
              <div
                key={axis}
                className={`rounded-[4px] border p-1.5 ${
                  activeGizmoAxis === axis
                    ? "border-[#F2542D] bg-[#1E1E22]"
                    : "border-[#242429] bg-[#111113]"
                }`}
              >
                <button
                  type="button"
                  onClick={() => setActiveGizmoAxis(axis)}
                  className="flex w-full items-center justify-between font-telemetry text-[10px] text-[#9898A0]"
                >
                  <span>{axis}</span>
                  <span className="text-[#EDEDEC]">
                    {(selectedNode.position[idx] ?? 0).toFixed(2)}
                  </span>
                </button>
                <div className="mt-1 flex gap-1">
                  <button
                    type="button"
                    onClick={() => updateNodePosition(selectedNode.id, axis, -0.1)}
                    className="flex-1 rounded-[2px] bg-[#161619] py-0.5 font-telemetry text-[10px] text-[#9898A0] hover:text-[#EDEDEC]"
                  >
                    -
                  </button>
                  <button
                    type="button"
                    onClick={() => updateNodePosition(selectedNode.id, axis, 0.1)}
                    className="flex-1 rounded-[2px] bg-[#161619] py-0.5 font-telemetry text-[10px] text-[#9898A0] hover:text-[#EDEDEC]"
                  >
                    +
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : null}

      {/* Hairline Key-Value Telemetry */}
      <SectionHeader
        title="Technical Budget"
        right={
          <button
            type="button"
            onClick={triggerHotSwap}
            className="font-telemetry text-[10px] text-[#34D399] hover:underline"
          >
            {assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "MESHOPT/KTX2" : "Hot-Swap"}
          </button>
        }
      />
      <HairlineKvRow
        label="Triangles"
        value={`118,400 / ${(activeScene?.budget.max_poly_budget ?? 150000).toLocaleString()}`}
        progressPct={Math.min(100, (118400 / (activeScene?.budget.max_poly_budget ?? 150000)) * 100)}
      />
      <HairlineKvRow
        label="Estimated VRAM"
        value={`94.2 / ${activeScene?.budget.max_vram_mb ?? 128} MB`}
        progressPct={Math.min(100, (94.2 / (activeScene?.budget.max_vram_mb ?? 128)) * 100)}
      />
      <HairlineKvRow
        label="Draw Calls"
        value={`84 / ${activeScene?.budget.max_draw_calls ?? 120}`}
        progressPct={Math.min(100, (84 / (activeScene?.budget.max_draw_calls ?? 120)) * 100)}
      />
      <HairlineKvRow
        label="Asset Stream"
        value={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "MESHOPT + KTX2" : "Raw GLB Fallback"}
        tone={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "sage" : "ochre"}
      />

      {/* Spatial Annotations */}
      <SectionHeader
        title={`Spatial Pins (${annotations.length})`}
        right={
          <button
            type="button"
            onClick={() => dropPin("Surface normal inspection", "MINOR")}
            className="font-telemetry text-[10px] text-[#F2542D] hover:underline"
          >
            + Drop Pin
          </button>
        }
      />
      <div className="divide-y divide-[#242429]">
        {annotations.map((pin) => {
          const active = pin.id === activePinId;
          return (
            <div
              key={pin.id}
              onClick={() => setActivePinId(pin.id)}
              className={`cursor-pointer px-3 py-2.5 transition-colors ${
                active ? "bg-[#1E1E22]" : "hover:bg-[#1E1E22]"
              }`}
            >
              <div className="flex items-center justify-between gap-2">
                <span className="font-telemetry text-[11px] text-[#EDEDEC]">
                  #{String(pin.pin_number).padStart(2, "0")} {pin.title}
                </span>
                <StatusDot
                  tone={
                    pin.status === "RESOLVED"
                      ? "sage"
                      : pin.severity === "BLOCKER"
                        ? "crimson"
                        : "ochre"
                  }
                  label={pin.status === "RESOLVED" ? "RESOLVED" : pin.severity}
                />
              </div>
              <p className="mt-1 text-[11px] text-[#9898A0]">{pin.body}</p>
              {pin.status !== "RESOLVED" ? (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    resolvePin(pin.id, "RESOLVED");
                  }}
                  className="mt-1.5 font-telemetry text-[10px] text-[#34D399] hover:underline"
                >
                  Mark Resolved
                </button>
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );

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

  const renderFloatingHud = () => (
    <div className="absolute bottom-4 left-1/2 z-20 flex h-[40px] -translate-x-1/2 items-center gap-1.5 rounded-[6px] border border-[#323238] bg-[#1E1E22]/85 px-2 backdrop-blur-md">
      {(["Orbit", "Fly"] as CameraMode[]).map((cm) => (
        <button
          key={cm}
          type="button"
          onClick={() => setCameraMode(cm)}
          className={`rounded-[4px] px-2 py-1 font-telemetry text-[11px] ${
            cameraMode === cm ? "bg-[#111113] text-[#EDEDEC]" : "text-[#9898A0]"
          }`}
        >
          {cm}
        </button>
      ))}
      <span className="mx-0.5 h-4 w-[1px] bg-[#242429]" />
      {SHADING_MODES.map((sm) => (
        <button
          key={sm}
          type="button"
          onClick={() => setShadingMode(sm)}
          className={`hidden rounded-[4px] px-2 py-1 font-telemetry text-[11px] sm:inline-block ${
            shadingMode === sm
              ? "border-b border-[#F2542D] text-[#EDEDEC]"
              : "text-[#9898A0] hover:text-[#EDEDEC]"
          }`}
        >
          {sm}
        </button>
      ))}
      <span className="mx-0.5 h-4 w-[1px] bg-[#242429]" />
      <PrimaryButton
        onClick={() => dropPin("Raycast pin #" + (annotations.length + 1), "MINOR")}
        className="h-[28px] px-2.5 text-[11px]"
      >
        <MapPin className="h-3 w-3" />
        Drop Pin
      </PrimaryButton>
    </div>
  );

  // ===========================================================================
  // Screen 04 — Mobile Studio Companion (`390×844` layout)
  // ===========================================================================
  if (forcedMode === "mobile") {
    return (
      <div className="flex h-full items-center justify-center bg-[#0B0B0D] p-2">
        <div className="flex h-full max-h-[844px] w-full max-w-[390px] flex-col overflow-hidden border border-[#242429] bg-[#111113]">
          {renderRollbackBanner()}
          <div className="flex h-[44px] items-center justify-between border-b border-[#242429] bg-[#161619] px-3">
            <span className="text-[12px] font-semibold text-[#EDEDEC]">EV-09 • main</span>
            <StatusDot tone="sage" label="Screen 04 Mobile" />
          </div>

          {/* 56% Unobstructed 3D Viewport + FAB `+` */}
          <div className={`relative ${mobileSheetExpanded ? "h-[34%]" : "h-[56%]"} transition-all duration-200`}>
            <ViewportCanvas
              nodes={nodes}
              selectedNodeId={selectedNodeId}
              shadingMode={shadingMode}
              activeGizmoAxis={activeGizmoAxis}
              glbUrl={activeGlbUrl}
              remoteCursors={remoteCursors}
              annotations={annotations}
              activePinId={activePinId}
              onSelectPin={setActivePinId}
              onTransformNode={setNodePosition}
              onPointerMove3D={sendLiveCursor}
              hotSwapped={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"}
            />
            <button
              type="button"
              onClick={() => dropPin("Field mobile pin", "MINOR")}
              aria-label="Drop Spatial Pin"
              className="absolute right-3 bottom-3 flex h-[44px] w-[44px] items-center justify-center rounded-full bg-[#F2542D] text-[#111113] shadow-lg"
            >
              <Plus className="h-5 w-5" />
            </button>
          </div>

          {/* 44% Draggable Bottom Sheet */}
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
                  <HairlineKvRow label="Triangles" value="118,400 / 150,000" progressPct={78.9} />
                  <HairlineKvRow label="VRAM" value="94.2 / 128 MB" progressPct={73.6} />
                  <HairlineKvRow label="Draw Calls" value="84 / 120" progressPct={70} />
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
        {renderRollbackBanner()}
        <div className="relative min-h-0 flex-1">
          <ViewportCanvas
            nodes={nodes}
            selectedNodeId={selectedNodeId}
            shadingMode={shadingMode}
            activeGizmoAxis={activeGizmoAxis}
            glbUrl={activeGlbUrl}
            remoteCursors={remoteCursors}
            annotations={annotations}
            activePinId={activePinId}
            onSelectPin={setActivePinId}
            onTransformNode={setNodePosition}
            onPointerMove3D={sendLiveCursor}
            hotSwapped={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"}
          />

          {/* Slide-Over Glass Inspector Drawer (300px) */}
          {tabletDrawerOpen ? (
            <aside className="absolute top-3 right-3 bottom-16 z-20 w-[300px] overflow-hidden rounded-[6px] border border-[#323238] bg-[#161619]/88 backdrop-blur-md">
              {renderInspector()}
            </aside>
          ) : null}

          {/* Touch-Spaced Bottom Studio Dock */}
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
  // Screen 02 — Desktop 3D Studio IDE (`1440×900`: 248px Outliner + Canvas + 320px Inspector)
  // ===========================================================================
  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      {renderRollbackBanner()}
      <div className="flex min-h-0 flex-1">
        <aside className="hidden w-[248px] shrink-0 border-r border-[#242429] lg:block">
          {renderOutliner()}
        </aside>

        <main className="relative min-w-0 flex-1 bg-[#111113]">
          <ViewportCanvas
            nodes={nodes}
            selectedNodeId={selectedNodeId}
            shadingMode={shadingMode}
            activeGizmoAxis={activeGizmoAxis}
            glbUrl={activeGlbUrl}
            remoteCursors={remoteCursors}
            annotations={annotations}
            activePinId={activePinId}
            onSelectPin={setActivePinId}
            onTransformNode={setNodePosition}
            onPointerMove3D={sendLiveCursor}
            hotSwapped={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"}
          />

          {/* Top-Left Live Asset Stream & Stale-Lock Test Overlay */}
          <div className="absolute top-3 left-3 z-20 flex flex-wrap items-center gap-2">
            <div className="inline-flex items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2.5 py-1 font-telemetry text-[11px] backdrop-blur-sm">
              <Layers className="h-3 w-3 text-[#9898A0]" />
              <StatusDot
                tone={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "sage" : "ochre"}
                label={
                  activeGlbFileName
                    ? `GLB LOADED: ${activeGlbFileName}`
                    : assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
                      ? "MESHOPT / KTX2 HOT-SWAPPED"
                      : "RAW GLB FALLBACK"
                }
              />
            </div>
            <GhostButton
              onClick={simulateStaleLockRollback}
              className="bg-[#161619]/90 text-[11px] backdrop-blur-sm"
            >
              <Crosshair className="h-3 w-3" />
              Test Selective Rollback
            </GhostButton>
          </div>

          {renderFloatingHud()}
        </main>

        <aside className="hidden w-[320px] shrink-0 border-l border-[#242429] xl:block">
          {renderInspector()}
        </aside>
      </div>
    </div>
  );
}
