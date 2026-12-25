import { GhostButton, HairlineKvRow, PrimaryButton, SectionHeader, StatusDot } from "./ui";

const SWATCHES = [
  { token: "--bg-canvas", hex: "#111113", role: "3D Viewport & Dashboard Canvas" },
  { token: "--bg-surface", hex: "#161619", role: "Flush Panes, Topbar, Sidebar" },
  { token: "--bg-elevated", hex: "#1E1E22", role: "Active Rows & Floating HUD (85%)" },
  { token: "--border-hairline", hex: "#242429", role: "1px Structural Pane Dividers" },
  { token: "--border-strong", hex: "#323238", role: "Focused Inputs & Dropzones" },
  { token: "--text-primary", hex: "#EDEDEC", role: "Bone Ink Primary Copy" },
  { token: "--text-secondary", hex: "#9898A0", role: "Labels & Breadcrumbs" },
  { token: "--accent-primary", hex: "#F2542D", role: "Signal Vermilion — Primary CTA & Gizmo" },
];

/** Screen 01 — Tactile Design System Specification Sheet (`DESIGN.md`). */
export function DesignSystemSheet() {
  return (
    <div className="h-full overflow-y-auto bg-[#111113] text-[#EDEDEC]">
      <div className="border-b border-[#242429] bg-[#161619] px-6 py-4">
        <div className="text-label font-medium tracking-[0.04em] text-[#9898A0] uppercase">
          Screen 01 &bull; Design System Spec Sheet
        </div>
        <h1 className="mt-1 text-[18px] font-semibold tracking-[-0.02em]">
          Warm Tactile Graphite &amp; Industrial Signal Studio
        </h1>
        <p className="mt-1 text-body text-[#9898A0]">
          Edge-to-edge flush panes, 1px hairlines, 4px mechanical corners, restrained 6px status dots, and tabular monospace telemetry.
        </p>
      </div>

      <div className="grid grid-cols-1 divide-y divide-[#242429] lg:grid-cols-3 lg:divide-x lg:divide-y-0">
        <div>
          <SectionHeader title="Semantic Graphite Palette" />
          <div className="divide-y divide-[#242429]">
            {SWATCHES.map((s) => (
              <div key={s.token} className="flex items-center justify-between px-3 py-2.5">
                <div className="flex items-center gap-2.5">
                  <span
                    aria-hidden="true"
                    className="h-5 w-5 rounded-[4px] border border-[#323238]"
                    style={{ backgroundColor: s.hex }}
                  />
                  <div>
                    <div className="font-telemetry text-label text-[#EDEDEC]">{s.token}</div>
                    <div className="text-label text-[#9898A0]">{s.role}</div>
                  </div>
                </div>
                <span className="font-telemetry text-label text-[#9898A0]">{s.hex}</span>
              </div>
            ))}
          </div>
        </div>

        <div>
          <SectionHeader title="Controls & Restrained Status Dots (6px)" />
          <div className="space-y-4 p-4">
            <div className="flex flex-wrap items-center gap-2">
              <PrimaryButton>Release Gate (5/6)</PrimaryButton>
              <GhostButton active>Lit PBR</GhostButton>
              <GhostButton>Wireframe</GhostButton>
              <GhostButton disabled>Locked</GhostButton>
            </div>
            <div className="divide-y divide-[#242429] border-t border-b border-[#242429]">
              <div className="flex items-center justify-between py-2">
                <span className="text-label text-[#9898A0]">Validated / WORM</span>
                <StatusDot tone="sage" label="VALIDATED" />
              </div>
              <div className="flex items-center justify-between py-2">
                <span className="text-label text-[#9898A0]">Override / Offline Queue</span>
                <StatusDot tone="ochre" label="BOUNDED_OVERRIDE" />
              </div>
              <div className="flex items-center justify-between py-2">
                <span className="text-label text-[#9898A0]">Blocker / Stale Token</span>
                <StatusDot tone="crimson" label="ERR_STALE_FENCING_TOKEN" />
              </div>
              <div className="flex items-center justify-between py-2">
                <span className="text-label text-[#9898A0]">Active Node Lock</span>
                <StatusDot tone="cyan" label="Raka • #42" />
              </div>
            </div>
          </div>
        </div>

        <div>
          <SectionHeader title="Hairline Telemetry List (`tabular-nums`)" />
          <HairlineKvRow label="Triangles" value="118,400 / 150,000" progressPct={78.9} />
          <HairlineKvRow label="Estimated VRAM" value="94.2 / 128 MB" progressPct={73.6} />
          <HairlineKvRow label="Draw Calls" value="108 / 120" tone="ochre" progressPct={90} />
          <HairlineKvRow label="Fencing Token" value="#42 • Exact Match" tone="cyan" />
          <HairlineKvRow label="Audit Chain Head" value="Seq #892 • 8f94e2...c91a" tone="sage" />
        </div>
      </div>
    </div>
  );
}
