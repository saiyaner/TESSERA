import { useState } from "react";
import { Copy, ExternalLink, KeyRound, Link2, Shield, X } from "lucide-react";
import {
  GhostButton,
  NumericInput,
  PrimaryButton,
  SectionHeader,
  StatusDot,
  useFocusTrap,
} from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useStudioStore } from "../../store/useStudioStore";
import type { WorkspaceRole } from "../../types/protocol";

/** Screen 08 — Team RBAC Matrix (`can_approve_release` toggle) & Guest Share Links + One-Time Token Modal. */
export function TeamRbacGuestPage() {
  const {
    members,
    toggleCanApproveRelease,
    updateMemberRole,
    guestLinks,
    lastOneTimeGuestToken,
    createGuestLink,
    clearOneTimeGuestToken,
    revokeGuestLink,
    isDemoSandbox,
    connectionMode,
    activeOrgId,
    activeBranchId,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
  } = useStudioStore();

  const [label, setLabel] = useState(
    isDemoSandbox ? "External Industrial Partner" : ""
  );
  const [watermark, setWatermark] = useState(
    isDemoSandbox ? "CONFIDENTIAL • PARTNER REVIEW" : ""
  );
  const [maxViews, setMaxViews] = useState(15);
  const [ttlHours, setTtlHours] = useState(168);
  const [allowComment, setAllowComment] = useState(true);
  const [copied, setCopied] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [formPending, setFormPending] = useState(false);
  const [rowBusyId, setRowBusyId] = useState<string | null>(null);
  const [rowError, setRowError] = useState<string | null>(null);
  const [rowRetry, setRowRetry] = useState<
    | { kind: "role"; memberId: string; role: WorkspaceRole }
    | { kind: "approve"; memberId: string }
    | null
  >(null);
  const [revokeBusyId, setRevokeBusyId] = useState<string | null>(null);
  const [revokeError, setRevokeError] = useState<string | null>(null);
  const [revokeRetryId, setRevokeRetryId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [reloadError, setReloadError] = useState<string | null>(null);

  const modalHasToken = Boolean(lastOneTimeGuestToken);
  const latestGuestLinkId = guestLinks[0]?.id ?? null;
  const oneTimePreviewPath = lastOneTimeGuestToken
    ? `/guest/${encodeURIComponent(lastOneTimeGuestToken)}`
    : null;

  const tokenModalRef = useFocusTrap<HTMLDivElement>(
    Boolean(lastOneTimeGuestToken),
    clearOneTimeGuestToken
  );

  const handleCopy = () => {
    if (!lastOneTimeGuestToken) return;
    const markCopied = () => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    };
    try {
      const result = navigator.clipboard?.writeText(lastOneTimeGuestToken);
      if (result && typeof result.then === "function") {
        void result.then(markCopied).catch(() => undefined);
      } else {
        markCopied();
      }
    } catch {
      // Clipboard API may be unavailable in insecure contexts.
    }
  };

  const handleOpenTokenPreview = () => {
    if (!oneTimePreviewPath) return;
    clearOneTimeGuestToken();
    navigateTo(oneTimePreviewPath);
  };

  const handleReload = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setReloadError(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setReloadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat ulang data tim.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setReloadError("Gagal memuat ulang anggota & guest link dari sync-server.");
      }
    } catch (err) {
      setReloadError(err instanceof Error ? err.message : "Gagal memuat ulang data tim.");
    } finally {
      setRefreshing(false);
    }
  };

  const handleRoleChange = async (memberId: string, role: WorkspaceRole) => {
    if (rowBusyId) return;
    setRowError(null);
    setRowRetry(null);
    setRowBusyId(memberId);
    try {
      const err = await updateMemberRole(memberId, role);
      if (err) {
        setRowError(err);
        setRowRetry({ kind: "role", memberId, role });
      }
    } catch (err) {
      setRowError(err instanceof Error ? err.message : "Gagal memperbarui role anggota.");
      setRowRetry({ kind: "role", memberId, role });
    } finally {
      setRowBusyId(null);
    }
  };

  const handleToggleApprove = async (memberId: string) => {
    if (rowBusyId) return;
    setRowError(null);
    setRowRetry(null);
    setRowBusyId(memberId);
    try {
      const err = await toggleCanApproveRelease(memberId);
      if (err) {
        setRowError(err);
        setRowRetry({ kind: "approve", memberId });
      }
    } catch (err) {
      setRowError(err instanceof Error ? err.message : "Gagal memperbarui izin rilis.");
      setRowRetry({ kind: "approve", memberId });
    } finally {
      setRowBusyId(null);
    }
  };

  const handleCreateGuestLink = async () => {
    if (formPending) return;
    setFormError(null);
    const trimmedLabel = label.trim();
    const trimmedWatermark = watermark.trim();
    if (!activeBranchId) {
      setFormError("Tidak ada branch aktif. Pilih scene/branch terlebih dahulu sebelum membuat guest link.");
      return;
    }
    if (trimmedLabel.length < 2 || trimmedLabel.length > 80) {
      setFormError("Client label wajib 2–80 karakter.");
      return;
    }
    if (trimmedWatermark.length < 2 || trimmedWatermark.length > 80) {
      setFormError("Watermark wajib 2–80 karakter.");
      return;
    }
    if (!Number.isInteger(maxViews) || maxViews < 1 || maxViews > 10_000) {
      setFormError("Atomic max_views harus bilangan bulat antara 1 dan 10.000.");
      return;
    }
    if (!Number.isInteger(ttlHours) || ttlHours < 1 || ttlHours > 720) {
      setFormError("Masa berlaku tautan harus bilangan bulat 1–720 jam.");
      return;
    }
    setFormPending(true);
    try {
      const err = await createGuestLink(
        trimmedLabel,
        trimmedWatermark,
        maxViews,
        allowComment,
        ttlHours
      );
      if (err) setFormError(err);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "Gagal membuat guest link.");
    } finally {
      setFormPending(false);
    }
  };

  const handleRevokeGuestLink = async (id: string) => {
    if (revokeBusyId) return;
    setRevokeError(null);
    setRevokeRetryId(null);
    setRevokeBusyId(id);
    try {
      const err = await revokeGuestLink(id);
      if (err) {
        setRevokeError(err);
        setRevokeRetryId(id);
      }
    } catch (err) {
      setRevokeError(err instanceof Error ? err.message : "Gagal mencabut guest link.");
      setRevokeRetryId(id);
    } finally {
      setRevokeBusyId(null);
    }
  };

  return (
    <div className="relative flex h-full flex-col overflow-y-auto bg-[#111113]">
      <div className="flex flex-wrap items-start justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div>
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            Screen 08 &bull; Access Governance
          </div>
          <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Team RBAC Matrix &amp; External Guest Share Links
          </h1>
        </div>
        <div className="flex items-center gap-2">
          {isDemoSandbox ? <StatusDot tone="ochre" label="SANDBOX PREVIEW" /> : null}
          <GhostButton
            disabled={refreshing}
            onClick={() => void handleReload()}
            className="h-[28px] px-2 text-label"
          >
            {refreshing ? "Memuat..." : "Muat Ulang"}
          </GhostButton>
        </div>
      </div>

      {refreshing ? (
        <div
          role="status"
          className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]"
        >
          Memuat ulang anggota &amp; guest link dari server...
        </div>
      ) : null}
      {reloadError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{reloadError}</span>
          <GhostButton
            type="button"
            disabled={refreshing}
            onClick={() => void handleReload()}
            className="h-[28px] px-2 text-label"
          >
            Coba Lagi
          </GhostButton>
        </div>
      ) : null}

      {/* Team RBAC Table */}
      <div className="border-b border-[#242429] bg-[#161619]">
        <SectionHeader
          title="Workspace Members & Release Approval Authority"
          right={<span className="font-telemetry text-label text-[#9898A0]">MFA enforced on approvers</span>}
        />
        {rowError ? (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#111113] px-4 py-2 font-telemetry text-label text-[#F87171]"
          >
            <span className="min-w-0 flex-1 break-words">{rowError}</span>
            {rowRetry ? (
              <GhostButton
                type="button"
                disabled={rowBusyId !== null}
                onClick={() =>
                  rowRetry.kind === "role"
                    ? void handleRoleChange(rowRetry.memberId, rowRetry.role)
                    : void handleToggleApprove(rowRetry.memberId)
                }
                className="h-[26px] px-2 text-caption"
              >
                Coba Lagi
              </GhostButton>
            ) : null}
          </div>
        ) : null}
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left text-label">
            <thead>
              <tr className="border-b border-[#242429] text-label text-[#9898A0] uppercase">
                <th className="px-4 py-2 font-medium">Member</th>
                <th className="px-4 py-2 font-medium">Org Role</th>
                <th className="px-4 py-2 font-medium">Workspace Role</th>
                <th className="px-4 py-2 font-medium">can_approve_release</th>
                <th className="px-4 py-2 font-medium">Status</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-[#242429]">
              {members.length === 0 ? (
                <tr>
                  <td colSpan={5} className="px-4 py-4 text-label text-[#9898A0]">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span>
                        {isDemoSandbox
                          ? "Tidak ada anggota workspace pada organisasi sandbox ini."
                          : "Belum ada anggota workspace yang dimuat dari sync-server."}
                      </span>
                      <GhostButton
                        type="button"
                        disabled={refreshing}
                        onClick={() => void handleReload()}
                        className="h-[26px] px-2 text-caption"
                      >
                        {refreshing ? "Memuat..." : "Muat Ulang"}
                      </GhostButton>
                    </div>
                  </td>
                </tr>
              ) : null}
              {members.map((m) => {
                const busy = rowBusyId === m.id;
                return (
                  <tr key={m.id} className="hover:bg-[#1E1E22]">
                    <td className="px-4 py-2.5">
                      <div className="text-[#EDEDEC]">{m.displayName}</div>
                      <div className="font-telemetry text-label text-[#9898A0]">{m.email}</div>
                    </td>
                    <td className="px-4 py-2.5 font-telemetry text-label text-[#9898A0]">
                      {m.orgRole}
                    </td>
                    <td className="px-4 py-2.5">
                      <select
                        aria-label={`Workspace role for ${m.displayName}`}
                        value={m.role}
                        disabled={busy}
                        onChange={(e) =>
                          void handleRoleChange(m.id, e.target.value as WorkspaceRole)
                        }
                        className="rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1 font-telemetry text-label text-[#EDEDEC] disabled:cursor-not-allowed disabled:opacity-50"
                      >
                        <option value="ADMIN">ADMIN</option>
                        <option value="TECH_ARTIST">TECH_ARTIST</option>
                        <option value="REVIEWER">REVIEWER</option>
                        <option value="VIEWER">VIEWER</option>
                      </select>
                    </td>
                    <td className="px-4 py-2.5">
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleToggleApprove(m.id)}
                        className={`inline-flex items-center gap-1.5 rounded-[4px] border px-2 py-1 font-telemetry text-label disabled:cursor-not-allowed disabled:opacity-50 ${
                          m.can_approve_release
                            ? "border-[#34D399]/40 bg-[#1E1E22] text-[#34D399]"
                            : "border-[#242429] bg-[#111113] text-[#9898A0]"
                        }`}
                      >
                        <Shield className="h-3 w-3" />
                        {busy ? "SAVING..." : m.can_approve_release ? "TRUE" : "FALSE"}
                      </button>
                    </td>
                    <td className="px-4 py-2.5">
                      <StatusDot
                        tone={
                          m.status === "ACTIVE"
                            ? "sage"
                            : m.status === "INVITED"
                              ? "ochre"
                              : "crimson"
                        }
                        label={m.status}
                      />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>

      {/* Guest Share Links Section */}
      <div className="grid flex-1 grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        <div className="bg-[#161619] p-4 lg:col-span-4">
          <SectionHeader title="Mint 256-Bit Guest Share Link" />
          <div className="mt-3 space-y-3">
            <label className="grid gap-1 text-label text-[#9898A0]">
              Client Label
              <input
                value={label}
                maxLength={80}
                onChange={(e) => setLabel(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 text-label text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Dynamic Diagonal Watermark
              <input
                value={watermark}
                maxLength={80}
                onChange={(e) => setWatermark(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Atomic max_views Quota
              <NumericInput
                ariaLabel="Atomic max_views quota"
                min={1}
                max={10000}
                step={1}
                value={maxViews}
                onValueChange={setMaxViews}
                className="w-28 rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Link Expiry (ttl_hours, 1–720)
              <NumericInput
                ariaLabel="Link expiry ttl_hours"
                min={1}
                max={720}
                step={1}
                value={ttlHours}
                onValueChange={setTtlHours}
                className="w-28 rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-label text-[#EDEDEC]"
              />
            </label>
            <label className="flex items-center gap-2 text-label text-[#9898A0]">
              <input
                type="checkbox"
                checked={allowComment}
                onChange={(e) => setAllowComment(e.target.checked)}
              />
              allow_commenting = TRUE
            </label>
            {!activeBranchId ? (
              <div className="font-telemetry text-caption text-[#FBBF24]">
                Tidak ada branch aktif — pilih scene/branch sebelum membuat guest link.
              </div>
            ) : null}
            {formError ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 font-telemetry text-label text-[#F87171]"
              >
                <span className="min-w-0 flex-1 break-words">{formError}</span>
                <GhostButton
                  type="button"
                  disabled={formPending}
                  onClick={() => void handleCreateGuestLink()}
                  className="h-[26px] px-2 text-caption"
                >
                  Coba Lagi
                </GhostButton>
              </div>
            ) : null}
            <PrimaryButton
              className="w-full"
              disabled={formPending || !activeBranchId}
              onClick={() => void handleCreateGuestLink()}
            >
              <Link2 className="h-3.5 w-3.5" />
              {formPending ? "Minting Link..." : "Generate One-Time Secret Link"}
            </PrimaryButton>
          </div>
        </div>

        <div className="lg:col-span-8">
          <SectionHeader title={`Issued Guest Links (${guestLinks.length}) • SHA-256 Stored Only`} />
          <div className="border-b border-[#242429] bg-[#111113] px-4 py-2 font-telemetry text-caption text-[#9898A0]">
            Raw tokens are shown only once at creation (only their SHA-256 digest is stored).
            To open a preview, copy the one-time token or use &ldquo;Open Preview&rdquo; from
            the token modal right after minting — a tokenless preview URL returns 410 Gone.
          </div>
          {revokeError ? (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#111113] px-4 py-2 font-telemetry text-label text-[#F87171]"
            >
              <span className="min-w-0 flex-1 break-words">{revokeError}</span>
              {revokeRetryId ? (
                <GhostButton
                  type="button"
                  disabled={revokeBusyId !== null}
                  onClick={() => void handleRevokeGuestLink(revokeRetryId)}
                  className="h-[26px] px-2 text-caption"
                >
                  Coba Lagi
                </GhostButton>
              ) : null}
            </div>
          ) : null}
          <div className="divide-y divide-[#242429]">
            {guestLinks.length === 0 ? (
              <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-4 text-label text-[#9898A0]">
                <span>
                  {activeBranchId
                    ? "Belum ada guest share link untuk branch aktif."
                    : "Tidak ada branch aktif untuk memuat guest share link."}
                </span>
                <GhostButton
                  type="button"
                  disabled={refreshing}
                  onClick={() => void handleReload()}
                  className="h-[26px] px-2 text-caption"
                >
                  {refreshing ? "Memuat..." : "Muat Ulang"}
                </GhostButton>
              </div>
            ) : null}
            {guestLinks.map((g) => {
              const revoked = Boolean(g.revoked_at);
              const expiresMs = Date.parse(g.expires_at);
              const expired = Number.isFinite(expiresMs) && expiresMs <= Date.now();
              const exhausted = g.view_count >= g.max_views;
              const statusLabel = revoked
                ? "REVOKED"
                : expired
                  ? "EXPIRED"
                  : exhausted
                    ? "EXHAUSTED"
                    : "ACTIVE";
              const statusTone = revoked
                ? "crimson"
                : expired || exhausted
                  ? "ochre"
                  : "sage";
              const previewAvailable = !revoked && !expired && !exhausted;
              return (
                <div
                  key={g.id}
                  className="flex flex-wrap items-center justify-between gap-2 px-4 py-3 hover:bg-[#1E1E22]"
                >
                  <div>
                    <div className="text-body font-medium text-[#EDEDEC]">{g.label}</div>
                    <div className="font-telemetry text-label text-[#9898A0]">
                      views {g.view_count}/{g.max_views} &bull; watermark &ldquo;{g.watermark_text}&rdquo; &bull;{" "}
                      {g.allow_commenting ? "commenting enabled" : "read-only"} &bull; expires {g.expires_at}
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    <StatusDot tone={statusTone} label={statusLabel} />
                    {!revoked ? (
                      <>
                        {modalHasToken && oneTimePreviewPath && g.id === latestGuestLinkId && previewAvailable ? (
                          <GhostButton
                            onClick={() => {
                              clearOneTimeGuestToken();
                              navigateTo(oneTimePreviewPath);
                            }}
                          >
                            <ExternalLink className="h-3 w-3" />
                            Open Preview
                          </GhostButton>
                        ) : (
                          <GhostButton
                            disabled
                            title={
                              !previewAvailable
                                ? "Guest link sudah kedaluwarsa atau kuota view habis — preview akan mengembalikan HTTP 410 Gone."
                                : "Raw token hanya ditampilkan sekali saat link dibuat. Salin token dari modal satu kali dan buka /guest/<token> secara manual, atau mint link baru untuk membuka preview."
                            }
                          >
                            <ExternalLink className="h-3 w-3" />
                            Open Preview
                          </GhostButton>
                        )}
                        <GhostButton
                          disabled={revokeBusyId === g.id}
                          onClick={() => void handleRevokeGuestLink(g.id)}
                        >
                          {revokeBusyId === g.id ? "Revoking..." : "Revoke"}
                        </GhostButton>
                      </>
                    ) : null}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      </div>

      {/* One-Time 256-Bit Secret Token Modal */}
      {lastOneTimeGuestToken ? (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4">
          <div
            ref={tokenModalRef}
            role="dialog"
            aria-modal="true"
            aria-labelledby="guest-token-modal-title"
            tabIndex={-1}
            className="w-full max-w-lg rounded-[6px] border border-[#323238] bg-[#161619]"
          >
            <div className="flex items-center justify-between border-b border-[#242429] px-4 py-3">
              <span
                id="guest-token-modal-title"
                className="inline-flex items-center gap-2 text-body font-semibold text-[#EDEDEC]"
              >
                <KeyRound className="h-4 w-4 text-[#F2542D]" />
                One-Time 256-Bit Guest Secret Token
              </span>
              <button
                type="button"
                onClick={clearOneTimeGuestToken}
                aria-label="Close one-time guest token modal"
                className="text-[#9898A0] hover:text-[#EDEDEC]"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 p-4">
              <p className="text-label text-[#9898A0]">
                Copy this secret token now. TESSERA stores only its <span className="font-telemetry">SHA-256</span> digest in PostgreSQL — this raw token will never be displayed again.
              </p>
              <div className="break-all rounded-[4px] border border-[#323238] bg-[#111113] p-3 font-telemetry text-label text-[#34D399]">
                {lastOneTimeGuestToken}
              </div>
              <p className="font-telemetry text-caption text-[#9898A0]">
                Preview URL: <span className="break-all text-[#EDEDEC]">{oneTimePreviewPath}</span>
              </p>
              <div className="flex flex-wrap justify-end gap-2">
                <GhostButton onClick={handleCopy}>
                  <Copy className="h-3.5 w-3.5" />
                  {copied ? "Copied" : "Copy Token"}
                </GhostButton>
                <GhostButton onClick={handleOpenTokenPreview}>
                  <ExternalLink className="h-3.5 w-3.5" />
                  Open Preview
                </GhostButton>
                <PrimaryButton onClick={clearOneTimeGuestToken}>Done</PrimaryButton>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
