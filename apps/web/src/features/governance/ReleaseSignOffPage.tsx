import { useState } from "react";
import { Lock, ShieldAlert, ShieldCheck } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import { useViewportStore } from "../../store/useViewportStore";

/** Screen 13 — Dedicated 6-Gate Release Sign-Off & Bounded Admin Override (+25% max). */
export function ReleaseSignOffPage() {
  const isDemoSandbox = useAuthStore((s) => s.isDemoSandbox);
  const {
    branches,
    activeBranchId,
    releaseGates,
    applyBoundedOverride,
    budgetOverridePct,
    budgetOverrideReason,
    finalizeReleaseLockAsync,
  } = useGovernanceStore();
  const setActiveScreen = useViewportStore((s) => s.setActiveScreen);

  const [overridePct, setOverridePct] = useState(10);
  const [overrideReason, setOverrideReason] = useState(
    "Hero marketing showcar tolerance approved by Engineering Lead for Q4 launch."
  );
  const [overrideErr, setOverrideErr] = useState<string | null>(null);
  const [overridePending, setOverridePending] = useState(false);
  const [totpCode, setTotpCode] = useState("");
  const [signing, setSigning] = useState(false);
  const [signoffMsg, setSignoffMsg] = useState<string | null>(null);

  const branch = branches.find((b) => b.id === activeBranchId) ?? branches[0];
  const isLocked = branch?.is_release_locked ?? false;
  const branchName = branch?.name ?? "main";
  const gates = releaseGates();
  const passedCount = gates.filter((g) => g.passed).length;

  const handleOverride = async () => {
    setOverrideErr(null);
    if (!Number.isFinite(overridePct) || overridePct <= 0 || overridePct > 25) {
      setOverrideErr("Override harus angka > 0 dan <= +25.00%.");
      return;
    }
    if (overrideReason.trim().length < 20) {
      setOverrideErr("Justifikasi tertulis minimal 20 karakter.");
      return;
    }
    if (overrideReason.trim().length > 1000) {
      setOverrideErr("Justifikasi tertulis maksimal 1000 karakter.");
      return;
    }
    setOverridePending(true);
    try {
      const err = await applyBoundedOverride(overridePct, overrideReason);
      setOverrideErr(err);
    } finally {
      setOverridePending(false);
    }
  };

  const handleSignOff = async () => {
    setSigning(true);
    try {
      const err = await finalizeReleaseLockAsync(totpCode);
      setSignoffMsg(
        err ??
          (isDemoSandbox
            ? "UI Sandbox Preview: 10-Step Atomic Release Finalization simulated locally (`is_release_locked = TRUE`, non-production)."
            : "10-Step Atomic Release Finalization committed: branch is now permanently locked (is_release_locked = TRUE).")
      );
    } finally {
      setSigning(false);
    }
  };

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left: 6 Pre-Release Gates */}
      <div className="lg:col-span-7">
        <div className="flex items-center justify-between border-b border-[#242429] bg-[#161619] px-5 py-3">
          <div>
            <div className="font-telemetry text-label text-[#9898A0] uppercase">
              Screen 13 &bull; Production Governance
            </div>
            <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
              6-Gate Release Sign-Off ({passedCount}/6)
            </h1>
          </div>
          <StatusDot
            tone={isLocked ? "sage" : passedCount === 6 ? "sage" : "ochre"}
            label={isLocked ? "RELEASE LOCKED" : `${passedCount}/6 PASSED`}
          />
        </div>

        <div className="divide-y divide-[#242429]">
          {gates.map((g) => (
            <div key={g.gate_number} className="flex items-start justify-between gap-4 px-5 py-3.5 hover:bg-[#1E1E22]">
              <div>
                <div className="flex items-center gap-2">
                  <span className="font-telemetry text-label text-[#9898A0]">
                    GATE 0{g.gate_number}
                  </span>
                  <span className="text-body font-medium text-[#EDEDEC]">{g.gate_key}</span>
                </div>
                <div className="mt-1 font-telemetry text-label text-[#9898A0]">{g.detail}</div>
              </div>
              <StatusDot tone={g.passed ? "sage" : "crimson"} label={g.passed ? "PASSED" : "BLOCKED"} />
            </div>
          ))}
        </div>

        <div className="flex flex-wrap gap-2 border-t border-[#242429] bg-[#161619] px-5 py-3">
          <GhostButton onClick={() => setActiveScreen("02_studio_desktop")}>
            Resolve Blocker Pins in Studio
          </GhostButton>
          <GhostButton onClick={() => setActiveScreen("05_branch_merge")}>
            Complete Open Merge Request
          </GhostButton>
        </div>
      </div>

      {/* Right: Bounded Admin Override + MFA 10-Step Atomic Finalization */}
      <div className="flex flex-col divide-y divide-[#242429] bg-[#161619] lg:col-span-5">
        <div className="p-5">
          <SectionHeader
            title="Bounded Admin Override (Hard Cap +25%)"
            right={<ShieldAlert className="h-3.5 w-3.5 text-[#FBBF24]" />}
          />
          <div className="mt-3 space-y-3">
            <label className="grid gap-1 text-label text-[#9898A0]">
              Override Tolerance (% above max_poly_budget, max 25%)
              <input
                type="number"
                min={0.01}
                max={25}
                step={0.5}
                value={Number.isFinite(overridePct) ? overridePct : ""}
                onChange={(e) => setOverridePct(Number(e.target.value))}
                className="w-32 rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Written Audit Justification (&gt;= 20 characters required)
              <textarea
                rows={3}
                maxLength={1000}
                value={overrideReason}
                onChange={(e) => setOverrideReason(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 text-label text-[#EDEDEC]"
              />
              <span className="font-telemetry text-caption text-[#9898A0]">
                {overrideReason.trim().length}/20 karakter minimum
              </span>
            </label>
            <GhostButton disabled={overridePending} onClick={() => void handleOverride()}>
              {overridePending ? "Mengirim Override..." : "Apply Bounded Override"}
            </GhostButton>
            {overrideErr ? (
              <div className="font-telemetry text-label text-[#F87171]">{overrideErr}</div>
            ) : budgetOverridePct ? (
              <div className="font-telemetry text-label text-[#FBBF24]">
                Active Override: +{budgetOverridePct}% — &ldquo;{budgetOverrideReason}&rdquo;
              </div>
            ) : null}
          </div>
        </div>

        <div className="p-5">
          <SectionHeader
            title="10-Step Atomic Release Lock"
            right={<Lock className="h-3.5 w-3.5 text-[#F2542D]" />}
          />
          <p className="mt-3 text-label text-[#9898A0]">
            Signing locks <span className="font-telemetry text-[#EDEDEC]">{branchName}</span> (`is_release_locked = TRUE`), sealing all 8 write paths and writing `RELEASE_LOCK` snapshot + cryptographic audit log in one transaction.
          </p>
          <div className="mt-3 space-y-3">
            <label className="grid gap-1 text-label text-[#9898A0]">
              Live 6-Digit TOTP MFA Code
              <input
                maxLength={6}
                placeholder="000000"
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                className="w-40 rounded-[4px] border border-[#323238] bg-[#111113] px-3 py-2 font-telemetry text-[15px] tracking-[0.25em] text-[#EDEDEC]"
              />
            </label>
            <PrimaryButton
              disabled={isLocked || signing}
              onClick={() => void handleSignOff()}
              className="w-full"
            >
              <ShieldCheck className="h-4 w-4" />
              {isLocked
                ? "Branch Permanently Locked"
                : signing
                  ? "Executing Atomic Lock..."
                  : isDemoSandbox
                    ? "Simulate 10-Step Atomic Lock (Sandbox)"
                    : "Sign & Execute 10-Step Atomic Lock"}
            </PrimaryButton>
            {signoffMsg ? (
              <div
                className={`font-telemetry text-label ${
                  isLocked ? "text-[#34D399]" : "text-[#F87171]"
                }`}
              >
                {signoffMsg}
              </div>
            ) : null}
            {isLocked ? (
              <GhostButton
                className="w-full justify-center"
                onClick={() => setActiveScreen("15_audit_ledger")}
              >
                Verify in Audit &amp; WORM Ledger &rarr;
              </GhostButton>
            ) : null}
          </div>
        </div>
      </div>
    </div>
  );
}
