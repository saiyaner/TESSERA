import { useMemo, useState } from "react";
import {
  Box,
  ChevronDown,
  ChevronRight,
  Combine,
  Eye,
  EyeOff,
  Folder,
  Hexagon,
  Layers,
  Lock,
  PanelLeftClose,
  Plus,
  Search,
  Sun,
} from "lucide-react";
import { useSceneDocStore, type SceneGraphNode } from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";
import type { NodeKind } from "../../sync/yjsSceneBinding";

function kindIcon(kind: NodeKind) {
  switch (kind) {
    case "primitive":
      return Box;
    case "csg":
      return Combine;
    case "group":
      return Folder;
    case "light":
      return Sun;
    case "glb_part":
      return Layers;
    case "editable_mesh":
      return Hexagon;
  }
}

export function HierarchyOutliner({
  onQuickAdd,
}: {
  onQuickAdd?: () => void;
}) {
  const {
    nodes,
    selectedNodeId,
    selectedNodeIds,
    selectNode,
    renameNode,
    toggleNodeVisibility,
    reparentNode,
    addPrimitive,
    remoteCursors,
  } = useSceneDocStore();
  const { followUserId, setFollowUserId, toggleLeftPanel } = useViewportStore();

  const [search, setSearch] = useState("");
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(new Set());
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [draggedId, setDraggedId] = useState<string | null>(null);
  const [dropTargetId, setDropTargetId] = useState<string | "ROOT" | null>(null);

  const { childrenByParent, rootNodes, visibleFlat } = useMemo(() => {
    const idSet = new Set(nodes.map((n) => n.id));
    const map = new Map<string | null, SceneGraphNode[]>();
    for (const node of nodes) {
      const parentKey = node.parentId && idSet.has(node.parentId) ? node.parentId : null;
      const list = map.get(parentKey);
      if (list) list.push(node);
      else map.set(parentKey, [node]);
    }

    const q = search.trim().toLowerCase();
    const out: Array<{ node: SceneGraphNode; depth: number; hasChildren: boolean }> = [];

    if (q) {
      for (const n of nodes) {
        if (n.name.toLowerCase().includes(q) || n.kind.toLowerCase().includes(q)) {
          out.push({ node: n, depth: 0, hasChildren: (map.get(n.id)?.length ?? 0) > 0 });
        }
      }
      return { childrenByParent: map, rootNodes: map.get(null) ?? [], visibleFlat: out };
    }

    const walk = (parentKey: string | null, depth: number) => {
      const children = map.get(parentKey) ?? [];
      for (const child of children) {
        const hasChildren = (map.get(child.id)?.length ?? 0) > 0;
        out.push({ node: child, depth, hasChildren });
        if (hasChildren && !collapsedIds.has(child.id)) {
          walk(child.id, depth + 1);
        }
      }
    };
    walk(null, 0);
    return { childrenByParent: map, rootNodes: map.get(null) ?? [], visibleFlat: out };
  }, [nodes, search, collapsedIds]);

  const toggleCollapse = (id: string) => {
    setCollapsedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const commitRename = () => {
    if (editingId && draftName.trim()) {
      renameNode(editingId, draftName.trim());
    }
    setEditingId(null);
  };

  void childrenByParent;
  void rootNodes;

  return (
    <div className="flex h-full flex-col bg-[#161619]">
      {/* Header */}
      <div className="flex h-[34px] shrink-0 items-center justify-between border-b border-[#242429] px-2.5">
        <span className="text-[11px] font-medium tracking-[0.04em] text-[#5C5C64] uppercase">
          Outliner ({nodes.length})
        </span>
        <div className="flex items-center gap-1">
          <button
            type="button"
            title="Add Object (Shift+A)"
            onClick={() => (onQuickAdd ? onQuickAdd() : addPrimitive("box"))}
            className="flex h-5 w-5 items-center justify-center rounded-[3px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#F2542D]"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Collapse Outliner ([)"
            onClick={toggleLeftPanel}
            className="flex h-5 w-5 items-center justify-center rounded-[3px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
          >
            <PanelLeftClose className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Search */}
      <div className="border-b border-[#242429] px-2 py-1.5">
        <div className="flex items-center gap-1.5 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1">
          <Search className="h-3 w-3 text-[#5C5C64]" />
          <input
            type="text"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Filter nodes..."
            className="w-full bg-transparent text-[11px] text-[#EDEDEC] placeholder-[#5C5C64] outline-none"
          />
        </div>
      </div>

      {/* Recursive Tree */}
      <div className="flex-1 overflow-y-auto py-1">
        {visibleFlat.map(({ node, depth, hasChildren }) => {
          const isSelected = selectedNodeIds.includes(node.id) || node.id === selectedNodeId;
          const Icon = kindIcon(node.kind);
          const isDropTarget = dropTargetId === node.id;

          return (
            <div
              key={node.id}
              draggable={editingId !== node.id}
              onDragStart={(e) => {
                setDraggedId(node.id);
                e.dataTransfer.setData("text/plain", node.id);
                e.dataTransfer.effectAllowed = "move";
              }}
              onDragOver={(e) => {
                e.preventDefault();
                if (draggedId && draggedId !== node.id) {
                  setDropTargetId(node.id);
                }
              }}
              onDragLeave={() => {
                if (dropTargetId === node.id) setDropTargetId(null);
              }}
              onDrop={(e) => {
                e.preventDefault();
                const sourceId = draggedId ?? e.dataTransfer.getData("text/plain");
                setDropTargetId(null);
                setDraggedId(null);
                if (sourceId && sourceId !== node.id) {
                  reparentNode(sourceId, node.id);
                }
              }}
              onDragEnd={() => {
                setDraggedId(null);
                setDropTargetId(null);
              }}
              onClick={(e) => selectNode(node.id, e.shiftKey)}
              onDoubleClick={() => {
                setEditingId(node.id);
                setDraftName(node.name);
              }}
              style={{ paddingLeft: `${8 + depth * 14}px` }}
              className={`group flex h-[32px] w-full cursor-pointer items-center justify-between gap-1 pr-2 text-left text-[12px] transition-colors ${
                isDropTarget
                  ? "border border-dashed border-[#22D3EE] bg-[#1E1E22]"
                  : isSelected
                    ? "bg-[#1E1E22] text-[#EDEDEC]"
                    : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              } ${!node.visible ? "opacity-50" : ""}`}
            >
              <div className="flex min-w-0 items-center gap-1">
                {hasChildren && !search ? (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      toggleCollapse(node.id);
                    }}
                    className="flex h-4 w-4 shrink-0 items-center justify-center text-[#5C5C64] hover:text-[#EDEDEC]"
                  >
                    {collapsedIds.has(node.id) ? (
                      <ChevronRight className="h-3 w-3" />
                    ) : (
                      <ChevronDown className="h-3 w-3" />
                    )}
                  </button>
                ) : (
                  <span className="inline-block w-4 shrink-0" />
                )}

                <Icon
                  className={`h-3.5 w-3.5 shrink-0 ${
                    node.kind === "light"
                      ? "text-[#FBBF24]"
                      : node.kind === "csg"
                        ? "text-[#22D3EE]"
                        : isSelected
                          ? "text-[#F2542D]"
                          : "text-[#5C5C64]"
                  }`}
                />

                {editingId === node.id ? (
                  <input
                    autoFocus
                    type="text"
                    value={draftName}
                    onChange={(e) => setDraftName(e.target.value)}
                    onBlur={commitRename}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") commitRename();
                      if (e.key === "Escape") setEditingId(null);
                    }}
                    onClick={(e) => e.stopPropagation()}
                    className="w-full rounded-[2px] border border-[#F2542D] bg-[#111113] px-1 font-telemetry text-[11px] text-[#EDEDEC] outline-none"
                  />
                ) : (
                  <span className="truncate font-telemetry text-[11px]">{node.name}</span>
                )}
              </div>

              <div className="flex shrink-0 items-center gap-1">
                {node.lockedBy ? (
                  <span
                    className="inline-flex items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 font-telemetry text-[10px]"
                    style={{ color: node.lockedBy.color }}
                  >
                    <Lock className="h-2.5 w-2.5" />
                    {node.lockedBy.displayName} &bull; #{node.lockedBy.fencingToken}
                  </span>
                ) : null}

                <button
                  type="button"
                  title={node.visible ? "Hide node (H)" : "Show node (H)"}
                  onClick={(e) => {
                    e.stopPropagation();
                    toggleNodeVisibility(node.id);
                  }}
                  className={`flex h-5 w-5 items-center justify-center rounded-[3px] text-[#5C5C64] hover:text-[#EDEDEC] ${
                    !node.visible ? "opacity-100" : "opacity-0 group-hover:opacity-100"
                  }`}
                >
                  {node.visible ? <Eye className="h-3 w-3" /> : <EyeOff className="h-3 w-3" />}
                </button>
              </div>
            </div>
          );
        })}

        {/* Explicit Root Drop Zone */}
        {draggedId ? (
          <div
            onDragOver={(e) => {
              e.preventDefault();
              setDropTargetId("ROOT");
            }}
            onDragLeave={() => {
              if (dropTargetId === "ROOT") setDropTargetId(null);
            }}
            onDrop={(e) => {
              e.preventDefault();
              const sourceId = draggedId ?? e.dataTransfer.getData("text/plain");
              setDropTargetId(null);
              setDraggedId(null);
              if (sourceId) reparentNode(sourceId, null);
            }}
            className={`mx-2 mt-2 rounded-[4px] border border-dashed px-2 py-2 text-center font-telemetry text-[10px] ${
              dropTargetId === "ROOT"
                ? "border-[#22D3EE] bg-[#1E1E22] text-[#22D3EE]"
                : "border-[#323238] text-[#5C5C64]"
            }`}
          >
            Drop here for root level
          </div>
        ) : null}
      </div>

      {/* Live Raycast Cursor Telemetry (click to follow camera) */}
      <div className="border-t border-[#242429] p-2.5">
        <div className="mb-1.5 font-telemetry text-[10px] tracking-[0.04em] text-[#5C5C64] uppercase">
          Live Raycast Cursors (60 Hz)
        </div>
        <div className="space-y-1 font-telemetry text-[11px]">
          {remoteCursors.map((c) => {
            const following = followUserId === c.userId;
            return (
              <button
                key={c.userId}
                type="button"
                onClick={() => setFollowUserId(following ? null : c.userId)}
                className={`flex w-full items-center justify-between rounded-[3px] px-1.5 py-0.5 text-left transition-colors ${
                  following ? "bg-[#1E1E22] ring-1 ring-[#F2542D]" : "hover:bg-[#1E1E22]"
                }`}
              >
                <span style={{ color: c.color }}>
                  {c.displayName}
                  {following ? " • Following" : ""}
                </span>
                <span className="text-[#9898A0]">
                  [{c.position.map((v) => v.toFixed(1)).join(", ")}]
                </span>
              </button>
            );
          })}
        </div>
      </div>
    </div>
  );
}
