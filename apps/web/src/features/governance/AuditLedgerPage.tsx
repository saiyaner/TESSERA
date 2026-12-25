import { useState } from "react";
import { RefreshCw, ShieldCheck } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";

/** Screen 15 — Full-Page Immutable Audit Ledger, SHA-256 Chain & WORM Verifier + JSON Diff. */
export function AuditLedgerPage() {
  const isDemoSandbox = useAuthStore((s) => s.isDemoSandbox);
  const connectionMode = useAuthStore((s) => s.connectionMode);
  const activeOrgId = useAuthStore((s) => s.activeOrgId);
  const {
    auditLogs,
    wormVerified,
    verifyWormChain,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
  } = useGovernanceStore();
  const [selectedId, setSelectedId] = useState(auditLogs[0]?.id ?? "");
  const [verifying, setVerifying] = useState(false);
  const [verifyError, setVerifyError] = useState<string | null>(null);
  const [reloading, setReloading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const handleVerify = async () => {
    if (verifying) return;
    setVerifying(true);
    setVerifyError(null);
    try {
      await verifyWormChain();
      const verified = useGovernanceStore.getState().wormVerified;
      if (!verified) {
        setVerifyError(
          isDemoSandbox
            ? "Verifikasi sandbox gagal: belum ada log audit yang dapat diverifikasi."
            : "Verifikasi hash chain & WORM gagal atau server tidak menjawab. Periksa koneksi lalu coba lagi."
        );
      }
    } catch (err) {
      setVerifyError(
        err instanceof Error ? err.message : "Gagal memverifikasi hash chain & WORM."
      );
    } finally {
      setVerifying(false);
    }
  };

  const handleReload = async () => {
    if (reloading) return;
    setReloading(true);
    setLoadError(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        setSelectedId("");
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setLoadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat audit ledger.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Gagal memuat ulang audit ledger dari sync-server. Periksa koneksi Anda.");
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : "Gagal memuat ulang audit ledger.");
    } finally {
      setReloading(false);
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
        <div className="flex flex-wrap items-center gap-2">
          {isDemoSandbox ? <StatusDot tone="ochre" label="SANDBOX SIMULATION" /> : null}
          <StatusDot
            tone={verifying ? "ochre" : wormVerified ? "sage" : "crimson"}
            label={
              verifying
                ? "VERIFYING..."
                : wormVerified
                  ? "WORM MERKLE VERIFIED"
                  : "UNVERIFIED"
            }
          />
          <GhostButton
            disabled={reloading || verifying}
            onClick={() => void handleReload()}
          >
            <RefreshCw className="h-3.5 w-3.5" />
            {reloading ? "Memuat..." : "Muat Ulang Log"}
          </GhostButton>
          <PrimaryButton
            disabled={verifying || reloading || auditLogs.length === 0}
            title={
              auditLogs.length === 0
                ? "Belum ada log audit untuk diverifikasi"
                : "Verifikasi kontiguitas chain, SHA-256, dan anchor WORM di server"
            }
            onClick={() => void handleVerify()}
          >
            <ShieldCheck className="h-3.5 w-3.5" />
            {verifying ? "Verifying Chain..." : "Verify Hash Chain & WORM"}
          </PrimaryButton>
        </div>
      </div>

      {reloading ? (
        <div
          role="status"
          className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]"
        >
          Memuat ulang audit ledger dari server...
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
      {verifyError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{verifyError}</span>
          <GhostButton
            type="button"
            disabled={verifying || auditLogs.length === 0}
            onClick={() => void handleVerify()}
            className="h-[28px] px-2 text-label"
          >
            Coba Lagi
          </GhostButton>
        </div>
      ) : null}

      {auditLogs.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center px-6 py-16 text-center">
          <ShieldCheck className="h-8 w-8 text-[#9898A0]" />
          <div className="mt-3 text-[14px] font-medium text-[#EDEDEC]">
            Belum ada catatan audit pada ledger
          </div>
          <p className="mt-1 max-w-md text-label text-[#9898A0]">
            {isDemoSandbox
              ? "Organisasi sandbox ini belum memiliki event audit. Ganti organisasi atau buat aksi terlebih dahulu."
              : "Ledger organisasi ini kosong atau belum termuat dari sync-server. Muat ulang log untuk memeriksa ulang."}
          </p>
          <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
            <GhostButton disabled={reloading} onClick={() => void handleReload()}>
              <RefreshCw className="h-3.5 w-3.5" />
              {reloading ? "Memuat..." : "Muat Ulang Log"}
            </GhostButton>
          </div>
        </div>
      ) : (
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
                      <StatusDot
                        tone={verifying ? "ochre" : wormVerified ? "sage" : "muted"}
                      />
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
                    wormVerified ? (
                      <span className="font-telemetry text-label text-[#34D399]">
                        SHA-256 15-Attr Canonical Match
                      </span>
                    ) : (
                      <span className="font-telemetry text-label text-[#FBBF24]">
                        {verifying
                          ? "Memverifikasi hash chain..."
                          : "Belum diverifikasi — jalankan Verify Hash Chain & WORM"}
                      </span>
                    )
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
      )}
    </div>
  );
}
