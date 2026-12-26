import {
  useEffect,
  useId,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type ChangeEvent,
  type ReactNode,
  type RefObject,
} from "react";

/** Selector for elements that can receive keyboard focus inside a dialog/drawer. */
export const FOCUSABLE_SELECTOR = [
  "a[href]",
  "area[href]",
  "button:not([disabled])",
  "input:not([disabled]):not([type='hidden'])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[tabindex]:not([tabindex='-1'])",
  "[contenteditable='true']",
].join(", ");

function isHiddenFromFocus(el: HTMLElement): boolean {
  if (el.hasAttribute("hidden") || el.hasAttribute("inert")) return true;
  if (el.getAttribute("aria-hidden") === "true") return true;
  if ((el as HTMLButtonElement).disabled === true) return true;
  if (typeof el.closest === "function") {
    if (el.closest("[hidden], [inert], [aria-hidden='true']")) return true;
  }
  return false;
}

/** Visible, enabled, focusable descendants of a container in DOM order. */
export function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => !isHiddenFromFocus(el) && el.getAttribute("tabindex") !== "-1"
  );
}

export interface FocusTrapOptions {
  onEscape?: () => void;
}

export interface FocusTrapController {
  activate: () => void;
  deactivate: () => void;
  handleKeyDown: (event: KeyboardEvent) => void;
  isActive: () => boolean;
}

const activeFocusTraps: FocusTrapController[] = [];

/**
 * Imperative focus-trap controller shared by `useFocusTrap`. Captures the
 * previously focused trigger, focuses the first focusable descendant, wraps
 * Tab/Shift+Tab, handles Escape, and restores trigger focus on teardown
 * (`AUDIT-P2-24`). Exported separately so keyboard behavior is unit-testable.
 */
export function createFocusTrapController(
  container: HTMLElement,
  options: FocusTrapOptions = {}
): FocusTrapController {
  const doc: Document | undefined =
    container.ownerDocument ?? (typeof document !== "undefined" ? document : undefined);
  let active = false;
  let previouslyFocused: HTMLElement | null = null;

  const controller: FocusTrapController = {
    isActive: () => active,
    activate() {
      if (active) return;
      active = true;
      activeFocusTraps.push(controller);
      const current = doc?.activeElement as HTMLElement | null;
      previouslyFocused = current && typeof current.focus === "function" ? current : null;
      if (!container.hasAttribute("tabindex")) {
        container.setAttribute("tabindex", "-1");
      }
      const initial = getFocusableElements(container)[0] ?? container;
      initial.focus();
    },
    deactivate() {
      if (!active) return;
      active = false;
      const stackIndex = activeFocusTraps.indexOf(controller);
      if (stackIndex !== -1) activeFocusTraps.splice(stackIndex, 1);
      const previous = previouslyFocused;
      previouslyFocused = null;
      if (!previous) return;
      const stillConnected =
        previous.isConnected !== false && (!doc || doc.contains(previous) !== false);
      if (!stillConnected) return;
      const current = doc?.activeElement as HTMLElement | null;
      const focusInside =
        !current ||
        current === doc?.body ||
        current === container ||
        (typeof container.contains === "function" && container.contains(current));
      // Do not steal focus if the user has already moved focus elsewhere.
      if (!focusInside) return;
      previous.focus();
    },
    handleKeyDown(event: KeyboardEvent) {
      if (!active) return;
      // Nested traps: only the topmost dialog reacts to Tab/Escape.
      if (activeFocusTraps[activeFocusTraps.length - 1] !== controller) return;
      if (event.key === "Escape") {
        if (event.repeat) return;
        event.preventDefault();
        event.stopPropagation();
        options.onEscape?.();
        return;
      }
      if (event.key !== "Tab") return;
      const focusables = getFocusableElements(container);
      if (focusables.length === 0) {
        event.preventDefault();
        container.focus();
        return;
      }
      const first = focusables[0]!;
      const last = focusables[focusables.length - 1]!;
      const current = doc?.activeElement as HTMLElement | null;
      const inside = Boolean(
        current && typeof container.contains === "function" && container.contains(current)
      );
      if (event.shiftKey) {
        if (!inside || current === first || current === container) {
          event.preventDefault();
          last.focus();
        }
      } else if (!inside || current === last) {
        event.preventDefault();
        first.focus();
      }
    },
  };
  return controller;
}

