/**
 * Automated keyboard & ARIA regression tests for Wave 10 (V10-B).
 *
 * Honest scope note: Vitest runs in the Node environment here (the workspace
 * does not install jsdom/happy-dom), so these tests exercise the focus-trap
 * controller, keyboard dispatch guards, SSR/static ARIA markup, and source
 * ARIA invariants. They verify baseline structural accessibility only and do
 * NOT substitute for manual screen-reader testing or full WCAG certification.
 */
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import uiSource from "../components/ui.tsx?raw";
import { DesignSystemSheet } from "../components/DesignSystemSheet";
import { ErrorBoundary } from "../components/ErrorBoundary";
import {
  createFocusTrapController,
  Dialog,
  Drawer,
  getFocusableElements,
  GhostButton,
  HairlineKvRow,
  NumericInput,
  PrimaryButton,
  SectionHeader,
  StatusDot,
  ToastRegion,
  type FocusTrapController,
} from "../components/ui";
import dockSource from "./studio/FloatingToolDock.tsx?raw";
import hierarchySource from "./studio/HierarchyOutliner.tsx?raw";
import paletteSource from "./studio/CommandPalette.tsx?raw";
import {
  createStudioShortcutKeyDownHandler,
  isEditableTarget,
  isInteractiveTarget,
  type StudioShortcutHandlers,
  type StudioShortcutStoreAccess,
} from "./studio/ShortcutManager";

// ShortcutManager imports the Zustand stores at module load; the pure handler
// tests inject their own store access, so keep store side effects out of Node.
vi.mock("../store/useAuthStore", () => ({ useAuthStore: { getState: () => ({}) } }));
vi.mock("../store/useSceneDocStore", () => ({ useSceneDocStore: { getState: () => ({}) } }));
vi.mock("../store/useViewportStore", () => ({ useViewportStore: { getState: () => ({}) } }));

class FakeElement {
  tagName: string;
  disabled: boolean;
  isConnected = true;
  ownerDocument: FakeDocument | undefined;
  attrs = new Map<string, string>();
  children: FakeElement[] = [];
  parent: FakeElement | null = null;
  focusSpy = vi.fn();

  constructor(
    options: {
      tagName?: string;
      disabled?: boolean;
      ownerDocument?: FakeDocument;
      parent?: FakeElement;
      attrs?: Record<string, string>;
    } = {}
  ) {
    this.tagName = (options.tagName ?? "BUTTON").toUpperCase();
    this.disabled = options.disabled ?? false;
    this.ownerDocument = options.ownerDocument;
    if (options.parent) {
      this.parent = options.parent;
      options.parent.children.push(this);
    }
    for (const [key, value] of Object.entries(options.attrs ?? {})) {
      this.attrs.set(key.toLowerCase(), value);
    }
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name.toLowerCase());
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name.toLowerCase()) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attrs.set(name.toLowerCase(), value);
  }

  focus(): void {
    this.focusSpy();
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }

  blur(): void {
    if (this.ownerDocument?.activeElement === this) {
      this.ownerDocument.activeElement = this.ownerDocument.body;
    }
  }

  contains(node: FakeElement | null): boolean {
    if (!node) return false;
    if (node === this) return true;
    return this.children.some((child) => child.contains(node));
  }

  closest(selector: string): FakeElement | null {
    if (this.matchesSelector(selector)) return this;
    return this.parent ? this.parent.closest(selector) : null;
  }

  matchesSelector(selector: string): boolean {
    return selector.split(",").some((rawPart) => {
      const part = rawPart.trim();
      if (part === "[hidden]" || part === "hidden") return this.hasAttribute("hidden");
      if (part === "[inert]" || part === "inert") return this.hasAttribute("inert");
      if (part.startsWith("[aria-hidden") && this.getAttribute("aria-hidden") === "true") {
        return true;
      }
      if (part === "button") return this.tagName === "BUTTON";
      if (part === "a[href]") return this.tagName === "A";
      return false;
    });
  }

  querySelectorAll(): FakeElement[] {
    return [];
  }
}

class FakeContainer extends FakeElement {
  focusables: FakeElement[] = [];

  override querySelectorAll(): FakeElement[] {
    return this.focusables;
  }
}

class FakeDocument {
  activeElement: FakeElement | null = null;
  body: FakeElement;

