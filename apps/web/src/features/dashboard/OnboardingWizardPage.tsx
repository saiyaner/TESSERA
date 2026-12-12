import { useState } from "react";
import { Check, Sliders } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader } from "../../components/ui";
import { createBudgetSpecFromForm, useStudioStore } from "../../store/useStudioStore";

/** Screen 09 — 2-Step Organization Onboarding & New Scene Technical Budget Gate Wizard. */
export function OnboardingWizardPage() {
  const { activeOrgId, addScene, setActiveScreen } = useStudioStore();
  const [step, setStep] = useState<1 | 2>(1);
  const [sceneName, setSceneName] = useState("Aero Front Wing Assembly");
  const [sceneSlug, setSceneSlug] = useState("aero-front-wing");
  const [description, setDescription] = useState("Wind-tunnel carbon-fiber front wing assembly.");
  const [maxPoly, setMaxPoly] = useState(150000);
  const [maxVram, setMaxVram] = useState(128);
  const [maxDraws, setMaxDraws] = useState(120);
  const [maxTex, setMaxTex] = useState(2048);

  const handleCreate = () => {
    addScene({
      id: `scene-${Date.now()}`,
      org_id: activeOrgId,
      workspace_id: "ws-0001-ev-powertrain",
      name: sceneName,
      slug: sceneSlug,
      description,
      budget: createBudgetSpecFromForm(maxPoly, maxVram, maxDraws, maxTex),
      created_at: new Date().toISOString(),
    });
    setActiveScreen("07_catalog_dashboard");
  };

  return (
    <div className="h-full overflow-y-auto bg-[#111113]">
      <div className="border-b border-[#242429] bg-[#161619] px-6 py-4">
        <div className="font-telemetry text-[11px] text-[#5C5C64] uppercase">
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
            className={`px-4 py-2.5 text-left text-[12px] font-medium ${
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
            className={`px-4 py-2.5 text-left text-[12px] font-medium ${
              step === 2
                ? "border-b-2 border-b-[#F2542D] text-[#EDEDEC]"
                : "text-[#9898A0]"
            }`}
          >
            2. Technical Budget Gate (4 Hard Limits)
          </button>
        </div>

        {step === 1 ? (
          <div className="space-y-4 p-5">
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Scene Name
              <input
                value={sceneName}
                onChange={(e) => setSceneName(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 text-[13px] text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Canonical Slug
              <input
                value={sceneSlug}
                onChange={(e) => setSceneSlug(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-[12px] text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Engineering Notes
              <textarea
                rows={3}
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 text-[13px] text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <div className="flex justify-end">
              <PrimaryButton onClick={() => setStep(2)}>
                <Sliders className="h-3.5 w-3.5" />
                Configure Technical Budget Gate
              </PrimaryButton>
            </div>
          </div>
        ) : (
          <div>
            <SectionHeader title="Enforced on Client WASM Audit & Release Gate #3" />
            <div className="grid grid-cols-1 gap-4 p-5 sm:grid-cols-2">
              <label className="grid gap-1 text-[12px] text-[#9898A0]">
                max_poly_budget (triangles)
                <input
                  type="number"
                  value={maxPoly}
                  onChange={(e) => setMaxPoly(Number(e.target.value))}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-[13px] text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-[12px] text-[#9898A0]">
                max_vram_mb (MB)
                <input
                  type="number"
                  value={maxVram}
                  onChange={(e) => setMaxVram(Number(e.target.value))}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-[13px] text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-[12px] text-[#9898A0]">
                max_draw_calls
                <input
                  type="number"
                  value={maxDraws}
                  onChange={(e) => setMaxDraws(Number(e.target.value))}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-[13px] text-[#EDEDEC]"
                />
              </label>
              <label className="grid gap-1 text-[12px] text-[#9898A0]">
                max_texture_res (px)
                <select
                  value={maxTex}
                  onChange={(e) => setMaxTex(Number(e.target.value))}
                  className="rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-2 font-telemetry text-[13px] text-[#EDEDEC]"
                >
                  <option value={1024}>1024 px</option>
                  <option value={2048}>2048 px</option>
                  <option value={4096}>4096 px</option>
                </select>
              </label>
            </div>
            <div className="flex items-center justify-between border-t border-[#242429] p-4">
              <GhostButton onClick={() => setStep(1)}>Back</GhostButton>
              <PrimaryButton onClick={handleCreate}>
                <Check className="h-3.5 w-3.5" />
                Provision Scene &amp; Main Branch
              </PrimaryButton>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
