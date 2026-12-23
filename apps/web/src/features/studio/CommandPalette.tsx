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
  run: () => void;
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
  const { showToast } = useAuthStore();

  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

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
        run: () => groupSelection(),
      },
      {
        id: "csg-union",
        group: "Modeling",
        label: "CSG Boolean: Union",
        icon: Combine,
        run: () => createCsgFromSelection("union"),
      },
      {
        id: "csg-subtract",
        group: "Modeling",
        label: "CSG Boolean: Subtract",
        icon: Combine,
        run: () => createCsgFromSelection("subtract"),
      },
      {
        id: "csg-intersect",
        group: "Modeling",
        label: "CSG Boolean: Intersect",
        icon: Combine,
        run: () => createCsgFromSelection("intersect"),
      },
      {
        id: "dup-sel",
        group: "Modeling",
        label: "Duplicate Selected",
        hint: "Shift+D",
        icon: Layers,
        run: duplicateSelected,
      },
      {
        id: "del-sel",
        group: "Modeling",
        label: "Delete Selected",
        hint: "Del",
        icon: Layers,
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
    if (commandPaletteOpen) {
      setQuery("");
      setActiveIndex(0);
      window.setTimeout(() => inputRef.current?.focus(), 20);
    }
  }, [commandPaletteOpen]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query]);

  if (!commandPaletteOpen) return null;

  const runItem = (item: CommandItem | undefined) => {
    if (!item) return;
    setCommandPaletteOpen(false);
    item.run();
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/60 pt-[12vh] backdrop-blur-[2px]"
      onMouseDown={() => setCommandPaletteOpen(false)}
    >
      <div
        role="dialog"
        aria-label="Command Palette"
        onMouseDown={(e) => e.stopPropagation()}
        className="w-full max-w-[520px] overflow-hidden rounded-[8px] border border-[#323238] bg-[#161619] shadow-2xl"
      >
        <div className="flex items-center gap-2 border-b border-[#242429] px-3 py-2.5">
          <Search className="h-4 w-4 text-[#9898A0]" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown") {
                e.preventDefault();
                setActiveIndex((i) => Math.min(filtered.length - 1, i + 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setActiveIndex((i) => Math.max(0, i - 1));
              } else if (e.key === "Enter") {
                e.preventDefault();
                runItem(filtered[activeIndex]);
              } else if (e.key === "Escape") {
                e.preventDefault();
                setCommandPaletteOpen(false);
              }
            }}
            placeholder="Search actions, primitives, lighting, export, pipeline..."
            className="w-full bg-transparent text-[13px] text-[#EDEDEC] placeholder-[#5C5C64] outline-none"
          />
          <kbd className="rounded-[3px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 font-telemetry text-[10px] text-[#5C5C64]">
            ESC
          </kbd>
        </div>

        <div className="max-h-[340px] overflow-y-auto py-1">
          {filtered.length === 0 ? (
            <div className="px-4 py-6 text-center text-[12px] text-[#5C5C64]">
              Tidak ada aksi yang cocok dengan &ldquo;{query}&rdquo;.
            </div>
          ) : (
            filtered.map((item, idx) => {
              const Icon = item.icon;
              const selected = idx === activeIndex;
              return (
                <button
                  key={item.id}
                  type="button"
                  onMouseEnter={() => setActiveIndex(idx)}
                  onClick={() => runItem(item)}
                  className={`flex w-full items-center justify-between px-3 py-2 text-left text-[12px] transition-colors ${
                    selected ? "bg-[#1E1E22] text-[#EDEDEC]" : "text-[#9898A0]"
                  }`}
                >
                  <span className="flex items-center gap-2.5">
                    <Icon
                      className={`h-3.5 w-3.5 ${
                        selected ? "text-[#F2542D]" : "text-[#5C5C64]"
                      }`}
                    />
                    <span className="font-telemetry text-[10px] uppercase text-[#5C5C64]">
                      {item.group}
                    </span>
                    <span className="text-[#EDEDEC]">{item.label}</span>
                  </span>
                  {item.hint ? (
                    <kbd className="rounded-[3px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 font-telemetry text-[10px] text-[#5C5C64]">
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
