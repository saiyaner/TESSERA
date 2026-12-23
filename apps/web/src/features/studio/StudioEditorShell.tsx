import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowLeft,
  Box,
  ChevronDown,
  Download,
  GitBranch,
  GitMerge,
  Lock,
  LogOut,
  Monitor,
  Search,
  ShieldCheck,
  Smartphone,
  Tablet,
  Upload,
  Users,
  Wifi,
  WifiOff,
} from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { navigateTo, type StudioSection } from "../../router/useAppRouter";
import { useAuthStore } from "../../store/useAuthStore";
import { useGovernanceStore } from "../../store/useGovernanceStore";
import { useSceneDocStore } from "../../store/useSceneDocStore";
import { useViewportStore } from "../../store/useViewportStore";
import { exportCurrentStudioGlb } from "./viewport/GlbExporter";

const STUDIO_TABS: Array<{ section: StudioSection; label: string; icon: typeof Box }> = [
  { section: "viewport", label: "3D Viewport", icon: Box },
  { section: "upload", label: "WASM Upload", icon: Upload },
  { section: "branches", label: "Branches", icon: GitBranch },
  { section: "merge", label: "3-Way Merge", icon: GitMerge },
  { section: "release", label: "Release Gate", icon: ShieldCheck },
  { section: "share", label: "Share & RBAC", icon: Users },
];