/**
 * Traps keyboard focus inside a modal/dialog while active, closes on Escape, and
 * restores focus to the previously focused element on cleanup (`AUDIT-P2-24`).
 */
export function useFocusTrap<T extends HTMLElement = HTMLDivElement>(
  active: boolean,
  onEscape?: () => void
): RefObject<T | null> {
  const containerRef = useRef<T | null>(null);
  const onEscapeRef = useRef(onEscape);
  onEscapeRef.current = onEscape;

  useEffect(() => {
    if (!active) return;
    const container = containerRef.current;
    if (!container) return;
    const controller = createFocusTrapController(container, {
      onEscape: () => onEscapeRef.current?.(),
    });
    controller.activate();

    const onKeyDown = (event: KeyboardEvent) => controller.handleKeyDown(event);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      controller.deactivate();
    };
  }, [active]);

  return containerRef;
}

export type DotTone = "sage" | "ochre" | "crimson" | "cyan" | "muted";

const DOT_COLOR: Record<DotTone, string> = {
  sage: "bg-[#34D399]",
  ochre: "bg-[#FBBF24]",
  crimson: "bg-[#F87171]",
  cyan: "bg-[#22D3EE]",
  muted: "bg-[#5C5C64]",
};

/** Restrained 7px semantic circle indicator with a readable caption label. */
export function StatusDot({ tone, label }: { tone: DotTone; label?: string }) {
  return (
    <span className="inline-flex items-center gap-2 text-label text-[#EDEDEC]">
      <span
        aria-hidden="true"
        className={`inline-block h-[7px] w-[7px] shrink-0 rounded-full ${DOT_COLOR[tone]}`}
      />
      {label ? <span className="font-telemetry text-caption">{label}</span> : null}
    </span>
  );
}

/** Signature Signal Vermilion (#F2542D) primary CTA button. */
export function PrimaryButton({
  className = "",
  children,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      type="button"
      className={`inline-flex items-center justify-center gap-2 rounded-[4px] bg-[#F2542D] px-4 py-2 text-label font-semibold text-[#111113] transition-colors duration-100 hover:bg-[#D9431F] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D] disabled:cursor-not-allowed disabled:opacity-40 ${className}`}
      {...props}
    >
      {children}
    </button>
  );
}