  constructor() {
    this.body = new FakeElement({ tagName: "BODY", ownerDocument: this });
  }

  contains(node: FakeElement): boolean {
    return node.isConnected;
  }
}

const controllers: FocusTrapController[] = [];

afterEach(() => {
  for (const controller of controllers.splice(0)) controller.deactivate();
  vi.restoreAllMocks();
});

function makeKeyEvent(
  key: string,
  init: { shiftKey?: boolean; repeat?: boolean } = {}
): {
  event: {
    key: string;
    shiftKey: boolean;
    repeat: boolean;
    preventDefault: ReturnType<typeof vi.fn>;
    stopPropagation: ReturnType<typeof vi.fn>;
  };
  asKeyboardEvent: KeyboardEvent;
} {
  const event = {
    key,
    shiftKey: init.shiftKey ?? false,
    repeat: init.repeat ?? false,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
  };
  return { event, asKeyboardEvent: event as unknown as KeyboardEvent };
}

function setupTrap(onEscape?: () => void) {
  const doc = new FakeDocument();
  const trigger = new FakeElement({ tagName: "BUTTON", ownerDocument: doc });
  doc.body.children.push(trigger);
  doc.activeElement = trigger;

  const container = new FakeContainer({ tagName: "DIV", ownerDocument: doc });
  const first = new FakeElement({ tagName: "BUTTON", ownerDocument: doc, parent: container });
  const middle = new FakeElement({ tagName: "BUTTON", ownerDocument: doc, parent: container });
  const last = new FakeElement({ tagName: "BUTTON", ownerDocument: doc, parent: container });
  container.focusables = [first, middle, last];

  const onEscapeSpy = onEscape ?? vi.fn();
  const controller = createFocusTrapController(container as unknown as HTMLElement, {
    onEscape: onEscapeSpy,
  });
  controllers.push(controller);
  return { doc, trigger, container, first, middle, last, controller, onEscape: onEscapeSpy };
}

interface FakeShortcutTarget {
  tagName: string;
  type?: string;
  isContentEditable: boolean;
  blur: ReturnType<typeof vi.fn>;
  closest: (selector: string) => unknown;
}

function makeTarget(
  tagName: string,
  options: { type?: string; contentEditable?: boolean; editableAncestor?: boolean } = {}
): FakeShortcutTarget {
  const element: FakeShortcutTarget = {
    tagName: tagName.toUpperCase(),
    type: options.type,
    isContentEditable: options.contentEditable ?? false,
    blur: vi.fn(),
    closest: () => null,
  };
  if (options.editableAncestor) {
    element.closest = (selector: string) => (selector.includes("contenteditable") ? element : null);
  }
  return element;
}

function makeShortcutEvent(
  key: string,
  init: {
    repeat?: boolean;
    isComposing?: boolean;
    altKey?: boolean;
    ctrlKey?: boolean;
    metaKey?: boolean;
    shiftKey?: boolean;
    defaultPrevented?: boolean;
    target?: unknown;
  } = {}
) {
  const event = {
    key,
    repeat: init.repeat ?? false,
    isComposing: init.isComposing ?? false,
    altKey: init.altKey ?? false,
    ctrlKey: init.ctrlKey ?? false,
    metaKey: init.metaKey ?? false,
    shiftKey: init.shiftKey ?? false,
    defaultPrevented: init.defaultPrevented ?? false,
    target: init.target ?? null,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
  };
  return { event, asKeyboardEvent: event as unknown as KeyboardEvent };
}