export function StudioEditorShell({
  sceneId,
  section,
  children,
}: {
  sceneId: string;
  section: StudioSection;
  children: ReactNode;
}) {
  const { currentUser, logoutAccount, connectionMode, showToast } = useAuthStore();
  const {
    liveWsState,
    connectLiveBranchWs,
    disconnectLiveBranchWs,
    isOffline,
    toggleOffline,
    offlineOps,
    serverAckCursor,
    collaborators,
    remoteCursors,
  } = useSceneDocStore();
  const {
    scenes,
    branches,
    activeBranchId,
    setActiveBranch,
    releaseGates,
  } = useGovernanceStore();
  const {
    studioViewportMode,
    setStudioViewportMode,
    followUserId,
    setFollowUserId,
    setCommandPaletteOpen,
  } = useViewportStore();

  const [userMenuOpen, setUserMenuOpen] = useState(false);
  const [pipelineOpen, setPipelineOpen] = useState(false);
  const [exporting, setExporting] = useState(false);
  const pipelineRef = useRef<HTMLDivElement | null>(null);

  const activeScene = scenes.find((s) => s.id === sceneId) ?? scenes[0];
  const activeBranch = branches.find((b) => b.id === activeBranchId) ?? branches[0];

  useEffect(() => {
    if (connectionMode !== "LIVE_BACKEND" || !activeBranch?.id) return;
    void connectLiveBranchWs(activeBranch.id);
    return () => {
      disconnectLiveBranchWs();
    };
  }, [connectionMode, activeBranch?.id, connectLiveBranchWs, disconnectLiveBranchWs]);

  useEffect(() => {
    if (!pipelineOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (pipelineRef.current && !pipelineRef.current.contains(e.target as Node)) {
        setPipelineOpen(false);
      }
    };
    window.addEventListener("mousedown", onDocClick);
    return () => window.removeEventListener("mousedown", onDocClick);
  }, [pipelineOpen]);

  const pendingOps = offlineOps.filter((o) => o.status === "PENDING").length;
  const rolledBackOps = offlineOps.filter((o) => o.status === "ROLLED_BACK").length;
  const passedGates = releaseGates().filter((g) => g.passed).length;

  const studioPath = (sub: StudioSection) => {
    const encoded = encodeURIComponent(activeScene?.id ?? sceneId);
    return sub === "viewport" ? `/studio/${encoded}` : `/studio/${encoded}/${sub}`;
  };

  const presenceList =
    collaborators.length > 0
      ? collaborators.map((c) => ({
          userId: c.userId,
          displayName: c.displayName,
          initials: c.displayName.slice(0, 2).toUpperCase(),
          color: c.color,
        }))
      : remoteCursors.map((c) => ({
          userId: c.userId,
          displayName: c.displayName,
          initials: c.displayName.slice(0, 2).toUpperCase(),
          color: c.color,
        }));

  const handleExportGlb = () => {
    setExporting(true);
    void exportCurrentStudioGlb(activeScene?.name ?? "tessera-scene")
      .then((ok) => {
        showToast(
          ok
            ? `Scene "${activeScene?.name ?? "tessera-scene"}" diekspor ke .glb.`
            : "Viewport 3D belum siap untuk export."
        );
      })
      .catch((err) => {
        showToast(err instanceof Error ? err.message : "Export .glb gagal.");
      })
      .finally(() => setExporting(false));
  };

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-[#111113] text-[#EDEDEC]">
      {/* Progressive-Disclosure Single 44px Top Command Bar */}
      <header className="flex h-[44px] shrink-0 items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-3">
        {/* Left: Back to Dashboard + Scene Breadcrumb + Branch Selector */}
        <div className="flex min-w-0 items-center gap-2">
          <button
            type="button"
            onClick={() => navigateTo("/dashboard")}
            className="inline-flex h-[28px] shrink-0 items-center gap-1.5 rounded-[4px] border border-[#242429] bg-[#111113] px-2 text-[11px] font-medium text-[#EDEDEC] transition-colors hover:border-[#F2542D]"
            title="Return to Account Dashboard"
          >
            <ArrowLeft className="h-3.5 w-3.5 text-[#F2542D]" />
            <span className="hidden sm:inline">Dashboard</span>
          </button>

          <span className="hidden text-[#5C5C64] sm:inline">/</span>
          <span className="max-w-[120px] truncate text-[12px] font-semibold text-[#EDEDEC] md:max-w-[200px]">
            {activeScene?.name ?? "3D Scene"}
          </span>

          <div className="hidden items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 sm:inline-flex">
            {activeBranch?.is_release_locked ? (
              <Lock className="h-3 w-3 text-[#34D399]" />
            ) : (
              <GitBranch className="h-3 w-3 text-[#9898A0]" />
            )}
            <select
              aria-label="Active Branch"
              value={activeBranch?.id ?? ""}
              onChange={(e) => setActiveBranch(e.target.value)}
              className="bg-transparent font-telemetry text-[11px] text-[#EDEDEC] outline-none"
            >
              {branches.map((b) => (
                <option key={b.id} value={b.id} className="bg-[#161619] text-[#EDEDEC]">
                  {b.name}
                </option>
              ))}
            </select>
          </div>
        </div>

        {/* Center: Device Switcher + Sync/WS Status */}
        <div className="hidden items-center gap-2 lg:flex">
          {section === "viewport" ? (
            <div className="flex items-center overflow-hidden rounded-[4px] border border-[#242429] bg-[#111113]">
              {(
                [
                  { mode: "desktop", icon: Monitor, label: "Desktop IDE" },
                  { mode: "tablet", icon: Tablet, label: "Tablet Review" },
                  { mode: "mobile", icon: Smartphone, label: "Mobile Companion" },
                ] as const
              ).map(({ mode, icon: Icon, label }) => (
                <button
                  key={mode}
                  type="button"
                  onClick={() => setStudioViewportMode(mode)}
                  title={label}
                  className={`inline-flex items-center gap-1 px-2 py-1 font-telemetry text-[10px] transition-colors ${
                    studioViewportMode === mode
                      ? "bg-[#1E1E22] text-[#F2542D]"
                      : "text-[#9898A0] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-3 w-3" />
                  <span className="capitalize">{mode}</span>
                </button>
              ))}
            </div>
          ) : null}

          <button
            type="button"
            onClick={toggleOffline}
            className="inline-flex items-center gap-1.5 rounded-[4px] px-2 py-1 font-telemetry text-[11px] text-[#9898A0] hover:bg-[#1E1E22]"
          >
            {isOffline ? (
              <>
                <WifiOff className="h-3.5 w-3.5 text-[#FBBF24]" />
                <StatusDot tone="ochre" label={`Offline • ${pendingOps} Queued`} />
              </>
            ) : rolledBackOps > 0 ? (
              <>
                <Wifi className="h-3.5 w-3.5 text-[#F87171]" />
                <StatusDot tone="crimson" label={`${rolledBackOps} Rollback`} />
              </>
            ) : (
              <>
                <Wifi className="h-3.5 w-3.5 text-[#34D399]" />
                <StatusDot
                  tone="sage"
                  label={
                    liveWsState === "CONNECTED"
                      ? `Live WS • #${serverAckCursor.toLocaleString()}`
                      : `Synced • #${serverAckCursor.toLocaleString()}`
                  }
                />
              </>
            )}
          </button>
        </div>

        {/* Right: Cmd+K + Presence Follow + Export .glb + Pipeline Dropdown + Share + Account */}
        <div className="flex items-center gap-1.5">
          {section === "viewport" ? (
            <button
              type="button"
              onClick={() => setCommandPaletteOpen(true)}
              title="Command Palette (Ctrl/Cmd+K)"
              className="hidden h-[28px] items-center gap-1.5 rounded-[4px] border border-[#242429] bg-[#111113] px-2 font-telemetry text-[10px] text-[#9898A0] hover:border-[#F2542D] hover:text-[#EDEDEC] md:inline-flex"
            >
              <Search className="h-3 w-3" />
              <span>⌘K</span>
            </button>
          ) : null}

          <div className="hidden items-center -space-x-1 sm:flex">
            {presenceList.slice(0, 4).map((p) => {
              const following = followUserId === p.userId;
              return (
                <button
                  key={p.userId}
                  type="button"
                  title={
                    following
                      ? `Stop following ${p.displayName}`
                      : `Follow ${p.displayName}'s camera`
                  }
                  onClick={() => setFollowUserId(following ? null : p.userId)}
                  className={`flex h-6 w-6 items-center justify-center rounded-full border font-telemetry text-[10px] font-semibold text-[#111113] transition-transform hover:scale-105 ${
                    following ? "border-[#F2542D] ring-1 ring-[#F2542D]" : "border-[#161619]"
                  }`}
                  style={{ backgroundColor: p.color }}
                >
                  {p.initials}
                </button>
              );
            })}
          </div>

          {section === "viewport" ? (
            <>
              <GhostButton
                onClick={handleExportGlb}
                disabled={exporting}
                className="hidden h-[28px] px-2 text-[11px] xl:inline-flex"
                title="Export active 3D scene as .glb"
              >
                <Download className="h-3 w-3" />
                {exporting ? "Exporting..." : "Export .glb"}
              </GhostButton>

              <div ref={pipelineRef} className="relative">
                <button
                  type="button"
                  onClick={() => setPipelineOpen((v) => !v)}
                  className="inline-flex h-[28px] items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 text-[11px] font-medium text-[#EDEDEC] hover:border-[#F2542D]"
                >
                  <span>Pipeline</span>
                  <ChevronDown className="h-3 w-3 text-[#9898A0]" />
                </button>

                {pipelineOpen ? (
                  <div
                    role="menu"
                    aria-label="Pipeline Governance Menu"
                    className="absolute top-9 right-0 z-50 w-56 rounded-[6px] border border-[#323238] bg-[#161619] py-1 shadow-2xl"
                  >
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("upload"));
                      }}
                      className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <Upload className="h-3.5 w-3.5 text-[#22D3EE]" />
                      WASM Upload
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("branches"));
                      }}
                      className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <GitBranch className="h-3.5 w-3.5 text-[#9898A0]" />
                      Branches
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("merge"));
                      }}
                      className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <GitMerge className="h-3.5 w-3.5 text-[#FBBF24]" />
                      3-Way Merge
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("release"));
                      }}
                      className="flex w-full items-center justify-between px-3 py-2 text-left text-[12px] text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <span className="flex items-center gap-2">
                        <ShieldCheck className="h-3.5 w-3.5 text-[#34D399]" />
                        Release Gate
                      </span>
                      <span className="font-telemetry text-[10px] text-[#9898A0]">
                        {passedGates}/6
                      </span>
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("share"));
                      }}
                      className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <Users className="h-3.5 w-3.5 text-[#9898A0]" />
                      Share &amp; RBAC
                    </button>
                    <div className="my-1 border-t border-[#242429]" />
                    <button
                      type="button"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo("/dashboard/audit");
                      }}
                      className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                    >
                      Audit Ledger &amp; WORM
                    </button>
                  </div>
                ) : null}
              </div>
            </>
          ) : null}

          <GhostButton
            onClick={() => navigateTo(studioPath("share"))}
            className="hidden h-[28px] px-2 text-[11px] sm:inline-flex"
          >
            Share
          </GhostButton>

          {section !== "viewport" ? (
            <PrimaryButton
              onClick={() => navigateTo(studioPath("release"))}
              className="h-[28px] px-2 text-[11px]"
            >
              Release ({passedGates}/6)
            </PrimaryButton>
          ) : null}

          {/* User Avatar Menu */}
          <div className="relative">
            <button
              type="button"
              onClick={() => setUserMenuOpen((v) => !v)}
              aria-label="Account Menu"
              className="flex h-7 w-7 items-center justify-center rounded-[4px] font-telemetry text-[10px] font-semibold text-[#111113]"
              style={{ backgroundColor: currentUser?.avatarColor ?? "#F2542D" }}
            >
              {currentUser?.initials ?? "TS"}
            </button>
            {userMenuOpen ? (
              <div className="absolute top-9 right-0 z-50 w-52 rounded-[6px] border border-[#323238] bg-[#161619] py-1 shadow-xl">
                <div className="border-b border-[#242429] px-3 py-2">
                  <div className="truncate text-[12px] font-semibold text-[#EDEDEC]">
                    {currentUser?.displayName}
                  </div>
                  <div className="truncate font-telemetry text-[10px] text-[#5C5C64]">
                    {currentUser?.email}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard");
                  }}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Back to Account Dashboard
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard/account");
                  }}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Account Security &amp; Offline DB
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard/audit");
                  }}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Audit Ledger &amp; WORM
                </button>
                <div className="my-1 border-t border-[#242429]" />
                <button
                  type="button"
                  onClick={() => {
                    setUserMenuOpen(false);
                    logoutAccount();
                  }}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-[12px] text-[#F87171] hover:bg-[#1E1E22]"
                >
                  <LogOut className="h-3.5 w-3.5" />
                  Sign Out
                </button>
              </div>
            ) : null}
          </div>
        </div>
      </header>

      {/* Progressive-Disclosure Sub-Bar: full governance tabs shown only on sub-routes */}
      {section !== "viewport" ? (
        <nav className="flex h-[36px] shrink-0 items-center justify-between gap-2 overflow-x-auto border-b border-[#242429] bg-[#141417] px-3">
          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={() => navigateTo(studioPath("viewport"))}
              className="mr-2 inline-flex h-[24px] shrink-0 items-center gap-1 rounded-[4px] border border-[#242429] bg-[#111113] px-2 text-[11px] text-[#EDEDEC] hover:border-[#F2542D]"
            >
              <ArrowLeft className="h-3 w-3 text-[#F2542D]" />
              Back to 3D Canvas
            </button>

            {STUDIO_TABS.map((tab) => {
              const Icon = tab.icon;
              const active = tab.section === section;
              return (
                <button
                  key={tab.section}
                  type="button"
                  onClick={() => navigateTo(studioPath(tab.section))}
                  className={`inline-flex h-[36px] shrink-0 items-center gap-1.5 border-b-2 px-3 text-[12px] transition-colors ${
                    active
                      ? "border-b-[#F2542D] text-[#EDEDEC]"
                      : "border-b-transparent text-[#9898A0] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  {tab.label}
                </button>
              );
            })}
          </div>
        </nav>
      ) : (
        <div className="flex h-[30px] shrink-0 items-center justify-between border-b border-[#242429] bg-[#141417] px-3 lg:hidden">
          <span className="font-telemetry text-[10px] text-[#5C5C64]">
            {activeBranch?.name ?? "main"}
          </span>
          <div className="flex items-center gap-1">
            {(["desktop", "tablet", "mobile"] as const).map((m) => (
              <button
                key={m}
                type="button"
                onClick={() => setStudioViewportMode(m)}
                className={`rounded-[4px] px-2 py-0.5 font-telemetry text-[10px] capitalize ${
                  studioViewportMode === m ? "bg-[#F2542D] text-[#111113]" : "text-[#9898A0]"
                }`}
              >
                {m}
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Active Studio Surface */}
      <div className="min-h-0 flex-1 overflow-hidden">{children}</div>
    </div>
  );
}
