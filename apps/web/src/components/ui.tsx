import type { ButtonHTMLAttributes, ReactNode } from "react";

export type DotTone = "sage" | "ochre" | "crimson" | "cyan" | "muted";

const DOT_COLOR: Record<DotTone, string> = {
  sage: "bg-[#34D399]",
  ochre: "bg-[#FBBF24]",
  crimson: "bg-[#F87171]",
  cyan: "bg-[#22D3EE]",
  muted: "bg-[#5C5C64]",
};

/** Restrained 6px semantic circle indicator (DESIGN.md §1.4 & §2.1). */
export function StatusDot({ tone, label }: { tone: DotTone; label?: string }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[12px] text-[#EDEDEC]">
      <span className={`inline-block h-[6px] w-[6px] shrink-0 rounded-full ${DOT_COLOR[tone]}`} />
      {label ? <span className="font-telemetry text-[11px]">{label}</span> : null}
    </span>
  );
}

/** Signature Signal Vermilion (#F2542D) primary CTA button with 4px mechanical radius. */
export function PrimaryButton({
  className = "",
  children,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      type="button"
      className={`inline-flex items-center justify-center gap-1.5 rounded-[4px] bg-[#F2542D] px-3 py-1.5 text-[12px] font-medium text-[#111113] transition-colors duration-100 hover:bg-[#D9431F] disabled:cursor-not-allowed disabled:opacity-40 ${className}`}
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
      className={`inline-flex items-center justify-center gap-1.5 rounded-[4px] border px-2.5 py-1.5 text-[12px] font-medium transition-colors duration-100 ${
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

/** Edge-to-edge section header label (11px uppercase tracked micro-label). */
export function SectionHeader({
  title,
  right,
}: {
  title: string;
  right?: ReactNode;
}) {
  return (
    <div className="flex h-[34px] items-center justify-between border-b border-[#242429] px-3">
      <span className="text-[11px] font-medium tracking-[0.04em] text-[#5C5C64] uppercase">
        {title}
      </span>
      {right}
    </div>
  );
}

/** Flat hairline key-value telemetry row with optional 2px budget progress bar. */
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
    <div className="border-b border-[#242429] px-3 py-2">
      <div className="flex items-center justify-between gap-2 text-[12px]">
        <span className="text-[#9898A0]">{label}</span>
        <span className="inline-flex items-center gap-1.5 font-telemetry text-[#EDEDEC]">
          {tone ? <StatusDot tone={tone} /> : null}
          {value}
        </span>
      </div>
      {progressPct !== undefined ? (
        <div className="mt-1.5 h-[2px] w-full bg-[#242429]">
          <div
            className={`h-full ${barColor}`}
            style={{ width: `${Math.min(100, Math.max(0, progressPct))}%` }}
          />
        </div>
      ) : null}
    </div>
  );
}
