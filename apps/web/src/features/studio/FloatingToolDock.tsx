import { useState } from "react";
import {
  Box,
  Circle,
  Combine,
  Cone,
  Cylinder,
  FolderPlus,
  Globe,
  Grid2X2,
  Hexagon,
  Magnet,
  MapPin,
  MousePointer2,
  Move3d,
  Plus,
  Redo2,
  Rotate3d,
  Scale3d,
  Square,
  Sun,
  Undo2,
} from "lucide-react";
import { PrimaryButton } from "../../components/ui";
import { useSceneDocStore } from "../../store/useSceneDocStore";
import {
  useViewportStore,
  type EditSubMode,
  type ShadingMode,
  type StudioTool,
} from "../../store/useViewportStore";
import type { CsgSpec, LightSpec, PrimitiveType } from "../../sync/yjsSceneBinding";

const SHADING_MODES: ShadingMode[] = [
  "Lit PBR",
  "MatCap",
  "Clay",
  "Wireframe",
  "Normals",
  "LOD0",
  "LOD1",
  "LOD2",
];

const PRIMITIVE_ITEMS: Array<{ type: PrimitiveType; label: string; icon: typeof Box }> = [
  { type: "box", label: "Box", icon: Box },
  { type: "sphere", label: "Sphere", icon: Circle },
  { type: "cylinder", label: "Cylinder", icon: Cylinder },
  { type: "cone", label: "Cone", icon: Cone },
  { type: "torus", label: "Torus", icon: Globe },
  { type: "plane", label: "Plane", icon: Square },
  { type: "capsule", label: "Capsule", icon: Cylinder },
];

const LIGHT_ITEMS: Array<{ type: LightSpec["lightType"]; label: string }> = [
  { type: "point", label: "Point Light" },
  { type: "spot", label: "Spot Light" },
  { type: "directional", label: "Directional" },
];

const TOOL_BUTTONS: Array<{
  tool: StudioTool;
  label: string;
  hotkey: string;
  icon: typeof MousePointer2;
}> = [
  { tool: "select", label: "Select", hotkey: "V", icon: MousePointer2 },
  { tool: "translate", label: "Move", hotkey: "G", icon: Move3d },
  { tool: "rotate", label: "Rotate", hotkey: "R", icon: Rotate3d },
  { tool: "scale", label: "Scale", hotkey: "S", icon: Scale3d },
];

