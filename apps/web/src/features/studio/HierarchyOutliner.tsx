import { useMemo, useRef, useState } from "react";
import {
  Box,
  ChevronDown,
  ChevronRight,
  Combine,
  Copy,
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
  Trash2,
} from "lucide-react";
import { useAuthStore } from "../../store/useAuthStore";
import {
  useSceneDocStore,
  type SceneGraphNode,
  type SceneNodeLock,
} from "../../store/useSceneDocStore";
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

function isLockedByOther(
  lock: SceneNodeLock | null,
  currentUser: { id?: string; displayName?: string } | null
): boolean {
  if (!lock) return false;
  if (lock.holderUserId) return lock.holderUserId !== currentUser?.id;
  const me = currentUser?.displayName?.split(" ")[0] ?? "You";
  return lock.displayName !== me;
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
    duplicateSelected,
    deleteSelected,
  } = useSceneDocStore();
  const currentUser = useAuthStore((s) => s.currentUser);
  const showToast = useAuthStore((s) => s.showToast);
  const { followUserId, setFollowUserId, toggleLeftPanel } = useViewportStore();

  const [search, setSearch] = useState("");
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(new Set());
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [draggedId, setDraggedId] = useState<string | null>(null);
  const [dropTargetId, setDropTargetId] = useState<string | "ROOT" | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const rowRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const cancelRenameRef = useRef(false);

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
    const out: Array<{
      node: SceneGraphNode;
      depth: number;
      hasChildren: boolean;
      parentId: string | null;
    }> = [];

    if (q) {
      for (const n of nodes) {
        if (n.name.toLowerCase().includes(q) || n.kind.toLowerCase().includes(q)) {
          out.push({
            node: n,
            depth: 0,
            hasChildren: (map.get(n.id)?.length ?? 0) > 0,
            parentId: null,
          });
        }
      }
      return { childrenByParent: map, rootNodes: map.get(null) ?? [], visibleFlat: out };
    }

    const walk = (parentKey: string | null, depth: number) => {
      const children = map.get(parentKey) ?? [];
      for (const child of children) {
        const hasChildren = (map.get(child.id)?.length ?? 0) > 0;
        out.push({ node: child, depth, hasChildren, parentId: parentKey });
        if (hasChildren && !collapsedIds.has(child.id)) {
          walk(child.id, depth + 1);
        }
      }
    };
    walk(null, 0);
    return { childrenByParent: map, rootNodes: map.get(null) ?? [], visibleFlat: out };
  }, [nodes, search, collapsedIds]);

  const activeRowId =
    (focusedId && visibleFlat.some((item) => item.node.id === focusedId) ? focusedId : null) ??
    (selectedNodeId && visibleFlat.some((item) => item.node.id === selectedNodeId)
      ? selectedNodeId
      : null) ??
    visibleFlat[0]?.node.id ??
    null;

  const focusRow = (id: string | null | undefined) => {
    if (!id) return;
    setFocusedId(id);
    const el = rowRefs.current.get(id);
    el?.focus();
  };

  const toggleCollapse = (id: string) => {
    setCollapsedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const startRename = (node: SceneGraphNode) => {
    if (isLockedByOther(node.lockedBy, currentUser)) {
      showToast(
        `Node "${node.name}" terkunci oleh ${node.lockedBy?.displayName ?? "pengguna lain"} — ganti nama dinonaktifkan.`
      );
      return;
    }
    cancelRenameRef.current = false;
    setEditingId(node.id);
    setDraftName(node.name);
  };

  const commitRename = () => {
    if (cancelRenameRef.current) {
      cancelRenameRef.current = false;
      setEditingId(null);
      return;
    }
    if (editingId && draftName.trim()) {
      const target = nodes.find((n) => n.id === editingId);
      if (target && isLockedByOther(target.lockedBy, currentUser)) {
        showToast(
          `Node "${target.name}" terkunci oleh ${target.lockedBy?.displayName ?? "pengguna lain"} — ganti nama dibatalkan.`
        );
      } else {
        renameNode(editingId, draftName.trim());
      }
    }
    setEditingId(null);
  };

  const handleDuplicateRow = (node: SceneGraphNode) => {
    if (isLockedByOther(node.lockedBy, currentUser)) {
      showToast(`Node "${node.name}" terkunci oleh pengguna lain — duplikasi dinonaktifkan.`);
      return;
    }
    if (selectedNodeIds.includes(node.id)) {
      const selectionLocked = nodes.some(
        (n) => selectedNodeIds.includes(n.id) && isLockedByOther(n.lockedBy, currentUser)
      );
      if (selectionLocked) {
        showToast("Selection berisi node yang terkunci oleh pengguna lain — duplikasi dinonaktifkan.");
        return;
      }
    } else {
      selectNode(node.id, false);
    }
    duplicateSelected();
  };

  const handleDeleteRow = (node: SceneGraphNode) => {
    if (isLockedByOther(node.lockedBy, currentUser)) {
      showToast(`Node "${node.name}" terkunci oleh pengguna lain — hapus dinonaktifkan.`);
      return;
    }
    if (selectedNodeIds.includes(node.id)) {
      const selectionLocked = nodes.some(
        (n) => selectedNodeIds.includes(n.id) && isLockedByOther(n.lockedBy, currentUser)
      );
      if (selectionLocked) {
        showToast("Selection berisi node yang terkunci oleh pengguna lain — hapus dinonaktifkan.");
        return;
      }
      deleteSelected();
      return;
    }
    selectNode(node.id, false);
    deleteSelected();
  };

  const handleRowKeyDown = (
    e: React.KeyboardEvent<HTMLDivElement>,
    index: number,
    node: SceneGraphNode,
    hasChildren: boolean
  ) => {
    if (e.target !== e.currentTarget) return;
    if (e.repeat && ["Delete", "Backspace", "Enter", " ", "F2"].includes(e.key)) return;
    const item = visibleFlat[index];
    if (!item) return;

    switch (e.key) {
      case "ArrowDown": {
        e.preventDefault();
        e.stopPropagation();
        focusRow(visibleFlat[Math.min(visibleFlat.length - 1, index + 1)]?.node.id);
        break;
      }
      case "ArrowUp": {
        e.preventDefault();
        e.stopPropagation();
        focusRow(visibleFlat[Math.max(0, index - 1)]?.node.id);
        break;
      }
      case "Home": {
        e.preventDefault();
        e.stopPropagation();
        focusRow(visibleFlat[0]?.node.id);
        break;
      }
      case "End": {
        e.preventDefault();
        e.stopPropagation();
        focusRow(visibleFlat[visibleFlat.length - 1]?.node.id);
        break;
      }
      case "ArrowRight": {
        e.preventDefault();
        e.stopPropagation();
        if (hasChildren && !search) {
          if (collapsedIds.has(node.id)) {
            toggleCollapse(node.id);
          } else {
            const next = visibleFlat[index + 1];
            if (next && next.depth > item.depth) focusRow(next.node.id);
          }
        }
        break;
      }
      case "ArrowLeft": {
        e.preventDefault();
        e.stopPropagation();
        if (hasChildren && !search && !collapsedIds.has(node.id)) {
          toggleCollapse(node.id);
        } else if (item.parentId) {
          focusRow(item.parentId);
        }
        break;
      }
      case "Enter":
      case " ": {
        e.preventDefault();
        e.stopPropagation();
        selectNode(node.id, e.shiftKey);
        break;
      }
      case "F2": {
        e.preventDefault();
        e.stopPropagation();
        startRename(node);
        break;
      }
      case "Delete":
      case "Backspace": {
        e.preventDefault();
        e.stopPropagation();
        handleDeleteRow(node);
        break;
      }
      case "Escape": {
        e.preventDefault();
        e.stopPropagation();
        e.currentTarget.blur();
        break;
      }
      default:
        break;
    }
  };

  void childrenByParent;
  void rootNodes;

  return (
    <div className="flex h-full flex-col bg-[#161619]">
      {/* Header */}
      <div className="flex h-11 shrink-0 items-center justify-between border-b border-[#242429] px-4">
        <span className="text-caption font-semibold tracking-[0.06em] text-[#9898A0] uppercase">
          Outliner ({nodes.length})
        </span>
        <div className="flex items-center gap-2">
          <button
            type="button"
            title="Add Object (Shift+A)"
            aria-label="Add object"
            onClick={() => (onQuickAdd ? onQuickAdd() : addPrimitive("box"))}
            className="flex h-8 w-8 items-center justify-center rounded-[4px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#F2542D]"
          >
            <Plus className="h-4 w-4" />
          </button>
          <button
            type="button"
            title="Collapse Outliner ([)"
            aria-label="Collapse outliner"
            onClick={() => toggleLeftPanel()}
            className="flex h-8 w-8 items-center justify-center rounded-[4px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
          >
            <PanelLeftClose className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Search */}
      <div className="border-b border-[#242429] px-3 py-2.5">
        <div className="flex items-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-2">
          <Search className="h-4 w-4 text-[#9898A0]" aria-hidden="true" />
          <input
            type="text"
            aria-label="Filter hierarchy nodes"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.stopPropagation();
                if (search) setSearch("");
                else e.currentTarget.blur();
              }
            }}
            placeholder="Filter nodes"
            className="w-full bg-transparent text-body text-[#EDEDEC] placeholder-[#9898A0] outline-none"
          />
        </div>
      </div>

      {/* Recursive Tree */}
      <div
        role="tree"
        aria-label="Scene hierarchy"
        aria-multiselectable="true"
        className="flex-1 overflow-y-auto py-1.5"
      >
        {visibleFlat.map(({ node, depth, hasChildren }, index) => {
          const isSelected = selectedNodeIds.includes(node.id) || node.id === selectedNodeId;
          const Icon = kindIcon(node.kind);
          const isDropTarget = dropTargetId === node.id;
          const lockedByOther = isLockedByOther(node.lockedBy, currentUser);
          const expanded = hasChildren && !search ? !collapsedIds.has(node.id) : undefined;

          return (
            <div
              key={node.id}
              ref={(el) => {
                if (el) rowRefs.current.set(node.id, el);
                else rowRefs.current.delete(node.id);
              }}
              role="treeitem"
              aria-level={depth + 1}
              aria-selected={isSelected}
              aria-expanded={expanded}
              aria-disabled={lockedByOther || undefined}
              aria-label={`${node.name}, ${node.kind}${
                lockedByOther ? `, locked by ${node.lockedBy?.displayName ?? "another user"}` : ""
              }`}
              tabIndex={activeRowId === node.id ? 0 : -1}
              onFocus={() => setFocusedId(node.id)}
              onKeyDown={(e) => handleRowKeyDown(e, index, node, hasChildren)}
              draggable={editingId !== node.id && !lockedByOther}
              onDragStart={(e) => {
                if (lockedByOther) {
                  e.preventDefault();
                  return;
                }
                setDraggedId(node.id);
                e.dataTransfer.setData("text/plain", node.id);
                e.dataTransfer.effectAllowed = "move";
              }}
              onDragOver={(e) => {
                if (lockedByOther) return;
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
                if (!sourceId || sourceId === node.id) return;
                const sourceNode = nodes.find((n) => n.id === sourceId);
                if (
                  isLockedByOther(sourceNode?.lockedBy ?? null, currentUser) ||
                  lockedByOther
                ) {
                  showToast("Reparent dibatalkan karena node sumber/target terkunci pengguna lain.");
                  return;
                }
                reparentNode(sourceId, node.id);
              }}
              onDragEnd={() => {
                setDraggedId(null);
                setDropTargetId(null);
              }}
              onClick={(e) => selectNode(node.id, e.shiftKey)}
              onDoubleClick={() => startRename(node)}
              style={{ paddingLeft: `${12 + depth * 16}px` }}
              className={`group flex h-10 w-full cursor-pointer items-center justify-between gap-2 pr-3 text-left text-label transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#22D3EE] ${
                isDropTarget
                  ? "border border-dashed border-[#22D3EE] bg-[#1E1E22]"
                  : isSelected
                    ? "bg-[#1E1E22] text-[#EDEDEC]"
                    : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              } ${!node.visible ? "opacity-50" : ""} ${
                lockedByOther ? "cursor-not-allowed" : ""
              }`}
            >
              <div className="flex min-w-0 items-center gap-2">
                {hasChildren && !search ? (
                  <button
                    type="button"
                    aria-label={collapsedIds.has(node.id) ? "Expand children" : "Collapse children"}
                    aria-expanded={!collapsedIds.has(node.id)}
                    onClick={(e) => {
                      e.stopPropagation();
                      toggleCollapse(node.id);
                    }}
                    className="flex h-7 w-7 shrink-0 items-center justify-center text-[#9898A0] hover:text-[#EDEDEC]"
                  >
                    {collapsedIds.has(node.id) ? (
                      <ChevronRight className="h-4 w-4" />
                    ) : (
                      <ChevronDown className="h-4 w-4" />
                    )}
                  </button>
                ) : (
                  <span className="inline-block w-7 shrink-0" />
                )}

                <Icon
                  className={`h-4 w-4 shrink-0 ${
                    node.kind === "light"
                      ? "text-[#FBBF24]"
                      : node.kind === "csg"
                        ? "text-[#22D3EE]"
                        : isSelected
                          ? "text-[#F2542D]"
                          : "text-[#9898A0]"
                  }`}
                />

                {editingId === node.id ? (
                  <input
                    autoFocus
                    type="text"
                    aria-label={`Rename ${node.name}`}
                    value={draftName}
                    onChange={(e) => setDraftName(e.target.value)}
                    onBlur={commitRename}
                    onKeyDown={(e) => {
                      e.stopPropagation();
                      if (e.key === "Enter") {
                        e.preventDefault();
                        commitRename();
                      }
                      if (e.key === "Escape") {
                        e.preventDefault();
                        cancelRenameRef.current = true;
                        setEditingId(null);
                        e.currentTarget.blur();
                      }
                    }}
                    onClick={(e) => e.stopPropagation()}
                    className="w-full rounded-[3px] border border-[#F2542D] bg-[#111113] px-1.5 py-0.5 font-telemetry text-label text-[#EDEDEC] outline-none"
                  />
                ) : (
                  <span className="truncate font-telemetry text-label">{node.name}</span>
                )}
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                {node.lockedBy ? (
                  <span
                    className="inline-flex items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-0.5 font-telemetry text-caption"
                    style={{ color: node.lockedBy.color }}
                  >
                    <Lock className="h-3 w-3" />
                    {node.lockedBy.displayName} &bull; #{node.lockedBy.fencingToken}
                  </span>
                ) : null}

                <button
                  type="button"
                  title={
                    lockedByOther
                      ? "Locked by another user"
                      : `Duplicate ${node.name} (Shift+D)`
                  }
                  aria-label={`Duplicate ${node.name}`}
                  disabled={lockedByOther}
                  onClick={(e) => {
                    e.stopPropagation();
                    handleDuplicateRow(node);
                  }}
                  className="flex h-7 w-7 items-center justify-center rounded-[4px] text-[#9898A0] hover:text-[#EDEDEC] disabled:cursor-not-allowed disabled:opacity-30"
                >
                  <Copy className="h-3.5 w-3.5" />
                </button>

                <button
                  type="button"
                  title={lockedByOther ? "Locked by another user" : `Delete ${node.name} (Del)`}
                  aria-label={`Delete ${node.name}`}
                  disabled={lockedByOther}
                  onClick={(e) => {
                    e.stopPropagation();
                    handleDeleteRow(node);
                  }}
                  className="flex h-7 w-7 items-center justify-center rounded-[4px] text-[#9898A0] hover:text-[#F87171] disabled:cursor-not-allowed disabled:opacity-30"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>

                <button
                  type="button"
                  title={
                    lockedByOther
                      ? "Locked by another user"
                      : node.visible
                        ? "Hide node (H)"
                        : "Show node (H)"
                  }
                  aria-label={node.visible ? "Hide node" : "Show node"}
                  disabled={lockedByOther}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (isLockedByOther(node.lockedBy, currentUser)) {
                      showToast(
                        `Node "${node.name}" terkunci oleh pengguna lain — visibilitas dinonaktifkan.`
                      );
                      return;
                    }
                    toggleNodeVisibility(node.id);
                  }}
                  className={`flex h-7 w-7 items-center justify-center rounded-[4px] text-[#9898A0] hover:text-[#EDEDEC] disabled:cursor-not-allowed disabled:opacity-30 ${
                    !node.visible ? "opacity-100" : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"
                  }`}
                >
                  {node.visible ? (
                    <Eye className="h-3.5 w-3.5" />
                  ) : (
                    <EyeOff className="h-3.5 w-3.5" />
                  )}
                </button>
              </div>
            </div>
          );
        })}

        {visibleFlat.length === 0 ? (
          <div className="px-4 py-10 text-center">
            <p className="text-label text-[#9898A0]">Belum ada objek.</p>
            <p className="mt-1 text-caption text-[#9898A0]">Tekan Shift+A untuk menambah objek.</p>
          </div>
        ) : null}

        {/* Explicit Root Drop Zone */}
        {draggedId ? (
          <div
            role="region"
            aria-label="Move to root level"
            onDragOver={(e) => {
              const source = nodes.find((n) => n.id === draggedId);
              if (isLockedByOther(source?.lockedBy ?? null, currentUser)) return;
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
              if (!sourceId) return;
              const source = nodes.find((n) => n.id === sourceId);
              if (isLockedByOther(source?.lockedBy ?? null, currentUser)) {
                showToast("Reparent dibatalkan karena node sumber terkunci pengguna lain.");
                return;
              }
              reparentNode(sourceId, null);
            }}
            className={`mx-3 mt-2.5 rounded-[4px] border border-dashed px-3 py-2.5 text-center font-telemetry text-caption ${
              dropTargetId === "ROOT"
                ? "border-[#22D3EE] bg-[#1E1E22] text-[#22D3EE]"
                : "border-[#323238] text-[#9898A0]"
            }`}
          >
            Drop here for root level
          </div>
        ) : null}
      </div>

      {/* Live collaborator cursors (click to follow camera) */}
      {remoteCursors.length > 0 ? (
        <div className="border-t border-[#242429] p-3">
          <div className="mb-2 font-telemetry text-caption tracking-[0.04em] text-[#9898A0] uppercase">
            Collaborators
          </div>
          <div className="space-y-1.5 font-telemetry text-caption">
            {remoteCursors.map((c) => {
              const following = followUserId === c.userId;
              return (
                <button
                  key={c.userId}
                  type="button"
                  aria-pressed={following}
                  onClick={() => setFollowUserId(following ? null : c.userId)}
                  className={`flex w-full items-center justify-between rounded-[4px] px-2 py-1.5 text-left transition-colors ${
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
      ) : null}
    </div>
  );
}
