import { useState } from "react";
import { Cpu, Layers, RefreshCw, UploadCloud, Zap } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot, type DotTone } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useStudioStore } from "../../store/useStudioStore";
import type { JobStatus } from "../../types/protocol";

function jobTone(s: JobStatus): DotTone {
  switch (s) {
    case "COMPLETED":
      return "sage";
    case "RUNNING":
      return "cyan";
    case "QUEUED":
      return "ochre";
    default:
      return "crimson";
  }
}

/** Screen 14 — Async Worker Lease / Heartbeat Monitor & Derived Artifacts Console. */
export function WorkerArtifactsPage() {
  const {
    workerJobs,
    derivedArtifacts,
    assetStreamStage,
    triggerHotSwap,
    isDemoSandbox,
    connectionMode,
    activeOrgId,
    activeBranchId,
    branches,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
  } = useStudioStore();
  const [reloading, setReloading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const activeBranch = branches.find((b) => b.id === activeBranchId) ?? branches[0];
  const sourceAssetVersionId =
    activeBranch?.active_asset_version_id ?? derivedArtifacts[0]?.asset_version_id ?? null;
  const sourceStorageKey = derivedArtifacts[0]?.storage_key ?? null;
  const hasSourceAsset = Boolean(sourceAssetVersionId);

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
        setLoadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat data worker.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Gagal memuat ulang workspace dari sync-server.");
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : "Gagal memuat ulang data worker.");
    } finally {
      setReloading(false);
    }
  };

  const hotSwapDisabled =
    assetStreamStage !== "MESHOPT_KTX2_HOTSWAPPED" && derivedArtifacts.length === 0;

  return (
    <div className="flex h-full flex-col overflow-y-auto bg-[#111113]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div>
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            Screen 14 &bull; Out-of-Process Asset Worker
          </div>
          <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Worker Lease Monitor &amp; Derived Artifacts Console
          </h1>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {isDemoSandbox ? <StatusDot tone="ochre" label="SANDBOX PREVIEW" /> : null}
          <GhostButton
            disabled={reloading}
            onClick={() => void handleReload()}
          >
            <RefreshCw className="h-3.5 w-3.5" />
            {reloading ? "Memuat..." : "Muat Ulang"}
          </GhostButton>
          <PrimaryButton
            onClick={triggerHotSwap}
            disabled={hotSwapDisabled}
            title={
              hotSwapDisabled
                ? "Belum ada derived artifact untuk di-hot-swap"
                : "Terapkan derived artifacts ke viewport"
            }
          >
            <Zap className="h-3.5 w-3.5" />
            {assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
              ? "MESHOPT/KTX2 Active in Viewport"
              : "Hot-Swap Derived Artifacts"}
          </PrimaryButton>
        </div>
      </div>

      {reloading ? (
        <div
          role="status"
          className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]"
        >
          Memuat ulang data worker &amp; artefak dari server...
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

      {/* Source Immutable vs Derived Artifacts Comparison */}
      <div className="grid grid-cols-1 divide-y divide-[#242429] border-b border-[#242429] bg-[#161619] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        <div className="p-4 lg:col-span-4">
          <SectionHeader title="Immutable Source (`asset_versions`)" />
          <div className="mt-3 space-y-2 font-telemetry text-label">
            <div className="flex justify-between gap-3">
              <span className="text-[#9898A0]">active_storage_key</span>
              <span className="truncate text-[#EDEDEC]">
                {sourceStorageKey ?? "—"}
              </span>
            </div>
            <div className="flex justify-between gap-3">
              <span className="text-[#9898A0]">asset_version_id</span>
              <span className="truncate text-[#EDEDEC]">
                {sourceAssetVersionId ?? "—"}
              </span>
            </div>
            <div className="flex justify-between">
              <span className="text-[#9898A0]">source_retention</span>
              {hasSourceAsset ? (
                <StatusDot tone="sage" label="IMMUTABLE" />
              ) : (
                <StatusDot tone="muted" label="NO SOURCE ASSET" />
              )}
            </div>
          </div>
        </div>

        <div className="lg:col-span-8">
          <SectionHeader
            title={`Derived Artifacts (${derivedArtifacts.length})`}
            right={<Layers className="h-3.5 w-3.5 text-[#9898A0]" />}
          />
          <div className="divide-y divide-[#242429]">
            {derivedArtifacts.length === 0 ? (
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-6 text-label text-[#9898A0]">
                <span>
                  {connectionMode === "LIVE_BACKEND" && !isDemoSandbox
                    ? "Belum ada derived artifact yang termuat dari server. Jika pipeline selesai, muat ulang workspace."
                    : "Belum ada derived artifact untuk branch aktif ini."}
                </span>
                <GhostButton onClick={() => navigateTo("/dashboard/upload")}>
                  <UploadCloud className="h-3.5 w-3.5" />
                  Buka Asset Upload
                </GhostButton>
              </div>
            ) : null}
            {derivedArtifacts.map((art) => (
              <div
                key={art.id}
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 hover:bg-[#1E1E22]"
              >
                <div>
                  <div className="font-telemetry text-label text-[#EDEDEC]">
                    {art.artifact_type}{" "}
                    <span className="text-[#9898A0]">• {art.compression_codec ?? "raw"}</span>
                  </div>
                  <div className="font-telemetry text-label text-[#9898A0]">
                    {art.storage_key} &bull; SHA-256 {art.sha256_hash.slice(0, 12)}...
                  </div>
                </div>
                <div className="font-telemetry text-label text-[#34D399]">
                  {(art.size_bytes / (1024 * 1024)).toFixed(2)} MB
                </div>
              </div>
            ))}
          </div>
        </div>
      </div>

      {/* Lease & Anti-Zombie Queue Table */}
      <div className="flex-1">
        <SectionHeader
          title="Lease-Monitored Processing Queue (`SKIP LOCKED` • 45s Lease / 15s Heartbeat)"
          right={<Cpu className="h-3.5 w-3.5 text-[#9898A0]" />}
        />
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left font-telemetry text-label">
            <thead>
              <tr className="border-b border-[#242429] bg-[#161619] text-[#9898A0] uppercase">
                <th className="px-4 py-2">Job Type</th>
                <th className="px-4 py-2">Status</th>
                <th className="px-4 py-2">Attempts</th>
                <th className="px-4 py-2">Worker / Attempt ID</th>
                <th className="px-4 py-2">Notes</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-[#242429]">
              {workerJobs.length === 0 ? (
                <tr>
                  <td colSpan={5} className="px-4 py-6 text-label text-[#9898A0]">
                    <div className="flex flex-wrap items-center justify-between gap-3">
                      <span>
                        {connectionMode === "LIVE_BACKEND" && !isDemoSandbox
                          ? "Belum ada data job pemrosesan yang termuat dari server. Pastikan asset-worker berjalan lalu muat ulang."
                          : "Belum ada job pemrosesan di antrean workspace ini."}
                      </span>
                      <GhostButton onClick={() => navigateTo("/dashboard/upload")}>
                        <UploadCloud className="h-3.5 w-3.5" />
                        Buka Asset Upload
                      </GhostButton>
                    </div>
                  </td>
                </tr>
              ) : null}
              {workerJobs.map((j) => (
                <tr key={j.id} className="hover:bg-[#1E1E22]">
                  <td className="px-4 py-2.5 text-[#EDEDEC]">{j.job_type}</td>
                  <td className="px-4 py-2.5">
                    <StatusDot tone={jobTone(j.status)} label={j.status} />
                  </td>
                  <td className="px-4 py-2.5 text-[#9898A0]">
                    {j.attempt_count}/{j.max_attempts}
                  </td>
                  <td className="px-4 py-2.5 text-[#9898A0]">
                    {j.worker_id ? `${j.worker_id} • ${j.worker_attempt_id}` : "—"}
                  </td>
                  <td
                    className={`px-4 py-2.5 ${
                      j.error_message
                        ? "text-[#F87171]"
                        : j.status === "COMPLETED"
                          ? "text-[#34D399]"
                          : "text-[#9898A0]"
                    }`}
                  >
                    {j.error_message ??
                      (j.status === "COMPLETED"
                        ? "OK"
                        : j.status === "RUNNING" || j.status === "QUEUED"
                          ? "In progress"
                          : "—")}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