export function FloatingToolDock({
  quickAddOpen,
  onQuickAddOpenChange,
  onDropPin,
  onToggleEditMode,
  onQuickExtrude,
  onQuickInset,
  onQuickBevel,
  onSubdivide,
}: {
  quickAddOpen: boolean;
  onQuickAddOpenChange: (open: boolean) => void;
  onDropPin: () => void;
  onToggleEditMode?: () => void;
  onQuickExtrude?: () => void;
  onQuickInset?: () => void;
  onQuickBevel?: () => void;
  onSubdivide?: () => void;
}) {
  const {
    activeTool,
    setActiveTool,
    editorMode,
    editSubMode,
    setEditSubMode,
    editToolParam,
    setEditToolParam,
    transformSpace,
    setTransformSpace,
    snapEnabled,
    setSnapEnabled,
    shadingMode,
    setShadingMode,
  } = useViewportStore();
  const {
    selectedNodeIds,
    addPrimitive,
    addLight,
    groupSelection,
    createCsgFromSelection,
    canUndo,
    canRedo,
    undo,
    redo,
  } = useSceneDocStore();
  const [csgMenuOpen, setCsgMenuOpen] = useState(false);

  const handleCsg = (op: CsgSpec["op"]) => {
    createCsgFromSelection(op);
    setCsgMenuOpen(false);
  };

  return (
    <div className="pointer-events-none absolute bottom-4 left-1/2 z-20 flex w-full max-w-[calc(100%-24px)] -translate-x-1/2 flex-col items-center gap-2">
      {/* Quick Add Popover (Shift+A) */}
      {quickAddOpen ? (
        <div
          className="pointer-events-auto w-[310px] rounded-[8px] border border-[#323238] bg-[#161619]/96 p-2.5 shadow-2xl backdrop-blur-md"
          role="dialog"
          aria-label="Quick Add Menu"
        >
          <div className="mb-1.5 flex items-center justify-between px-1">
            <span className="font-telemetry text-[10px] tracking-[0.06em] text-[#5C5C64] uppercase">
              Primitives
            </span>
            <span className="font-telemetry text-[10px] text-[#5C5C64]">Shift+A</span>
          </div>
          <div className="grid grid-cols-4 gap-1">
            {PRIMITIVE_ITEMS.map(({ type, label, icon: Icon }) => (
              <button
                key={type}
                type="button"
                onClick={() => {
                  addPrimitive(type);
                  onQuickAddOpenChange(false);
                }}
                className="flex flex-col items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] py-2 text-[10px] text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
              >
                <Icon className="h-3.5 w-3.5 text-[#EDEDEC]" />
                {label}
              </button>
            ))}
            <button
              type="button"
              onClick={() => {
                groupSelection();
                onQuickAddOpenChange(false);
              }}
              className="flex flex-col items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] py-2 text-[10px] text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
            >
              <FolderPlus className="h-3.5 w-3.5 text-[#22D3EE]" />
              Group
            </button>
          </div>

          <div className="mt-2.5 mb-1.5 px-1 font-telemetry text-[10px] tracking-[0.06em] text-[#5C5C64] uppercase">
            Lights
          </div>
          <div className="grid grid-cols-3 gap-1">
            {LIGHT_ITEMS.map(({ type, label }) => (
              <button
                key={type}
                type="button"
                onClick={() => {
                  addLight(type);
                  onQuickAddOpenChange(false);
                }}
                className="inline-flex items-center justify-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1.5 text-[10px] text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
              >
                <Sun className="h-3 w-3 text-[#FBBF24]" />
                {label}
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {/* CSG Boolean Popover */}
      {csgMenuOpen && editorMode === "object" ? (
        <div
          className="pointer-events-auto flex items-center gap-1 rounded-[6px] border border-[#323238] bg-[#161619]/96 p-1.5 shadow-xl backdrop-blur-md"
          role="menu"
          aria-label="Boolean CSG Operations"
        >
          {(["union", "subtract", "intersect"] as CsgSpec["op"][]).map((op) => (
            <button
              key={op}
              type="button"
              onClick={() => handleCsg(op)}
              className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1 font-telemetry text-[11px] capitalize text-[#EDEDEC] hover:border-[#F2542D]"
            >
              {op}
            </button>
          ))}
          {selectedNodeIds.length < 2 ? (
            <span className="px-2 font-telemetry text-[10px] text-[#FBBF24]">
              Shift+Click 2+ objects
            </span>
          ) : null}
        </div>
      ) : null}

      {/* Main Dock Bar */}
      <div className="pointer-events-auto flex h-[40px] max-w-full items-center gap-0.5 overflow-x-auto rounded-[8px] border border-[#323238] bg-[#161619]/92 px-1.5 shadow-xl backdrop-blur-md">
        {/* Object / Edit Mode Toggle */}
        <button
          type="button"
          title="Toggle Object / Edit Mode (Tab)"
          aria-label="Toggle Edit Mode"
          onClick={onToggleEditMode}
          className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border px-1.5 font-telemetry text-[10px] transition-colors ${
            editorMode === "edit"
              ? "border-[#F2542D] bg-[#F2542D] font-semibold text-[#111113]"
              : "border-[#242429] bg-[#111113] text-[#EDEDEC] hover:border-[#F2542D]"
          }`}
        >
          <Hexagon className="h-3 w-3" />
          <span>{editorMode === "edit" ? "Edit" : "Object"}</span>
        </button>

        <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

        {editorMode === "edit" ? (
          <>
            {(
              [
                { id: "vertex", label: "Vtx", title: "Vertex Select (1)", key: "1" },
                { id: "edge", label: "Edge", title: "Edge Select (2)", key: "2" },
                { id: "face", label: "Face", title: "Face Select (3)", key: "3" },
              ] as Array<{ id: EditSubMode; label: string; title: string; key: string }>
            ).map((sub) => (
              <button
                key={sub.id}
                type="button"
                title={sub.title}
                onClick={() => setEditSubMode(sub.id)}
                className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] px-1.5 font-telemetry text-[10px] transition-colors ${
                  editSubMode === sub.id
                    ? "bg-[#1E1E22] text-[#22D3EE] ring-1 ring-[#22D3EE]/60"
                    : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                }`}
              >
                <span>{sub.label}</span>
                <span className="hidden text-[9px] opacity-60 2xl:inline">{sub.key}</span>
              </button>
            ))}

            <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

            <button
              type="button"
              title="Extrude Selected Faces (E)"
              onClick={onQuickExtrude}
              className="inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              Extrude
            </button>
            <button
              type="button"
              title="Inset Selected Faces (I)"
              onClick={onQuickInset}
              className="inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              Inset
            </button>
            <button
              type="button"
              title="Bevel Selected Edges (Ctrl/Cmd+B)"
              onClick={onQuickBevel}
              className="inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              Bevel
            </button>
            <button
              type="button"
              title="Catmull-Clark Subdivide"
              onClick={onSubdivide}
              className="inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              <Grid2X2 className="h-3 w-3 text-[#22D3EE]" />
              Subdiv
            </button>

            <input
              type="number"
              aria-label="Edit Operation Amount"
              step={0.05}
              min={0.01}
              max={5}
              value={editToolParam}
              onChange={(e) => {
                const v = Number.parseFloat(e.target.value);
                if (Number.isFinite(v)) setEditToolParam(v);
              }}
              className="h-[28px] w-[48px] shrink-0 rounded-[4px] border border-[#242429] bg-[#111113] px-1 font-telemetry text-[10px] text-[#EDEDEC] outline-none focus:border-[#F2542D]"
            />
          </>
        ) : (
          <>
            {TOOL_BUTTONS.map(({ tool, label, hotkey, icon: Icon }) => {
              const active = activeTool === tool;
              return (
                <button
                  key={tool}
                  type="button"
                  title={`${label} (${hotkey})`}
                  aria-label={`${label} (${hotkey})`}
                  onClick={() => setActiveTool(tool)}
                  className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] px-1.5 text-[11px] transition-colors ${
                    active
                      ? "bg-[#F2542D] font-medium text-[#111113]"
                      : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  <span className="hidden font-telemetry text-[10px] 2xl:inline">{hotkey}</span>
                </button>
              );
            })}

            <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

            <button
              type="button"
              title="Quick Add (Shift+A)"
              aria-label="Quick Add"
              onClick={() => {
                setCsgMenuOpen(false);
                onQuickAddOpenChange(!quickAddOpen);
              }}
              className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] border px-1.5 text-[11px] transition-colors ${
                quickAddOpen
                  ? "border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
                  : "border-[#242429] bg-[#111113] text-[#EDEDEC] hover:border-[#F2542D]"
              }`}
            >
              <Plus className="h-3.5 w-3.5 text-[#F2542D]" />
              <span className="hidden sm:inline">Add</span>
            </button>

            <button
              type="button"
              title="Boolean CSG"
              aria-label="Boolean CSG"
              onClick={() => {
                onQuickAddOpenChange(false);
                setCsgMenuOpen((v) => !v);
              }}
              className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] px-1.5 text-[11px] transition-colors ${
                csgMenuOpen
                  ? "bg-[#1E1E22] text-[#22D3EE]"
                  : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              }`}
            >
              <Combine className="h-3.5 w-3.5" />
              <span className="hidden xl:inline">CSG</span>
            </button>

            <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

            <button
              type="button"
              title="Toggle Grid & Angle Snap"
              onClick={() => setSnapEnabled(!snapEnabled)}
              className={`inline-flex h-[28px] shrink-0 items-center gap-1 rounded-[4px] px-1.5 font-telemetry text-[10px] transition-colors ${
                snapEnabled
                  ? "bg-[#1E1E22] text-[#34D399]"
                  : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              }`}
            >
              <Magnet className="h-3.5 w-3.5" />
              <span className="hidden 2xl:inline">Snap</span>
            </button>

            <button
              type="button"
              title="Toggle World / Local Transform Space"
              onClick={() => setTransformSpace(transformSpace === "world" ? "local" : "world")}
              className="inline-flex h-[28px] shrink-0 items-center rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] uppercase text-[#9898A0] hover:text-[#EDEDEC]"
            >
              {transformSpace === "world" ? "WLD" : "LCL"}
            </button>
          </>
        )}

        <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

        {/* Undo / Redo */}
        <button
          type="button"
          title="Undo (Ctrl+Z)"
          aria-label="Undo"
          disabled={!canUndo}
          onClick={undo}
          className="inline-flex h-[28px] w-[26px] shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] disabled:opacity-30"
        >
          <Undo2 className="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          title="Redo (Ctrl+Shift+Z)"
          aria-label="Redo"
          disabled={!canRedo}
          onClick={redo}
          className="inline-flex h-[28px] w-[26px] shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] disabled:opacity-30"
        >
          <Redo2 className="h-3.5 w-3.5" />
        </button>

        <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

        {/* Shading Mode Selector */}
        <select
          aria-label="Shading Mode"
          value={shadingMode}
          onChange={(e) => setShadingMode(e.target.value as ShadingMode)}
          className="h-[28px] shrink-0 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 font-telemetry text-[10px] text-[#EDEDEC] outline-none"
        >
          {SHADING_MODES.map((sm) => (
            <option key={sm} value={sm} className="bg-[#161619] text-[#EDEDEC]">
              {sm}
            </option>
          ))}
        </select>

        <span className="mx-0.5 h-4 w-[1px] shrink-0 bg-[#242429]" />

        <PrimaryButton onClick={onDropPin} className="h-[28px] shrink-0 px-2 text-[11px]">
          <MapPin className="h-3 w-3" />
          Drop Pin
        </PrimaryButton>
      </div>
    </div>
  );
}
