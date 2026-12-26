import { useEffect, useRef, useState } from "react";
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
import { useAuthStore } from "../../store/useAuthStore";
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
    nodes,
    selectedNodeIds,
    selectedNodeId,
    addPrimitive,
    addLight,
    groupSelection,
    createCsgFromSelection,
    canUndo,
    canRedo,
    undo,
    redo,
  } = useSceneDocStore();
  const currentUser = useAuthStore((s) => s.currentUser);
  const [csgMenuOpen, setCsgMenuOpen] = useState(false);
  const [editParamDraft, setEditParamDraft] = useState(String(editToolParam));
  const editFocusedRef = useRef(false);
  const quickAddDialogRef = useRef<HTMLDivElement | null>(null);
  const quickAddTriggerRef = useRef<HTMLButtonElement | null>(null);
  const csgMenuRef = useRef<HTMLDivElement | null>(null);
  const csgTriggerRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!editFocusedRef.current) setEditParamDraft(String(editToolParam));
  }, [editToolParam]);

  useEffect(() => {
    if (!quickAddOpen) return;
    const first = quickAddDialogRef.current?.querySelector<HTMLButtonElement>(
      "button:not([disabled])"
    );
    first?.focus();
  }, [quickAddOpen]);

  useEffect(() => {
    if (!csgMenuOpen || editorMode !== "object") return;
    const first = csgMenuRef.current?.querySelector<HTMLButtonElement>(
      "button:not([disabled])"
    );
    first?.focus();
  }, [csgMenuOpen, editorMode]);

  const selectionLocked = nodes.some((node) => {
    if (!(selectedNodeIds.includes(node.id) || node.id === selectedNodeId)) return false;
    const lock = node.lockedBy;
    if (!lock) return false;
    if (lock.holderUserId) return lock.holderUserId !== currentUser?.id;
    const me = currentUser?.displayName?.split(" ")[0] ?? "You";
    return lock.displayName !== me;
  });

  const closeQuickAdd = () => {
    onQuickAddOpenChange(false);
    quickAddTriggerRef.current?.focus();
  };

  const closeCsgMenu = () => {
    setCsgMenuOpen(false);
    csgTriggerRef.current?.focus();
  };

  const handleCsg = (op: CsgSpec["op"]) => {
    if (selectionLocked) return;
    createCsgFromSelection(op);
    setCsgMenuOpen(false);
  };

  const handleQuickAddKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeQuickAdd();
      return;
    }
    const buttons = Array.from(
      quickAddDialogRef.current?.querySelectorAll<HTMLButtonElement>("button:not([disabled])") ?? []
    );
    if (buttons.length === 0) return;
    const activeIndex = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === "Tab") {
      if (activeIndex === -1) return;
      const nextIndex = e.shiftKey
        ? (activeIndex - 1 + buttons.length) % buttons.length
        : (activeIndex + 1) % buttons.length;
      e.preventDefault();
      buttons[nextIndex]?.focus();
      return;
    }
    let delta = 0;
    if (e.key === "ArrowRight") delta = 1;
    else if (e.key === "ArrowLeft") delta = -1;
    else if (e.key === "ArrowDown") delta = 4;
    else if (e.key === "ArrowUp") delta = -4;
    if (delta !== 0) {
      e.preventDefault();
      e.stopPropagation();
      const base = activeIndex === -1 ? 0 : activeIndex;
      const nextIndex = Math.min(buttons.length - 1, Math.max(0, base + delta));
      buttons[nextIndex]?.focus();
    }
  };

  const handleCsgMenuKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeCsgMenu();
      return;
    }
    const buttons = Array.from(
      csgMenuRef.current?.querySelectorAll<HTMLButtonElement>("button:not([disabled])") ?? []
    );
    if (buttons.length === 0) return;
    const activeIndex = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === "Tab") {
      if (activeIndex === -1) return;
      const nextIndex = e.shiftKey
        ? (activeIndex - 1 + buttons.length) % buttons.length
        : (activeIndex + 1) % buttons.length;
      e.preventDefault();
      buttons[nextIndex]?.focus();
      return;
    }
    if (["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowUp", "Home", "End"].includes(e.key)) {
      e.preventDefault();
      e.stopPropagation();
      let nextIndex = activeIndex === -1 ? 0 : activeIndex;
      if (e.key === "ArrowRight" || e.key === "ArrowDown") nextIndex = (nextIndex + 1) % buttons.length;
      else if (e.key === "ArrowLeft" || e.key === "ArrowUp")
        nextIndex = (nextIndex - 1 + buttons.length) % buttons.length;
      else if (e.key === "Home") nextIndex = 0;
      else if (e.key === "End") nextIndex = buttons.length - 1;
      buttons[nextIndex]?.focus();
    }
  };

  const handleToolbarKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      if (quickAddOpen) {
        e.preventDefault();
        e.stopPropagation();
        closeQuickAdd();
      } else if (csgMenuOpen) {
        e.preventDefault();
        e.stopPropagation();
        closeCsgMenu();
      }
      return;
    }
    if (!["ArrowRight", "ArrowLeft", "Home", "End"].includes(e.key)) return;
    const target = e.target as HTMLElement | null;
    if (!target) return;
    if (
      target.tagName === "INPUT" ||
      target.tagName === "SELECT" ||
      target.tagName === "TEXTAREA"
    ) {
      return;
    }
    const items = Array.from(
      e.currentTarget.querySelectorAll<HTMLElement>(
        'button:not([disabled]), select:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])'
      )
    ).filter((el) => el.getAttribute("aria-hidden") !== "true");
    if (items.length === 0) return;
    const currentIndex = items.indexOf(target as HTMLElement);
    if (currentIndex === -1) return;
    e.preventDefault();
    let nextIndex = currentIndex;
    if (e.key === "ArrowRight") nextIndex = (currentIndex + 1) % items.length;
    else if (e.key === "ArrowLeft")
      nextIndex = (currentIndex - 1 + items.length) % items.length;
    else if (e.key === "Home") nextIndex = 0;
    else if (e.key === "End") nextIndex = items.length - 1;
    items[nextIndex]?.focus();
  };

  return (
    <div className="pointer-events-none absolute bottom-3 left-1/2 z-20 flex w-full min-w-0 max-w-[calc(100%-1rem)] -translate-x-1/2 flex-col items-center gap-2 sm:bottom-4 sm:max-w-[calc(100%-24px)]">
      {/* Quick Add Popover (Shift+A) */}
      {quickAddOpen ? (
        <div
          ref={quickAddDialogRef}
          id="quick-add-menu"
          className="pointer-events-auto max-h-[min(420px,calc(100dvh-9rem))] w-[min(360px,calc(100vw-1.5rem))] overflow-y-auto rounded-[8px] border border-[#323238] bg-[#161619]/96 p-3 shadow-2xl backdrop-blur-md sm:p-3.5"
          role="dialog"
          aria-label="Quick Add Menu"
          onKeyDown={handleQuickAddKeyDown}
        >
          <div className="mb-1.5 flex items-center justify-between px-1">
            <span className="font-telemetry text-caption tracking-[0.06em] text-[#9898A0] uppercase">
              Primitives
            </span>
            <span className="font-telemetry text-caption text-[#9898A0]">Shift+A</span>
          </div>
          <div className="grid grid-cols-4 gap-2" role="group" aria-label="Primitives">
            {PRIMITIVE_ITEMS.map(({ type, label, icon: Icon }) => (
              <button
                key={type}
                type="button"
                aria-label={`Add ${label}`}
                onClick={() => {
                  addPrimitive(type);
                  onQuickAddOpenChange(false);
                }}
                className="flex min-w-0 flex-col items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1 py-2.5 text-label text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
              >
                <Icon className="h-4 w-4 shrink-0 text-[#EDEDEC]" />
                {label}
              </button>
            ))}
            <button
              type="button"
              disabled={selectionLocked}
              title={selectionLocked ? "Locked by another user" : "Group selected nodes"}
              onClick={() => {
                if (selectionLocked) return;
                groupSelection();
                onQuickAddOpenChange(false);
              }}
              className="flex min-w-0 flex-col items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1 py-2.5 text-label text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC] disabled:cursor-not-allowed disabled:opacity-40"
            >
              <FolderPlus className="h-4 w-4 shrink-0 text-[#22D3EE]" />
              Group
            </button>
          </div>

          <div className="mt-2.5 mb-1.5 px-1 font-telemetry text-caption tracking-[0.06em] text-[#9898A0] uppercase">
            Lights
          </div>
          <div className="grid grid-cols-3 gap-1" role="group" aria-label="Lights">
            {LIGHT_ITEMS.map(({ type, label }) => (
              <button
                key={type}
                type="button"
                aria-label={`Add ${label}`}
                onClick={() => {
                  addLight(type);
                  onQuickAddOpenChange(false);
                }}
                className="inline-flex min-w-0 items-center justify-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 text-label text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
              >
                <Sun className="h-4 w-4 shrink-0 text-[#FBBF24]" />
                {label}
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {/* CSG Boolean Popover */}
      {csgMenuOpen && editorMode === "object" ? (
        <div
          ref={csgMenuRef}
          id="csg-boolean-menu"
          className="pointer-events-auto flex max-w-full flex-wrap items-center justify-center gap-1 rounded-[6px] border border-[#323238] bg-[#161619]/96 p-1.5 shadow-xl backdrop-blur-md"
          role="menu"
          aria-label="Boolean CSG Operations"
          onKeyDown={handleCsgMenuKeyDown}
        >
          {(["union", "subtract", "intersect"] as CsgSpec["op"][]).map((op) => (
            <button
              key={op}
              type="button"
              role="menuitem"
              disabled={selectionLocked}
              onClick={() => handleCsg(op)}
              className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-label capitalize text-[#EDEDEC] hover:border-[#F2542D] disabled:cursor-not-allowed disabled:opacity-40"
            >
              {op}
            </button>
          ))}
          {selectedNodeIds.length < 2 ? (
            <span className="px-2 font-telemetry text-caption text-[#FBBF24]">
              Shift+Click 2+ objects
            </span>
          ) : null}
        </div>
      ) : null}

      {/* Main Dock Bar */}
      <div
        role="toolbar"
        aria-label="Studio tool dock"
        aria-orientation="horizontal"
        onKeyDown={handleToolbarKeyDown}
        className="pointer-events-auto flex max-h-[40vh] max-w-full flex-wrap items-center justify-center gap-1 overflow-y-auto rounded-[10px] border border-[#323238] bg-[#161619]/92 px-2 py-1.5 shadow-xl backdrop-blur-md"
      >
        {/* Object / Edit Mode Toggle */}
        <button
          type="button"
          title="Toggle Object / Edit Mode (Tab)"
          aria-label="Toggle Edit Mode"
          aria-pressed={editorMode === "edit"}
          onClick={onToggleEditMode}
          className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border px-2 font-telemetry text-label transition-colors 2xl:px-3 ${
            editorMode === "edit"
              ? "border-[#F2542D] bg-[#F2542D] font-semibold text-[#111113]"
              : "border-[#242429] bg-[#111113] text-[#EDEDEC] hover:border-[#F2542D]"
          }`}
        >
          <Hexagon className="h-4 w-4" />
          <span className="hidden 2xl:inline">{editorMode === "edit" ? "Edit" : "Object"}</span>
        </button>

        <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

        {editorMode === "edit" ? (
          <>
            {(
              [
                { id: "vertex", label: "Vertex", title: "Vertex Select (1)", key: "1" },
                { id: "edge", label: "Edge", title: "Edge Select (2)", key: "2" },
                { id: "face", label: "Face", title: "Face Select (3)", key: "3" },
              ] as Array<{ id: EditSubMode; label: string; title: string; key: string }>
            ).map((sub) => (
              <button
                key={sub.id}
                type="button"
                title={sub.title}
                aria-pressed={editSubMode === sub.id}
                onClick={() => setEditSubMode(sub.id)}
                className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] px-2 font-telemetry text-label transition-colors 2xl:px-3 ${
                  editSubMode === sub.id
                    ? "bg-[#1E1E22] text-[#22D3EE] ring-1 ring-[#22D3EE]/60"
                    : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                }`}
              >
                <span>{sub.label}</span>
                <span className="hidden text-caption opacity-60 2xl:inline">{sub.key}</span>
              </button>
            ))}

            <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

            <button
              type="button"
              title="Extrude Selected Faces (E)"
              onClick={onQuickExtrude}
              className="inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D] 2xl:px-3"
            >
              Extrude
            </button>
            <button
              type="button"
              title="Inset Selected Faces (I)"
              onClick={onQuickInset}
              className="inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D] 2xl:px-3"
            >
              Inset
            </button>
            <button
              type="button"
              title="Bevel Selected Edges (Ctrl/Cmd+B)"
              onClick={onQuickBevel}
              className="inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D] 2xl:px-3"
            >
              Bevel
            </button>
            <button
              type="button"
              title="Catmull-Clark Subdivide"
              onClick={onSubdivide}
              className="inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] hover:border-[#F2542D] 2xl:px-3"
            >
              <Grid2X2 className="h-4 w-4 text-[#22D3EE]" />
              Subdiv
            </button>

            <input
              type="number"
              inputMode="decimal"
              aria-label="Edit Operation Amount"
              step={0.05}
              min={0.01}
              max={5}
              value={editParamDraft}
              onFocus={(e) => {
                editFocusedRef.current = true;
                setEditParamDraft(String(editToolParam));
                e.currentTarget.select();
              }}
              onChange={(e) => {
                const raw = e.target.value;
                setEditParamDraft(raw);
                if (raw.trim() === "" || raw === "-" || raw === ".") return;
                const v = Number.parseFloat(raw);
                if (Number.isFinite(v)) setEditToolParam(Math.min(5, Math.max(0.01, v)));
              }}
              onBlur={() => {
                editFocusedRef.current = false;
                const parsed = Number.parseFloat(editParamDraft);
                if (Number.isFinite(parsed)) {
                  const clamped = Math.min(5, Math.max(0.01, parsed));
                  setEditToolParam(clamped);
                  setEditParamDraft(String(clamped));
                } else {
                  setEditParamDraft(String(editToolParam));
                }
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.currentTarget.blur();
                } else if (e.key === "Escape") {
                  e.stopPropagation();
                  setEditParamDraft(String(editToolParam));
                  e.currentTarget.blur();
                }
              }}
              className="h-10 w-14 shrink-0 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] outline-none focus:border-[#F2542D] 2xl:w-16"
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
                  aria-pressed={active}
                  onClick={() => setActiveTool(tool)}
                  className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] px-2 text-label transition-colors 2xl:px-3 ${
                    active
                      ? "bg-[#F2542D] font-medium text-[#111113]"
                      : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-4 w-4" />
                  <span className="hidden font-telemetry text-caption 2xl:inline">{hotkey}</span>
                </button>
              );
            })}

            <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

            <button
              ref={quickAddTriggerRef}
              type="button"
              title="Quick Add (Shift+A)"
              aria-label="Quick Add"
              aria-haspopup="dialog"
              aria-expanded={quickAddOpen}
              aria-controls="quick-add-menu"
              onClick={() => {
                setCsgMenuOpen(false);
                onQuickAddOpenChange(!quickAddOpen);
              }}
              className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] border px-2 text-label transition-colors 2xl:px-3 ${
                quickAddOpen
                  ? "border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
                  : "border-[#242429] bg-[#111113] text-[#EDEDEC] hover:border-[#F2542D]"
              }`}
            >
              <Plus className="h-4 w-4 text-[#F2542D]" />
              <span className="hidden 2xl:inline">Add</span>
            </button>

            <button
              ref={csgTriggerRef}
              type="button"
              title="Boolean CSG"
              aria-label="Boolean CSG"
              aria-haspopup="menu"
              aria-expanded={csgMenuOpen}
              aria-controls="csg-boolean-menu"
              onClick={() => {
                onQuickAddOpenChange(false);
                setCsgMenuOpen((v) => !v);
              }}
              className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] px-2 text-label transition-colors 2xl:px-3 ${
                csgMenuOpen
                  ? "bg-[#1E1E22] text-[#22D3EE]"
                  : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              }`}
            >
              <Combine className="h-4 w-4" />
              <span className="hidden 2xl:inline">CSG</span>
            </button>

            <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

            <button
              type="button"
              title="Toggle Grid & Angle Snap"
              aria-label="Toggle Grid and Angle Snap"
              aria-pressed={snapEnabled}
              onClick={() => setSnapEnabled(!snapEnabled)}
              className={`inline-flex h-10 shrink-0 items-center gap-1 rounded-[4px] px-2 font-telemetry text-label transition-colors 2xl:px-3 ${
                snapEnabled
                  ? "bg-[#1E1E22] text-[#34D399]"
                  : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              }`}
            >
              <Magnet className="h-4 w-4" />
              <span className="hidden 2xl:inline">Snap</span>
            </button>

            <button
              type="button"
              title="Toggle World / Local Transform Space"
              aria-label={`Transform space: ${transformSpace}. Toggle world or local`}
              aria-pressed={transformSpace === "local"}
              onClick={() => setTransformSpace(transformSpace === "world" ? "local" : "world")}
              className="inline-flex h-10 shrink-0 items-center rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label uppercase text-[#9898A0] hover:text-[#EDEDEC] 2xl:px-3"
            >
              {transformSpace === "world" ? "WLD" : "LCL"}
            </button>
          </>
        )}

        <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

        {/* Undo / Redo */}
        <button
          type="button"
          title="Undo (Ctrl+Z)"
          aria-label="Undo"
          disabled={!canUndo}
          onClick={undo}
          className="inline-flex h-10 w-9 shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] disabled:opacity-30 2xl:w-10"
        >
          <Undo2 className="h-4 w-4" />
        </button>
        <button
          type="button"
          title="Redo (Ctrl+Shift+Z)"
          aria-label="Redo"
          disabled={!canRedo}
          onClick={redo}
          className="inline-flex h-10 w-9 shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] disabled:opacity-30 2xl:w-10"
        >
          <Redo2 className="h-4 w-4" />
        </button>

        <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

        {/* Shading Mode Selector */}
        <select
          aria-label="Shading Mode"
          value={shadingMode}
          onChange={(e) => setShadingMode(e.target.value as ShadingMode)}
          className="h-10 shrink-0 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-label text-[#EDEDEC] outline-none 2xl:px-3"
        >
          {SHADING_MODES.map((sm) => (
            <option key={sm} value={sm} className="bg-[#161619] text-[#EDEDEC]">
              {sm}
            </option>
          ))}
        </select>

        <span className="mx-0.5 hidden h-6 w-[1px] shrink-0 bg-[#242429] sm:block" />

        <PrimaryButton
          onClick={onDropPin}
          aria-label="Drop Pin"
          title="Drop Pin"
          className="h-10 shrink-0 px-2 2xl:px-3"
        >
          <MapPin className="h-4 w-4" />
          <span className="hidden 2xl:inline">Drop Pin</span>
        </PrimaryButton>
      </div>
    </div>
  );
}
