import { useState } from "react";
import { Check, Sliders } from "lucide-react";
import { GhostButton, NumericInput, PrimaryButton, SectionHeader } from "../../components/ui";
import { createBudgetSpecFromForm, useStudioStore } from "../../store/useStudioStore";

/** Screen 09 — 2-Step Organization Onboarding & New Scene Technical Budget Gate Wizard. */
export function OnboardingWizardPage() {
  const {
    isDemoSandbox,
    connectionMode,
    activeOrgId,
    activeWorkspaceId,
    createSceneAsync,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
    setActiveScreen,
  } = useStudioStore();
  const [step, setStep] = useState<1 | 2>(1);
  const [sceneName, setSceneName] = useState(isDemoSandbox ? "Aero Front Wing Assembly" : "");
  const [sceneSlug, setSceneSlug] = useState(isDemoSandbox ? "aero-front-wing" : "");
  const [description, setDescription] = useState(
    isDemoSandbox ? "Wind-tunnel carbon-fiber front wing assembly." : ""
  );
  const [maxPoly, setMaxPoly] = useState(150000);
  const [maxVram, setMaxVram] = useState(128);
  const [maxDraws, setMaxDraws] = useState(120);
  const [maxTex, setMaxTex] = useState(2048);
  const [stepError, setStepError] = useState<string | null>(null);
  const [retryAction, setRetryAction] = useState<"submit" | "reload" | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [reloadingWorkspace, setReloadingWorkspace] = useState(false);

  const SLUG_RE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

  const validateIdentity = (): string | null => {
    const name = sceneName.trim();
    const slug = sceneSlug.trim();
    if (name.length < 2 || name.length > 120) return "Scene name harus 2–120 karakter.";
    if (slug.length < 2 || slug.length > 80) return "Canonical slug harus 2–80 karakter.";
    if (!SLUG_RE.test(slug)) {
      return "Slug hanya boleh huruf kecil, angka, dan tanda hubung (-) tanpa spasi.";
    }
    if (description.length > 2000) return "Engineering notes maksimal 2000 karakter.";
    return null;
  };

  const validateBudget = (): string | null => {
    if (!Number.isFinite(maxPoly) || !Number.isInteger(maxPoly) || maxPoly <= 0 || maxPoly > 100_000_000) {
      return "max_poly_budget harus bilangan bulat positif (maks 100.000.000).";
    }
    if (!Number.isFinite(maxVram) || maxVram <= 0 || maxVram > 1024) {
      return "max_vram_mb harus angka > 0 dan <= 1024 MB.";
    }
    if (!Number.isFinite(maxDraws) || !Number.isInteger(maxDraws) || maxDraws <= 0 || maxDraws > 100_000) {
      return "max_draw_calls harus bilangan bulat positif (maks 100.000).";
    }
    if (![1024, 2048, 4096].includes(maxTex)) {
      return "max_texture_res harus 1024, 2048, atau 4096 px.";
    }
    return null;
  };

  const liveMode = !isDemoSandbox && connectionMode === "LIVE_BACKEND";

  const handleNextStep = () => {
    const err = validateIdentity();
    setStepError(err);
    setRetryAction(null);
    if (!err) setStep(2);
  };

  const handleReloadWorkspace = async () => {
    if (reloadingWorkspace) return;
    setReloadingWorkspace(true);
    setStepError(null);
    setRetryAction(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setStepError("Gagal memuat ulang workspace dari sync-server. Periksa koneksi lalu coba lagi.");
        setRetryAction("reload");
      }
    } catch (err) {
      setStepError(err instanceof Error ? err.message : "Gagal memuat ulang workspace.");
      setRetryAction("reload");
    } finally {
      setReloadingWorkspace(false);
    }
  };

  const handleCreate = async () => {
    if (submitting) return;
    const identityErr = validateIdentity();
    if (identityErr) {
      setStepError(identityErr);
      setRetryAction(null);
      setStep(1);
      return;
    }
    const budgetErr = validateBudget();
    if (budgetErr) {
      setStepError(budgetErr);
      setRetryAction(null);
      return;
    }
    if (!isDemoSandbox && !liveMode) {
      setStepError("Tidak terhubung ke sync-server. Masuk kembali sebelum membuat scene.");
      setRetryAction(null);
      return;
    }
    if (liveMode && !activeWorkspaceId) {
      setStepError("Workspace aktif belum termuat dari server. Muat ulang workspace terlebih dahulu.");
      setRetryAction("reload");
      return;
    }
    setStepError(null);
    setRetryAction(null);
    setSubmitting(true);
    try {
      await createSceneAsync({
        workspace_id: activeWorkspaceId,
        name: sceneName.trim(),
        slug: sceneSlug.trim(),
        description: description.trim(),
        budget: createBudgetSpecFromForm(maxPoly, maxVram, maxDraws, maxTex),
      });
      setActiveScreen("07_catalog_dashboard");
    } catch (err) {
      setStepError(
        err instanceof Error
          ? err.message
          : isDemoSandbox
            ? "Gagal membuat scene pada workspace sandbox."
            : "Gagal membuat scene di server."
      );
      setRetryAction("submit");
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="h-full overflow-y-auto bg-[#111113]">
      <div className="border-b border-[#242429] bg-[#161619] px-6 py-4">
        <div className="font-telemetry text-label text-[#9898A0] uppercase">
          Screen 09 &bull; 2-Step Scene Provisioning Wizard
        </div>
        <h1 className="mt-1 text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
          New 3D Scene &amp; Technical Budget Gate
        </h1>
      </div>

      <div className="mx-auto max-w-2xl border-x border-b border-[#242429] bg-[#161619]">
        <div className="grid grid-cols-2 divide-x divide-[#242429] border-b border-[#242429]">
          <button
            type="button"
            onClick={() => setStep(1)}
            className={`px-4 py-2.5 text-left text-label font-medium ${
              step === 1
                ? "border-b-2 border-b-[#F2542D] text-[#EDEDEC]"
                : "text-[#9898A0]"
            }`}
          >
            1. Workspace &amp; Scene Identity
          </button>
          <button
            type="button"
            onClick={() => setStep(2)}
            className={`px-4 py-2.5 text-left text-label font-medium ${
              step === 2
                ? "border-b-2 border-b-[#F2542D] text-[#EDEDEC]"
                : "text-[#9898A0]"
            }`}
          >
            2. Technical Budget Gate (4 Hard Limits)
          </button>
        </div>

        {stepError ? (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#111113] px-5 py-2.5 font-telemetry text-label text-[#F87171]"
          >
            <span className="min-w-0 flex-1 break-words">{stepError}</span>
            {retryAction === "submit" ? (
              <GhostButton
                type="button"
                disabled={submitting || reloadingWorkspace}
                onClick={() => void handleCreate()}
                className="h-[28px] px-2 text-label"
              >
                {submitting ? "Memproses..." : "Coba Lagi"}
              </GhostButton>
            ) : retryAction === "reload" ? (
              <GhostButton
                type="button"
                disabled={reloadingWorkspace || submitting}
                onClick={() => void handleReloadWorkspace()}
                className="h-[28px] px-2 text-label"
              >
                {reloadingWorkspace ? "Memuat..." : "Muat Ulang Workspace"}
              </GhostButton>
            ) : null}
          </div>
        ) : reloadingWorkspace ? (
          <div role="status" className="border-b border-[#242429] bg-[#111113] px-5 py-2.5 font-telemetry text-label text-[#FBBF24]">
            Memuat ulang workspace dari server...
          </div>
        ) : null}

        {step === 1 ? (
          <div className="space-y-4 p-5">
            <label className="grid gap-1 text-label text-[#9898A0]">
              Scene Name
              <input
                value={sceneName}
                placeholder="Nama scene 3D"
                onChange={(e) => setSceneName(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 text-body text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Canonical Slug
              <input
                value={sceneSlug}
                placeholder="canonical-slug"
                onChange={(e) => setSceneSlug(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-label text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Engineering Notes
              <textarea
                rows={3}
                value={description}
                placeholder="Catatan teknis scene (opsional)"
                onChange={(e) => setDescription(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 text-body text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <div className="flex justify-end">
              <PrimaryButton onClick={handleNextStep}>
                <Sliders className="h-3.5 w-3.5" />
                Configure Technical Budget Gate
              </PrimaryButton>
            </div>
          </div>
        ) : (
          <div>
            <SectionHeader title="Enforced on Client WASM Audit & Release Gate #3" />
            <div className="grid grid-cols-1 gap-4 p-5 sm:grid-cols-2">
              <label className="grid gap-1 text-label text-[#9898A0]">
                max_poly_budget (triangles)
                <NumericInput
                  ariaLabel="max_poly_budget (triangles)"
                  min={1}
                  max={100000000}
                  step={1}
                  value={maxPoly}
                  onValueChange={setMaxPoly}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-body text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-label text-[#9898A0]">
                max_vram_mb (MB)
                <NumericInput
                  ariaLabel="max_vram_mb (MB)"
                  min={1}
                  max={1024}
                  step={1}
                  value={maxVram}
                  onValueChange={setMaxVram}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-body text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-label text-[#9898A0]">
                max_draw_calls
                <NumericInput
                  ariaLabel="max_draw_calls"
                  min={1}
                  max={100000}
                  step={1}
                  value={maxDraws}
                  onValueChange={setMaxDraws}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-body text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-label text-[#9898A0]">
                max_texture_res (px)
                <select
                  value={maxTex}
                  onChange={(e) => setMaxTex(Number(e.target.value))}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-body text-[#EDEDEC]"
                >
                  <option value={1024}>1024 px</option>
                  <option value={2048}>2048 px</option>
                  <option value={4096}>4096 px</option>
                </select>
              </label>
            </div>
            <div className="flex items-center justify-between border-t border-[#242429] p-4">
              <GhostButton
                disabled={submitting || reloadingWorkspace}
                onClick={() => {
                  setStepError(null);
                  setRetryAction(null);
                  setStep(1);
                }}
              >
                Back
              </GhostButton>
              <PrimaryButton
                disabled={submitting || reloadingWorkspace}
                onClick={() => void handleCreate()}
              >
                <Check className="h-3.5 w-3.5" />
                {submitting ? "Provisioning..." : "Provision Scene & Main Branch"}
              </PrimaryButton>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
