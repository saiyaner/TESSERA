import { useEffect } from "react";
import { useAuthStore } from "../../store/useAuthStore";
import { useSceneDocStore, type SceneGraphNode, type SceneNodeLock } from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";

const TEXT_INPUT_TYPES = new Set([
  "text",
  "search",
  "email",
  "url",
  "tel",
  "password",
  "number",
  "date",
  "datetime-local",
  "month",
  "week",
  "time",
]);

/** Only actual text-entry controls should swallow viewport hotkeys (`AUDIT-P1-35`). */
function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  if (target.closest("[contenteditable='true']")) return true;
  if (target.tagName === "TEXTAREA") return true;
  if (target.tagName === "INPUT") {
    const inputType = (target as HTMLInputElement).type.toLowerCase() || "text";
    return TEXT_INPUT_TYPES.has(inputType);
  }
  return false;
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

function hasLockedSelection(nodes: SceneGraphNode[]): boolean {
  const doc = useSceneDocStore.getState();
  const user = useAuthStore.getState().currentUser;
  const selectedIds = new Set(doc.selectedNodeIds);
  if (doc.selectedNodeId) selectedIds.add(doc.selectedNodeId);
  return nodes.some(
    (node) => selectedIds.has(node.id) && isLockedByOther(node.lockedBy, user)
  );
}

/**
 * Global keyboard shortcut manager blending Figma-first ergonomics with
 * Blender power hotkeys (`V/G/R/S`, `X/Y/Z`, `Tab`, `1/2/3`, `E/I/Ctrl+B`,
 * `Shift+A`, `Shift+D`, `Ctrl+K`, etc.).
 */
export function useStudioShortcuts({
  onFocusSelected,
  onToggleQuickAdd,
  onToggleEditMode,
  onQuickExtrude,
  onQuickInset,
  onQuickBevel,
  enabled = true,
}: {
  onFocusSelected: () => void;
  onToggleQuickAdd: () => void;
  onToggleEditMode?: () => void;
  onQuickExtrude?: () => void;
  onQuickInset?: () => void;
  onQuickBevel?: () => void;
  enabled?: boolean;
}) {
  useEffect(() => {
    if (!enabled) return;

    const handleKeyDown = (e: KeyboardEvent) => {
      // Discrete shortcuts must never auto-repeat while a key is held down
      // (holding Backspace previously cascaded scene deletion).
      if (e.repeat) return;

      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();

      if (mod && key === "k") {
        e.preventDefault();
        const vp = useViewportStore.getState();
        vp.setCommandPaletteOpen(!vp.commandPaletteOpen);
        return;
      }

      if (key === "escape") {
        const vp = useViewportStore.getState();
        if (vp.commandPaletteOpen) {
          vp.setCommandPaletteOpen(false);
          return;
        }
        // While typing in an input, Escape must blur the field first instead
        // of clearing scene selection or exiting edit mode.
        if (isEditableTarget(e.target)) {
          (e.target as HTMLElement).blur();
          return;
        }
        if (vp.editorMode === "edit") {
          const hasSubSel =
            vp.selectedVertexIds.length > 0 ||
            vp.selectedEdgeIds.length > 0 ||
            vp.selectedFaceIds.length > 0;
          if (hasSubSel) {
            vp.clearEditSelection();
          } else {
            vp.setEditorMode("object");
          }
          return;
        }
        if (vp.activeGizmoAxis !== null) {
          vp.setActiveGizmoAxis(null);
          return;
        }
        useSceneDocStore.getState().selectNode("", false);
        return;
      }

      // Typing in text inputs must never trigger viewport hotkeys.
      if (isEditableTarget(e.target)) return;

      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();
      const guardLockedSelection = (actionLabel: string): boolean => {
        if (!hasLockedSelection(doc.nodes)) return false;
        useAuthStore
          .getState()
          .showToast(`Node terkunci oleh pengguna lain — ${actionLabel} dinonaktifkan.`);
        return true;
      };

      if (key === "tab") {
        e.preventDefault();
        if (onToggleEditMode) {
          onToggleEditMode();
        } else {
          vp.setEditorMode(vp.editorMode === "edit" ? "object" : "edit");
        }
        return;
      }

      if (mod) {
        if (key === "z" && !e.shiftKey) {
          e.preventDefault();
          doc.undo();
          return;
        }
        if ((key === "z" && e.shiftKey) || key === "y") {
          e.preventDefault();
          doc.redo();
          return;
        }
        if (key === "g") {
          e.preventDefault();
          if (guardLockedSelection("group")) return;
          doc.groupSelection();
          return;
        }
        if (key === "b" && vp.editorMode === "edit") {
          e.preventDefault();
          onQuickBevel?.();
          return;
        }
        return;
      }

      if (e.shiftKey) {
        if (key === "a") {
          e.preventDefault();
          onToggleQuickAdd();
          return;
        }
        if (key === "d") {
          e.preventDefault();
          if (guardLockedSelection("duplikasi")) return;
          doc.duplicateSelected();
          return;
        }
        return;
      }

      if (vp.editorMode === "edit") {
        if (key === "1") {
          vp.setEditSubMode("vertex");
          return;
        }
        if (key === "2") {
          vp.setEditSubMode("edge");
          return;
        }
        if (key === "3") {
          vp.setEditSubMode("face");
          return;
        }
        if (key === "e") {
          onQuickExtrude?.();
          return;
        }
        if (key === "i") {
          onQuickInset?.();
          return;
        }
      }

      switch (key) {
        case "v":
          vp.setActiveTool("select");
          break;
        case "g":
          vp.setActiveTool("translate");
          break;
        case "r":
          vp.setActiveTool("rotate");
          break;
        case "s":
          vp.setActiveTool("scale");
          break;
        case "x":
          vp.setActiveGizmoAxis(vp.activeGizmoAxis === "X" ? null : "X");
          break;
        case "y":
          vp.setActiveGizmoAxis(vp.activeGizmoAxis === "Y" ? null : "Y");
          break;
        case "z":
          vp.setActiveGizmoAxis(vp.activeGizmoAxis === "Z" ? null : "Z");
          break;
        case "delete":
        case "backspace":
          e.preventDefault();
          if (guardLockedSelection("hapus")) return;
          doc.deleteSelected();
          break;
        case "h":
          if (doc.selectedNodeId) {
            if (guardLockedSelection("visibilitas")) return;
            doc.toggleNodeVisibility(doc.selectedNodeId);
          }
          break;
        case "f":
          onFocusSelected();
          break;
        case "[":
          vp.toggleLeftPanel();
          break;
        case "]":
          vp.toggleRightPanel();
          break;
        default:
          break;
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [
    enabled,
    onFocusSelected,
    onToggleQuickAdd,
    onToggleEditMode,
    onQuickExtrude,
    onQuickInset,
    onQuickBevel,
  ]);
}