function createShortcutHarness() {
  const viewport = {
    commandPaletteOpen: false,
    editorMode: "object" as "object" | "edit",
    selectedVertexIds: [] as string[],
    selectedEdgeIds: [] as string[],
    selectedFaceIds: [] as string[],
    activeGizmoAxis: null as "X" | "Y" | "Z" | null,
    setCommandPaletteOpen: vi.fn(),
    clearEditSelection: vi.fn(),
    setEditorMode: vi.fn(),
    setActiveGizmoAxis: vi.fn(),
    setActiveTool: vi.fn(),
    setEditSubMode: vi.fn(),
    toggleLeftPanel: vi.fn(),
    toggleRightPanel: vi.fn(),
  };
  const scene = {
    nodes: [] as Array<{ id: string; lockedBy: { holderUserId?: string; displayName?: string } | null }>,
    selectedNodeIds: [] as string[],
    selectedNodeId: null as string | null,
    selectNode: vi.fn(),
    undo: vi.fn(),
    redo: vi.fn(),
    groupSelection: vi.fn(),
    duplicateSelected: vi.fn(),
    deleteSelected: vi.fn(),
    toggleNodeVisibility: vi.fn(),
  };
  const auth = {
    currentUser: { id: "user-a", displayName: "Raka Pratama" } as {
      id?: string;
      displayName?: string;
    } | null,
    showToast: vi.fn(),
  };
  const handlers: StudioShortcutHandlers = {
    onFocusSelected: vi.fn(),
    onToggleQuickAdd: vi.fn(),
    onToggleEditMode: vi.fn(),
    onQuickExtrude: vi.fn(),
    onQuickInset: vi.fn(),
    onQuickBevel: vi.fn(),
  };
  const access = {
    getViewport: () => viewport,
    getSceneDoc: () => scene,
    getAuth: () => auth,
  } as unknown as StudioShortcutStoreAccess;
  const handle = createStudioShortcutKeyDownHandler(handlers, access);
  const dispatch = (
    key: string,
    init: Parameters<typeof makeShortcutEvent>[1] = {}
  ): ReturnType<typeof makeShortcutEvent>["event"] => {
    const { event, asKeyboardEvent } = makeShortcutEvent(key, init);
    handle(asKeyboardEvent);
    return event;
  };
  return { viewport, scene, auth, handlers, handle, dispatch };
}

describe("focus trap controller (Dialog/Drawer/useFocusTrap core)", () => {
  it("collects only visible, enabled, focusable descendants", () => {
    const container = new FakeContainer({ tagName: "DIV" });
    const visible = new FakeElement({ tagName: "BUTTON", parent: container });
    const disabled = new FakeElement({ tagName: "BUTTON", disabled: true, parent: container });
    const ariaHidden = new FakeElement({
      tagName: "BUTTON",
      attrs: { "aria-hidden": "true" },
      parent: container,
    });
    const hidden = new FakeElement({ tagName: "BUTTON", attrs: { hidden: "" }, parent: container });
    const inert = new FakeElement({ tagName: "BUTTON", attrs: { inert: "" }, parent: container });
    const roving = new FakeElement({
      tagName: "BUTTON",
      attrs: { tabindex: "-1" },
      parent: container,
    });
    container.focusables = [visible, disabled, ariaHidden, hidden, inert, roving];

    expect(getFocusableElements(container as unknown as HTMLElement)).toEqual([visible]);
  });

  it("focuses the first control on activate and wraps Tab / Shift+Tab inside the dialog", () => {
    const trap = setupTrap();
    trap.controller.activate();
    expect(trap.controller.isActive()).toBe(true);
    expect(trap.doc.activeElement).toBe(trap.first);
    expect(trap.container.getAttribute("tabindex")).toBe("-1");

    trap.last.focus();
    const tabFromLast = makeKeyEvent("Tab");
    trap.controller.handleKeyDown(tabFromLast.asKeyboardEvent);
    expect(tabFromLast.event.preventDefault).toHaveBeenCalledTimes(1);
    expect(trap.doc.activeElement).toBe(trap.first);

    trap.first.focus();
    const shiftTabFromFirst = makeKeyEvent("Tab", { shiftKey: true });
    trap.controller.handleKeyDown(shiftTabFromFirst.asKeyboardEvent);
    expect(shiftTabFromFirst.event.preventDefault).toHaveBeenCalledTimes(1);
    expect(trap.doc.activeElement).toBe(trap.last);

    trap.middle.focus();
    const tabFromMiddle = makeKeyEvent("Tab");
    trap.controller.handleKeyDown(tabFromMiddle.asKeyboardEvent);
    expect(tabFromMiddle.event.preventDefault).not.toHaveBeenCalled();
    expect(trap.doc.activeElement).toBe(trap.middle);

    // Focus that escaped outside the container is pulled back in.
    trap.trigger.focus();
    const shiftTabOutside = makeKeyEvent("Tab", { shiftKey: true });
    trap.controller.handleKeyDown(shiftTabOutside.asKeyboardEvent);
    expect(shiftTabOutside.event.preventDefault).toHaveBeenCalledTimes(1);
    expect(trap.doc.activeElement).toBe(trap.last);
  });

  it("closes on Escape (ignoring key repeat) and restores focus to the trigger on deactivate", () => {
    const trap = setupTrap();
    trap.controller.activate();

    const repeatedEscape = makeKeyEvent("Escape", { repeat: true });
    trap.controller.handleKeyDown(repeatedEscape.asKeyboardEvent);
    expect(trap.onEscape).not.toHaveBeenCalled();

    const escape = makeKeyEvent("Escape");
    trap.controller.handleKeyDown(escape.asKeyboardEvent);
    expect(trap.onEscape).toHaveBeenCalledTimes(1);
    expect(escape.event.preventDefault).toHaveBeenCalledTimes(1);
    expect(escape.event.stopPropagation).toHaveBeenCalledTimes(1);

    trap.controller.deactivate();
    expect(trap.controller.isActive()).toBe(false);
    expect(trap.doc.activeElement).toBe(trap.trigger);
    expect(trap.trigger.focusSpy).toHaveBeenCalledTimes(1);
  });

  it("does not restore focus to a trigger that was removed from the DOM", () => {
    const trap = setupTrap();
    trap.controller.activate();
    trap.trigger.isConnected = false;
    trap.controller.deactivate();
    expect(trap.doc.activeElement).not.toBe(trap.trigger);
  });

  it("lets only the topmost nested trap handle Tab/Escape", () => {
    const outer = setupTrap();
    const inner = setupTrap();
    outer.controller.activate();
    inner.controller.activate();

    const outerEscape = makeKeyEvent("Escape");
    outer.controller.handleKeyDown(outerEscape.asKeyboardEvent);
    expect(outer.onEscape).not.toHaveBeenCalled();
    expect(outerEscape.event.preventDefault).not.toHaveBeenCalled();

    const innerEscape = makeKeyEvent("Escape");
    inner.controller.handleKeyDown(innerEscape.asKeyboardEvent);
    expect(inner.onEscape).toHaveBeenCalledTimes(1);

    inner.controller.deactivate();
    const outerEscapeAfter = makeKeyEvent("Escape");
    outer.controller.handleKeyDown(outerEscapeAfter.asKeyboardEvent);
    expect(outer.onEscape).toHaveBeenCalledTimes(1);
    expect(outerEscapeAfter.event.preventDefault).toHaveBeenCalledTimes(1);
  });
});

