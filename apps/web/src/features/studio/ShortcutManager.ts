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

interface ShortcutTargetLike {
  tagName?: unknown;
  type?: unknown;
  isContentEditable?: unknown;
  closest?: (selector: string) => unknown;
}

const INTERACTIVE_TARGET_SELECTOR = [
  "button",
  "a[href]",
  "input",
  "select",
  "textarea",
  "summary",
  '[role="button"]',
  '[role="tab"]',
  '[role="menuitem"]',
  '[role="option"]',
  '[role="treeitem"]',
  '[role="combobox"]',
].join(", ");

/** Only actual text-entry controls should swallow viewport hotkeys (`AUDIT-P1-35`). */
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as ShortcutTargetLike;
  const tagName = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  const contentEditable = el.isContentEditable === true;
  if (!tagName && !contentEditable) return false;
  if (contentEditable) return true;
  if (typeof el.closest === "function" && el.closest("[contenteditable='true']")) return true;
  if (tagName === "TEXTAREA") return true;
  if (tagName === "INPUT") {
    const inputType = (typeof el.type === "string" && el.type.toLowerCase()) || "text";
    return TEXT_INPUT_TYPES.has(inputType);
  }
  return false;
}

/**
 * Tab must keep its native focus-traversal behavior on buttons, links, fields
 * and composite widgets so keyboard / screen-reader users can move focus. The
 * global Object/Edit Tab shortcut only applies when focus is on the viewport.
 */
export function isInteractiveTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as ShortcutTargetLike;
  const tagName = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  if (["BUTTON", "A", "INPUT", "SELECT", "TEXTAREA", "SUMMARY"].includes(tagName)) return true;
  return typeof el.closest === "function" && Boolean(el.closest(INTERACTIVE_TARGET_SELECTOR));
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

function hasLockedSelection(
  nodes: SceneGraphNode[],
  selectedNodeIds: string[],
  selectedNodeId: string | null,
  currentUser: { id?: string; displayName?: string } | null
): boolean {
  const selectedIds = new Set(selectedNodeIds);
  if (selectedNodeId) selectedIds.add(selectedNodeId);
  return nodes.some(
    (node) => selectedIds.has(node.id) && isLockedByOther(node.lockedBy, currentUser)
  );
}

export interface StudioShortcutHandlers {
  onFocusSelected: () => void;
  onToggleQuickAdd: () => void;
  onToggleEditMode?: () => void;
  onQuickExtrude?: () => void;
  onQuickInset?: () => void;
  onQuickBevel?: () => void;
}

export interface StudioShortcutStoreAccess {
  getViewport: () => ReturnType<typeof useViewportStore.getState>;
  getSceneDoc: () => ReturnType<typeof useSceneDocStore.getState>;
  getAuth: () => ReturnType<typeof useAuthStore.getState>;
}

export const defaultStudioShortcutStoreAccess: StudioShortcutStoreAccess = {
  getViewport: () => useViewportStore.getState(),
  getSceneDoc: () => useSceneDocStore.getState(),
  getAuth: () => useAuthStore.getState(),
};

/**
 * Pure keydown handler for the studio shortcut map (injectable store access so
 * keyboard guard behavior is unit-testable without mounting React).
 */
export function createStudioShortcutKeyDownHandler(
  {
    onFocusSelected,
    onToggleQuickAdd,
    onToggleEditMode,
    onQuickExtrude,
    onQuickInset,
    onQuickBevel,
  }: StudioShortcutHandlers,
  access: StudioShortcutStoreAccess = defaultStudioShortcutStoreAccess
): (e: KeyboardEvent) => void {
  return (e: KeyboardEvent) => {
    // Discrete shortcuts must never auto-repeat while a key is held down
    // (holding Backspace previously cascaded scene deletion).
    if (e.repeat) return;
    // IME composition candidates are text input, never viewport shortcuts.
    if (e.isComposing) return;
    // A focused component (focus trap, combobox, editor) already handled it.
    if (e.defaultPrevented) return;
    // Alt/AltGr chords belong to the browser, OS, or text composition.
    if (e.altKey) return;

    const mod = e.metaKey || e.ctrlKey;
    const key = (e.key || "").toLowerCase();

    if (mod && key === "k") {
      e.preventDefault();
      const vp = access.getViewport();
      vp.setCommandPaletteOpen(!vp.commandPaletteOpen);
      return;
    }

    if (key === "escape") {
      const vp = access.getViewport();
      if (vp.commandPaletteOpen) {
        e.preventDefault();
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
      access.getSceneDoc().selectNode("", false);
      return;
    }

    // Typing in text inputs must never trigger viewport hotkeys.
    if (isEditableTarget(e.target)) return;

    const vp = access.getViewport();
    const doc = access.getSceneDoc();
    const auth = access.getAuth();
    const guardLockedSelection = (actionLabel: string): boolean => {
      if (
        !hasLockedSelection(doc.nodes, doc.selectedNodeIds, doc.selectedNodeId, auth.currentUser)
      ) {
        return false;
      }
      auth.showToast(`Node terkunci oleh pengguna lain — ${actionLabel} dinonaktifkan.`);
      return true;
    };

    if (key === "tab") {
      // Never hijack Tab focus traversal on interactive controls (keyboard a11y).
      if (isInteractiveTarget(e.target)) return;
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
}: StudioShortcutHandlers & { enabled?: boolean }) {
  useEffect(() => {
    if (!enabled) return;
    const handleKeyDown = createStudioShortcutKeyDownHandler({
      onFocusSelected,
      onToggleQuickAdd,
      onToggleEditMode,
      onQuickExtrude,
      onQuickInset,
      onQuickBevel,
    });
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
