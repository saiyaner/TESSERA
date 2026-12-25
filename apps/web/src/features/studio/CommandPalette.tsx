import { useEffect, useMemo, useRef, useState } from "react";
import {
  Box,
  Combine,
  Download,
  GitBranch,
  Hexagon,
  History,
  Layers,
  Search,
  ShieldCheck,
  Sun,
} from "lucide-react";
import { navigateTo } from "../../router/useAppRouter";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import { useSceneDocStore } from "../../store/useSceneDocStore";
import { useViewportStore, type ShadingMode } from "../../store/useViewportStore";
import type { PrimitiveType, SceneEnvironmentData } from "../../sync/yjsSceneBinding";
import { exportCurrentStudioGlb } from "./viewport/GlbExporter";

interface CommandItem {
  id: string;
  group: string;
  label: string;
  hint?: string;
  icon: typeof Box;
  disabled?: boolean;
  run: () => void;
}

function isLockedByOther(
  lock: { holderUserId?: string; displayName?: string } | null,
  currentUser: { id?: string; displayName?: string } | null
): boolean {
  if (!lock) return false;
  if (lock.holderUserId) return lock.holderUserId !== currentUser?.id;
  const me = currentUser?.displayName?.split(" ")[0] ?? "You";
  return lock.displayName !== me;
}

