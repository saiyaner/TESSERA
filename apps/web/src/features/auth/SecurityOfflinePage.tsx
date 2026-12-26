import { useCallback, useEffect, useState } from "react";
import { Database, RefreshCw, ShieldAlert, Trash2 } from "lucide-react";
import {
  GhostButton,
  PrimaryButton,
  SectionHeader,
  StatusDot,
  type DotTone,
} from "../../components/ui";
import { OfflineSyncDb, STORE_DRAFT_ANNOTATIONS } from "../../sync/indexedDb";
import { useStudioStore } from "../../store/useStudioStore";

interface IdbStats {
  hasSnapshot: boolean;
  snapshotBytes: number;
  vectorBytes: number;
  drafts: number | null;
}

function countDraftAnnotations(dbName: string): Promise<number | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    let req: IDBOpenDBRequest;
    try {
      req = indexedDB.open(dbName);
    } catch {
      resolve(null);
      return;
    }
    req.onerror = () => resolve(null);
    req.onblocked = () => resolve(null);
    req.onupgradeneeded = () => {
      try {
        req.transaction?.abort();
      } catch {
        // Ignore abort failures on a brand-new DB probe.
      }
      resolve(null);
    };
    req.onsuccess = () => {
      const db = req.result;
      try {
        if (!db.objectStoreNames.contains(STORE_DRAFT_ANNOTATIONS)) {
          db.close();
          resolve(0);
          return;
        }
        const tx = db.transaction(STORE_DRAFT_ANNOTATIONS, "readonly");
        const countReq = tx.objectStore(STORE_DRAFT_ANNOTATIONS).count();
        countReq.onsuccess = () => {
          db.close();
          resolve(countReq.result);
        };
        countReq.onerror = () => {
          db.close();
          resolve(null);
        };
      } catch {
        try {
          db.close();
        } catch {
          // Ignore close failures.
        }
        resolve(null);
      }
    };
  });
}

