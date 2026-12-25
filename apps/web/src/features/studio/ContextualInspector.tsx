import { useRef, useState } from "react";
import {
  Copy,
  Eye,
  EyeOff,
  Hexagon,
  Link2,
  Lock,
  PanelRightClose,
  RotateCcw,
  Trash2,
  Unlink2,
} from "lucide-react";
import { HairlineKvRow, SectionHeader, StatusDot } from "../../components/ui";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import { useSceneDocStore } from "../../store/useSceneDocStore";
import { useViewportStore, type EditSubMode } from "../../store/useViewportStore";
import type {
  CsgSpec,
  LightSpec,
  PrimitiveType,
  SceneEnvironmentData,
  Transform9,
} from "../../sync/yjsSceneBinding";
import { MATERIAL_PRESETS } from "./viewport/SceneRegistry";

const RAD_TO_DEG = 180 / Math.PI;
const DEG_TO_RAD = Math.PI / 180;

const PRIMITIVE_PARAM_DEFS: Record<
  PrimitiveType,
  Array<{ key: string; label: string; min: number; max: number; step: number }>
> = {
  box: [
    { key: "width", label: "Width", min: 0.1, max: 6, step: 0.05 },
    { key: "height", label: "Height", min: 0.1, max: 6, step: 0.05 },
    { key: "depth", label: "Depth", min: 0.1, max: 6, step: 0.05 },
    { key: "bevel", label: "Bevel", min: 0, max: 0.25, step: 0.01 },
  ],
  sphere: [
    { key: "radius", label: "Radius", min: 0.1, max: 4, step: 0.05 },
    { key: "widthSegments", label: "Segments", min: 8, max: 64, step: 2 },
  ],
  cylinder: [
    { key: "radiusTop", label: "Radius Top", min: 0.01, max: 3, step: 0.05 },
    { key: "radiusBottom", label: "Radius Bot", min: 0.01, max: 3, step: 0.05 },
    { key: "height", label: "Height", min: 0.1, max: 6, step: 0.05 },
    { key: "radialSegments", label: "Segments", min: 6, max: 64, step: 2 },
  ],
  cone: [
    { key: "radius", label: "Radius", min: 0.1, max: 3, step: 0.05 },
    { key: "height", label: "Height", min: 0.1, max: 6, step: 0.05 },
    { key: "radialSegments", label: "Segments", min: 6, max: 64, step: 2 },
  ],
  torus: [
    { key: "radius", label: "Radius", min: 0.1, max: 4, step: 0.05 },
    { key: "tube", label: "Tube", min: 0.02, max: 1.5, step: 0.02 },
    { key: "tubularSegments", label: "Segments", min: 12, max: 72, step: 4 },
  ],
  plane: [
    { key: "width", label: "Width", min: 0.2, max: 12, step: 0.1 },
    { key: "height", label: "Height", min: 0.2, max: 12, step: 0.1 },
  ],
  capsule: [
    { key: "radius", label: "Radius", min: 0.05, max: 2, step: 0.02 },
    { key: "length", label: "Length", min: 0.1, max: 5, step: 0.05 },
  ],
};

