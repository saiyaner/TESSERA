import { useEffect } from "react";
import { useSceneDocStore } from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (target.isContentEditable) return true;
  return Boolean(target.closest("[contenteditable='true']"));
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

      if (isEditableTarget(e.target)) return;

      const vp = useViewportStore.getState();
      const doc = useSceneDocStore.getState();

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
          doc.deleteSelected();
          break;
        case "h":
          if (doc.selectedNodeId) {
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
