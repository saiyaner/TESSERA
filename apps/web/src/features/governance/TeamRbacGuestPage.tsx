import { useState } from "react";
import { Copy, ExternalLink, KeyRound, Link2, Shield, X } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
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
  } = useStudioStore();

  const [label, setLabel] = useState("External Industrial Partner");
  const [watermark, setWatermark] = useState("CONFIDENTIAL • PARTNER REVIEW");
  const [maxViews, setMaxViews] = useState(15);
  const [allowComment, setAllowComment] = useState(true);
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    if (!lastOneTimeGuestToken) return;
    void navigator.clipboard?.writeText(lastOneTimeGuestToken);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  return (
    <div className="relative flex h-full flex-col overflow-y-auto bg-[#111113]">
      <div className="border-b border-[#242429] bg-[#161619] px-5 py-3">
        <div className="font-telemetry text-[11px] text-[#5C5C64] uppercase">
          Screen 08 &bull; Access Governance
        </div>
        <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
          Team RBAC Matrix &amp; External Guest Share Links
        </h1>
      </div>

      {/* Team RBAC Table */}
      <div className="border-b border-[#242429] bg-[#161619]">
        <SectionHeader
          title="Workspace Members & Release Approval Authority"
          right={<span className="font-telemetry text-[11px] text-[#5C5C64]">MFA enforced on approvers</span>}
        />
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left text-[12px]">
            <thead>
              <tr className="border-b border-[#242429] text-[11px] text-[#5C5C64] uppercase">
                <th className="px-4 py-2 font-medium">Member</th>
                <th className="px-4 py-2 font-medium">Org Role</th>
                <th className="px-4 py-2 font-medium">Workspace Role</th>
                <th className="px-4 py-2 font-medium">can_approve_release</th>
                <th className="px-4 py-2 font-medium">Status</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-[#242429]">
              {members.map((m) => (
                <tr key={m.id} className="hover:bg-[#1E1E22]">
                  <td className="px-4 py-2.5">
                    <div className="text-[#EDEDEC]">{m.displayName}</div>
                    <div className="font-telemetry text-[11px] text-[#5C5C64]">{m.email}</div>
                  </td>
                  <td className="px-4 py-2.5 font-telemetry text-[11px] text-[#9898A0]">
                    {m.orgRole}
                  </td>
                  <td className="px-4 py-2.5">
                    <select
                      value={m.role}
                      onChange={(e) => updateMemberRole(m.id, e.target.value as WorkspaceRole)}
                      className="rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1 font-telemetry text-[11px] text-[#EDEDEC]"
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
                      onClick={() => toggleCanApproveRelease(m.id)}
                      className={`inline-flex items-center gap-1.5 rounded-[4px] border px-2 py-1 font-telemetry text-[11px] ${
                        m.can_approve_release
                          ? "border-[#34D399]/40 bg-[#1E1E22] text-[#34D399]"
                          : "border-[#242429] bg-[#111113] text-[#5C5C64]"
                      }`}
                    >
                      <Shield className="h-3 w-3" />
                      {m.can_approve_release ? "TRUE" : "FALSE"}
                    </button>
                  </td>
                  <td className="px-4 py-2.5">
                    <StatusDot tone="sage" label={m.status} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {/* Guest Share Links Section */}
      <div className="grid flex-1 grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        <div className="bg-[#161619] p-4 lg:col-span-4">
          <SectionHeader title="Mint 256-Bit Guest Share Link" />
          <div className="mt-3 space-y-3">
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Client Label
              <input
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 text-[12px] text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Dynamic Diagonal Watermark
              <input
                value={watermark}
                onChange={(e) => setWatermark(e.target.value)}
                className="rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-[11px] text-[#EDEDEC]"
              />
            </label>
            <label className="grid gap-1 text-[12px] text-[#9898A0]">
              Atomic max_views Quota
              <input
                type="number"
                min={1}
                value={maxViews}
                onChange={(e) => setMaxViews(Number(e.target.value))}
                className="w-28 rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-1.5 font-telemetry text-[12px] text-[#EDEDEC]"
              />
            </label>
            <label className="flex items-center gap-2 text-[12px] text-[#9898A0]">
              <input
                type="checkbox"
                checked={allowComment}
                onChange={(e) => setAllowComment(e.target.checked)}
              />
              allow_commenting = TRUE
            </label>
            <PrimaryButton
              className="w-full"
              onClick={() => createGuestLink(label, watermark, maxViews, allowComment)}
            >
              <Link2 className="h-3.5 w-3.5" />
              Generate One-Time Secret Link
            </PrimaryButton>
          </div>
        </div>

        <div className="lg:col-span-8">
          <SectionHeader title={`Issued Guest Links (${guestLinks.length}) • SHA-256 Stored Only`} />
          <div className="divide-y divide-[#242429]">
            {guestLinks.map((g) => {
              const revoked = Boolean(g.revoked_at);
              return (
                <div
                  key={g.id}
                  className="flex flex-wrap items-center justify-between gap-2 px-4 py-3 hover:bg-[#1E1E22]"
                >
                  <div>
                    <div className="text-[13px] font-medium text-[#EDEDEC]">{g.label}</div>
                    <div className="font-telemetry text-[11px] text-[#9898A0]">
                      views {g.view_count}/{g.max_views} &bull; watermark &ldquo;{g.watermark_text}&rdquo; &bull;{" "}
                      {g.allow_commenting ? "commenting enabled" : "read-only"}
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    <StatusDot tone={revoked ? "crimson" : "sage"} label={revoked ? "REVOKED" : "ACTIVE"} />
                    {!revoked ? (
                      <>
                        <GhostButton onClick={() => navigateTo("/guest-preview")}>
                          <ExternalLink className="h-3 w-3" />
                          Open Preview
                        </GhostButton>
                        <GhostButton onClick={() => revokeGuestLink(g.id)}>Revoke</GhostButton>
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
          <div className="w-full max-w-lg rounded-[6px] border border-[#323238] bg-[#161619]">
            <div className="flex items-center justify-between border-b border-[#242429] px-4 py-3">
              <span className="inline-flex items-center gap-2 text-[13px] font-semibold text-[#EDEDEC]">
                <KeyRound className="h-4 w-4 text-[#F2542D]" />
                One-Time 256-Bit Guest Secret Token
              </span>
              <button
                type="button"
                onClick={clearOneTimeGuestToken}
                className="text-[#9898A0] hover:text-[#EDEDEC]"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 p-4">
              <p className="text-[12px] text-[#9898A0]">
                Copy this secret token now. TESSERA stores only its <span className="font-telemetry">SHA-256</span> digest in PostgreSQL — this raw token will never be displayed again.
              </p>
              <div className="break-all rounded-[4px] border border-[#323238] bg-[#111113] p-3 font-telemetry text-[11px] text-[#34D399]">
                {lastOneTimeGuestToken}
              </div>
              <div className="flex justify-end gap-2">
                <GhostButton onClick={handleCopy}>
                  <Copy className="h-3.5 w-3.5" />
                  {copied ? "Copied" : "Copy Token"}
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
