import {
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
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
  const pipelineTriggerRef = useRef<HTMLButtonElement | null>(null);
  const userMenuRef = useRef<HTMLDivElement | null>(null);
  const userMenuTriggerRef = useRef<HTMLButtonElement | null>(null);
  const autoModeRef = useRef<"desktop" | "tablet" | "mobile" | null>(null);

  const activeScene = scenes.find((s) => s.id === sceneId) ?? scenes[0];
  const activeBranch = branches.find((b) => b.id === activeBranchId) ?? branches[0];

  // Responsive matchMedia auto-mode: keep tablet/mobile layouts reachable at 1024–1279px
  // unless the user explicitly picked a mode for the current breakpoint.
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mobileQuery = window.matchMedia("(max-width: 767px)");
    const tabletQuery = window.matchMedia("(min-width: 768px) and (max-width: 1279px)");
    const resolveMode = (): "desktop" | "tablet" | "mobile" =>
      mobileQuery.matches ? "mobile" : tabletQuery.matches ? "tablet" : "desktop";
    const applyAutoMode = (force: boolean) => {
      const next = resolveMode();
      const current = useViewportStore.getState().studioViewportMode;
      if (force || current === autoModeRef.current) {
        useViewportStore.getState().setStudioViewportMode(next);
      }
      autoModeRef.current = next;
    };
    applyAutoMode(true);
    const onChange = () => applyAutoMode(false);
    if (typeof mobileQuery.addEventListener === "function") {
      mobileQuery.addEventListener("change", onChange);
      tabletQuery.addEventListener("change", onChange);
      return () => {
        mobileQuery.removeEventListener("change", onChange);
        tabletQuery.removeEventListener("change", onChange);
      };
    }
    mobileQuery.addListener(onChange);
    tabletQuery.addListener(onChange);
    return () => {
      mobileQuery.removeListener(onChange);
      tabletQuery.removeListener(onChange);
    };
  }, []);

  useEffect(() => {
    if (connectionMode !== "LIVE_BACKEND" || !activeBranch?.id) return;
    void connectLiveBranchWs(activeBranch.id);
    return () => {
      disconnectLiveBranchWs();
    };
  }, [connectionMode, activeBranch?.id, connectLiveBranchWs, disconnectLiveBranchWs]);

  useEffect(() => {
    if (!pipelineOpen && !userMenuOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (
        pipelineOpen &&
        pipelineRef.current &&
        !pipelineRef.current.contains(e.target as Node)
      ) {
        setPipelineOpen(false);
      }
      if (
        userMenuOpen &&
        userMenuRef.current &&
        !userMenuRef.current.contains(e.target as Node)
      ) {
        setUserMenuOpen(false);
      }
    };
    const onDocKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (pipelineOpen) {
        setPipelineOpen(false);
        pipelineTriggerRef.current?.focus();
      } else if (userMenuOpen) {
        setUserMenuOpen(false);
        userMenuTriggerRef.current?.focus();
      }
    };
    window.addEventListener("mousedown", onDocClick);
    window.addEventListener("keydown", onDocKeyDown);
    return () => {
      window.removeEventListener("mousedown", onDocClick);
      window.removeEventListener("keydown", onDocKeyDown);
    };
  }, [pipelineOpen, userMenuOpen]);

  const handleMenuKeyDown = (
    e: ReactKeyboardEvent<HTMLDivElement>,
    closeMenu: () => void,
    triggerRef: RefObject<HTMLButtonElement | null>
  ) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeMenu();
      triggerRef.current?.focus();
      return;
    }
    if (e.key === "Tab") {
      closeMenu();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
    const items = Array.from(
      e.currentTarget.querySelectorAll<HTMLButtonElement>(
        '[role="menuitem"]:not([disabled])'
      )
    );
    if (items.length === 0) return;
    e.preventDefault();
    e.stopPropagation();
    const activeIndex = items.indexOf(document.activeElement as HTMLButtonElement);
    let nextIndex = activeIndex === -1 ? 0 : activeIndex;
    if (e.key === "ArrowDown") nextIndex = (nextIndex + 1) % items.length;
    else if (e.key === "ArrowUp")
      nextIndex = (nextIndex - 1 + items.length) % items.length;
    else if (e.key === "Home") nextIndex = 0;
    else if (e.key === "End") nextIndex = items.length - 1;
    items[nextIndex]?.focus();
  };

  const handleSelectViewportMode = (mode: "desktop" | "tablet" | "mobile") => {
    autoModeRef.current = null;
    setStudioViewportMode(mode);
  };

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
    <div className="flex h-full w-full min-w-0 flex-col overflow-hidden overflow-x-hidden bg-[#111113] text-[#EDEDEC]">
      {/* Progressive-Disclosure Single Top Command Bar */}
      <header className="relative z-40 flex h-14 min-w-0 shrink-0 items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-2 sm:gap-3 sm:px-3 lg:px-4">
        {/* Left: Back to Dashboard + Scene Breadcrumb + Branch Selector */}
        <div className="flex min-w-0 flex-1 items-center gap-1.5 sm:gap-2.5">
          <button
            type="button"
            onClick={() => navigateTo("/dashboard")}
            className="inline-flex h-9 shrink-0 items-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-2 text-label font-medium text-[#EDEDEC] transition-colors hover:border-[#F2542D] sm:px-3"
            title="Return to Account Dashboard"
          >
            <ArrowLeft className="h-4 w-4 shrink-0 text-[#F2542D]" />
            <span className="hidden sm:inline">Dashboard</span>
          </button>

          <span className="hidden shrink-0 text-[#9898A0] sm:inline">/</span>
          <span
            className="min-w-0 max-w-[140px] truncate text-title font-semibold text-[#EDEDEC] sm:max-w-[160px] lg:max-w-[170px] 2xl:max-w-[240px]"
            title={activeScene?.name ?? "3D Scene"}
          >
            {activeScene?.name ?? "3D Scene"}
          </span>

          <div className="hidden min-w-0 max-w-[150px] items-center gap-2 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1 sm:inline-flex lg:max-w-[170px]">
            {activeBranch?.is_release_locked ? (
              <Lock className="h-3.5 w-3.5 shrink-0 text-[#34D399]" />
            ) : (
              <GitBranch className="h-3.5 w-3.5 shrink-0 text-[#9898A0]" />
            )}
            <select
              aria-label="Active Branch"
              title={activeBranch?.name}
              value={activeBranch?.id ?? ""}
              onChange={(e) => setActiveBranch(e.target.value)}
              className="studio-select-truncate min-w-0 flex-1 bg-transparent py-0.5 font-telemetry text-label text-[#EDEDEC] outline-none"
            >
              {branches.map((b) => (
                <option key={b.id} value={b.id} className="bg-[#161619] text-[#EDEDEC]">
                  {b.name}
                </option>
              ))}
            </select>
          </div>
        </div>

        {/* Center: Device Switcher + Sync/WS Status (>=1280px; compact bar below xl is in sub-bar) */}
        <div className="hidden shrink-0 items-center gap-2.5 xl:flex">
          {section === "viewport" ? (
            <div className="flex items-center overflow-hidden rounded-[4px] border border-[#242429] bg-[#111113]">
              {(
                [
                  { mode: "desktop", icon: Monitor, label: "Desktop studio" },
                  { mode: "tablet", icon: Tablet, label: "Tablet review" },
                  { mode: "mobile", icon: Smartphone, label: "Mobile companion" },
                ] as const
              ).map(({ mode, icon: Icon, label }) => (
                <button
                  key={mode}
                  type="button"
                  onClick={() => handleSelectViewportMode(mode)}
                  title={label}
                  aria-label={label}
                  aria-pressed={studioViewportMode === mode}
                  className={`inline-flex items-center gap-1.5 whitespace-nowrap px-2.5 py-1.5 font-telemetry text-caption transition-colors 2xl:px-3 ${
                    studioViewportMode === mode
                      ? "bg-[#1E1E22] text-[#F2542D]"
                      : "text-[#9898A0] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  <span className="capitalize">{mode}</span>
                </button>
              ))}
            </div>
          ) : null}

          <button
            type="button"
            onClick={toggleOffline}
            title="Toggle offline mode"
            className="inline-flex shrink-0 items-center gap-2 whitespace-nowrap rounded-[4px] px-2 py-1.5 text-[#9898A0] hover:bg-[#1E1E22]"
          >
            {isOffline ? (
              <>
                <WifiOff className="h-4 w-4 text-[#FBBF24]" />
                <StatusDot tone="ochre" label={`Offline • ${pendingOps} queued`} />
              </>
            ) : rolledBackOps > 0 ? (
              <>
                <Wifi className="h-4 w-4 text-[#F87171]" />
                <StatusDot tone="crimson" label={`${rolledBackOps} rolled back`} />
              </>
            ) : (
              <>
                <Wifi className="h-4 w-4 text-[#34D399]" />
                <StatusDot
                  tone="sage"
                  label={
                    liveWsState === "CONNECTED"
                      ? `Live • #${serverAckCursor.toLocaleString()}`
                      : `Synced • #${serverAckCursor.toLocaleString()}`
                  }
                />
              </>
            )}
          </button>
        </div>

        {/* Right: Cmd+K + Presence Follow + Export .glb + Pipeline Dropdown + Share + Account */}
        <div className="flex shrink-0 items-center gap-1.5 sm:gap-2">
          {section === "viewport" ? (
            <button
              type="button"
              onClick={() => setCommandPaletteOpen(true)}
              title="Command Palette (Ctrl/Cmd+K)"
              className="hidden h-9 shrink-0 items-center gap-2 whitespace-nowrap rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 font-telemetry text-caption text-[#9898A0] hover:border-[#F2542D] hover:text-[#EDEDEC] md:inline-flex"
            >
              <Search className="h-3.5 w-3.5" />
              <span>⌘K</span>
            </button>
          ) : null}

          <div className="hidden items-center -space-x-1 min-[1400px]:flex">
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
                  className={`flex h-8 w-8 items-center justify-center rounded-full border font-telemetry text-caption font-semibold text-[#111113] transition-transform hover:scale-105 ${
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
              <div className="hidden shrink-0 xl:block">
                <GhostButton
                  onClick={handleExportGlb}
                  disabled={exporting}
                  className="h-9 whitespace-nowrap px-3"
                  title="Export active 3D scene as .glb"
                >
                  <Download className="h-4 w-4 shrink-0" />
                  {exporting ? "Exporting..." : "Export .glb"}
                </GhostButton>
              </div>

              <div ref={pipelineRef} className="relative">
                <button
                  ref={pipelineTriggerRef}
                  type="button"
                  onClick={() => setPipelineOpen((v) => !v)}
                  aria-haspopup="menu"
                  aria-expanded={pipelineOpen}
                  aria-controls="pipeline-governance-menu"
                  className="inline-flex h-9 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 text-label font-medium text-[#EDEDEC] hover:border-[#F2542D] sm:px-3"
                >
                  <span>Pipeline</span>
                  <ChevronDown className="h-4 w-4 text-[#9898A0]" />
                </button>

                {pipelineOpen ? (
                  <div
                    id="pipeline-governance-menu"
                    role="menu"
                    aria-label="Pipeline Governance Menu"
                    onKeyDown={(e) =>
                      handleMenuKeyDown(e, () => setPipelineOpen(false), pipelineTriggerRef)
                    }
                    className="absolute top-11 right-0 z-50 max-h-[min(420px,70vh)] w-60 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-[6px] border border-[#323238] bg-[#161619] py-1.5 shadow-2xl"
                  >
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("upload"));
                      }}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left text-label text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <Upload className="h-4 w-4 text-[#22D3EE]" />
                      WASM Upload
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("branches"));
                      }}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left text-label text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <GitBranch className="h-4 w-4 text-[#9898A0]" />
                      Branches
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("merge"));
                      }}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left text-label text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <GitMerge className="h-4 w-4 text-[#FBBF24]" />
                      3-Way Merge
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("release"));
                      }}
                      className="flex w-full items-center justify-between px-4 py-2.5 text-left text-label text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <span className="flex items-center gap-3">
                        <ShieldCheck className="h-4 w-4 text-[#34D399]" />
                        Release Gate
                      </span>
                      <span className="font-telemetry text-caption text-[#9898A0]">
                        {passedGates}/6
                      </span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo(studioPath("share"));
                      }}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left text-label text-[#EDEDEC] hover:bg-[#1E1E22]"
                    >
                      <Users className="h-4 w-4 text-[#9898A0]" />
                      Share &amp; RBAC
                    </button>
                    <div role="separator" className="my-1.5 border-t border-[#242429]" />
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setPipelineOpen(false);
                        navigateTo("/dashboard/audit");
                      }}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left text-label text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                    >
                      Audit Ledger &amp; WORM
                    </button>
                  </div>
                ) : null}
              </div>
            </>
          ) : null}

          <div className="hidden shrink-0 2xl:block">
            <GhostButton
              onClick={() => navigateTo(studioPath("share"))}
              className="h-9 whitespace-nowrap px-3"
            >
              Share
            </GhostButton>
          </div>

          {section !== "viewport" ? (
            <PrimaryButton
              onClick={() => navigateTo(studioPath("release"))}
              className="h-9 shrink-0 whitespace-nowrap px-2.5 sm:px-3"
            >
              Release ({passedGates}/6)
            </PrimaryButton>
          ) : null}

          {/* User Avatar Menu */}
          <div ref={userMenuRef} className="relative">
            <button
              ref={userMenuTriggerRef}
              type="button"
              onClick={() => setUserMenuOpen((v) => !v)}
              aria-label="Account Menu"
              aria-haspopup="menu"
              aria-expanded={userMenuOpen}
              aria-controls="account-menu"
              className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[4px] font-telemetry text-caption font-semibold text-[#111113]"
              style={{ backgroundColor: currentUser?.avatarColor ?? "#F2542D" }}
            >
              {currentUser?.initials ?? "TS"}
            </button>
            {userMenuOpen ? (
              <div
                id="account-menu"
                role="menu"
                aria-label="Account Menu"
                onKeyDown={(e) =>
                  handleMenuKeyDown(e, () => setUserMenuOpen(false), userMenuTriggerRef)
                }
                className="absolute top-11 right-0 z-50 w-56 max-w-[calc(100vw-1rem)] rounded-[6px] border border-[#323238] bg-[#161619] py-1.5 shadow-xl"
              >
                <div className="border-b border-[#242429] px-4 py-3">
                  <div className="truncate text-label font-semibold text-[#EDEDEC]">
                    {currentUser?.displayName}
                  </div>
                  <div className="mt-0.5 truncate font-telemetry text-caption text-[#9898A0]">
                    {currentUser?.email}
                  </div>
                </div>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard");
                  }}
                  className="flex w-full items-center gap-2 px-4 py-2.5 text-left text-label text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Dashboard
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard/account");
                  }}
                  className="flex w-full items-center gap-2 px-4 py-2.5 text-left text-label text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Security &amp; offline data
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setUserMenuOpen(false);
                    navigateTo("/dashboard/audit");
                  }}
                  className="flex w-full items-center gap-2 px-4 py-2.5 text-left text-label text-[#9898A0] hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  Audit ledger
                </button>
                <div role="separator" className="my-1.5 border-t border-[#242429]" />
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setUserMenuOpen(false);
                    logoutAccount();
                  }}
                  className="flex w-full items-center gap-2 px-4 py-2.5 text-left text-label text-[#F87171] hover:bg-[#1E1E22]"
                >
                  <LogOut className="h-4 w-4" />
                  Sign out
                </button>
              </div>
            ) : null}
          </div>
        </div>
      </header>

      {/* Progressive-Disclosure Sub-Bar: full governance tabs shown only on sub-routes */}
      {section !== "viewport" ? (
        <nav
          aria-label="Studio pipeline sections"
          className="studio-scroll-x relative z-30 flex h-12 min-w-0 shrink-0 items-center justify-between gap-3 overflow-x-auto overflow-y-hidden border-b border-[#242429] bg-[#141417] px-2 sm:px-4"
        >
          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => navigateTo(studioPath("viewport"))}
              className="mr-2 inline-flex h-9 shrink-0 items-center gap-2 whitespace-nowrap rounded-[4px] border border-[#242429] bg-[#111113] px-2.5 text-label text-[#EDEDEC] hover:border-[#F2542D] sm:mr-3 sm:px-3"
            >
              <ArrowLeft className="h-3.5 w-3.5 text-[#F2542D]" />
              Back to canvas
            </button>

            {STUDIO_TABS.map((tab) => {
              const Icon = tab.icon;
              const active = tab.section === section;
              return (
                <button
                  key={tab.section}
                  type="button"
                  aria-current={active ? "page" : undefined}
                  onClick={() => navigateTo(studioPath(tab.section))}
                  className={`inline-flex h-12 shrink-0 items-center gap-2 whitespace-nowrap border-b-2 px-3 text-label transition-colors sm:px-4 ${
                    active
                      ? "border-b-[#F2542D] text-[#EDEDEC]"
                      : "border-b-transparent text-[#9898A0] hover:text-[#EDEDEC]"
                  }`}
                >
                  <Icon className="h-4 w-4" />
                  {tab.label}
                </button>
              );
            })}
          </div>
        </nav>
      ) : (
        <div className="relative z-30 flex h-9 min-w-0 shrink-0 items-center justify-between gap-2 border-b border-[#242429] bg-[#141417] px-2 sm:px-4 xl:hidden">
          <span
            className="min-w-0 flex-1 truncate font-telemetry text-caption text-[#9898A0]"
            title={activeBranch?.name ?? "main"}
          >
            {activeBranch?.name ?? "main"}
          </span>
          <div className="flex shrink-0 items-center gap-1 sm:gap-1.5">
            {(["desktop", "tablet", "mobile"] as const).map((m) => (
              <button
                key={m}
                type="button"
                onClick={() => handleSelectViewportMode(m)}
                aria-label={`${m} viewport layout`}
                aria-pressed={studioViewportMode === m}
                className={`whitespace-nowrap rounded-[4px] px-2 py-1 font-telemetry text-caption capitalize sm:px-2.5 ${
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
      <div className="min-h-0 min-w-0 flex-1 overflow-hidden">{children}</div>
    </div>
  );
}