/** Tactile ghost/outline studio button with 1px hairline border and flat hover fill. */
export function GhostButton({
  className = "",
  active = false,
  children,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { active?: boolean }) {
  return (
    <button
      type="button"
      className={`inline-flex items-center justify-center gap-2 rounded-[4px] border px-3 py-2 text-label font-medium transition-colors duration-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D] ${
        active
          ? "border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
          : "border-[#242429] bg-transparent text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
      } disabled:cursor-not-allowed disabled:opacity-40 ${className}`}
      {...props}
    >
      {children}
    </button>
  );
}

/** Edge-to-edge section header label (12px uppercase tracked micro-label). */
export function SectionHeader({
  title,
  right,
}: {
  title: string;
  right?: ReactNode;
}) {
  return (
    <div className="flex h-11 items-center justify-between border-b border-[#242429] px-4">
      <span
        role="heading"
        aria-level={2}
        className="text-caption font-semibold tracking-[0.06em] text-[#9898A0] uppercase"
      >
        {title}
      </span>
      {right}
    </div>
  );
}

/**
 * Clearable controlled numeric input (`SA9-20`): keeps an editable string draft
 * so users can empty the field, type negatives/decimals, and let form validation
 * reject invalid/empty values instead of snapping to `0` on clear.
 */
export function NumericInput({
  value,
  onValueChange,
  min,
  max,
  step,
  className = "",
  ariaLabel,
}: {
  value: number;
  onValueChange: (next: number) => void;
  min?: number;
  max?: number;
  step?: number;
  className?: string;
  ariaLabel?: string;
}) {
  const format = (next: number) => (Number.isFinite(next) ? String(next) : "");
  const [draft, setDraft] = useState<string>(() => format(value));
  const focusedRef = useRef(false);

  useEffect(() => {
    if (!focusedRef.current) {
      setDraft(format(value));
    }
  }, [value]);

  const handleChange = (e: ChangeEvent<HTMLInputElement>) => {
    const raw = e.target.value;
    setDraft(raw);
    if (raw.trim() === "" || raw === "-" || raw === "." || raw === "-.") {
      onValueChange(Number.NaN);
      return;
    }
    const parsed = Number(raw);
    onValueChange(Number.isFinite(parsed) ? parsed : Number.NaN);
  };

  return (
    <input
      type="number"
      inputMode="decimal"
      aria-label={ariaLabel}
      min={min}
      max={max}
      step={step}
      value={draft}
      onFocus={() => {
        focusedRef.current = true;
      }}
      onChange={handleChange}
      onBlur={() => {
        focusedRef.current = false;
        const parsed = Number(draft);
        if (draft.trim() !== "" && Number.isFinite(parsed)) {
          setDraft(format(parsed));
          if (parsed !== value) onValueChange(parsed);
        } else {
          setDraft(format(value));
        }
      }}
      className={`${className} focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]`}
    />
  );
}

/** Flat hairline key-value telemetry row with optional budget progress bar. */
export function HairlineKvRow({
  label,
  value,
  tone,
  progressPct,
}: {
  label: string;
  value: ReactNode;
  tone?: DotTone;
  progressPct?: number;
}) {
  const barColor =
    progressPct !== undefined && progressPct > 100
      ? "bg-[#F87171]"
      : progressPct !== undefined && progressPct >= 80
        ? "bg-[#FBBF24]"
        : "bg-[#34D399]";

  return (
    <div className="border-b border-[#242429] px-4 py-3">
      <div className="flex items-center justify-between gap-3 text-label">
        <span className="text-[#9898A0]">{label}</span>
        <span className="inline-flex items-center gap-2 font-telemetry text-[#EDEDEC]">
          {tone ? <StatusDot tone={tone} /> : null}
          {value}
        </span>
      </div>
      {progressPct !== undefined ? (
        <div
          role="progressbar"
          aria-label={`${label} usage`}
          aria-valuemin={0}
          aria-valuemax={Math.max(100, Math.ceil(progressPct))}
          aria-valuenow={Math.round(Math.max(0, progressPct))}
          aria-valuetext={`${Math.round(progressPct)}%`}
          className="mt-2 h-[3px] w-full rounded-full bg-[#242429]"
        >
          <div
            aria-hidden="true"
            className={`h-full rounded-full ${barColor}`}
            style={{ width: `${Math.min(100, Math.max(0, progressPct))}%` }}
          />
        </div>
      ) : null}
    </div>
  );
}

export interface DialogProps {
  open: boolean;
  onClose: () => void;
  title: string;
  description?: string;
  children?: ReactNode;
  footer?: ReactNode;
  className?: string;
  closeLabel?: string;
}

/**
 * Accessible modal dialog primitive: exposes `role="dialog"`, `aria-modal`,
 * `aria-labelledby`/`aria-describedby`, traps focus with `useFocusTrap`,
 * closes on Escape, and restores focus to the previously focused trigger.
 */
export function Dialog({
  open,
  onClose,
  title,
  description,
  children,
  footer,
  className = "",
  closeLabel = "Close dialog",
}: DialogProps) {
  const titleId = useId();
  const descriptionId = useId();
  const dialogRef = useFocusTrap<HTMLDivElement>(open, onClose);
  if (!open) return null;

  return (
    <div
      role="presentation"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-[2px]"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={description ? descriptionId : undefined}
        tabIndex={-1}
        onMouseDown={(event) => event.stopPropagation()}
        className={`w-full max-w-lg overflow-hidden rounded-[8px] border border-[#323238] bg-[#161619] text-[#EDEDEC] shadow-2xl focus:outline-none ${className}`}
      >
        <div className="flex items-start justify-between gap-3 border-b border-[#242429] px-4 py-3">
          <div className="min-w-0">
            <h2 id={titleId} className="text-heading font-semibold tracking-[-0.01em]">
              {title}
            </h2>
            {description ? (
              <p id={descriptionId} className="mt-1 text-body text-[#9898A0]">
                {description}
              </p>
            ) : null}
          </div>
          <button
            type="button"
            aria-label={closeLabel}
            onClick={onClose}
            className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
          >
            <span aria-hidden="true" className="text-[16px] leading-none">
              &times;
            </span>
          </button>
        </div>
        <div className="px-4 py-4">{children}</div>
        {footer ? (
          <div className="flex flex-wrap justify-end gap-2 border-t border-[#242429] px-4 py-3">
            {footer}
          </div>
        ) : null}
      </div>
    </div>
  );
}

export interface DrawerProps {
  open: boolean;
  onClose: () => void;
  title: string;
  side?: "left" | "right";
  children?: ReactNode;
  className?: string;
  closeLabel?: string;
}

/**
 * Accessible edge drawer primitive (`role="dialog"`, `aria-modal`,
 * `aria-labelledby`) sharing the same focus trap, Escape close, and focus
 * restoration contract as `Dialog`.
 */
export function Drawer({
  open,
  onClose,
  title,
  side = "right",
  children,
  className = "",
  closeLabel = "Close drawer",
}: DrawerProps) {
  const titleId = useId();
  const drawerRef = useFocusTrap<HTMLDivElement>(open, onClose);
  if (!open) return null;

  return (
    <div
      role="presentation"
      className={`fixed inset-0 z-50 flex bg-black/60 backdrop-blur-[2px] ${
        side === "right" ? "justify-end" : "justify-start"
      }`}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={drawerRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        onMouseDown={(event) => event.stopPropagation()}
        className={`flex h-full w-full max-w-[380px] flex-col border-[#323238] bg-[#161619] text-[#EDEDEC] shadow-2xl focus:outline-none ${
          side === "right" ? "border-l" : "border-r"
        } ${className}`}
      >
        <div className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-[#242429] px-4">
          <h2 id={titleId} className="min-w-0 truncate text-heading font-semibold tracking-[-0.01em]">
            {title}
          </h2>
          <button
            type="button"
            aria-label={closeLabel}
            onClick={onClose}
            className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
          >
            <span aria-hidden="true" className="text-[16px] leading-none">
              &times;
            </span>
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4">{children}</div>
      </div>
    </div>
  );
}

export interface ToastRegionProps {
  message: string | null;
  onDismiss?: () => void;
  dismissLabel?: string;
}

/**
 * Polite live region for transient notifications. The region is always mounted
 * so assistive tech announces subsequent toast updates (`aria-live="polite"`).
 */
export function ToastRegion({
  message,
  onDismiss,
  dismissLabel = "Dismiss notification",
}: ToastRegionProps) {
  return (
    <div
      role="status"
      aria-live="polite"
      aria-atomic="true"
      className="pointer-events-none fixed right-4 bottom-4 z-50 flex max-w-md flex-col gap-2"
    >
      {message ? (
        <div className="pointer-events-auto flex items-center gap-3 rounded-[6px] border border-[#323238] bg-[#161619] px-3.5 py-2.5 font-telemetry text-label text-[#EDEDEC] shadow-2xl">
          <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-[#34D399]" />
          <span>{message}</span>
          {onDismiss ? (
            <button
              type="button"
              onClick={onDismiss}
              aria-label={dismissLabel}
              className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
            >
              <span aria-hidden="true">&times;</span>
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
