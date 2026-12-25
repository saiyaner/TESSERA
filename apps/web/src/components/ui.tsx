import {
  useEffect,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type ChangeEvent,
  type ReactNode,
  type RefObject,
} from "react";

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

    const previouslyFocused =
      typeof document !== "undefined" && document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;

    const getFocusable = (): HTMLElement[] => {
      const selector =
        'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';
      return Array.from(container.querySelectorAll<HTMLElement>(selector)).filter(
        (el) =>
          el.getAttribute("aria-hidden") !== "true" &&
          !el.hasAttribute("hidden") &&
          !el.hasAttribute("inert")
      );
    };

    if (!container.hasAttribute("tabindex")) {
      container.setAttribute("tabindex", "-1");
    }
    const initial = getFocusable()[0] ?? container;
    initial.focus();

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onEscapeRef.current?.();
        return;
      }
      if (event.key !== "Tab") return;
      const focusables = getFocusable();
      if (focusables.length === 0) {
        event.preventDefault();
        container.focus();
        return;
      }
      const first = focusables[0]!;
      const last = focusables[focusables.length - 1]!;
      const activeEl = document.activeElement;
      if (event.shiftKey) {
        if (activeEl === first || activeEl === container || !container.contains(activeEl)) {
          event.preventDefault();
          last.focus();
        }
      } else if (activeEl === last || !container.contains(activeEl)) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      if (previouslyFocused && document.contains(previouslyFocused)) {
        previouslyFocused.focus();
      }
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
      <span className={`inline-block h-[7px] w-[7px] shrink-0 rounded-full ${DOT_COLOR[tone]}`} />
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
      className={`inline-flex items-center justify-center gap-2 rounded-[4px] bg-[#F2542D] px-4 py-2 text-label font-semibold text-[#111113] transition-colors duration-100 hover:bg-[#D9431F] disabled:cursor-not-allowed disabled:opacity-40 ${className}`}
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
      className={`inline-flex items-center justify-center gap-2 rounded-[4px] border px-3 py-2 text-label font-medium transition-colors duration-100 ${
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
      <span className="text-caption font-semibold tracking-[0.06em] text-[#9898A0] uppercase">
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
      className={className}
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
        <div className="mt-2 h-[3px] w-full rounded-full bg-[#242429]">
          <div
            className={`h-full rounded-full ${barColor}`}
            style={{ width: `${Math.min(100, Math.max(0, progressPct))}%` }}
          />
        </div>
      ) : null}
    </div>
  );
}
