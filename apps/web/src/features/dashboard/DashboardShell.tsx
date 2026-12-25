import { useState, type ReactNode } from "react";
import {
  Activity,
  Box,
  Building2,
  Clock,
  Cpu,
  ExternalLink,
  FileClock,
  FolderKanban,
  HardDrive,
  Home,
  KeyRound,
  LogOut,
  Menu,
  Palette,
  Plus,
  ShieldCheck,
  Upload,
  Users,
  X,
} from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot, useFocusTrap } from "../../components/ui";
import { navigateTo, type DashboardSection } from "../../router/useAppRouter";
import { useStudioStore } from "../../store/useStudioStore";

interface NavItem {
  section: DashboardSection;
  path: string;
  label: string;
  icon: typeof Clock;
}

const WORKSPACE_NAV: NavItem[] = [
  { section: "recents", path: "/dashboard", label: "Recents", icon: Clock },
  { section: "scenes", path: "/dashboard/scenes", label: "All 3D Scenes", icon: FolderKanban },
  { section: "new-scene", path: "/dashboard/new-scene", label: "New Scene Wizard", icon: Plus },
  { section: "upload", path: "/dashboard/upload", label: "WASM Asset Upload", icon: Upload },
];

const GOVERNANCE_NAV: NavItem[] = [
  { section: "team", path: "/dashboard/team", label: "Team & Guest Links", icon: Users },
  { section: "releases", path: "/dashboard/releases", label: "6-Gate Release", icon: ShieldCheck },
  { section: "workers", path: "/dashboard/workers", label: "Worker & Artifacts", icon: Cpu },
  { section: "audit", path: "/dashboard/audit", label: "Audit Ledger & WORM", icon: FileClock },
];

const ACCOUNT_NAV: NavItem[] = [
  { section: "account", path: "/dashboard/account", label: "Security & Offline DB", icon: KeyRound },
  { section: "tenants", path: "/dashboard/tenants", label: "Orgs & MFA Settings", icon: Building2 },
  { section: "design-system", path: "/dashboard/design-system", label: "Design System", icon: Palette },
];

const SECTION_TITLES: Record<DashboardSection, string> = {
  recents: "Recents & Workspace Overview",
  scenes: "All 3D Scenes",
  "new-scene": "New Scene & Technical Budget Wizard",
  upload: "WASM Pre-Flight & S3 Upload",
  team: "Team RBAC & Guest Share Links",
  releases: "6-Gate Release Sign-Off",
  workers: "Async Worker Lease & Artifacts",
  audit: "Immutable Audit Ledger & WORM",
  account: "Account Security & IndexedDB Queue",
  tenants: "Organization Tenants & MFA",
  "design-system": "Semantic Design System",
};

