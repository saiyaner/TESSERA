import { Cpu, Layers, Zap } from "lucide-react";
import { PrimaryButton, SectionHeader, StatusDot, type DotTone } from "../../components/ui";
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
  const { workerJobs, derivedArtifacts, assetStreamStage, triggerHotSwap } = useStudioStore();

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
        <PrimaryButton onClick={triggerHotSwap}>
          <Zap className="h-3.5 w-3.5" />
          {assetStreamStage === "MESHOPT_KTX2_HOTSWAPPED"
            ? "MESHOPT/KTX2 Active in Viewport"
            : "Hot-Swap Derived Artifacts"}
        </PrimaryButton>
      </div>

      {/* Source Immutable vs Derived Artifacts Comparison */}
      <div className="grid grid-cols-1 divide-y divide-[#242429] border-b border-[#242429] bg-[#161619] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        <div className="p-4 lg:col-span-4">
          <SectionHeader title="Immutable Source (`asset_versions`)" />
          <div className="mt-3 space-y-2 font-telemetry text-label">
            <div className="flex justify-between gap-3">
              <span className="text-[#9898A0]">active_storage_key</span>
              <span className="truncate text-[#EDEDEC]">
                {derivedArtifacts[0]?.storage_key ?? "—"}
              </span>
            </div>
            <div className="flex justify-between">
              <span className="text-[#9898A0]">asset_version_id</span>
              <span className="text-[#EDEDEC]">
                {derivedArtifacts[0]?.asset_version_id ?? "—"}
              </span>
            </div>
            <div className="flex justify-between">
              <span className="text-[#9898A0]">source_retention</span>
              <StatusDot tone="sage" label="IMMUTABLE" />
            </div>
          </div>
        </div>

        <div className="lg:col-span-8">
          <SectionHeader
            title={`Derived Artifacts (${derivedArtifacts.length}) • SHA-256 Verified`}
            right={<Layers className="h-3.5 w-3.5 text-[#9898A0]" />}
          />
          <div className="divide-y divide-[#242429]">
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
                  <td className="px-4 py-2.5 text-[#F87171]">{j.error_message ?? "OK"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
