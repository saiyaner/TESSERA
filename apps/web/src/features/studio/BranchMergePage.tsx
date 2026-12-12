import { GitMerge } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useStudioStore } from "../../store/useStudioStore";
import type { ConflictResolutionStrategy } from "../../types/protocol";
import { ViewportCanvas } from "./ViewportCanvas";

/** Screen 05 — Split 3D Viewport Comparison & 3-Way Semantic Branch Merge Conflict Resolver. */
export function BranchMergePage() {
  const {
    nodes,
    selectedNodeId,
    mergeConflicts,
    mergeResolutions,
    setMergeResolution,
    mergeStatus,
    commitSemanticMerge,
  } = useStudioStore();

  const resolvedCount = mergeConflicts.filter((c) => Boolean(mergeResolutions[c.conflict_id])).length;

  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div>
          <div className="font-telemetry text-[11px] text-[#5C5C64] uppercase">
            Screen 05 &bull; Off-Transaction 3-Way Semantic Diff + `ERR_MERGE_HEAD_DRIFT` Guard
          </div>
          <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Merge `feat/active-diffuser-v2` &rarr; `main`
          </h1>
        </div>
        <div className="flex items-center gap-3">
          <StatusDot
            tone={
              mergeStatus === "MERGED"
                ? "sage"
                : mergeStatus === "READY_TO_MERGE"
                  ? "cyan"
                  : "ochre"
            }
            label={`${mergeStatus} (${resolvedCount}/${mergeConflicts.length})`}
          />
          <PrimaryButton
            disabled={mergeStatus !== "READY_TO_MERGE"}
            onClick={commitSemanticMerge}
          >
            <GitMerge className="h-3.5 w-3.5" />
            {mergeStatus === "MERGED" ? "Merged Atomically" : "Commit Optimistic Merge"}
          </PrimaryButton>
          {mergeStatus === "MERGED" ? (
            <GhostButton onClick={() => useStudioStore.getState().setActiveScreen("13_release_signoff")}>
              Proceed to 6-Gate Release &rarr;
            </GhostButton>
          ) : null}
        </div>
      </div>

      {/* Split 3D Viewport Comparison (`main` OURS vs `feat/active-diffuser-v2` THEIRS) */}
      <div className="grid h-[44%] min-h-[220px] grid-cols-1 divide-y divide-[#242429] border-b border-[#242429] md:grid-cols-2 md:divide-x md:divide-y-0">
        <div className="relative">
          <div className="absolute top-2.5 left-2.5 z-10 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2 py-1 font-telemetry text-[11px] text-[#EDEDEC]">
            OURS &bull; target: main (snap-004)
          </div>
          <ViewportCanvas
            nodes={nodes}
            selectedNodeId={selectedNodeId}
            shadingMode="Lit PBR"
            activeGizmoAxis={null}
            tintAccent="#27272E"
          />
        </div>
        <div className="relative">
          <div className="absolute top-2.5 left-2.5 z-10 rounded-[4px] border border-[#22D3EE]/40 bg-[#161619]/90 px-2 py-1 font-telemetry text-[11px] text-[#22D3EE]">
            THEIRS &bull; source: feat/active-diffuser-v2 (snap-005)
          </div>
          <ViewportCanvas
            nodes={nodes}
            selectedNodeId={selectedNodeId}
            shadingMode="Wireframe"
            activeGizmoAxis={null}
            tintAccent="#1F2A30"
          />
        </div>
      </div>

      {/* Per-Property Conflict Resolution Table (`OURS` / `THEIRS` / `CUSTOM`) */}
      <div className="min-h-0 flex-1 overflow-y-auto bg-[#161619]">
        <SectionHeader title="Semantic Property Conflicts (Transform, Material, Lighting, Delete-Modify, DAG Cycle, Asset Drift)" />
        <div className="divide-y divide-[#242429]">
          {mergeConflicts.map((c) => {
            const chosen = mergeResolutions[c.conflict_id];
            return (
              <div
                key={c.conflict_id}
                className="grid grid-cols-1 items-center gap-3 px-4 py-3 hover:bg-[#1E1E22] lg:grid-cols-12"
              >
                <div className="lg:col-span-4">
                  <div className="font-telemetry text-[12px] text-[#EDEDEC]">{c.node_uuid_path}</div>
                  <div className="font-telemetry text-[11px] text-[#FBBF24]">{c.property_kind}</div>
                </div>
                <div className="grid grid-cols-2 gap-2 font-telemetry text-[11px] lg:col-span-5">
                  <div className="rounded-[4px] border border-[#242429] bg-[#111113] p-2">
                    <div className="text-[10px] text-[#5C5C64]">OURS (main)</div>
                    <div className="truncate text-[#EDEDEC]">{JSON.stringify(c.target_value)}</div>
                  </div>
                  <div className="rounded-[4px] border border-[#242429] bg-[#111113] p-2">
                    <div className="text-[10px] text-[#22D3EE]">THEIRS (source)</div>
                    <div className="truncate text-[#EDEDEC]">{JSON.stringify(c.source_value)}</div>
                  </div>
                </div>
                <div className="flex items-center justify-end gap-1.5 lg:col-span-3">
                  {(["OURS", "THEIRS", "CUSTOM"] as ConflictResolutionStrategy[]).map((strat) => (
                    <GhostButton
                      key={strat}
                      active={chosen === strat}
                      onClick={() => setMergeResolution(c.conflict_id, strat)}
                    >
                      {strat}
                    </GhostButton>
                  ))}
                </div>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