function NumericScrubInput({
  label,
  value,
  step = 0.05,
  precision = 2,
  accent,
  onChange,
  onCommitEnd,
}: {
  label: string;
  value: number;
  step?: number;
  precision?: number;
  accent?: string;
  onChange: (next: number) => void;
  onCommitEnd?: () => void;
}) {
  const startXRef = useRef(0);
  const startValRef = useRef(0);

  const handlePointerDown = (e: React.PointerEvent<HTMLSpanElement>) => {
    e.preventDefault();
    startXRef.current = e.clientX;
    startValRef.current = value;

    const onMove = (ev: PointerEvent) => {
      const dx = ev.clientX - startXRef.current;
      const mult = ev.shiftKey ? 0.2 : 1;
      const next = Number((startValRef.current + dx * step * 0.35 * mult).toFixed(precision));
      if (Number.isFinite(next)) onChange(next);
    };

    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      onCommitEnd?.();
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  return (
    <div className="flex items-center rounded-[4px] border border-[#242429] bg-[#111113] focus-within:border-[#F2542D]">
      <span
        onPointerDown={handlePointerDown}
        title={`Drag to scrub ${label}`}
        className="w-6 shrink-0 cursor-ew-resize select-none py-2 text-center font-telemetry text-caption font-semibold"
        style={{ color: accent ?? "#9898A0" }}
      >
        {label}
      </span>
      <input
        type="number"
        step={step}
        value={Number.isFinite(value) ? Number(value.toFixed(precision)) : 0}
        onChange={(e) => {
          const parsed = Number.parseFloat(e.target.value);
          if (Number.isFinite(parsed)) onChange(parsed);
        }}
        onBlur={() => onCommitEnd?.()}
        className="w-full min-w-0 bg-transparent px-1.5 py-2 font-telemetry text-label text-[#EDEDEC] outline-none [appearance:textfield] [&::-webkit-inner-spin-button]:appearance-none [&::-webkit-outer-spin-button]:appearance-none"
      />
    </div>
  );
}

export function ContextualInspector({
  compact = false,
  onToggleEditMode,
  onExtrude,
  onInset,
  onBevel,
  onSubdivide,
  onMoveSelection,
}: {
  compact?: boolean;
  onToggleEditMode?: () => void;
  onExtrude?: (distance: number) => void;
  onInset?: (amount: number, depth: number) => void;
  onBevel?: (offset: number) => void;
  onSubdivide?: (levels: number, smooth: boolean) => void;
  onMoveSelection?: (delta: [number, number, number]) => void;
}) {
  const {
    nodes,
    selectedNodeId,
    toggleNodeLock,
    toggleNodeVisibility,
    duplicateSelected,
    deleteSelected,
    setNodeTransform,
    updateNodeMaterial,
    updateNodeLighting,
    updateNodePrimitiveParams,
    resetNodeToPrimitive,
    stopUndoCapturing,
    environment,
    setEnvironment,
  } = useSceneDocStore();
  const {
    editorMode,
    editSubMode,
    selectedVertexIds,
    selectedEdgeIds,
    selectedFaceIds,
    editToolParam,
    setEditSubMode,
    setEditToolParam,
    assetStreamStage,
    triggerHotSwap,
    liveStats,
    lastAuditReport,
    gridSnapSize,
    angleSnapDeg,
    setGridSnapSize,
    setAngleSnapDeg,
    toggleRightPanel,
  } = useViewportStore();
  const {
    scenes,
    activeSceneId,
    annotations,
    activePinId,
    setActivePinId,
    dropPin,
    resolvePin,
  } = useGovernanceStore();

  const [tab, setTab] = useState<"design" | "pins">("design");
  const [scaleLocked, setScaleLocked] = useState(true);
  const [insetDepth, setInsetDepth] = useState(0);
  const [subdivLevels, setSubdivLevels] = useState(1);
  const [subdivSmooth, setSubdivSmooth] = useState(true);
  const [moveDelta, setMoveDelta] = useState<[number, number, number]>([0, 0.2, 0]);

  const activeScene = scenes.find((s) => s.id === activeSceneId) ?? scenes[0];
  const selectedNode = nodes.find((n) => n.id === selectedNodeId) ?? null;

  const openBlockers = annotations.filter(
    (a) => a.severity === "BLOCKER" && a.status !== "RESOLVED"
  ).length;

  const updateTransformIdx = (index: number, value: number) => {
    if (!selectedNode) return;
    const next: Transform9 = [...selectedNode.transform];
    next[index] = value;
    setNodeTransform(selectedNode.id, next);
  };

  const updateScaleIdx = (index: 6 | 7 | 8, value: number) => {
    if (!selectedNode) return;
    const clamped = Math.max(0.05, value);
    const next: Transform9 = [...selectedNode.transform];
    if (scaleLocked) {
      const prev = Math.max(0.001, selectedNode.transform[index]);
      const ratio = clamped / prev;
      next[6] = Math.max(0.05, Number((next[6] * ratio).toFixed(3)));
      next[7] = Math.max(0.05, Number((next[7] * ratio).toFixed(3)));
      next[8] = Math.max(0.05, Number((next[8] * ratio).toFixed(3)));
    } else {
      next[index] = clamped;
    }
    setNodeTransform(selectedNode.id, next);
  };

  const effectiveTriangles =
    lastAuditReport && liveStats.triangles === 0
      ? lastAuditReport.triangle_count
      : liveStats.triangles;
  const effectiveDrawCalls =
    lastAuditReport && liveStats.drawCalls === 0
      ? lastAuditReport.draw_calls
      : liveStats.drawCalls;
  const effectiveVramMb =
    lastAuditReport && liveStats.estimatedVramMb === 0
      ? lastAuditReport.estimated_vram_mb
      : liveStats.estimatedVramMb;

  const maxTris = activeScene?.budget.max_poly_budget ?? 150000;
  const maxVram = activeScene?.budget.max_vram_mb ?? 128;
  const maxDraws = activeScene?.budget.max_draw_calls ?? 120;

  return (
    <div className="flex h-full flex-col bg-[#161619]">
      {/* Tab Bar */}
      <div className="flex h-12 shrink-0 items-center justify-between border-b border-[#242429] px-3">
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => setTab("design")}
            className={`rounded-[4px] px-3 py-1.5 text-label font-medium transition-colors ${
              tab === "design"
                ? "bg-[#1E1E22] text-[#EDEDEC]"
                : "text-[#9898A0] hover:text-[#EDEDEC]"
            }`}
          >
            Design
          </button>
          <button
            type="button"
            onClick={() => setTab("pins")}
            className={`inline-flex items-center gap-2 rounded-[4px] px-3 py-1.5 text-label font-medium transition-colors ${
              tab === "pins"
                ? "bg-[#1E1E22] text-[#EDEDEC]"
                : "text-[#9898A0] hover:text-[#EDEDEC]"
            }`}
          >
            Pins &amp; Budget
            {openBlockers > 0 ? (
              <span className="rounded-full bg-[#F87171]/20 px-1.5 py-0.5 font-telemetry text-caption text-[#F87171]">
                {openBlockers}
              </span>
            ) : null}
          </button>
        </div>

        {!compact ? (
          <button
            type="button"
            title="Collapse Inspector (])"
            aria-label="Collapse inspector"
            onClick={toggleRightPanel}
            className="flex h-8 w-8 items-center justify-center rounded-[4px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
          >
            <PanelRightClose className="h-4 w-4" />
          </button>
        ) : null}
      </div>

      {/* Body */}
      <div className="flex-1 overflow-y-auto">
        {tab === "design" ? (
          <div>
            {selectedNode ? (
              <>
                {/* Node Header Actions */}
                <div className="border-b border-[#242429] p-4">
                  <div className="flex items-center justify-between gap-3">
                    <div className="min-w-0">
                      <div className="truncate font-telemetry text-title font-medium text-[#EDEDEC]">
                        {selectedNode.name}
                      </div>
                      <div className="font-telemetry text-caption uppercase text-[#9898A0]">
                        {selectedNode.kind}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      <button
                        type="button"
                        title={selectedNode.visible ? "Hide" : "Show"}
                        aria-label={selectedNode.visible ? "Hide node" : "Show node"}
                        onClick={() => toggleNodeVisibility(selectedNode.id)}
                        className="flex h-8 w-8 items-center justify-center rounded-[4px] border border-[#242429] bg-[#111113] text-[#9898A0] hover:text-[#EDEDEC]"
                      >
                        {selectedNode.visible ? (
                          <Eye className="h-4 w-4" />
                        ) : (
                          <EyeOff className="h-4 w-4" />
                        )}
                      </button>
                      <button
                        type="button"
                        title="Duplicate (Shift+D)"
                        aria-label="Duplicate selected node"
                        onClick={duplicateSelected}
                        className="flex h-8 w-8 items-center justify-center rounded-[4px] border border-[#242429] bg-[#111113] text-[#9898A0] hover:text-[#EDEDEC]"
                      >
                        <Copy className="h-4 w-4" />
                      </button>
                      <button
                        type="button"
                        title="Delete (Del)"
                        aria-label="Delete selected node"
                        onClick={deleteSelected}
                        className="flex h-8 w-8 items-center justify-center rounded-[4px] border border-[#242429] bg-[#111113] text-[#9898A0] hover:border-[#F87171] hover:text-[#F87171]"
                      >
                        <Trash2 className="h-4 w-4" />
                      </button>
                    </div>
                  </div>

                  <button
                    type="button"
                    onClick={() => toggleNodeLock(selectedNode.id)}
                    className="mt-3 inline-flex w-full items-center justify-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-1.5 font-telemetry text-caption text-[#EDEDEC] transition-colors hover:border-[#F2542D]"
                  >
                    <Lock className="h-3 w-3 text-[#F2542D]" />
                    {selectedNode.lockedBy
                      ? `Locked (${selectedNode.lockedBy.displayName} • #${selectedNode.lockedBy.fencingToken})`
                      : "Acquire lock"}
                  </button>
                </div>

                {/* Transform Controls */}
                <SectionHeader title="Transform" />
                <div className="space-y-3 border-b border-[#242429] p-4">
                  <div>
                    <div className="mb-1 font-telemetry text-caption text-[#9898A0]">Position (m)</div>
                    <div className="grid grid-cols-3 gap-1.5">
                      <NumericScrubInput
                        label="X"
                        accent="#F87171"
                        value={selectedNode.transform[0]}
                        onChange={(v) => updateTransformIdx(0, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Y"
                        accent="#34D399"
                        value={selectedNode.transform[1]}
                        onChange={(v) => updateTransformIdx(1, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Z"
                        accent="#22D3EE"
                        value={selectedNode.transform[2]}
                        onChange={(v) => updateTransformIdx(2, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                    </div>
                  </div>

                  <div>
                    <div className="mb-1 font-telemetry text-caption text-[#9898A0]">Rotation (°)</div>
                    <div className="grid grid-cols-3 gap-1.5">
                      <NumericScrubInput
                        label="X"
                        accent="#F87171"
                        step={1}
                        precision={1}
                        value={selectedNode.transform[3] * RAD_TO_DEG}
                        onChange={(v) => updateTransformIdx(3, v * DEG_TO_RAD)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Y"
                        accent="#34D399"
                        step={1}
                        precision={1}
                        value={selectedNode.transform[4] * RAD_TO_DEG}
                        onChange={(v) => updateTransformIdx(4, v * DEG_TO_RAD)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Z"
                        accent="#22D3EE"
                        step={1}
                        precision={1}
                        value={selectedNode.transform[5] * RAD_TO_DEG}
                        onChange={(v) => updateTransformIdx(5, v * DEG_TO_RAD)}
                        onCommitEnd={stopUndoCapturing}
                      />
                    </div>
                  </div>

                  <div>
                    <div className="mb-1 flex items-center justify-between font-telemetry text-caption text-[#9898A0]">
                      <span>Scale</span>
                      <div className="flex items-center gap-1">
                        <button
                          type="button"
                          title={scaleLocked ? "Unlock uniform scale" : "Lock uniform scale"}
                          onClick={() => setScaleLocked((v) => !v)}
                          className={`rounded-[3px] p-0.5 ${
                            scaleLocked ? "text-[#F2542D]" : "text-[#9898A0] hover:text-[#EDEDEC]"
                          }`}
                        >
                          {scaleLocked ? (
                            <Link2 className="h-3 w-3" />
                          ) : (
                            <Unlink2 className="h-3 w-3" />
                          )}
                        </button>
                        <button
                          type="button"
                          title="Reset scale to 1,1,1"
                          onClick={() => {
                            const next: Transform9 = [...selectedNode.transform];
                            next[6] = 1;
                            next[7] = 1;
                            next[8] = 1;
                            setNodeTransform(selectedNode.id, next);
                          }}
                          className="rounded-[3px] p-0.5 text-[#9898A0] hover:text-[#EDEDEC]"
                        >
                          <RotateCcw className="h-3 w-3" />
                        </button>
                      </div>
                    </div>
                    <div className="grid grid-cols-3 gap-1.5">
                      <NumericScrubInput
                        label="X"
                        accent="#F87171"
                        value={selectedNode.transform[6]}
                        onChange={(v) => updateScaleIdx(6, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Y"
                        accent="#34D399"
                        value={selectedNode.transform[7]}
                        onChange={(v) => updateScaleIdx(7, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                      <NumericScrubInput
                        label="Z"
                        accent="#22D3EE"
                        value={selectedNode.transform[8]}
                        onChange={(v) => updateScaleIdx(8, v)}
                        onCommitEnd={stopUndoCapturing}
                      />
                    </div>
                  </div>
                </div>

                {/* Parametric Primitive Geometry */}
                {selectedNode.kind === "primitive" && selectedNode.primitive ? (
                  <>
                    <SectionHeader
                      title={`Geometry (${selectedNode.primitive.type})`}
                    />
                    <div className="space-y-3 border-b border-[#242429] p-4">
                      {PRIMITIVE_PARAM_DEFS[selectedNode.primitive.type].map((def) => {
                        const val = selectedNode.primitive?.params[def.key] ?? def.min;
                        return (
                          <div key={def.key} className="space-y-1">
                            <div className="flex items-center justify-between font-telemetry text-caption">
                              <span className="text-[#9898A0]">{def.label}</span>
                              <span className="text-[#EDEDEC]">{val.toFixed(2)}</span>
                            </div>
                            <input
                              type="range"
                              min={def.min}
                              max={def.max}
                              step={def.step}
                              value={val}
                              onChange={(e) =>
                                updateNodePrimitiveParams(selectedNode.id, {
                                  [def.key]: Number.parseFloat(e.target.value),
                                })
                              }
                              className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-[#242429] accent-[#F2542D]"
                            />
                          </div>
                        );
                      })}
                    </div>
                  </>
                ) : null}

                {/* Mesh Edit Mode (Phase 2) */}
                {selectedNode.kind === "primitive" || selectedNode.kind === "editable_mesh" ? (
                  <>
                    <SectionHeader
                      title="Mesh Edit"
                      right={<Hexagon className="h-4 w-4 text-[#22D3EE]" />}
                    />
                    <div className="space-y-3 border-b border-[#242429] p-4">
                      <button
                        type="button"
                        onClick={onToggleEditMode}
                        className={`w-full rounded-[4px] border px-3 py-2 font-telemetry text-label font-medium transition-colors ${
                          editorMode === "edit"
                            ? "border-[#F2542D] bg-[#F2542D] text-[#111113]"
                            : "border-[#242429] bg-[#111113] text-[#EDEDEC] hover:border-[#F2542D]"
                        }`}
                      >
                        {editorMode === "edit"
                          ? "Exit edit mode (Tab)"
                          : "Enter edit mode (Tab)"}
                      </button>

                      <div className="grid grid-cols-3 gap-1.5">
                        {(
                          [
                            { id: "vertex", label: `Vertex (${selectedVertexIds.length})` },
                            { id: "edge", label: `Edge (${selectedEdgeIds.length})` },
                            { id: "face", label: `Face (${selectedFaceIds.length})` },
                          ] as Array<{ id: EditSubMode; label: string }>
                        ).map((m) => (
                          <button
                            key={m.id}
                            type="button"
                            onClick={() => setEditSubMode(m.id)}
                            className={`rounded-[4px] border py-2 font-telemetry text-caption ${
                              editSubMode === m.id
                                ? "border-[#22D3EE] bg-[#1E1E22] text-[#22D3EE]"
                                : "border-[#242429] bg-[#111113] text-[#9898A0]"
                            }`}
                          >
                            {m.label}
                          </button>
                        ))}
                      </div>

                      <div className="space-y-2">
                        <div className="flex items-center justify-between font-telemetry text-caption">
                          <span className="text-[#9898A0]">Amount</span>
                          <span className="text-[#EDEDEC]">{editToolParam.toFixed(2)}</span>
                        </div>
                        <input
                          type="range"
                          min={0.02}
                          max={2.0}
                          step={0.02}
                          value={editToolParam}
                          onChange={(e) => setEditToolParam(Number.parseFloat(e.target.value))}
                          className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-[#242429] accent-[#22D3EE]"
                        />
                        <div className="grid grid-cols-3 gap-1.5">
                          <button
                            type="button"
                            onClick={() => onExtrude?.(editToolParam)}
                            className="rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D]"
                          >
                            Extrude
                          </button>
                          <button
                            type="button"
                            onClick={() => onInset?.(Math.min(0.9, editToolParam), insetDepth)}
                            className="rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D]"
                          >
                            Inset
                          </button>
                          <button
                            type="button"
                            onClick={() => onBevel?.(Math.min(0.45, editToolParam))}
                            className="rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D]"
                          >
                            Bevel
                          </button>
                        </div>
                      </div>

                      <div className="flex items-center justify-between gap-3">
                        <span className="font-telemetry text-caption text-[#9898A0]">
                          Inset depth
                        </span>
                        <input
                          type="number"
                          step={0.05}
                          value={insetDepth}
                          onChange={(e) => {
                            const v = Number.parseFloat(e.target.value);
                            if (Number.isFinite(v)) setInsetDepth(v);
                          }}
                          className="w-20 rounded-[3px] border border-[#242429] bg-[#111113] px-2 py-1.5 font-telemetry text-label text-[#EDEDEC] outline-none"
                        />
                      </div>

                      <div className="flex items-center justify-between gap-2">
                        <select
                          aria-label="Subdivide Levels"
                          value={subdivLevels}
                          onChange={(e) => setSubdivLevels(Number(e.target.value))}
                          className="rounded-[3px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
                        >
                          <option value={1}>Level 1</option>
                          <option value={2}>Level 2</option>
                          <option value={3}>Level 3</option>
                        </select>
                        <label className="flex items-center gap-2 font-telemetry text-caption text-[#9898A0]">
                          <input
                            type="checkbox"
                            checked={subdivSmooth}
                            onChange={(e) => setSubdivSmooth(e.target.checked)}
                            className="accent-[#22D3EE]"
                          />
                          Smooth
                        </label>
                        <button
                          type="button"
                          onClick={() => onSubdivide?.(subdivLevels, subdivSmooth)}
                          className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-1.5 font-telemetry text-label text-[#22D3EE] hover:border-[#22D3EE]"
                        >
                          Subdivide
                        </button>
                      </div>

                      <div className="space-y-2">
                        <div className="grid grid-cols-3 gap-1.5">
                          {(["X", "Y", "Z"] as const).map((axis, idx) => (
                            <NumericScrubInput
                              key={axis}
                              label={axis}
                              accent={idx === 0 ? "#F87171" : idx === 1 ? "#34D399" : "#22D3EE"}
                              value={moveDelta[idx] ?? 0}
                              onChange={(v) => {
                                const next: [number, number, number] = [...moveDelta];
                                next[idx] = v;
                                setMoveDelta(next);
                              }}
                            />
                          ))}
                        </div>
                        <button
                          type="button"
                          onClick={() => onMoveSelection?.(moveDelta)}
                          className="w-full rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D]"
                        >
                          Move selected
                        </button>
                      </div>

                      {selectedNode.meshOps && selectedNode.meshOps.length > 0 ? (
                        <div className="space-y-2 rounded-[4px] border border-[#242429] bg-[#111113] p-3">
                          <div className="font-telemetry text-caption uppercase text-[#9898A0]">
                            Mesh ops ({selectedNode.meshOps.length})
                          </div>
                          <div className="max-h-28 space-y-1 overflow-y-auto font-telemetry text-caption text-[#9898A0]">
                            {selectedNode.meshOps.map((op, i) => (
                              <div key={i} className="truncate">
                                #{i + 1} {op.op}
                              </div>
                            ))}
                          </div>
                          {selectedNode.primitive ? (
                            <button
                              type="button"
                              onClick={() => resetNodeToPrimitive(selectedNode.id)}
                              className="mt-1 w-full rounded-[3px] border border-[#F87171]/40 py-1.5 font-telemetry text-caption text-[#F87171] hover:bg-[#F87171]/10"
                            >
                              Reset to primitive
                            </button>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                  </>
                ) : null}

                {/* CSG Boolean Info */}
                {selectedNode.kind === "csg" && selectedNode.csg ? (
                  <>
                    <SectionHeader title="Boolean CSG" />
                    <div className="border-b border-[#242429] p-4">
                      <div className="grid grid-cols-3 gap-1.5">
                        {(["union", "subtract", "intersect"] as CsgSpec["op"][]).map((op) => (
                          <div
                            key={op}
                            className={`rounded-[4px] border px-2 py-1.5 text-center font-telemetry text-caption capitalize ${
                              selectedNode.csg?.op === op
                                ? "border-[#22D3EE] bg-[#1E1E22] text-[#22D3EE]"
                                : "border-[#242429] bg-[#111113] text-[#9898A0]"
                            }`}
                          >
                            {op}
                          </div>
                        ))}
                      </div>
                      <p className="mt-2.5 text-caption text-[#9898A0]">
                        {selectedNode.csg.childOrder.length} operands
                      </p>
                    </div>
                  </>
                ) : null}

                {/* PBR Material */}
                {(selectedNode.kind === "primitive" ||
                  selectedNode.kind === "csg" ||
                  selectedNode.material !== null) ? (
                  <>
                    <SectionHeader title="Material" />
                    <div className="space-y-3 border-b border-[#242429] p-4">
                      <div className="grid grid-cols-4 gap-2">
                        {MATERIAL_PRESETS.map((preset) => {
                          const active = selectedNode.material?.preset === preset.id;
                          return (
                            <button
                              key={preset.id}
                              type="button"
                              title={preset.label}
                              onClick={() => updateNodeMaterial(selectedNode.id, preset.spec)}
                              className={`flex flex-col items-center gap-1.5 rounded-[4px] border p-1.5 transition-colors ${
                                active
                                  ? "border-[#F2542D] bg-[#1E1E22]"
                                  : "border-[#242429] bg-[#111113] hover:border-[#5C5C64]"
                              }`}
                            >
                              <span
                                className="h-6 w-full rounded-[2px] border border-white/10"
                                style={{ backgroundColor: preset.swatch }}
                              />
                              <span className="w-full truncate text-center font-telemetry text-caption text-[#9898A0]">
                                {preset.label}
                              </span>
                            </button>
                          );
                        })}
                      </div>

                      <div className="flex items-center justify-between gap-2">
                        <span className="font-telemetry text-label text-[#9898A0]">Base Color</span>
                        <input
                          type="color"
                          value={selectedNode.material?.color ?? "#B4B4BC"}
                          onChange={(e) =>
                            updateNodeMaterial(selectedNode.id, {
                              color: e.target.value,
                              preset: "custom",
                            })
                          }
                          className="h-7 w-14 cursor-pointer rounded-[3px] border border-[#242429] bg-transparent"
                        />
                      </div>

                      {(
                        [
                          { key: "metalness", label: "Metalness", max: 1, step: 0.01 },
                          { key: "roughness", label: "Roughness", max: 1, step: 0.01 },
                          { key: "clearcoat", label: "Clearcoat", max: 1, step: 0.01 },
                          { key: "opacity", label: "Opacity", max: 1, step: 0.01 },
                          { key: "emissiveIntensity", label: "Emissive", max: 4, step: 0.05 },
                        ] as const
                      ).map((slider) => {
                        const val =
                          slider.key === "opacity"
                            ? (selectedNode.material?.opacity ?? 1)
                            : slider.key === "clearcoat"
                              ? (selectedNode.material?.clearcoat ?? 0)
                              : slider.key === "emissiveIntensity"
                                ? (selectedNode.material?.emissiveIntensity ?? 0)
                                : (selectedNode.material?.[slider.key] ?? 0.5);
                        return (
                          <div key={slider.key} className="space-y-1.5">
                            <div className="flex justify-between font-telemetry text-caption">
                              <span className="text-[#9898A0]">{slider.label}</span>
                              <span className="text-[#EDEDEC]">{val.toFixed(2)}</span>
                            </div>
                            <input
                              type="range"
                              min={0}
                              max={slider.max}
                              step={slider.step}
                              value={val}
                              onChange={(e) =>
                                updateNodeMaterial(selectedNode.id, {
                                  [slider.key]: Number.parseFloat(e.target.value),
                                })
                              }
                              className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-[#242429] accent-[#F2542D]"
                            />
                          </div>
                        );
                      })}
                    </div>
                  </>
                ) : null}

                {/* Light Node Controls */}
                {selectedNode.kind === "light" && selectedNode.lighting ? (
                  <>
                    <SectionHeader title="Light" />
                    <div className="space-y-3 border-b border-[#242429] p-4">
                      <div className="grid grid-cols-3 gap-1.5">
                        {(["point", "spot", "directional"] as LightSpec["lightType"][]).map(
                          (lt) => (
                            <button
                              key={lt}
                              type="button"
                              onClick={() =>
                                updateNodeLighting(selectedNode.id, { lightType: lt })
                              }
                              className={`rounded-[4px] border px-3 py-1.5 font-telemetry text-label capitalize ${
                                selectedNode.lighting?.lightType === lt
                                  ? "border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
                                  : "border-[#242429] bg-[#111113] text-[#9898A0]"
                              }`}
                            >
                              {lt}
                            </button>
                          )
                        )}
                      </div>

                      <div className="flex items-center justify-between">
                        <span className="font-telemetry text-label text-[#9898A0]">Color</span>
                        <input
                          type="color"
                          value={selectedNode.lighting.color}
                          onChange={(e) =>
                            updateNodeLighting(selectedNode.id, { color: e.target.value })
                          }
                          className="h-7 w-14 cursor-pointer rounded-[3px] border border-[#242429] bg-transparent"
                        />
                      </div>

                      <div className="space-y-1.5">
                        <div className="flex justify-between font-telemetry text-caption">
                          <span className="text-[#9898A0]">Intensity</span>
                          <span className="text-[#EDEDEC]">
                            {selectedNode.lighting.intensity.toFixed(1)}
                          </span>
                        </div>
                        <input
                          type="range"
                          min={0}
                          max={40}
                          step={0.2}
                          value={selectedNode.lighting.intensity}
                          onChange={(e) =>
                            updateNodeLighting(selectedNode.id, {
                              intensity: Number.parseFloat(e.target.value),
                            })
                          }
                          className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-[#242429] accent-[#FBBF24]"
                        />
                      </div>

                      <label className="flex cursor-pointer items-center justify-between font-telemetry text-caption text-[#9898A0]">
                        <span>Cast shadow</span>
                        <input
                          type="checkbox"
                          checked={Boolean(selectedNode.lighting.castShadow)}
                          onChange={(e) =>
                            updateNodeLighting(selectedNode.id, { castShadow: e.target.checked })
                          }
                          className="accent-[#F2542D]"
                        />
                      </label>
                    </div>
                  </>
                ) : null}
              </>
            ) : (
              <div className="border-b border-[#242429] px-4 py-10 text-center text-label text-[#9898A0]">
                Pilih objek untuk mengedit properti.
              </div>
            )}

            {/* Studio Environment & Snap */}
            <SectionHeader title="Environment" />
            <div className="space-y-3 p-4">
              <div className="grid grid-cols-2 gap-2">
                {(
                  [
                    { id: "studio_softbox", label: "Softbox" },
                    { id: "automotive_rim", label: "Auto Rim" },
                    { id: "daylight", label: "Daylight" },
                    { id: "dark_clay", label: "Dark Clay" },
                  ] as Array<{ id: SceneEnvironmentData["preset"]; label: string }>
                ).map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    onClick={() => setEnvironment({ preset: preset.id })}
                    className={`rounded-[4px] border px-3 py-1.5 font-telemetry text-label transition-colors ${
                      environment.preset === preset.id
                        ? "border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
                        : "border-[#242429] bg-[#111113] text-[#9898A0] hover:text-[#EDEDEC]"
                    }`}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>

              <div className="space-y-1.5">
                <div className="flex justify-between font-telemetry text-caption">
                  <span className="text-[#9898A0]">Exposure</span>
                  <span className="text-[#EDEDEC]">{environment.exposure.toFixed(2)}</span>
                </div>
                <input
                  type="range"
                  min={0.3}
                  max={2.2}
                  step={0.05}
                  value={environment.exposure}
                  onChange={(e) =>
                    setEnvironment({ exposure: Number.parseFloat(e.target.value) })
                  }
                  className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-[#242429] accent-[#F2542D]"
                />
              </div>

              <label className="flex cursor-pointer items-center justify-between font-telemetry text-caption text-[#9898A0]">
                <span>Ground grid</span>
                <input
                  type="checkbox"
                  checked={environment.gridVisible}
                  onChange={(e) => setEnvironment({ gridVisible: e.target.checked })}
                  className="accent-[#F2542D]"
                />
              </label>

              <div className="grid grid-cols-2 gap-1.5 pt-1">
                <div>
                  <div className="mb-1 font-telemetry text-caption text-[#9898A0]">Grid snap</div>
                  <NumericScrubInput
                    label="m"
                    step={0.05}
                    precision={2}
                    value={gridSnapSize}
                    onChange={(v) => setGridSnapSize(Math.max(0.05, v))}
                  />
                </div>
                <div>
                  <div className="mb-1 font-telemetry text-caption text-[#9898A0]">Angle snap</div>
                  <NumericScrubInput
                    label="°"
                    step={1}
                    precision={0}
                    value={angleSnapDeg}
                    onChange={(v) => setAngleSnapDeg(Math.max(1, v))}
                  />
                </div>
              </div>
            </div>
          </div>
        ) : (
          <div>
            <SectionHeader
              title="Budget"
              right={
                <button
                  type="button"
                  onClick={triggerHotSwap}
                  className="font-telemetry text-caption text-[#34D399] hover:underline"
                >
                  {assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "MESHOPT/KTX2" : "Hot-Swap"}
                </button>
              }
            />
            <HairlineKvRow
              label="Triangles"
              value={`${effectiveTriangles.toLocaleString()} / ${maxTris.toLocaleString()}`}
              progressPct={Math.min(100, (effectiveTriangles / maxTris) * 100)}
            />
            <HairlineKvRow
              label="Vertices / Meshes"
              value={`${liveStats.vertices.toLocaleString()} / ${liveStats.meshes}`}
            />
            <HairlineKvRow
              label="Estimated VRAM"
              value={`${effectiveVramMb.toFixed(2)} / ${maxVram} MB`}
              progressPct={Math.min(100, (effectiveVramMb / maxVram) * 100)}
            />
            <HairlineKvRow
              label="Draw Calls"
              value={`${effectiveDrawCalls} / ${maxDraws}`}
              progressPct={Math.min(100, (effectiveDrawCalls / maxDraws) * 100)}
            />
            <HairlineKvRow
              label="Asset Stream"
              value={
                assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
                  ? "MESHOPT + KTX2"
                  : "Raw GLB Fallback"
              }
              tone={assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED" ? "sage" : "ochre"}
            />

            <SectionHeader
              title={`Spatial Pins (${annotations.length})`}
              right={
                <button
                  type="button"
                  onClick={() => dropPin("Surface normal inspection", "MINOR")}
                  className="font-telemetry text-caption text-[#F2542D] hover:underline"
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
                    className={`cursor-pointer px-4 py-3.5 transition-colors ${
                      active ? "bg-[#1E1E22]" : "hover:bg-[#1E1E22]"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-3">
                      <span className="font-telemetry text-label text-[#EDEDEC]">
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
                    <p className="mt-2 text-label text-[#9898A0]">{pin.body}</p>
                    {pin.status !== "RESOLVED" ? (
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          resolvePin(pin.id, "RESOLVED");
                        }}
                        className="mt-2 font-telemetry text-caption text-[#34D399] hover:underline"
                      >
                        Mark Resolved
                      </button>
                    ) : null}
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