export function DashboardShell({
  section,
  children,
}: {
  section: DashboardSection;
  children: ReactNode;
}) {
  const {
    currentUser,
    logoutAccount,
    organizations,
    activeOrgId,
    setActiveOrg,
    activeSceneId,
    openSceneInStudio,
    releaseGates,
    serverReleaseGates,
    isDemoSandbox,
    connectionMode,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
    showToast,
  } = useStudioStore();
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [switchingOrg, setSwitchingOrg] = useState(false);
  const [orgSwitchError, setOrgSwitchError] = useState<string | null>(null);
  const sidebarRef = useFocusTrap<HTMLElement>(sidebarOpen, () => setSidebarOpen(false));

  const handleOrgChange = async (orgId: string) => {
    if (switchingOrg || orgId === activeOrgId) return;
    setOrgSwitchError(null);
    setSwitchingOrg(true);
    try {
      const err = await setActiveOrg(orgId);
      if (err) setOrgSwitchError(err);
    } finally {
      setSwitchingOrg(false);
    }
  };

  const handleRetryOrg = async () => {
    if (switchingOrg) return;
    setOrgSwitchError(null);
    setSwitchingOrg(true);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setOrgSwitchError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat ulang workspace.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setOrgSwitchError("Gagal memuat ulang data organisasi dari server.");
      } else {
        showToast("Data workspace dimuat ulang dari server.");
      }
    } catch (err) {
      setOrgSwitchError(err instanceof Error ? err.message : "Gagal memuat ulang data organisasi.");
    } finally {
      setSwitchingOrg(false);
    }
  };

  const activeOrg = organizations.find((o) => o.id === activeOrgId) ?? organizations[0];
  const hasActiveOrg = Boolean(activeOrg);
  const usedGb = ((activeOrg?.storage_used_bytes ?? 0) / 1024 ** 3).toFixed(0);
  const quotaGb = ((activeOrg?.storage_quota_bytes ?? 0) / 1024 ** 3).toFixed(0);
  const quotaPct =
    activeOrg && activeOrg.storage_quota_bytes > 0
      ? Math.min(
          100,
          Math.round((activeOrg.storage_used_bytes / activeOrg.storage_quota_bytes) * 100)
        )
      : 0;
  const gatesVerified =
    isDemoSandbox || Boolean(serverReleaseGates && serverReleaseGates.length > 0);
  const passedGates = gatesVerified ? releaseGates().filter((g) => g.passed).length : 0;
  const gatesTone = !gatesVerified ? "muted" : passedGates === 6 ? "sage" : "ochre";
  const gatesLabel = gatesVerified
    ? `Gates ${passedGates}/6${isDemoSandbox ? " • Sandbox" : ""}`
    : "Gates unverified";
  const modeTone = isDemoSandbox
    ? "ochre"
    : connectionMode === "LIVE_BACKEND"
      ? "sage"
      : "ochre";
  const modeLabel = isDemoSandbox
    ? "Sandbox Preview"
    : connectionMode === "LIVE_BACKEND"
      ? "Live Server"
      : "Offline";

  const renderNavGroup = (title: string, items: NavItem[]) => (
    <div className="border-b border-[#242429] py-2">
      <div className="px-4 py-2 font-telemetry text-caption tracking-[0.06em] text-[#9898A0] uppercase">
        {title}
      </div>
      {items.map((item) => {
        const Icon = item.icon;
        const active = item.section === section;
        return (
          <button
            key={item.section}
            type="button"
            onClick={() => {
              navigateTo(item.path);
              setSidebarOpen(false);
            }}
            className={`flex h-10 w-full items-center gap-3 px-4 text-left text-label transition-colors ${
              active
                ? "border-l-2 border-l-[#F2542D] bg-[#1E1E22] font-medium text-[#EDEDEC]"
                : "text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
            }`}
          >
            <Icon className={`h-4 w-4 shrink-0 ${active ? "text-[#F2542D]" : "text-[#9898A0]"}`} />
            <span className="truncate">{item.label}</span>
          </button>
        );
      })}
    </div>
  );

  return (
    <div className="flex h-full w-full overflow-hidden bg-[#111113] text-[#EDEDEC]">
      {/* Mobile Drawer Backdrop */}
      {sidebarOpen ? (
        <div
          className="fixed inset-0 z-30 bg-black/60 md:hidden"
          onClick={() => setSidebarOpen(false)}
        />
      ) : null}

      {/* Figma-Style Left Workspace Sidebar */}
      <aside
        ref={sidebarRef}
        aria-label="Workspace Navigation"
        className={`fixed inset-y-0 left-0 z-40 flex w-[268px] shrink-0 flex-col border-r border-[#242429] bg-[#161619] transition-transform md:static md:translate-x-0 ${
          sidebarOpen ? "translate-x-0" : "-translate-x-full"
        }`}
      >
        {/* User Account Header */}
        <div className="flex items-center justify-between border-b border-[#242429] px-4 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <span
              className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[4px] font-telemetry text-caption font-semibold text-[#111113]"
              style={{ backgroundColor: currentUser?.avatarColor ?? "#F2542D" }}
            >
              {currentUser?.initials ?? "TS"}
            </span>
            <div className="min-w-0">
              <div className="truncate text-label font-semibold text-[#EDEDEC]">
                {currentUser?.displayName ?? "Studio User"}
              </div>
              <div className="truncate font-telemetry text-caption text-[#9898A0]">
                {currentUser?.email ?? "—"}
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => setSidebarOpen(false)}
            className="rounded-[4px] p-1 text-[#9898A0] hover:bg-[#1E1E22] md:hidden"
            aria-label="Close Sidebar"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Organization Tenant Switcher */}
        <div className="border-b border-[#242429] px-4 py-3">
          <label className="block font-telemetry text-caption tracking-[0.06em] text-[#9898A0] uppercase">
            Active Organization
          </label>
          <select
            aria-label="Active Organization"
            value={activeOrgId}
            disabled={switchingOrg || organizations.length === 0}
            onChange={(e) => void handleOrgChange(e.target.value)}
            className="mt-1.5 w-full rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 py-2 text-label text-[#EDEDEC] outline-none focus:border-[#F2542D] disabled:cursor-not-allowed disabled:opacity-60"
          >
            {organizations.length === 0 ? (
              <option value="">No organization loaded</option>
            ) : null}
            {organizations.map((org) => (
              <option key={org.id} value={org.id}>
                {org.name} ({org.tier})
              </option>
            ))}
          </select>
          {switchingOrg ? (
            <div role="status" className="mt-1.5 font-telemetry text-caption text-[#FBBF24]">
              Switching organization &amp; refreshing tenant state...
            </div>
          ) : null}
          {orgSwitchError ? (
            <div
              role="alert"
              className="mt-1.5 flex flex-wrap items-center justify-between gap-1.5 font-telemetry text-caption text-[#F87171]"
            >
              <span className="min-w-0 flex-1 break-words">{orgSwitchError}</span>
              <GhostButton
                type="button"
                disabled={switchingOrg}
                onClick={() => void handleRetryOrg()}
                className="h-[24px] px-1.5 text-caption"
              >
                {switchingOrg ? "Memuat..." : "Coba Lagi"}
              </GhostButton>
            </div>
          ) : null}
          {organizations.length === 0 && !switchingOrg ? (
            <div className="mt-1.5 flex flex-wrap items-center justify-between gap-1.5 font-telemetry text-caption text-[#9898A0]">
              <span>No organization loaded.</span>
              <GhostButton
                type="button"
                onClick={() => void handleRetryOrg()}
                className="h-[24px] px-1.5 text-caption"
              >
                Muat Ulang
              </GhostButton>
            </div>
          ) : null}
        </div>

        {/* Scrollable Navigation Groups */}
        <nav className="flex-1 overflow-y-auto">
          {renderNavGroup("Workspace", WORKSPACE_NAV)}
          {renderNavGroup("Governance", GOVERNANCE_NAV)}
          {renderNavGroup("Account", ACCOUNT_NAV)}
        </nav>

        {/* Bottom Storage Quota & Sign Out */}
        <div className="border-t border-[#242429] p-4">
          <div className="flex items-center justify-between font-telemetry text-caption text-[#9898A0]">
            <span className="inline-flex items-center gap-1">
              <HardDrive className="h-3 w-3 text-[#9898A0]" />
              S3 Quota
            </span>
            <span className="text-[#EDEDEC]">
              {hasActiveOrg ? `${usedGb}/${quotaGb} GB (${quotaPct}%)` : "—"}
            </span>
          </div>
          <div className="mt-2 h-[3px] w-full rounded-full bg-[#242429]">
            <div
              className={`h-full rounded-full ${quotaPct >= 90 ? "bg-[#F87171]" : quotaPct >= 75 ? "bg-[#FBBF24]" : "bg-[#34D399]"}`}
              style={{ width: `${quotaPct}%` }}
            />
          </div>

          <div className="mt-3 flex items-center gap-1.5">
            <button
              type="button"
              onClick={() => navigateTo("/welcome")}
              className="flex flex-1 items-center justify-center gap-1.5 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 text-label text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
            >
              <Home className="h-3 w-3" />
              Welcome
            </button>
            <button
              type="button"
              onClick={logoutAccount}
              className="flex flex-1 items-center justify-center gap-1.5 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-2 text-label text-[#F87171] hover:bg-[#1E1E22]"
            >
              <LogOut className="h-3 w-3" />
              Sign Out
            </button>
          </div>
        </div>
      </aside>

      {/* Main Dashboard Content Area */}
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {/* Top Dashboard Command Bar */}
        <header className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-[#242429] bg-[#161619] px-4">
          <div className="flex min-w-0 items-center gap-2.5">
            <button
              type="button"
              onClick={() => setSidebarOpen(true)}
              className="rounded-[4px] border border-[#242429] p-1.5 text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC] md:hidden"
              aria-label="Toggle Dashboard Menu"
            >
              <Menu className="h-4 w-4" />
            </button>
            <button
              type="button"
              onClick={() => navigateTo("/dashboard")}
              className="flex items-center gap-1.5"
            >
              <span className="flex h-5 w-5 items-center justify-center rounded-[4px] bg-[#F2542D] text-[#111113]">
                <Box className="h-3 w-3" />
              </span>
              <span className="text-label font-semibold tracking-[-0.02em]">TESSERA</span>
            </button>
            <span className="text-[#9898A0]">/</span>
            <span className="truncate text-label text-[#9898A0]">{SECTION_TITLES[section]}</span>
          </div>

          <div className="flex items-center gap-2">
            <div className="hidden items-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-1.5 font-telemetry text-caption text-[#9898A0] xl:flex">
              <StatusDot tone={modeTone} label={modeLabel} />
            </div>
            <div className="hidden items-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-3 py-1.5 font-telemetry text-caption text-[#9898A0] lg:flex">
              <Activity
                className={`h-4 w-4 ${gatesVerified ? "text-[#34D399]" : "text-[#5C5C64]"}`}
              />
              <StatusDot tone={gatesTone} label={gatesLabel} />
            </div>
            <GhostButton onClick={() => navigateTo("/dashboard/team")} className="hidden sm:inline-flex">
              <ExternalLink className="h-3.5 w-3.5" />
              Guest Share Links
            </GhostButton>
            <GhostButton
              disabled={!activeSceneId}
              title={activeSceneId ? "Open active scene in 3D Studio" : "Belum ada scene aktif"}
              onClick={() => openSceneInStudio(activeSceneId)}
            >
              <Box className="h-3.5 w-3.5 text-[#F2542D]" />
              Open 3D Studio
            </GhostButton>
            <PrimaryButton onClick={() => navigateTo("/dashboard/new-scene")}>
              <Plus className="h-3.5 w-3.5" />
              New 3D Scene
            </PrimaryButton>
          </div>
        </header>

        {/* Active Dashboard Page Body */}
        <main className="min-h-0 flex-1 overflow-hidden">{children}</main>
      </div>
    </div>
  );
}