describe("accessible Dialog/Drawer primitives and UI components", () => {
  it("renders Dialog with role=dialog, aria-modal, labelled/described ids and close label", () => {
    const html = renderToStaticMarkup(
      <Dialog
        open
        onClose={() => {}}
        title="Release Gate"
        description="Konfirmasi rilis produksi"
        footer={<button type="button">Confirm</button>}
      >
        <p>Body copy</p>
      </Dialog>
    );
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toContain('tabindex="-1"');
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(html)?.[1];
    expect(labelledBy).toBeTruthy();
    expect(html).toContain(`id="${labelledBy}"`);
    const describedBy = /aria-describedby="([^"]+)"/.exec(html)?.[1];
    expect(describedBy).toBeTruthy();
    expect(html).toContain(`id="${describedBy}"`);
    expect(html).toContain('aria-label="Close dialog"');
    expect(html).toContain("Konfirmasi rilis produksi");
    expect(html).toContain("Body copy");
    expect(html).toContain("Confirm");
    expect(html).toContain("focus-visible:outline");
    expect(renderToStaticMarkup(<Dialog open={false} onClose={() => {}} title="Hidden" />)).toBe(
      ""
    );
  });

  it("renders Drawer with modal dialog semantics, labelled title and close label", () => {
    const html = renderToStaticMarkup(
      <Drawer open onClose={() => {}} title="Inspector" side="left">
        <p>Drawer body</p>
      </Drawer>
    );
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toContain("border-r");
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(html)?.[1];
    expect(labelledBy).toBeTruthy();
    expect(html).toContain(`id="${labelledBy}"`);
    expect(html).toContain('aria-label="Close drawer"');
    expect(html).toContain("Drawer body");
    expect(renderToStaticMarkup(<Drawer open={false} onClose={() => {}} title="Hidden" />)).toBe(
      ""
    );
  });

  it("ErrorBoundary renders role=alert fallback with keyboard-reachable recovery buttons and focuses it", () => {
    const healthy = new ErrorBoundary({ children: <div>healthy child</div> });
    expect(renderToStaticMarkup(healthy.render())).toContain("healthy child");

    const failed = new ErrorBoundary({ children: null });
    failed.state = ErrorBoundary.getDerivedStateFromError(new Error("render exploded"));
    const html = renderToStaticMarkup(failed.render());
    expect(html).toContain('role="alert"');
    expect(html).toContain('aria-labelledby="tessera-error-heading"');
    expect(html).toContain('id="tessera-error-heading"');
    expect(html).toContain('aria-describedby="tessera-error-description"');
    expect(html).toContain('id="tessera-error-description"');
    expect(html).toContain('tabindex="-1"');
    expect(html).toContain("render exploded");
    expect(html).toContain("Muat Ulang Halaman");
    expect(html).toContain("Kembali ke Beranda");
    expect(html).toContain("focus-visible:outline");

    const buttons = html.match(/<button\b[^>]*>/g) ?? [];
    expect(buttons).toHaveLength(2);
    for (const button of buttons) expect(button).toContain('type="button"');

    const focusSpy = vi.fn();
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    (
      failed as unknown as { alertRef: { current: { focus: () => void } | null } }
    ).alertRef = { current: { focus: focusSpy } };
    failed.componentDidCatch(new Error("render exploded"), { componentStack: "" } as never);
    expect(errorSpy).toHaveBeenCalled();
    expect(focusSpy).toHaveBeenCalledTimes(1);
  });

  it("exposes focus-visible outlines, labels, progress semantics and a polite toast live region", () => {
    const primary = renderToStaticMarkup(<PrimaryButton disabled>Release</PrimaryButton>);
    expect(primary).toContain('type="button"');
    expect(primary).toContain("disabled");
    expect(primary).toContain("focus-visible:outline");

    const ghost = renderToStaticMarkup(<GhostButton active>Lit PBR</GhostButton>);
    expect(ghost).toContain('type="button"');
    expect(ghost).toContain("focus-visible:outline");

    const numeric = renderToStaticMarkup(
      <NumericInput value={12.5} onValueChange={() => {}} ariaLabel="Width (cm)" />
    );
    expect(numeric).toContain('type="number"');
    expect(numeric).toContain('aria-label="Width (cm)"');
    expect(numeric).toContain("focus-visible:outline");

    const dot = renderToStaticMarkup(<StatusDot tone="sage" label="VALIDATED" />);
    expect(dot).toContain('aria-hidden="true"');
    expect(dot).toContain("VALIDATED");

    const header = renderToStaticMarkup(<SectionHeader title="Telemetry" />);
    expect(header).toContain('role="heading"');
    expect(header).toContain('aria-level="2"');

    const row = renderToStaticMarkup(
      <HairlineKvRow label="Triangles" value="118,400" progressPct={120} />
    );
    expect(row).toContain('role="progressbar"');
    expect(row).toContain('aria-label="Triangles usage"');
    expect(row).toContain('aria-valuenow="120"');
    expect(row).toContain('aria-valuemax="120"');
    expect(row).toContain('aria-valuetext="120%"');

    const toast = renderToStaticMarkup(<ToastRegion message="Tersimpan" onDismiss={() => {}} />);
    expect(toast).toContain('role="status"');
    expect(toast).toContain('aria-live="polite"');
    expect(toast).toContain('aria-atomic="true"');
    expect(toast).toContain("Tersimpan");
    expect(toast).toContain('aria-label="Dismiss notification"');
  });

  it("DesignSystemSheet marks decorative swatches/icons hidden and keeps semantic labels", () => {
    const html = renderToStaticMarkup(<DesignSystemSheet />);
    expect(html).toContain("<h1");
    expect(html).toContain("Screen 01");
    expect(html).toContain("aria-hidden=\"true\"");
    expect(html).toContain('role="progressbar"');
    expect(html).toContain("VALIDATED");
    expect(html).toContain("ERR_STALE_FENCING_TOKEN");
    expect(html).toContain("Release Gate (5/6)");
    expect(html).toContain("--accent-primary");
  });
});

