import { useState } from "react";
import { Lock, RefreshCw, ShieldAlert, ShieldCheck } from "lucide-react";
import { GhostButton, NumericInput, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import { useViewportStore } from "../../store/useViewportStore";

/** Screen 13 — Dedicated 6-Gate Release Sign-Off & Bounded Admin Override (+25% max). */
export function ReleaseSignOffPage() {
  const isDemoSandbox = useAuthStore((s) => s.isDemoSandbox);
  const connectionMode = useAuthStore((s) => s.connectionMode);
  const activeOrgId = useAuthStore((s) => s.activeOrgId);
  const {
    branches,
    activeBranchId,
    releaseGates,
    serverReleaseGates,
    applyBoundedOverride,
    budgetOverridePct,
    budgetOverrideReason,
    finalizeReleaseLockAsync,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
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
  const [signoffError, setSignoffError] = useState<string | null>(null);
  const [signoffSuccess, setSignoffSuccess] = useState<string | null>(null);
  const [reloading, setReloading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const branch = branches.find((b) => b.id === activeBranchId) ?? branches[0];
  const isLocked = branch?.is_release_locked ?? false;
  const branchName = branch?.name ?? "—";
  const gatesVerified =
    isDemoSandbox ||
    (connectionMode === "LIVE_BACKEND" &&
      Array.isArray(serverReleaseGates) &&
      serverReleaseGates.length > 0);
  const gates = releaseGates().map((g) =>
    gatesVerified
      ? g
      : {
          ...g,
          passed: false,
          detail:
            connectionMode === "LIVE_BACKEND"
              ? "Menunggu status gate terverifikasi dari sync-server..."
              : "Tidak terhubung ke sync-server — status gate belum dapat diverifikasi.",
        }
  );
  const passedCount = gatesVerified ? gates.filter((g) => g.passed).length : 0;

  const handleReload = async () => {
    if (reloading) return;
    setReloading(true);
    setLoadError(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setLoadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat status rilis.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Gagal memuat ulang status gate & branch dari sync-server.");
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : "Gagal memuat ulang status rilis.");
    } finally {
      setReloading(false);
    }
  };

  const handleOverride = async () => {
    if (overridePending) return;
    setOverrideErr(null);
    if (isLocked) {
      setOverrideErr("Branch ini sudah release-locked dan tidak menerima override baru.");
      return;
    }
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
      if (err) setOverrideErr(err);
    } catch (err) {
      setOverrideErr(err instanceof Error ? err.message : "Gagal mengirim bounded override.");
    } finally {
      setOverridePending(false);
    }
  };

  const handleSignOff = async () => {
    if (signing) return;
    setSignoffError(null);
    setSignoffSuccess(null);
    if (!gatesVerified) {
      setSignoffError(
        "Status 6-gate belum terverifikasi dari server. Muat ulang gate sebelum menandatangani rilis."
      );
      return;
    }
    setSigning(true);
    try {
      const err = await finalizeReleaseLockAsync(totpCode);
      if (err) {
        setSignoffError(err);
        return;
      }
      setSignoffSuccess(
        isDemoSandbox
          ? "UI Sandbox Preview: 10-Step Atomic Release Finalization simulated locally (`is_release_locked = TRUE`, non-production)."
          : "10-Step Atomic Release Finalization committed: branch is now permanently locked (is_release_locked = TRUE)."
      );
    } catch (err) {
      setSignoffError(
        err instanceof Error ? err.message : "Gagal mengeksekusi 10-step atomic release lock."
      );
    } finally {
      setSigning(false);
    }
  };

  const reloadBanner = (
    <>
      {reloading ? (
        <div
          role="status"
          className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]"
        >
          Memuat ulang branch &amp; status gate dari server...
        </div>
      ) : null}
      {loadError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{loadError}</span>
          <GhostButton
            type="button"
            disabled={reloading}
            onClick={() => void handleReload()}
            className="h-[28px] px-2 text-label"
          >
            Coba Lagi
          </GhostButton>
        </div>
      ) : null}
    </>
  );

  if (!branch) {
    return (
      <div className="flex h-full flex-col overflow-y-auto bg-[#111113]">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
          <div>
            <div className="font-telemetry text-label text-[#9898A0] uppercase">
              Screen 13 &bull; Production Governance
            </div>
            <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
              6-Gate Release Sign-Off
            </h1>
          </div>
          <StatusDot
            tone={isLocked ? "sage" : gatesVerified ? "ochre" : "muted"}
            label={
              isLocked
                ? "RELEASE LOCKED"
                : gatesVerified
                  ? `${passedCount}/6 PASSED`
                  : "GATES UNVERIFIED"
            }
          />
        </div>
        {reloadBanner}
        <div className="flex flex-1 flex-col items-center justify-center px-6 py-16 text-center">
          <Lock className="h-8 w-8 text-[#9898A0]" />
          <div className="mt-3 text-[14px] font-medium text-[#EDEDEC]">
            Belum ada branch aktif untuk release sign-off
          </div>
          <p className="mt-1 max-w-md text-label text-[#9898A0]">
            {isDemoSandbox
              ? "Organisasi sandbox ini belum memiliki branch. Pilih organisasi lain atau buat scene terlebih dahulu."
              : "Workspace ini belum memiliki branch, atau data branch belum termuat dari sync-server. Muat ulang untuk mencoba kembali."}
          </p>
          <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
            <GhostButton disabled={reloading} onClick={() => void handleReload()}>
              <RefreshCw className="h-3.5 w-3.5" />
              {reloading ? "Memuat..." : "Muat Ulang Workspace"}
            </GhostButton>
            <GhostButton onClick={() => setActiveScreen("09_onboarding_wizard")}>
              Buat Scene Baru
            </GhostButton>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left: 6 Pre-Release Gates */}
      <div className="lg:col-span-7">
        <div className="flex items-center justify-between gap-3 border-b border-[#242429] bg-[#161619] px-5 py-3">
          <div>
            <div className="font-telemetry text-label text-[#9898A0] uppercase">
              Screen 13 &bull; Production Governance
            </div>
            <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
              6-Gate Release Sign-Off ({gatesVerified ? `${passedCount}/6` : "—/6"})
            </h1>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-2">
            {isDemoSandbox ? <StatusDot tone="ochre" label="SANDBOX SIMULATION" /> : null}
            {!gatesVerified ? (
              <GhostButton
                type="button"
                disabled={reloading}
                onClick={() => void handleReload()}
                className="h-[28px] px-2 text-label"
              >
                {reloading ? "Memuat..." : "Muat Ulang Gate"}
              </GhostButton>
            ) : null}
            <StatusDot
              tone={
                !gatesVerified
                  ? "muted"
                  : isLocked
                    ? "sage"
                    : passedCount === 6
                      ? "sage"
                      : "ochre"
              }
              label={
                !gatesVerified
                  ? "GATES UNVERIFIED"
                  : isLocked
                    ? "RELEASE LOCKED"
                    : `${passedCount}/6 PASSED`
              }
            />
          </div>
        </div>
        {reloadBanner}
        {!gatesVerified ? (
          <div
            role="status"
            className="flex flex-wrap items-center justify-between gap-2 border-b border-[#FBBF24]/40 bg-[#161619] px-5 py-2.5 font-telemetry text-label text-[#FBBF24]"
          >
            <span>
              Status 6-gate belum dimuat dari sync-server. Semua gate ditampilkan UNVERIFIED
              sampai server mengonfirmasi.
            </span>
            <GhostButton
              type="button"
              disabled={reloading}
              onClick={() => void handleReload()}
              className="h-[28px] px-2 text-label"
            >
              Muat Ulang Gate
            </GhostButton>
          </div>
        ) : null}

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
              <StatusDot
                tone={!gatesVerified ? "muted" : g.passed ? "sage" : "crimson"}
                label={!gatesVerified ? "UNVERIFIED" : g.passed ? "PASSED" : "BLOCKED"}
              />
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
              <NumericInput
                ariaLabel="Override tolerance percent"
                min={0.01}
                max={25}
                step={0.5}
                value={overridePct}
                onValueChange={setOverridePct}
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
            <GhostButton
              disabled={overridePending || isLocked}
              title={isLocked ? "Branch release-locked — override tidak diizinkan" : undefined}
              onClick={() => void handleOverride()}
            >
              {overridePending
                ? "Mengirim Override..."
                : isLocked
                  ? "Override Locked"
                  : "Apply Bounded Override"}
            </GhostButton>
            {overrideErr ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 font-telemetry text-label text-[#F87171]"
              >
                <span className="min-w-0 flex-1 break-words">{overrideErr}</span>
                {!isLocked ? (
                  <GhostButton
                    type="button"
                    disabled={overridePending}
                    onClick={() => void handleOverride()}
                    className="h-[26px] px-2 text-caption"
                  >
                    Coba Lagi
                  </GhostButton>
                ) : null}
              </div>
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
              6-Digit TOTP MFA Code
              <input
                maxLength={6}
                placeholder="000000"
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                className="w-40 rounded-[4px] border border-[#323238] bg-[#111113] px-3 py-2 font-telemetry text-[15px] tracking-[0.25em] text-[#EDEDEC]"
              />
            </label>
            <PrimaryButton
              disabled={isLocked || signing || reloading || !gatesVerified}
              title={
                !gatesVerified
                  ? "Status gate belum terverifikasi dari server"
                  : isLocked
                    ? "Branch sudah release-locked"
                    : undefined
              }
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
            {signoffError ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 font-telemetry text-label text-[#F87171]"
              >
                <span className="min-w-0 flex-1 break-words">{signoffError}</span>
                {!isLocked ? (
                  <GhostButton
                    type="button"
                    disabled={signing || !gatesVerified}
                    onClick={() => void handleSignOff()}
                    className="h-[26px] px-2 text-caption"
                  >
                    Coba Lagi
                  </GhostButton>
                ) : null}
              </div>
            ) : null}
            {signoffSuccess ? (
              <div role="status" className="font-telemetry text-label text-[#34D399]">
                {signoffSuccess}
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