/** Screen 16 — Account Security (TOTP MFA, Session Revocation) & IndexedDB v2 Offline Queue Inspector. */
export function SecurityOfflinePage() {
  const {
    totpEnrolled,
    mfaVerified,
    mfaEnrollUri,
    enrollMfaAsync,
    clearMfaEnrollUri,
    isDemoSandbox,
    connectionMode,
    currentUser,
    activeBranchId,
    sessions,
    refreshSessions,
    revokeSession,
    offlineOps,
    serverAckCursor,
    isOffline,
    liveWsState,
    toggleOffline,
    simulateStaleLockRollback,
    flushOfflineQueue,
  } = useStudioStore();
  const [mfaMsg, setMfaMsg] = useState<string | null>(null);
  const [mfaError, setMfaError] = useState<string | null>(null);
  const [enrolling, setEnrolling] = useState(false);
  const [sessionBusyId, setSessionBusyId] = useState<string | null>(null);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [sessionLoading, setSessionLoading] = useState(false);
  const [failedRevokeId, setFailedRevokeId] = useState<string | null>(null);
  const [idbStats, setIdbStats] = useState<IdbStats | null>(null);
  const [idbError, setIdbError] = useState<string | null>(null);
  const [idbLoading, setIdbLoading] = useState(false);

  const loadSessions = useCallback(
    async (showLoading = true) => {
      if (showLoading) setSessionLoading(true);
      setSessionError(null);
      setFailedRevokeId(null);
      try {
        const err = await refreshSessions();
        if (err) setSessionError(err);
      } catch (err) {
        setSessionError(
          err instanceof Error ? err.message : "Gagal memuat daftar sesi aktif."
        );
      } finally {
        setSessionLoading(false);
      }
    },
    [refreshSessions]
  );

  const loadIdbStats = useCallback(async () => {
    setIdbLoading(true);
    setIdbError(null);
    try {
      const db = new OfflineSyncDb(undefined, currentUser?.id);
      const [snap, vec, drafts] = await Promise.all([
        activeBranchId ? db.getLocalSnapshot(activeBranchId) : Promise.resolve(undefined),
        activeBranchId ? db.getStateVector(activeBranchId) : Promise.resolve(new Uint8Array()),
        countDraftAnnotations(db.dbName),
      ]);
      setIdbStats({
        hasSnapshot: Boolean(snap),
        snapshotBytes: snap?.snapshot_bytes?.byteLength ?? 0,
        vectorBytes: vec?.byteLength ?? 0,
        drafts,
      });
    } catch (err) {
      setIdbStats(null);
      setIdbError(err instanceof Error ? err.message : "Gagal membaca IndexedDB lokal.");
    } finally {
      setIdbLoading(false);
    }
  }, [activeBranchId, currentUser?.id]);

  // Never leave the raw TOTP provisioning URI in store memory after leaving the page.
  useEffect(() => {
    void loadSessions();
    return () => {
      clearMfaEnrollUri();
    };
  }, [clearMfaEnrollUri, loadSessions]);

  useEffect(() => {
    void loadIdbStats();
  }, [loadIdbStats]);

  const handleEnrollMfa = async () => {
    if (enrolling) return;
    setEnrolling(true);
    setMfaMsg(null);
    setMfaError(null);
    try {
      const err = await enrollMfaAsync();
      if (err) {
        setMfaError(err);
        return;
      }
      setMfaMsg(
        "Secret TOTP MFA dibuat di server (AES-256-GCM). Verifikasi kode 6-digit untuk mengaktifkan MFA."
      );
    } catch (err) {
      setMfaError(err instanceof Error ? err.message : "Gagal memulai enrollment TOTP MFA.");
    } finally {
      setEnrolling(false);
    }
  };

  const handleRevokeSession = async (sessionId: string) => {
    if (sessionBusyId) return;
    setSessionError(null);
    setFailedRevokeId(null);
    setSessionBusyId(sessionId);
    try {
      const err = await revokeSession(sessionId);
      if (err) {
        setSessionError(err);
        setFailedRevokeId(sessionId);
      }
    } catch (err) {
      setSessionError(err instanceof Error ? err.message : "Gagal mencabut sesi aktif.");
      setFailedRevokeId(sessionId);
    } finally {
      setSessionBusyId(null);
    }
  };

  const mfaPendingVerify = Boolean(mfaEnrollUri);
  const mfaStatusLabel = mfaPendingVerify
    ? "PENDING VERIFY"
    : totpEnrolled && mfaVerified
      ? "VERIFIED"
      : totpEnrolled
        ? "ENROLLED — VERIFY PENDING"
        : "DISABLED";
  const mfaTone: DotTone = mfaPendingVerify || (totpEnrolled && !mfaVerified)
    ? "ochre"
    : totpEnrolled
      ? "sage"
      : "ochre";

  let syncTone: DotTone = "muted";
  let syncLabel = "OFFLINE — NOT CONNECTED";
  if (isOffline) {
    syncTone = "ochre";
    syncLabel = "OFFLINE MODE";
  } else if (isDemoSandbox) {
    syncTone = "ochre";
    syncLabel = "UI SANDBOX • LOCAL ONLY";
  } else if (connectionMode === "LIVE_BACKEND") {
    if (liveWsState === "CONNECTED") {
      syncTone = "sage";
      syncLabel = "LIVE SYNC CONNECTED";
    } else if (liveWsState === "CONNECTING") {
      syncTone = "ochre";
      syncLabel = "SYNCING...";
    } else if (liveWsState === "ERROR") {
      syncTone = "crimson";
      syncLabel = "SYNC ERROR";
    } else {
      syncTone = "muted";
      syncLabel = "LIVE API • STUDIO SYNC IDLE";
    }
  }

  const canFlushQueue =
    offlineOps.length > 0 && !isOffline && liveWsState === "CONNECTED" && !isDemoSandbox;
  const idbUnavailable = Boolean(idbError);

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left: Security & Sessions */}
      <div className="flex flex-col divide-y divide-[#242429] bg-[#161619] lg:col-span-5">
        <div className="p-4">
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            Screen 16 &bull; Security &amp; Offline Inspector
          </div>
          <h1 className="mt-1 text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            MFA Enrollment &amp; Active Sessions
          </h1>
        </div>

        <div className="p-4">
          <div className="flex items-center justify-between gap-3">
            <div>
              <div className="text-body font-medium text-[#EDEDEC]">
                Hardware-Backed TOTP MFA (AES-256-GCM)
              </div>
              <div className="mt-0.5 text-label text-[#9898A0]">
                Required for ORG_OWNER, ORG_ADMIN, and release gate approvers.
              </div>
            </div>
            <StatusDot tone={mfaTone} label={mfaStatusLabel} />
          </div>
          <div className="mt-3 flex items-center gap-2">
            <PrimaryButton
              disabled={enrolling || isDemoSandbox}
              onClick={() => void handleEnrollMfa()}
            >
              {enrolling ? "Provisioning..." : totpEnrolled ? "Rotate TOTP Secret" : "Enroll TOTP MFA"}
            </PrimaryButton>
          </div>
          {mfaError ? (
            <div
              role="alert"
              className="mt-2 flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#F87171]/40 bg-[#111113] px-2.5 py-2 font-telemetry text-label text-[#F87171]"
            >
              <span className="min-w-0 flex-1 break-words">{mfaError}</span>
              {!isDemoSandbox ? (
                <GhostButton
                  type="button"
                  disabled={enrolling}
                  onClick={() => void handleEnrollMfa()}
                  className="h-[26px] px-2 text-caption"
                >
                  Coba Lagi
                </GhostButton>
              ) : null}
            </div>
          ) : null}
          {mfaMsg ? (
            <div role="status" className="mt-2 font-telemetry text-label text-[#9898A0]">
              {mfaMsg}
            </div>
          ) : null}
          <div className="mt-3 break-all rounded-[4px] border border-[#242429] bg-[#111113] p-2.5 font-telemetry text-label text-[#9898A0]">
            {mfaEnrollUri ? (
              <div className="space-y-2">
                <div className="select-all text-[#FBBF24]">{mfaEnrollUri}</div>
                <div className="flex flex-wrap gap-2">
                  <GhostButton onClick={clearMfaEnrollUri}>Hide Provisioning URI</GhostButton>
                </div>
                <div className="text-label text-[#9898A0]">
                  Verifikasi kode 6-digit melalui menu Organization &amp; MFA Settings; URI ini
                  otomatis dihapus dari memori setelah verifikasi berhasil atau saat halaman ditutup.
                </div>
              </div>
            ) : isDemoSandbox ? (
              "UI Sandbox Mode — Non-Production (Server MFA enrollment disabled offline)"
            ) : (
              "Enroll via live sync-server to generate your encrypted TOTP provisioning URI."
            )}
          </div>
        </div>

        <div>
          <SectionHeader
            title={`Active Sessions (${sessions.length})`}
            right={
              <GhostButton
                onClick={() => void loadSessions()}
                disabled={sessionLoading || (isDemoSandbox && sessions.length > 0)}
              >
                {sessionLoading ? "Memuat..." : "Refresh"}
              </GhostButton>
            }
          />
          {sessionLoading ? (
            <div role="status" className="border-b border-[#242429] px-4 py-2 font-telemetry text-label text-[#FBBF24]">
              Memuat daftar sesi aktif dari server...
            </div>
          ) : null}
          {sessionError ? (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] px-4 py-2 font-telemetry text-label text-[#F87171]"
            >
              <span className="min-w-0 flex-1 break-words">{sessionError}</span>
              <GhostButton
                type="button"
                disabled={sessionBusyId !== null || sessionLoading}
                onClick={() =>
                  failedRevokeId
                    ? void handleRevokeSession(failedRevokeId)
                    : void loadSessions()
                }
                className="h-[26px] px-2 text-caption"
              >
                {failedRevokeId ? "Coba Cabut Lagi" : "Coba Lagi"}
              </GhostButton>
            </div>
          ) : null}
          <div className="divide-y divide-[#242429]">
            {sessions.length === 0 && !sessionLoading ? (
              <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-3 text-label text-[#9898A0]">
                <span>
                  {isDemoSandbox
                    ? "Tidak ada sesi pada organisasi sandbox ini."
                    : "Tidak ada sesi aktif yang tercatat untuk akun ini."}
                </span>
                {!isDemoSandbox ? (
                  <GhostButton
                    type="button"
                    disabled={sessionLoading}
                    onClick={() => void loadSessions()}
                    className="h-[26px] px-2 text-caption"
                  >
                    Muat Ulang
                  </GhostButton>
                ) : null}
              </div>
            ) : null}
            {sessions.map((s) => (
              <div key={s.sessionId} className="flex items-center justify-between gap-2 px-4 py-3">
                <div className="min-w-0">
                  <div className="truncate text-body text-[#EDEDEC]">{s.device}</div>
                  <div className="break-all font-telemetry text-label text-[#9898A0]">
                    {s.sessionId} &bull; {s.ip} &bull; {s.lastSeen}
                  </div>
                </div>
                {s.current ? (
                  <StatusDot tone="sage" label="CURRENT" />
                ) : (
                  <GhostButton
                    disabled={sessionBusyId === s.sessionId || sessionBusyId !== null}
                    onClick={() => void handleRevokeSession(s.sessionId)}
                  >
                    <Trash2 className="h-3.5 w-3.5 text-[#F87171]" />
                    {sessionBusyId === s.sessionId ? "Revoking..." : "Revoke"}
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
            <span className="text-body font-medium text-[#EDEDEC]">
              IndexedDB v2 (`tessera_offline_v2`)
            </span>
            <span className="font-telemetry text-label text-[#9898A0]">
              server_ack_cursor #{serverAckCursor}
            </span>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <StatusDot tone={syncTone} label={syncLabel} />
            <GhostButton
              onClick={() => void loadIdbStats()}
              disabled={idbLoading}
              title="Baca ulang statistik IndexedDB lokal"
            >
              {idbLoading ? "Membaca..." : "Refresh DB"}
            </GhostButton>
            <GhostButton active={isOffline} onClick={toggleOffline}>
              {isOffline ? "Offline Mode Active" : "Go Offline"}
            </GhostButton>
            {isDemoSandbox ? (
              <GhostButton onClick={simulateStaleLockRollback}>
                <ShieldAlert className="h-3.5 w-3.5 text-[#F87171]" />
                Simulate Stale Rollback
              </GhostButton>
            ) : null}
            <PrimaryButton
              onClick={flushOfflineQueue}
              disabled={!canFlushQueue}
              title={
                offlineOps.length === 0
                  ? "Tidak ada operasi offline tertunda untuk di-flush."
                  : isOffline
                    ? "Matikan Offline Mode sebelum flush antrean."
                    : liveWsState !== "CONNECTED"
                      ? "WebSocket live belum terhubung; antrean tetap tersimpan di IndexedDB."
                      : "Kirim operasi tertunda ke server"
              }
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Replay &amp; Flush Queue
            </PrimaryButton>
          </div>
        </div>

        {idbError ? (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-4 py-2 font-telemetry text-label text-[#F87171]"
          >
            <span className="min-w-0 flex-1 break-words">
              Gagal membaca IndexedDB lokal: {idbError}
            </span>
            <GhostButton
              type="button"
              disabled={idbLoading}
              onClick={() => void loadIdbStats()}
              className="h-[26px] px-2 text-caption"
            >
              Coba Lagi
            </GhostButton>
          </div>
        ) : null}

        <div className="grid grid-cols-2 divide-x divide-[#242429] border-b border-[#242429] bg-[#161619] font-telemetry text-label sm:grid-cols-4">
          <div className="px-3 py-2">
            <div className="text-[#9898A0]">local_snapshots</div>
            <div className="text-[#EDEDEC]">
              {idbLoading
                ? "memuat..."
                : idbUnavailable
                  ? "unavailable"
                  : idbStats
                    ? idbStats.hasSnapshot
                      ? `1 branch (${idbStats.snapshotBytes} bytes)`
                      : "0 cached"
                    : "—"}
            </div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#9898A0]">state_vectors</div>
            <div className="text-[#EDEDEC]">
              {idbLoading
                ? "memuat..."
                : idbUnavailable
                  ? "unavailable"
                  : idbStats
                    ? idbStats.vectorBytes > 0
                      ? `v1 • ${idbStats.vectorBytes} bytes`
                      : "0 bytes"
                    : "—"}
            </div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#9898A0]">pending_operations_queue</div>
            <div className="text-[#FBBF24]">{offlineOps.length} op(s)</div>
          </div>
          <div className="px-3 py-2">
            <div className="text-[#9898A0]">offline_draft_annotations</div>
            <div className="text-[#EDEDEC]">
              {idbLoading
                ? "memuat..."
                : idbUnavailable
                  ? "unavailable"
                  : idbStats && idbStats.drafts !== null
                    ? `${idbStats.drafts} drafts`
                    : idbStats
                      ? "unavailable"
                      : "—"}
            </div>
          </div>
        </div>

        <div className="divide-y divide-[#242429]">
          {offlineOps.length === 0 ? (
            <div className="p-6 font-telemetry text-label text-[#9898A0]">
              {isOffline
                ? "Offline Mode aktif — belum ada operasi lokal yang diantrikan."
                : "Tidak ada operasi offline tertunda di antrean lokal."}
              {serverAckCursor > 0 ? ` Server ack cursor #${serverAckCursor}.` : ""}
            </div>
          ) : (
            offlineOps.map((op) => (
              <div key={op.clientOpId} className="flex flex-wrap items-center justify-between gap-2 px-4 py-3 hover:bg-[#1E1E22]">
                <div>
                  <div className="font-telemetry text-label text-[#EDEDEC]">
                    {op.nodeUuidPath}{" "}
                    <span className="text-[#9898A0]">• token #{op.fencingToken}</span>
                  </div>
                  <div className="font-telemetry text-label text-[#9898A0]">
                    UUIDv7: {op.clientOpId} &bull; SHA-256: {op.payloadHash}
                  </div>
                  {op.reason ? (
                    <div className="mt-1 font-telemetry text-label text-[#F87171]">{op.reason}</div>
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