describe("ShortcutManager keyboard guards", () => {
  it("treats only text-entry controls as editable (AUDIT-P1-35)", () => {
    expect(isEditableTarget(makeTarget("input", { type: "text" }) as unknown as EventTarget)).toBe(
      true
    );
    expect(
      isEditableTarget(makeTarget("input", { type: "number" }) as unknown as EventTarget)
    ).toBe(true);
    expect(isEditableTarget(makeTarget("input") as unknown as EventTarget)).toBe(true);
    expect(isEditableTarget(makeTarget("textarea") as unknown as EventTarget)).toBe(true);
    expect(
      isEditableTarget(makeTarget("div", { contentEditable: true }) as unknown as EventTarget)
    ).toBe(true);
    expect(
      isEditableTarget(makeTarget("span", { editableAncestor: true }) as unknown as EventTarget)
    ).toBe(true);
    expect(isEditableTarget(makeTarget("input", { type: "range" }) as unknown as EventTarget)).toBe(
      false
    );
    expect(
      isEditableTarget(makeTarget("input", { type: "checkbox" }) as unknown as EventTarget)
    ).toBe(false);
    expect(isEditableTarget(makeTarget("input", { type: "color" }) as unknown as EventTarget)).toBe(
      false
    );
    expect(isEditableTarget(makeTarget("button") as unknown as EventTarget)).toBe(false);
    expect(isEditableTarget(null)).toBe(false);
  });

  it("typing in input/textarea/contenteditable never fires viewport hotkeys", () => {
    const h = createShortcutHarness();

    const textEvent = h.dispatch("v", { target: makeTarget("input", { type: "text" }) });
    expect(h.viewport.setActiveTool).not.toHaveBeenCalled();
    expect(textEvent.preventDefault).not.toHaveBeenCalled();

    h.dispatch("x", { target: makeTarget("textarea") });
    expect(h.viewport.setActiveGizmoAxis).not.toHaveBeenCalled();

    h.dispatch("Backspace", { target: makeTarget("div", { contentEditable: true }) });
    expect(h.scene.deleteSelected).not.toHaveBeenCalled();
  });

  it("Escape blurs editable targets first and closes the command palette first", () => {
    const h = createShortcutHarness();
    h.viewport.editorMode = "edit";
    const input = makeTarget("input", { type: "text" });

    h.dispatch("Escape", { target: input });
    expect(input.blur).toHaveBeenCalledTimes(1);
    expect(h.viewport.setEditorMode).not.toHaveBeenCalled();
    expect(h.scene.selectNode).not.toHaveBeenCalled();

    h.viewport.commandPaletteOpen = true;
    const input2 = makeTarget("input", { type: "text" });
    const escape = h.dispatch("Escape", { target: input2 });
    expect(h.viewport.setCommandPaletteOpen).toHaveBeenCalledWith(false);
    expect(input2.blur).not.toHaveBeenCalled();
    expect(escape.preventDefault).toHaveBeenCalled();
  });

  it("Escape clears edit sub-selection, exits edit mode, cancels gizmo axis, then clears selection", () => {
    const h = createShortcutHarness();
    h.viewport.editorMode = "edit";
    h.viewport.selectedVertexIds = ["v1"];

    h.dispatch("Escape", { target: makeTarget("canvas") });
    expect(h.viewport.clearEditSelection).toHaveBeenCalledTimes(1);
    expect(h.viewport.setEditorMode).not.toHaveBeenCalled();

    h.viewport.selectedVertexIds = [];
    h.dispatch("Escape", { target: makeTarget("canvas") });
    expect(h.viewport.setEditorMode).toHaveBeenCalledWith("object");

    h.viewport.editorMode = "object";
    h.viewport.activeGizmoAxis = "X";
    h.dispatch("Escape", { target: makeTarget("canvas") });
    expect(h.viewport.setActiveGizmoAxis).toHaveBeenCalledWith(null);

    h.viewport.activeGizmoAxis = null;
    h.dispatch("Escape", { target: makeTarget("body") });
    expect(h.scene.selectNode).toHaveBeenCalledWith("", false);
  });

  it("ignores key repeat, IME composition, Alt chords and already-prevented events", () => {
    const h = createShortcutHarness();
    const canvas = makeTarget("canvas");

    h.dispatch("x", { repeat: true, target: canvas });
    expect(h.viewport.setActiveGizmoAxis).not.toHaveBeenCalled();

    h.dispatch("Backspace", { repeat: true, target: canvas });
    expect(h.scene.deleteSelected).not.toHaveBeenCalled();

    h.dispatch("x", { isComposing: true, target: canvas });
    h.dispatch("x", { altKey: true, target: canvas });
    h.dispatch("x", { defaultPrevented: true, target: canvas });
    expect(h.viewport.setActiveGizmoAxis).not.toHaveBeenCalled();

    h.dispatch("x", { target: canvas });
    expect(h.viewport.setActiveGizmoAxis).toHaveBeenCalledWith("X");
  });

  it("preserves native Tab focus traversal on interactive controls while viewport Tab still toggles", () => {
    const h = createShortcutHarness();
    const button = makeTarget("button");
    expect(isInteractiveTarget(button as unknown as EventTarget)).toBe(true);
    expect(isInteractiveTarget(makeTarget("canvas") as unknown as EventTarget)).toBe(false);

    const onButton = h.dispatch("Tab", { target: button });
    expect(onButton.preventDefault).not.toHaveBeenCalled();
    expect(h.handlers.onToggleEditMode).not.toHaveBeenCalled();

    const onCanvas = h.dispatch("Tab", { target: makeTarget("canvas") });
    expect(onCanvas.preventDefault).toHaveBeenCalledTimes(1);
    expect(h.handlers.onToggleEditMode).toHaveBeenCalledTimes(1);
  });

  it("dispatches global shortcuts and enforces the locked-by-other selection guard", () => {
    const h = createShortcutHarness();
    const canvas = makeTarget("canvas");

    h.dispatch("v", { target: canvas });
    expect(h.viewport.setActiveTool).toHaveBeenCalledWith("select");

    const shiftA = h.dispatch("A", { shiftKey: true, target: canvas });
    expect(shiftA.preventDefault).toHaveBeenCalled();
    expect(h.handlers.onToggleQuickAdd).toHaveBeenCalledTimes(1);

    const ctrlK = h.dispatch("k", { ctrlKey: true, target: makeTarget("input", { type: "text" }) });
    expect(ctrlK.preventDefault).toHaveBeenCalled();
    expect(h.viewport.setCommandPaletteOpen).toHaveBeenCalledTimes(1);

    h.scene.nodes = [{ id: "node-1", lockedBy: { holderUserId: "user-b" } }];
    h.scene.selectedNodeIds = ["node-1"];
    h.dispatch("Backspace", { target: canvas });
    expect(h.scene.deleteSelected).not.toHaveBeenCalled();
    expect(h.auth.showToast).toHaveBeenCalledWith(expect.stringContaining("terkunci"));
  });
});

