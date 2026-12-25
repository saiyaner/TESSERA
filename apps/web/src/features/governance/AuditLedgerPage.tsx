import { useState } from "react";
import { ShieldCheck } from "lucide-react";
import { PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useGovernanceStore } from "../../store/useGovernanceStore";

/** Screen 15 — Full-Page Immutable Audit Ledger, SHA-256 Chain & WORM Verifier + JSON Diff. */
export function AuditLedgerPage() {
  const { auditLogs, wormVerified, verifyWormChain } = useGovernanceStore();
  const [selectedId, setSelectedId] = useState(auditLogs[0]?.id ?? "");
  const [verifying, setVerifying] = useState(false);

  const handleVerify = async () => {
    setVerifying(true);
    try {
      await verifyWormChain();
    } finally {
      setVerifying(false);
    }
  };

  const selected = auditLogs.find((a) => a.id === selectedId) ?? auditLogs[0];

  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div>
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            Screen 15 &bull; Cryptographic Ledger (`audit_logs` + `audit_chain_heads`)
          </div>
          <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Immutable Audit Ledger &amp; S3 WORM Verifier
          </h1>
        </div>
        <div className="flex items-center gap-3">
          <StatusDot
            tone={wormVerified ? "sage" : "crimson"}
            label={wormVerified ? "WORM MERKLE VERIFIED" : "UNVERIFIED"}
          />
          <PrimaryButton disabled={verifying} onClick={() => void handleVerify()}>
            <ShieldCheck className="h-3.5 w-3.5" />
            {verifying ? "Verifying Chain..." : "Verify Hash Chain & WORM"}
          </PrimaryButton>
        </div>
      </div>

      <div className="grid min-h-0 flex-1 grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        {/* Left Chain Sequence List */}
        <div className="overflow-y-auto bg-[#161619] lg:col-span-5">
          <SectionHeader title={`Per-Org Contiguous Chain (${auditLogs.length} entries)`} />
          <div className="divide-y divide-[#242429]">
            {auditLogs.map((log) => {
              const active = log.id === selected?.id;
              return (
                <button
                  key={log.id}
                  type="button"
                  onClick={() => setSelectedId(log.id)}
                  className={`flex w-full flex-col gap-1 px-4 py-3 text-left transition-colors ${
                    active ? "bg-[#1E1E22]" : "hover:bg-[#1E1E22]"
                  }`}
                >
                  <div className="flex items-center justify-between">
                    <span className="font-telemetry text-label text-[#EDEDEC]">
                      Seq #{log.chain_sequence} &bull; {log.action}
                    </span>
                    <StatusDot tone="sage" />
                  </div>
                  <div className="font-telemetry text-label text-[#9898A0]">
                    hash {log.event_hash.slice(0, 10)}...{log.event_hash.slice(-6)}
                  </div>
                  <div className="font-telemetry text-caption text-[#9898A0]">
                    prev {log.prev_hash.slice(0, 10)}... &bull; {log.created_at}
                  </div>
                </button>
              );
            })}
          </div>
        </div>

        {/* Right Side-by-Side JSON Diff (`before_state` vs `after_state`) */}
        <div className="flex flex-col overflow-y-auto lg:col-span-7">
          {selected ? (
            <>
              <SectionHeader
                title={`Seq #${selected.chain_sequence} • ${selected.resource_type} (${selected.action})`}
                right={
                  <span className="font-telemetry text-label text-[#34D399]">
                    SHA-256 15-Attr Canonical Match
                  </span>
                }
              />
              <div className="border-b border-[#242429] bg-[#161619] px-4 py-2.5 font-telemetry text-label text-[#9898A0]">
                <div>event_hash: {selected.event_hash}</div>
                <div>prev_hash : {selected.prev_hash}</div>
              </div>
              <div className="grid flex-1 grid-cols-1 divide-y divide-[#242429] md:grid-cols-2 md:divide-x md:divide-y-0">
                <div className="p-4">
                  <div className="mb-2 font-telemetry text-label text-[#F87171] uppercase">
                    before_state
                  </div>
                  <pre className="overflow-x-auto rounded-[4px] border border-[#242429] bg-[#161619] p-3 font-telemetry text-label text-[#9898A0]">
                    {JSON.stringify(selected.before_state, null, 2)}
                  </pre>
                </div>
                <div className="p-4">
                  <div className="mb-2 font-telemetry text-label text-[#34D399] uppercase">
                    after_state
                  </div>
                  <pre className="overflow-x-auto rounded-[4px] border border-[#242429] bg-[#161619] p-3 font-telemetry text-label text-[#EDEDEC]">
                    {JSON.stringify(selected.after_state, null, 2)}
                  </pre>
                </div>
              </div>
            </>
          ) : null}
        </div>
      </div>
    </div>
  );
}
