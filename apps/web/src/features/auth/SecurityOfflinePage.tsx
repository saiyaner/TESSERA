import { Database, RefreshCw, ShieldAlert, Trash2 } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useStudioStore } from "../../store/useStudioStore";

/** Screen 16 — Account Security (TOTP MFA, Session Revocation) & IndexedDB v2 Offline Queue Inspector. */
export function SecurityOfflinePage() {
  const {
    totpEnrolled,
    setTotpEnrolled,
    sessions,
    revokeSession,
    offlineOps,
    serverAckCursor,
    isOffline,
    toggleOffline,
    simulateStaleLockRollback,
    flushOfflineQueue,
  } = useStudioStore();

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left: Security & Sessions */}
      <div className="flex flex-col divide-y divide-[#242429] bg-[#161619] lg:col-span-5">
        <div className="p-4">
          <div className="font-telemetry text-[11px] text-[#5C5C64] uppercase">
            Screen 16 &bull; Security &amp; Offline Inspector
          </div>
          <h1 className="mt-1 text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            MFA Enrollment &amp; Active Sessions
          </h1>
        </div>

        <div className="p-4">
          <div className="flex items-center justify-between">
            <div>
              <div className="text-[13px] font-medium text-[#EDEDEC]">
                Hardware-Backed TOTP MFA (AES-256-GCM)
              </div>
              <div className="mt-0.5 text-[12px] text-[#9898A0]">
                Required for ORG_OWNER, ORG_ADMIN, and release gate approvers.
              </div>
            </div>
            <StatusDot tone={totpEnrolled ? "sage" : "ochre"} label={totpEnrolled ? "ENROLLED" : "DISABLED"} />
          </div>
          <div className="mt-3 flex items-center gap-2">
            <PrimaryButton onClick={() => setTotpEnrolled(!totpEnrolled)}>
              {totpEnrolled ? "Rotate TOTP Secret" : "Enroll TOTP MFA"}
            </PrimaryButton>
          </div>
          <div className="mt-3 rounded-[4px] border border-[#242429] bg-[#111113] p-2.5 font-telemetry text-[11px] text-[#9898A0]">
            otpauth://totp/TESSERA:nadia@kinetix.studio?issuer=TESSERA&amp;digits=6&amp;period=30
          </div>
        </div>

        <div>
          <SectionHeader title={`Active Sessions (${sessions.length})`} />
          <div className="divide-y divide-[#242429]">
            {sessions.map((s) => (
              <div key={s.sessionId} className="flex items-center justify-between px-4 py-3">
                <div>
                  <div className="text-[13px] text-[#EDEDEC]">{s.device}</div>
                  <div className="font-telemetry text-[11px] text-[#5C5C64]">
                    {s.sessionId} &bull; {s.ip} &bull; {s.lastSeen}
                  </div>
                </div>
                {s.current ? (
                  <StatusDot tone="sage" label="CURRENT" />
                ) : (
                  <GhostButton onClick={() => revokeSession(s.sessionId)}>
                    <Trash2 className="h-3.5 w-3.5 text-[#F87171]" />
                    Revoke
                  </GhostButton>
                )}
              </div>
            ))}
          </div>
        </div>
      </div>

      {/* Right: IndexedDB v2 Offline Sync Inspector */}
      <div className="flex flex-col lg:col-span-7">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-4 py-3">
          <div className="flex items-center gap-2">
            <Database className="h-4 w-4 text-[#9898A0]" />
            <span className="text-[13px] font-medium text-[#EDEDEC]">
              IndexedDB v2 (`tessera_offline_v2`)
            </span>
            <span className="font-telemetry text-[11px] text-[#5C5C64]">
              server_ack_cursor #{serverAckCursor}
            </span>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <GhostButton active={isOffline} onClick={toggleOffline}>
              {isOffline ? "Offline Mode Active" : "Go Offline"}
            </GhostButton>
            <GhostButton onClick={simulateStaleLockRollback}>
              <ShieldAlert className="h-3.5 w-3.5 text-[#F87171]" />
              Simulate Stale Rollback
            </GhostButton>
            <PrimaryButton onClick={flushOfflineQueue}>
              <RefreshCw className="h-3.5 w-3.5" />
              Replay &amp; Flush Queue
            </PrimaryButton>
          </div>
        </div>

        <div className="grid grid-cols-2 divide-x divide-[#242429] border-b border-[#242429] bg-[#161619] font-telemetry text-[11px] sm:grid-cols-4">
          <div className="px-3 py-2">
            <div className="text-[#5C5C64]">local_snapshots</div>
            <div className="text-[#EDEDEC]">1 branch cached</div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#5C5C64]">state_vectors</div>
            <div className="text-[#EDEDEC]">v1 • 128 bytes</div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#5C5C64]">pending_operations_queue</div>
            <div className="text-[#FBBF24]">{offlineOps.length} op(s)</div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#5C5C64]">offline_draft_annotations</div>
            <div className="text-[#EDEDEC]">0 drafts</div>
          </div>
        </div>

        <div className="divide-y divide-[#242429]">
          {offlineOps.length === 0 ? (
            <div className="p-6 font-telemetry text-[12px] text-[#34D399]">
              Queue clean — all local CRDT deltas acknowledged up to sequence #{serverAckCursor}.
            </div>
          ) : (
            offlineOps.map((op) => (
              <div key={op.clientOpId} className="flex flex-wrap items-center justify-between gap-2 px-4 py-3 hover:bg-[#1E1E22]">
                <div>
                  <div className="font-telemetry text-[12px] text-[#EDEDEC]">
                    {op.nodeUuidPath}{" "}
                    <span className="text-[#5C5C64]">• token #{op.fencingToken}</span>
                  </div>
                  <div className="font-telemetry text-[11px] text-[#9898A0]">
                    UUIDv7: {op.clientOpId} &bull; SHA-256: {op.payloadHash}
                  </div>
                  {op.reason ? (
                    <div className="mt-1 font-telemetry text-[11px] text-[#F87171]">{op.reason}</div>
                  ) : null}
                </div>
                <StatusDot
                  tone={op.status === "PENDING" ? "ochre" : "crimson"}
                  label={op.status}
                />
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