describe("static ARIA/keyboard invariants for studio panels and reduced motion", () => {
  it("keeps tree, combobox/listbox, toolbar roles, roving tabindex and reduced-motion CSS", () => {
    expect(hierarchySource).toMatch(/role=["']tree["']/);
    expect(hierarchySource).toMatch(/role=["']tree["'][^>]*aria-multiselectable=["']true["']/);
    expect(hierarchySource).toMatch(/role=["']treeitem["']/);
    expect(hierarchySource).toMatch(/aria-expanded=/);
    expect(hierarchySource).toMatch(/aria-selected=/);
    expect(hierarchySource).toMatch(/tabIndex=\{[^}]*\?\s*0\s*:\s*-1\s*\}/);

    expect(paletteSource).toMatch(/role=["']dialog["']/);
    expect(paletteSource).toMatch(/aria-modal=["']true["']/);
    expect(paletteSource).toMatch(/role=["']combobox["']/);
    expect(paletteSource).toMatch(/aria-activedescendant=/);
    expect(paletteSource).toMatch(/role=["']listbox["']/);
    expect(paletteSource).toMatch(/role=["']option["']/);

    expect(dockSource).toMatch(/role=["']toolbar["']/);
    expect(dockSource).toMatch(/role=["']dialog["']/);
    expect(dockSource).toMatch(/role=["']menu["']/);
    expect(dockSource).toMatch(/role=["']menuitem["']/);
    expect(dockSource).toMatch(/aria-expanded=/);
    expect(dockSource).toMatch(/aria-pressed=/);

    const indexCssSource = readFileSync(new URL("../index.css", import.meta.url), "utf8");
    expect(indexCssSource).toMatch(/prefers-reduced-motion:\s*reduce/);
    expect(uiSource).toMatch(/role="dialog"/);
    expect(uiSource).toMatch(/aria-modal="true"/);
    expect(uiSource).toMatch(/aria-labelledby=/);
    expect(uiSource).toMatch(/useFocusTrap/);
  });
});
