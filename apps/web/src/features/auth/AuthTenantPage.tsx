import { useState } from "react";
import { Building2, KeyRound, ShieldCheck } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useStudioStore } from "../../store/useStudioStore";

/** Screen 06 — Auth, Hardware-Backed TOTP MFA & Multi-Tenant Organization Switcher. */
export function AuthTenantPage() {
  const {
    currentUser,
    organizations,
    activeOrgId,
    setActiveOrg,
    mfaVerified,
    loginAccountAsync,
    verifyMfaAsync,
    isDemoSandbox,
    setActiveScreen,
  } = useStudioStore();
  const [email, setEmail] = useState(currentUser?.email ?? "");
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [isError, setIsError] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [switchingOrgId, setSwitchingOrgId] = useState<string | null>(null);
  const [orgError, setOrgError] = useState<string | null>(null);

  const handleSwitchOrg = async (orgId: string) => {
    if (switchingOrgId) return;
    setOrgError(null);
    setSwitchingOrgId(orgId);
    try {
      const err = await setActiveOrg(orgId);
      if (err) setOrgError(err);
    } finally {
      setSwitchingOrgId(null);
    }
  };

  const handleVerify = async () => {
    setSubmitting(true);
    try {
      const err =
        password.trim().length > 0 && email.trim().length > 0
          ? await loginAccountAsync(email, password, totp)
          : await verifyMfaAsync(totp);
      if (err) {
        setIsError(true);
        setStatusMsg(err);
        return;
      }
      setIsError(false);
      setPassword("");
      setStatusMsg("EdDSA JWT (15m) + HttpOnly refresh rotation active. TOTP MFA verified by sync-server.");
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left Architectural Wireframe Split */}
      <div className="flex flex-col justify-between bg-[#161619] p-6 lg:col-span-5">
        <div>
          <div className="font-telemetry text-label tracking-[0.06em] text-[#9898A0] uppercase">
            Screen 06 &bull; Identity &amp; Multi-Tenancy
          </div>
          <h1 className="mt-2 text-heading font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            TESSERA Studio Authentication
          </h1>
          <p className="mt-2 text-body text-[#9898A0]">
            Argon2id (64 MiB, 3 iter, 4 par) + Ed25519 Access JWT (15m) + AES-256-GCM encrypted TOTP MFA enforced for ORG_OWNER, ORG_ADMIN, and release approvers.
          </p>
        </div>

        <div className="my-6 border border-[#242429] bg-[#111113] p-4 font-telemetry text-label text-[#9898A0]">
          <div className="flex items-center justify-between border-b border-[#242429] pb-2">
            <span>RLS ISOLATION GUARD</span>
            <StatusDot tone="sage" label="FORCE RLS (22 TABLES)" />
          </div>
          <div className="mt-2 space-y-1">
            <div>app.current_org_id = {activeOrgId}</div>
            <div>pool_hook = RESET ALL</div>
            <div>mfa_session = {mfaVerified ? "VERIFIED" : "PENDING"}</div>
          </div>
        </div>

        <div className="text-label text-[#9898A0]">
          Zero cross-tenant visibility guaranteed by PostgreSQL non-superuser role `tessera_app_role`.
        </div>
      </div>

      {/* Right Login + TOTP + Tenant Switcher */}
      <div className="flex flex-col divide-y divide-[#242429] lg:col-span-7">
        <div className="p-6">
          <SectionHeader title="Credentials & 6-Digit TOTP MFA" />
          <div className="mt-4 grid max-w-lg gap-3">
            <label className="grid gap-1 text-label text-[#9898A0]">
              Studio Email
              <input
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="name@studio.com"
                className="rounded-[4px] border border-[#242429] bg-[#161619] px-3 py-2 text-body text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              Password (Argon2id — enter only when re-authenticating)
              <input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="Leave blank to verify active session TOTP"
                className="rounded-[4px] border border-[#242429] bg-[#161619] px-3 py-2 text-body text-[#EDEDEC] outline-none focus:border-[#323238]"
              />
            </label>
            <label className="grid gap-1 text-label text-[#9898A0]">
              <span className="inline-flex items-center gap-1.5">
                <KeyRound className="h-3.5 w-3.5 text-[#F2542D]" />
                6-Digit TOTP MFA Code
              </span>
              <input
                maxLength={6}
                placeholder="000000"
                value={totp}
                onChange={(e) => setTotp(e.target.value)}
                className="w-44 rounded-[4px] border border-[#323238] bg-[#161619] px-3 py-2 font-telemetry text-[16px] tracking-[0.28em] text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>
            <div className="flex items-center gap-2 pt-1">
              <PrimaryButton disabled={submitting} onClick={() => void handleVerify()}>
                <ShieldCheck className="h-3.5 w-3.5" />
                {submitting ? "Verifying..." : isDemoSandbox ? "Verify MFA (Requires Live Server)" : "Verify Session & MFA"}
              </PrimaryButton>
              <GhostButton onClick={() => setActiveScreen("07_catalog_dashboard")}>
                Enter Workspace Catalog
              </GhostButton>
            </div>
            {statusMsg ? (
              <div className={`font-telemetry text-label ${isError ? "text-[#F87171]" : "text-[#34D399]"}`}>
                {statusMsg}
              </div>
            ) : null}
          </div>
        </div>

        <div className="p-6">
          <SectionHeader title="Organization Tenant Switcher (MinIO S3 Quota)" />
          {orgError ? (
            <div
              role="alert"
              className="mt-3 rounded-[4px] border border-[#F87171]/40 bg-[#111113] px-3 py-2 font-telemetry text-label text-[#F87171]"
            >
              {orgError}
            </div>
          ) : null}
          <div className="mt-3 divide-y divide-[#242429] border border-[#242429]">
            {organizations.length === 0 ? (
              <div className="px-3 py-3 text-label text-[#9898A0]">
                Belum ada organisasi tenant yang termuat.
              </div>
            ) : null}
            {organizations.map((org) => {
              const usedGb = (org.storage_used_bytes / 1024 ** 3).toFixed(0);
              const quotaGb = (org.storage_quota_bytes / 1024 ** 3).toFixed(0);
              const pct = Math.round((org.storage_used_bytes / org.storage_quota_bytes) * 100);
              const selected = org.id === activeOrgId;
              const switching = switchingOrgId === org.id;
              return (
                <button
                  key={org.id}
                  type="button"
                  disabled={switchingOrgId !== null}
                  onClick={() => void handleSwitchOrg(org.id)}
                  className={`flex w-full items-center justify-between px-3 py-3 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-60 ${
                    selected ? "bg-[#1E1E22]" : "bg-[#161619] hover:bg-[#1E1E22]"
                  }`}
                >
                  <div className="flex items-center gap-2.5">
                    <Building2 className="h-4 w-4 text-[#9898A0]" />
                    <div>
                      <div className="text-body font-medium text-[#EDEDEC]">{org.name}</div>
                      <div className="font-telemetry text-label text-[#9898A0]">
                        {org.slug} &bull; {org.tier}
                      </div>
                    </div>
                  </div>
                  <div className="text-right">
                    <div className="font-telemetry text-label text-[#EDEDEC]">
                      {usedGb} / {quotaGb} GB ({pct}%)
                    </div>
                    <StatusDot
                      tone={selected ? "sage" : switching ? "ochre" : "muted"}
                      label={selected ? "ACTIVE TENANT" : switching ? "SWITCHING..." : "SWITCH"}
                    />
                  </div>
                </button>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
}