export function CommandPalette({
  sceneId,
  onFocusSelected,
  onToggleEditMode,
  onQuickExtrude,
  onQuickInset,
  onQuickBevel,
  onSubdivide,
}: {
  sceneId: string;
  onFocusSelected: () => void;
  onToggleEditMode?: () => void;
  onQuickExtrude?: () => void;
  onQuickInset?: () => void;
  onQuickBevel?: () => void;
  onSubdivide?: () => void;
}) {
  const {
    commandPaletteOpen,
    setCommandPaletteOpen,
    setShadingMode,
  } = useViewportStore();
  const {
    selectedNodeId,
    selectedNodeIds,
    nodes,
    addPrimitive,
    addLight,
    groupSelection,
    createCsgFromSelection,
    duplicateSelected,
    deleteSelected,
    resetNodeToPrimitive,
    undo,
    redo,
    environment,
    setEnvironment,
  } = useSceneDocStore();
  const { scenes } = useGovernanceStore();
  const currentUser = useAuthStore((s) => s.currentUser);
  const { showToast } = useAuthStore();

  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);

  const selectionLocked = nodes.some(
    (node) =>
      (selectedNodeIds.includes(node.id) || node.id === selectedNodeId) &&
      isLockedByOther(node.lockedBy, currentUser)
  );

  const activeScene = scenes.find((s) => s.id === sceneId) ?? scenes[0];
  const encodedScene = encodeURIComponent(activeScene?.id ?? sceneId);

  const commands = useMemo<CommandItem[]>(() => {
    const primTypes: PrimitiveType[] = [
      "box",
      "sphere",
      "cylinder",
      "cone",
      "torus",
      "plane",
      "capsule",
    ];
    const presets: Array<{ id: SceneEnvironmentData["preset"]; label: string }> = [
      { id: "studio_softbox", label: "Studio Softbox" },
      { id: "automotive_rim", label: "Automotive Rim" },
      { id: "daylight", label: "Daylight" },
      { id: "dark_clay", label: "Dark Clay" },
    ];
    const shadings: ShadingMode[] = [
      "Lit PBR",
      "Clay",
      "Wireframe",
      "Normals",
      "LOD0",
      "LOD1",
      "LOD2",
    ];

    return [
      ...primTypes.map((type) => ({
        id: `add-${type}`,
        group: "Create",
        label: `Add ${type.charAt(0).toUpperCase() + type.slice(1)}`,
        hint: "Shift+A",
        icon: Box,
        run: () => addPrimitive(type),
      })),
      {
        id: "add-point-light",
        group: "Create",
        label: "Add Point Light",
        icon: Sun,
        run: () => addLight("point"),
      },
      {
        id: "add-spot-light",
        group: "Create",
        label: "Add Spot Light",
        icon: Sun,
        run: () => addLight("spot"),
      },
      {
        id: "add-dir-light",
        group: "Create",
        label: "Add Directional Light",
        icon: Sun,
        run: () => addLight("directional"),
      },
      {
        id: "group-sel",
        group: "Modeling",
        label: "Group Selected Nodes",
        hint: "Ctrl+G",
        icon: Layers,
        disabled: selectionLocked,
        run: () => groupSelection(),
      },
      {
        id: "csg-union",
        group: "Modeling",
        label: "CSG Boolean: Union",
        icon: Combine,
        disabled: selectionLocked,
        run: () => createCsgFromSelection("union"),
      },
      {
        id: "csg-subtract",
        group: "Modeling",
        label: "CSG Boolean: Subtract",
        icon: Combine,
        disabled: selectionLocked,
        run: () => createCsgFromSelection("subtract"),
      },
      {
        id: "csg-intersect",
        group: "Modeling",
        label: "CSG Boolean: Intersect",
        icon: Combine,
        disabled: selectionLocked,
        run: () => createCsgFromSelection("intersect"),
      },
      {
        id: "dup-sel",
        group: "Modeling",
        label: "Duplicate Selected",
        hint: "Shift+D",
        icon: Layers,
        disabled: selectionLocked,
        run: duplicateSelected,
      },
      {
        id: "del-sel",
        group: "Modeling",
        label: "Delete Selected",
        hint: "Del",
        icon: Layers,
        disabled: selectionLocked,
        run: deleteSelected,
      },
      {
        id: "edit-toggle",
        group: "Mesh Edit",
        label: "Toggle Edit Mode",
        hint: "Tab",
        icon: Hexagon,
        run: () => onToggleEditMode?.(),
      },
      {
        id: "edit-extrude",
        group: "Mesh Edit",
        label: "Mesh: Extrude Selected Faces",
        hint: "E",
        icon: Hexagon,
        run: () => onQuickExtrude?.(),
      },
      {
        id: "edit-inset",
        group: "Mesh Edit",
        label: "Mesh: Inset Selected Faces",
        hint: "I",
        icon: Hexagon,
        run: () => onQuickInset?.(),
      },
      {
        id: "edit-bevel",
        group: "Mesh Edit",
        label: "Mesh: Bevel Selected Edges",
        hint: "Ctrl+B",
        icon: Hexagon,
        run: () => onQuickBevel?.(),
      },
      {
        id: "edit-subdivide",
        group: "Mesh Edit",
        label: "Mesh: Subdivide (Catmull-Clark)",
        icon: Hexagon,
        run: () => onSubdivide?.(),
      },
      {
        id: "edit-reset",
        group: "Mesh Edit",
        label: "Mesh: Reset to Base Primitive",
        icon: Hexagon,
        disabled: selectionLocked,
        run: () => {
          if (selectedNodeId) resetNodeToPrimitive(selectedNodeId);
        },
      },
      {
        id: "focus-sel",
        group: "Viewport",
        label: "Focus Selected Object",
        hint: "F",
        icon: Layers,
        run: onFocusSelected,
      },
      {
        id: "toggle-grid",
        group: "Viewport",
        label: environment.gridVisible ? "Hide Viewport Grid" : "Show Viewport Grid",
        icon: Layers,
        run: () => setEnvironment({ gridVisible: !environment.gridVisible }),
      },
      {
        id: "undo",
        group: "History",
        label: "Undo Last Edit",
        hint: "Ctrl+Z",
        icon: History,
        run: undo,
      },
      {
        id: "redo",
        group: "History",
        label: "Redo Edit",
        hint: "Ctrl+Shift+Z",
        icon: History,
        run: redo,
      },
      ...presets.map((p) => ({
        id: `env-${p.id}`,
        group: "Lighting",
        label: `Environment: ${p.label}`,
        icon: Sun,
        run: () => setEnvironment({ preset: p.id }),
      })),
      ...shadings.map((sm) => ({
        id: `shade-${sm}`,
        group: "Shading",
        label: `Shading Mode: ${sm}`,
        icon: Layers,
        run: () => setShadingMode(sm),
      })),
      {
        id: "export-glb",
        group: "Export",
        label: "Export Scene to .GLB",
        icon: Download,
        run: () => {
          void exportCurrentStudioGlb(activeScene?.name ?? "tessera-scene")
            .then((ok) => {
              showToast(ok ? "Scene diekspor ke file .glb." : "Viewport belum siap untuk export.");
            })
            .catch((err) => {
              showToast(err instanceof Error ? err.message : "Export .glb gagal.");
            });
        },
      },
      {
        id: "nav-upload",
        group: "Pipeline",
        label: "Open WASM Upload & Audit",
        icon: GitBranch,
        run: () => navigateTo(`/studio/${encodedScene}/upload`),
      },
      {
        id: "nav-branches",
        group: "Pipeline",
        label: "Open Branch Lineage",
        icon: GitBranch,
        run: () => navigateTo(`/studio/${encodedScene}/branches`),
      },
      {
        id: "nav-merge",
        group: "Pipeline",
        label: "Open 3-Way Semantic Merge",
        icon: GitBranch,
        run: () => navigateTo(`/studio/${encodedScene}/merge`),
      },
      {
        id: "nav-release",
        group: "Pipeline",
        label: "Open 6-Gate Release Sign-Off",
        icon: ShieldCheck,
        run: () => navigateTo(`/studio/${encodedScene}/release`),
      },
      {
        id: "nav-share",
        group: "Pipeline",
        label: "Open Share & RBAC",
        icon: ShieldCheck,
        run: () => navigateTo(`/studio/${encodedScene}/share`),
      },
      {
        id: "nav-audit",
        group: "Pipeline",
        label: "Open Immutable Audit Ledger",
        icon: ShieldCheck,
        run: () => navigateTo("/dashboard/audit"),
      },
    ];
  }, [
    addLight,
    addPrimitive,
    activeScene?.name,
    createCsgFromSelection,
    deleteSelected,
    duplicateSelected,
    encodedScene,
    environment.gridVisible,
    groupSelection,
    onFocusSelected,
    onQuickBevel,
    onQuickExtrude,
    onQuickInset,
    onSubdivide,
    onToggleEditMode,
    redo,
    resetNodeToPrimitive,
    selectedNodeId,
    selectionLocked,
    setEnvironment,
    setShadingMode,
    showToast,
    undo,
  ]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return commands;
    return commands.filter(
      (c) =>
        c.label.toLowerCase().includes(q) ||
        c.group.toLowerCase().includes(q) ||
        (c.hint?.toLowerCase().includes(q) ?? false)
    );
  }, [commands, query]);

  useEffect(() => {
    if (!commandPaletteOpen) return;
    previousFocusRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setQuery("");
    setActiveIndex(0);
    const focusTimer = window.setTimeout(() => inputRef.current?.focus(), 20);
    return () => {
      window.clearTimeout(focusTimer);
      const previous = previousFocusRef.current;
      if (previous && document.contains(previous)) {
        previous.focus();
      } else {
        inputRef.current?.blur();
      }
    };
  }, [commandPaletteOpen]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query]);

  useEffect(() => {
    if (!commandPaletteOpen) return;
    const active = document.getElementById(`command-palette-option-${activeIndex}`);
    active?.scrollIntoView?.({ block: "nearest" });
  }, [activeIndex, commandPaletteOpen, filtered]);

  if (!commandPaletteOpen) return null;

  const runItem = (item: CommandItem | undefined) => {
    if (!item || item.disabled) return;
    setCommandPaletteOpen(false);
    item.run();
  };

  const activeOption = filtered[activeIndex];

  return (
    <div
      role="presentation"
      className="fixed inset-0 z-50 flex items-start justify-center overflow-y-auto bg-black/60 px-3 pt-[12vh] pb-6 backdrop-blur-[2px] sm:px-4"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) setCommandPaletteOpen(false);
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Command Palette"
        tabIndex={-1}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Tab") {
            e.preventDefault();
            inputRef.current?.focus();
          }
        }}
        className="w-full min-w-0 max-w-[600px] overflow-hidden rounded-[8px] border border-[#323238] bg-[#161619] shadow-2xl"
      >
        <div className="flex min-w-0 items-center gap-2 border-b border-[#242429] px-3 py-3 sm:gap-3 sm:px-4">
          <Search className="h-4 w-4 shrink-0 text-[#9898A0]" aria-hidden="true" />
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-label="Search commands"
            aria-expanded="true"
            aria-autocomplete="list"
            aria-controls="command-palette-listbox"
            aria-activedescendant={
              activeOption ? `command-palette-option-${activeIndex}` : undefined
            }
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              const count = filtered.length;
              if (e.key === "ArrowDown") {
                e.preventDefault();
                e.stopPropagation();
                if (count > 0) setActiveIndex((i) => (i + 1) % count);
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                e.stopPropagation();
                if (count > 0) setActiveIndex((i) => (i - 1 + count) % count);
              } else if (e.key === "Home") {
                e.preventDefault();
                e.stopPropagation();
                setActiveIndex(0);
              } else if (e.key === "End") {
                e.preventDefault();
                e.stopPropagation();
                setActiveIndex(Math.max(0, count - 1));
              } else if (e.key === "PageDown") {
                e.preventDefault();
                e.stopPropagation();
                setActiveIndex((i) => Math.min(Math.max(0, count - 1), i + 5));
              } else if (e.key === "PageUp") {
                e.preventDefault();
                e.stopPropagation();
                setActiveIndex((i) => Math.max(0, i - 5));
              } else if (e.key === "Enter") {
                e.preventDefault();
                e.stopPropagation();
                runItem(filtered[activeIndex]);
              } else if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                setCommandPaletteOpen(false);
              }
            }}
            placeholder="Search actions and settings"
            className="min-w-0 flex-1 bg-transparent text-body text-[#EDEDEC] placeholder-[#9898A0] outline-none"
          />
          <kbd className="shrink-0 rounded-[3px] border border-[#242429] bg-[#111113] px-2 py-0.5 font-telemetry text-caption text-[#9898A0]">
            ESC
          </kbd>
        </div>

        <div
          id="command-palette-listbox"
          role="listbox"
          aria-label="Commands"
          className="max-h-[min(440px,calc(100dvh-12rem))] overflow-y-auto overflow-x-hidden overscroll-contain py-2"
        >
          {filtered.length === 0 ? (
            <div role="status" className="break-words px-4 py-8 text-center text-label text-[#9898A0]">
              Tidak ada aksi yang cocok dengan &ldquo;{query}&rdquo;.
            </div>
          ) : (
            filtered.map((item, idx) => {
              const Icon = item.icon;
              const selected = idx === activeIndex;
              return (
                <button
                  key={item.id}
                  id={`command-palette-option-${idx}`}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  aria-disabled={item.disabled || undefined}
                  tabIndex={-1}
                  onMouseEnter={() => setActiveIndex(idx)}
                  onClick={() => runItem(item)}
                  className={`flex w-full min-w-0 items-center justify-between gap-2 px-3 py-3 text-left text-label transition-colors sm:px-4 ${
                    selected ? "bg-[#1E1E22] text-[#EDEDEC]" : "text-[#9898A0]"
                  } ${item.disabled ? "cursor-not-allowed opacity-40" : ""}`}
                >
                  <span className="flex min-w-0 flex-1 items-center gap-2 sm:gap-3">
                    <Icon
                      className={`h-4 w-4 shrink-0 ${
                        selected ? "text-[#F2542D]" : "text-[#9898A0]"
                      }`}
                    />
                    <span className="shrink-0 font-telemetry text-caption uppercase text-[#9898A0]">
                      {item.group}
                    </span>
                    <span className="min-w-0 truncate text-[#EDEDEC]" title={item.label}>
                      {item.label}
                    </span>
                  </span>
                  {item.hint ? (
                    <kbd className="ml-2 shrink-0 rounded-[3px] border border-[#242429] bg-[#111113] px-2 py-0.5 font-telemetry text-caption text-[#9898A0]">
                      {item.hint}
                    </kbd>
                  ) : null}
                </button>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
