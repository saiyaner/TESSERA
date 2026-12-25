import { useState } from "react";
import { GitBranch, History, Lock } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useStudioStore } from "../../store/useStudioStore";

/** Screen 11 — Git-Style Branch Lineage DAG & CRDT Snapshot Time-Travel Explorer. */
export function BranchLineagePage() {
  const { branches, activeBranchId, setActiveBranch, forkBranch, snapshots, setActiveScreen } =
    useStudioStore();
  const [newBranchName, setNewBranchName] = useState("feat/intake-thermal-v3");
  const [scrubIndex, setScrubIndex] = useState(snapshots.length - 1);

  const activeSnap = snapshots[scrubIndex] ?? snapshots[0];

  const handleFork = () => {
    if (!newBranchName.trim()) return;
    forkBranch(newBranchName.trim());
    setNewBranchName("");
  };

  return (
    <div className="flex h-full flex-col overflow-y-auto bg-[#111113]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div>
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            Screen 11 &bull; Scene Branching &amp; Snapshots
          </div>
          <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Branch Lineage DAG &amp; CRDT Time-Travel
          </h1>
        </div>
        <div className="flex items-center gap-2">
          <input
            aria-label="New branch name"
            value={newBranchName}
            onChange={(e) => setNewBranchName(e.target.value)}
            placeholder="feat/new-variant"
            className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
          />
          <PrimaryButton onClick={handleFork} disabled={!newBranchName.trim()}>
            <GitBranch className="h-3.5 w-3.5" />
            Fork Branch
          </PrimaryButton>
        </div>
      </div>

      {/* Visual DAG & Branch List */}
      <div className="grid grid-cols-1 divide-y divide-[#242429] border-b border-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        <div className="bg-[#161619] lg:col-span-5">
          <SectionHeader title={`Scene Branches (${branches.length})`} />
          <div className="divide-y divide-[#242429]">
            {branches.map((b) => {
              const active = b.id === activeBranchId;
              return (
                <div
                  key={b.id}
                  onClick={() => setActiveBranch(b.id)}
                  className={`flex cursor-pointer items-center justify-between px-4 py-3 ${
                    active ? "bg-[#1E1E22]" : "hover:bg-[#1E1E22]"
                  }`}
                >
                  <div>
                    <div className="flex items-center gap-2 font-telemetry text-label text-[#EDEDEC]">
                      <GitBranch className="h-3.5 w-3.5 text-[#F2542D]" />
                      {b.name}
                      {b.is_release_locked ? <Lock className="h-3 w-3 text-[#34D399]" /> : null}
                    </div>
                    <div className="mt-0.5 font-telemetry text-label text-[#9898A0]">
                      base {b.base_snapshot_id ?? "—"} &rarr; head {b.head_snapshot_id ?? "—"}
                    </div>
                  </div>
                  <StatusDot
                    tone={
                      b.is_release_locked
                        ? "sage"
                        : b.review_status === "QA_GATE"
                          ? "ochre"
                          : "cyan"
                    }
                    label={b.review_status}
                  />
                </div>
              );
            })}
          </div>
        </div>

        {/* SVG Git-Style Branch Lineage Graph */}
        <div className="p-5 lg:col-span-7">
          <SectionHeader
            title="Acyclic Branch Lineage Graph (`fn_guard_branch_parent_cycle`)"
            right={
              <GhostButton onClick={() => setActiveScreen("05_branch_merge")}>
                Open 3-Way Merge
              </GhostButton>
            }
          />
          <svg viewBox="0 0 640 170" className="mt-4 w-full border border-[#242429] bg-[#161619]">
            <line x1="40" y1="50" x2="580" y2="50" stroke="#34D399" strokeWidth="2" />
            <path d="M 190 50 C 240 50, 240 120, 290 120 L 500 120" fill="none" stroke="#22D3EE" strokeWidth="2" />
            <circle cx="80" cy="50" r="6" fill="#34D399" />
            <text x="68" y="34" fill="#9898A0" fontSize="10" fontFamily="monospace">snap-001</text>
            <circle cx="190" cy="50" r="6" fill="#34D399" />
            <text x="172" y="34" fill="#9898A0" fontSize="10" fontFamily="monospace">snap-002 (LCA)</text>
            <circle cx="440" cy="50" r="7" fill="#F2542D" />
            <text x="412" y="34" fill="#EDEDEC" fontSize="10" fontFamily="monospace">main HEAD</text>
            <circle cx="340" cy="120" r="6" fill="#22D3EE" />
            <text x="305" y="144" fill="#22D3EE" fontSize="10" fontFamily="monospace">feat/active-diffuser-v2</text>
            <circle cx="480" cy="120" r="6" fill="#22D3EE" />
            <text x="458" y="144" fill="#9898A0" fontSize="10" fontFamily="monospace">snap-005</text>
          </svg>
        </div>
      </div>

      {/* CRDT Snapshot Time-Travel Scrubber */}
      <div className="p-5">
        <SectionHeader
          title="CRDT Snapshot Time-Travel Scrubber (`crdt_snapshots`)"
          right={<History className="h-3.5 w-3.5 text-[#9898A0]" />}
        />
        <div className="mt-4 border border-[#242429] bg-[#161619] p-4">
          <input
            type="range"
            aria-label="Snapshot time-travel scrubber"
            min={0}
            max={Math.max(0, snapshots.length - 1)}
            value={scrubIndex}
            onChange={(e) => setScrubIndex(Number(e.target.value))}
            className="w-full accent-[#F2542D]"
          />
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 font-telemetry text-label">
            <span className="text-[#EDEDEC]">
              {activeSnap?.id ?? "—"} &bull; {activeSnap?.branchName ?? "main"} &bull; Seq #
              {activeSnap?.sequence ?? 0}
            </span>
            <span className="text-[#9898A0]">
              {activeSnap?.reason ?? "INITIAL"} &bull; {activeSnap?.author ?? "System"} &bull;{" "}
              {activeSnap?.createdAt ?? "—"}
            </span>
            <span className="text-[#34D399]">SHA-256 {activeSnap?.sha256Short ?? "—"}</span>
          </div>
        </div>
      </div>
    </div>
  );
}
