import { useMemo, useState } from "react";
import {
  ArrowUpRight,
  Box,
  Copy,
  GitBranch,
  GitMerge,
  HardDrive,
  LayoutGrid,
  List,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  Trash2,
  Upload,
} from "lucide-react";
import { apiClient } from "../../api/client";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useStudioStore, type SceneStageStatus } from "../../store/useStudioStore";
import type { SceneDto } from "../../types/protocol";

/** Figma-Style Account Dashboard & 3D Scene Catalog Browser. */
export function CatalogDashboardPage({ mode = "recents" }: { mode?: "recents" | "scenes" }) {
  const {
    currentUser,
    organizations,
    activeOrgId,
    activeWorkspaceId,
    scenes,
    sceneStatuses,
    branches,
    openSceneInStudio,
    duplicateScene,
    createSceneAsync,
    deleteScene,
    releaseGates,
    serverReleaseGates,
    isDemoSandbox,
    connectionMode,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
  } = useStudioStore();

  const [filter, setFilter] = useState<"ALL" | SceneStageStatus>("ALL");
  const [searchQuery, setSearchQuery] = useState("");
  const [viewMode, setViewMode] = useState<"grid" | "list">("grid");
  const [reloading, setReloading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [duplicatingId, setDuplicatingId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [failedDuplicateId, setFailedDuplicateId] = useState<string | null>(null);
  const [failedDeleteId, setFailedDeleteId] = useState<string | null>(null);

  const activeOrg = organizations.find((o) => o.id === activeOrgId) ?? organizations[0];
  const usedGb = ((activeOrg?.storage_used_bytes ?? 0) / 1024 ** 3).toFixed(1);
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
  const liveMode = !isDemoSandbox && connectionMode === "LIVE_BACKEND";

  const handleReload = async () => {
    if (reloading) return;
    setReloading(true);
    setLoadError(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setLoadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat katalog.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Gagal memuat ulang katalog dari sync-server. Periksa koneksi Anda.");
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : "Gagal memuat ulang katalog.");
    } finally {
      setReloading(false);
    }
  };

  const handleDuplicateScene = async (scene: SceneDto) => {
    if (duplicatingId) return;
    setActionError(null);
    setFailedDuplicateId(null);
    setFailedDeleteId(null);
    if (!liveMode) {
      duplicateScene(scene.id);
      return;
    }
    setDuplicatingId(scene.id);
    try {
      let copySlug = `${scene.slug}-copy`;
      let suffix = 2;
      while (scenes.some((s) => s.slug === copySlug)) {
        copySlug = `${scene.slug}-copy-${suffix}`;
        suffix += 1;
      }
      await createSceneAsync({
        workspace_id: scene.workspace_id || activeWorkspaceId,
        name: `${scene.name} (Copy)`,
        slug: copySlug,
        description: scene.description ?? "",
        budget: scene.budget,
      });
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Gagal menduplikasi scene di server.");
      setFailedDuplicateId(scene.id);
    } finally {
      setDuplicatingId(null);
    }
  };

  const handleDeleteScene = async (scene: SceneDto) => {
    if (deletingId) return;
    setActionError(null);
    setFailedDuplicateId(null);
    setFailedDeleteId(null);
    if (!liveMode) {
      deleteScene(scene.id);
      return;
    }
    if (scenes.length <= 1) {
      setActionError("Minimal satu scene harus tetap ada di workspace.");
      return;
    }
    setDeletingId(scene.id);
    try {
      await apiClient.deleteScene(scene.id);
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Scene terhapus di server, tetapi katalog gagal dimuat ulang. Muat ulang untuk menyinkronkan.");
      }
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Gagal menghapus scene di server.");
      setFailedDeleteId(scene.id);
    } finally {
      setDeletingId(null);
    }
  };

  const filteredScenes = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return scenes.filter((scene) => {
      const status = sceneStatuses[scene.id] ?? "WIP";
      if (filter !== "ALL" && status !== filter) return false;
      if (!q) return true;
      return (
        scene.name.toLowerCase().includes(q) ||
        scene.slug.toLowerCase().includes(q) ||
        (scene.description ?? "").toLowerCase().includes(q)
      );
    });
  }, [scenes, sceneStatuses, filter, searchQuery]);

  const statusTone = (status: SceneStageStatus) =>
    status === "APPROVED" ? "sage" : status === "QA_GATE" ? "ochre" : "cyan";

  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      {/* Account Greeting & Quick Actions Strip */}
      <div className="flex flex-wrap items-center justify-between gap-4 border-b border-[#242429] bg-[#161619] px-5 py-4">
        <div>
          <div className="font-telemetry text-label text-[#9898A0] uppercase">
            {activeOrg?.name ?? "TESSERA Studio"} &bull; {mode === "recents" ? "Recents Dashboard" : "All 3D Scenes"}
          </div>
          <h1 className="mt-0.5 text-heading font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            {mode === "recents"
              ? `Welcome back, ${currentUser?.displayName.split(" ")[0] ?? "Director"}`
              : "3D Scene Catalog"}
          </h1>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <GhostButton onClick={() => navigateTo("/dashboard/upload")}>
            <Upload className="h-3.5 w-3.5" />
            Import .GLB
          </GhostButton>
          <GhostButton onClick={() => navigateTo("/dashboard/team")}>
            Manage Team &amp; Links
          </GhostButton>
          <PrimaryButton onClick={() => navigateTo("/dashboard/new-scene")}>
            <Plus className="h-3.5 w-3.5" />
            New Scene Budget
          </PrimaryButton>
        </div>
      </div>

      {/* Quick Telemetry Summary Row */}
      <div className="grid grid-cols-2 divide-x divide-[#242429] border-b border-[#242429] bg-[#161619] lg:grid-cols-4">
        <div className="px-5 py-3">
          <div className="font-telemetry text-caption text-[#9898A0] uppercase">Production Scenes</div>
          <div className="mt-1 font-telemetry text-[16px] font-semibold text-[#EDEDEC]">
            {scenes.length}
          </div>
        </div>
        <div className="px-5 py-3">
          <div className="font-telemetry text-caption text-[#9898A0] uppercase">Active Branches</div>
          <div className="mt-1 font-telemetry text-[16px] font-semibold text-[#EDEDEC]">
            {branches.length}
          </div>
        </div>
        <button
          type="button"
          onClick={() => navigateTo("/dashboard/releases")}
          className="px-5 py-3 text-left transition-colors hover:bg-[#1E1E22]"
        >
          <div className="font-telemetry text-caption text-[#9898A0] uppercase">Release Readiness</div>
          <div className="mt-1 flex items-center gap-2 font-telemetry text-[16px] font-semibold text-[#EDEDEC]">
            <span className={gatesVerified ? "" : "text-[#9898A0]"}>
              {gatesVerified ? `${passedGates}/6 Gates` : "Unverified"}
            </span>
            <ArrowUpRight className="h-3.5 w-3.5 text-[#F2542D]" />
          </div>
        </button>
        <div className="px-5 py-3">
          <div className="flex items-center justify-between font-telemetry text-caption text-[#9898A0] uppercase">
            <span className="inline-flex items-center gap-1">
              <HardDrive className="h-3 w-3" />
              S3 Quota
            </span>
            <span>{activeOrg ? `${quotaPct}%` : "—"}</span>
          </div>
          <div className="mt-1 font-telemetry text-body font-semibold text-[#EDEDEC]">
            {activeOrg ? `${usedGb} / ${quotaGb} GB` : "—"}
          </div>
        </div>
      </div>

      {reloading ? (
        <div
          role="status"
          className="flex items-center gap-2 border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]"
        >
          <RefreshCw className="h-3.5 w-3.5" />
          Memuat ulang katalog workspace dari server...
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
      {actionError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{actionError}</span>
          {failedDuplicateId ? (
            <GhostButton
              type="button"
              disabled={duplicatingId !== null || deletingId !== null}
              onClick={() => {
                const target = scenes.find((s) => s.id === failedDuplicateId);
                if (target) void handleDuplicateScene(target);
              }}
              className="h-[28px] px-2 text-label"
            >
              Coba Lagi
            </GhostButton>
          ) : failedDeleteId ? (
            <GhostButton
              type="button"
              disabled={deletingId !== null || duplicatingId !== null}
              onClick={() => {
                const target = scenes.find((s) => s.id === failedDeleteId);
                if (target) void handleDeleteScene(target);
              }}
              className="h-[28px] px-2 text-label"
            >
              Coba Lagi
            </GhostButton>
          ) : null}
        </div>
      ) : null}

      {/* Search, Filter & View Controls */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#242429] bg-[#161619] px-5 py-2.5">
        <div className="relative min-w-[220px] flex-1 max-w-sm">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[#9898A0]" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="Search 3D scenes, slugs, or notes..."
            className="h-[32px] w-full rounded-[4px] border border-[#242429] bg-[#111113] pr-3 pl-8 text-label text-[#EDEDEC] outline-none focus:border-[#F2542D]"
          />
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-1">
            {(["ALL", "WIP", "QA_GATE", "APPROVED"] as const).map((tab) => (
              <GhostButton key={tab} active={filter === tab} onClick={() => setFilter(tab)}>
                {tab}
              </GhostButton>
            ))}
          </div>
          <div className="flex items-center overflow-hidden rounded-[4px] border border-[#242429] bg-[#111113]">
            <button
              type="button"
              onClick={() => setViewMode("grid")}
              aria-label="Grid View"
              className={`p-1.5 ${viewMode === "grid" ? "bg-[#1E1E22] text-[#EDEDEC]" : "text-[#9898A0]"}`}
            >
              <LayoutGrid className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => setViewMode("list")}
              aria-label="List View"
              className={`p-1.5 ${viewMode === "list" ? "bg-[#1E1E22] text-[#EDEDEC]" : "text-[#9898A0]"}`}
            >
              <List className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      {/* Scene Files Area */}
      <div className="flex-1 overflow-y-auto">
        <SectionHeader
          title={`3D Studio Files (${filteredScenes.length} of ${scenes.length})`}
          right={
            <span className="font-telemetry text-caption text-[#9898A0]">
              Click any file to open in 3D Studio IDE
            </span>
          }
        />

        {scenes.length === 0 ? (
          <div className="flex flex-col items-center justify-center px-6 py-16 text-center">
            <Box className="h-8 w-8 text-[#9898A0]" />
            <div className="mt-3 text-[14px] font-medium text-[#EDEDEC]">
              {isDemoSandbox
                ? "Belum ada scene 3D pada organisasi sandbox ini"
                : "Belum ada scene 3D di workspace ini"}
            </div>
            <p className="mt-1 max-w-md text-label text-[#9898A0]">
              {isDemoSandbox
                ? "Buat scene baru untuk mengisi katalog sandbox, atau ganti organisasi di sidebar."
                : "Buat scene pertama Anda, atau muat ulang data dari sync-server jika katalog seharusnya sudah berisi scene."}
            </p>
            <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
              {!isDemoSandbox ? (
                <GhostButton disabled={reloading} onClick={() => void handleReload()}>
                  <RefreshCw className="h-3.5 w-3.5" />
                  {reloading ? "Memuat..." : "Muat Ulang dari Server"}
                </GhostButton>
              ) : null}
              <PrimaryButton onClick={() => navigateTo("/dashboard/new-scene")}>
                <Plus className="h-3.5 w-3.5" />
                New 3D Scene
              </PrimaryButton>
            </div>
            {!isDemoSandbox && connectionMode !== "LIVE_BACKEND" ? (
              <p className="mt-3 font-telemetry text-label text-[#FBBF24]">
                Sesi live tidak aktif — katalog belum dapat dimuat dari server.
              </p>
            ) : null}
          </div>
        ) : filteredScenes.length === 0 ? (
          <div className="flex flex-col items-center justify-center px-6 py-16 text-center">
            <Box className="h-8 w-8 text-[#9898A0]" />
            <div className="mt-3 text-[14px] font-medium text-[#EDEDEC]">
              Tidak ada scene yang cocok dengan filter Anda
            </div>
            <p className="mt-1 text-label text-[#9898A0]">
              Coba ubah kata kunci pencarian atau buat scene 3D baru.
            </p>
            <div className="mt-4 flex items-center gap-2">
              <GhostButton
                onClick={() => {
                  setSearchQuery("");
                  setFilter("ALL");
                }}
              >
                Reset Filter
              </GhostButton>
              <PrimaryButton onClick={() => navigateTo("/dashboard/new-scene")}>
                <Plus className="h-3.5 w-3.5" />
                New 3D Scene
              </PrimaryButton>
            </div>
          </div>
        ) : viewMode === "grid" ? (
          <div className="grid grid-cols-1 gap-3 p-4 md:grid-cols-2 xl:grid-cols-3">
            {filteredScenes.map((scene) => {
              const status = sceneStatuses[scene.id] ?? "WIP";
              return (
                <div
                  key={scene.id}
                  className="group flex flex-col justify-between overflow-hidden rounded-[6px] border border-[#242429] bg-[#161619] transition-colors hover:bg-[#1E1E22]"
                >
                  {/* Clickable Figma-like 3D Scene Preview Thumbnail */}
                  <button
                    type="button"
                    onClick={() => openSceneInStudio(scene.id)}
                    className="relative flex h-[136px] w-full flex-col justify-between overflow-hidden border-b border-[#242429] bg-[#111113] p-3.5 text-left"
                  >
                    {/* Subtle Architectural Blueprint Grid */}
                    <div
                      aria-hidden="true"
                      className="pointer-events-none absolute inset-0 opacity-20"
                      style={{
                        backgroundImage:
                          "linear-gradient(to right, #242429 1px, transparent 1px), linear-gradient(to bottom, #242429 1px, transparent 1px)",
                        backgroundSize: "24px 24px",
                      }}
                    />
                    <div className="relative z-10 flex items-center justify-between">
                      <span className="rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2 py-0.5 font-telemetry text-caption text-[#9898A0]">
                        {scene.slug}
                      </span>
                      <StatusDot tone={statusTone(status)} label={status} />
                    </div>

                    <div className="relative z-10 flex items-end justify-between">
                      <div className="flex items-center gap-2">
                        <span className="flex h-8 w-8 items-center justify-center rounded-[4px] border border-[#323238] bg-[#161619] text-[#F2542D]">
                          <Box className="h-4 w-4" />
                        </span>
                        <div className="font-telemetry text-caption text-[#9898A0]">
                          <div>{scene.budget.max_poly_budget.toLocaleString()} tris max</div>
                          <div>{scene.budget.max_vram_mb} MB VRAM</div>
                        </div>
                      </div>
                      <span className="inline-flex items-center gap-1 rounded-[4px] bg-[#F2542D] px-2 py-1 font-telemetry text-caption font-medium text-[#111113] opacity-90 transition-opacity group-hover:opacity-100">
                        Open Studio
                        <ArrowUpRight className="h-3 w-3" />
                      </span>
                    </div>
                  </button>

                  {/* Card Details & Direct Actions */}
                  <div className="flex flex-1 flex-col justify-between p-4">
                    <div>
                      <div className="flex items-start justify-between gap-2">
                        <button
                          type="button"
                          onClick={() => openSceneInStudio(scene.id)}
                          className="text-left text-[14px] font-semibold text-[#EDEDEC] hover:text-[#F2542D]"
                        >
                          {scene.name}
                        </button>
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            disabled={duplicatingId !== null || deletingId !== null}
                            onClick={() => void handleDuplicateScene(scene)}
                            title={
                              duplicatingId === scene.id
                                ? "Menduplikasi di server..."
                                : "Duplicate Scene"
                            }
                            className="rounded-[4px] p-1 text-[#9898A0] hover:bg-[#111113] hover:text-[#EDEDEC] disabled:cursor-not-allowed disabled:opacity-40"
                          >
                            <Copy className="h-3.5 w-3.5" />
                          </button>
                          <button
                            type="button"
                            disabled={deletingId !== null || duplicatingId !== null}
                            onClick={() => void handleDeleteScene(scene)}
                            title={deletingId === scene.id ? "Menghapus di server..." : "Delete Scene"}
                            className="rounded-[4px] p-1 text-[#9898A0] hover:bg-[#111113] hover:text-[#F87171] disabled:cursor-not-allowed disabled:opacity-40"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      </div>
                      <p className="mt-1 text-label text-[#9898A0]">{scene.description}</p>
                    </div>

                    <div className="mt-4 border-t border-[#242429] pt-3">
                      <div className="flex items-center justify-between font-telemetry text-caption text-[#9898A0]">
                        <span>Draws &le; {scene.budget.max_draw_calls}</span>
                        <span>Tex &le; {scene.budget.max_texture_res}px</span>
                      </div>
                      <div className="mt-3 flex flex-wrap gap-1.5">
                        <PrimaryButton
                          className="flex-1"
                          onClick={() => openSceneInStudio(scene.id)}
                        >
                          Open 3D Studio
                        </PrimaryButton>
                        <GhostButton
                          onClick={() => openSceneInStudio(scene.id, "branches")}
                          title="Branch Lineage DAG"
                        >
                          <GitBranch className="h-3.5 w-3.5" />
                        </GhostButton>
                        <GhostButton
                          onClick={() => openSceneInStudio(scene.id, "merge")}
                          title="3-Way Merge"
                        >
                          <GitMerge className="h-3.5 w-3.5" />
                        </GhostButton>
                        <GhostButton
                          onClick={() => openSceneInStudio(scene.id, "release")}
                          title="6-Gate Release"
                        >
                          <ShieldCheck className="h-3.5 w-3.5" />
                        </GhostButton>
                      </div>
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <div className="divide-y divide-[#242429] bg-[#161619]">
            {filteredScenes.map((scene) => {
              const status = sceneStatuses[scene.id] ?? "WIP";
              return (
                <div
                  key={scene.id}
                  className="flex flex-wrap items-center justify-between gap-3 px-5 py-3 hover:bg-[#1E1E22]"
                >
                  <button
                    type="button"
                    onClick={() => openSceneInStudio(scene.id)}
                    className="flex min-w-0 flex-1 items-center gap-3 text-left"
                  >
                    <Box className="h-4 w-4 shrink-0 text-[#F2542D]" />
                    <div className="min-w-0">
                      <div className="truncate text-body font-semibold text-[#EDEDEC]">
                        {scene.name}
                      </div>
                      <div className="truncate font-telemetry text-label text-[#9898A0]">
                        {scene.slug} &bull; {scene.budget.max_poly_budget.toLocaleString()} tris &bull;{" "}
                        {scene.budget.max_vram_mb} MB VRAM
                      </div>
                    </div>
                  </button>
                  <div className="flex items-center gap-2">
                    <StatusDot tone={statusTone(status)} label={status} />
                    <PrimaryButton onClick={() => openSceneInStudio(scene.id)}>
                      Open Studio
                    </PrimaryButton>
                    <GhostButton onClick={() => openSceneInStudio(scene.id, "branches")}>
                      Branches
                    </GhostButton>
                    <GhostButton onClick={() => openSceneInStudio(scene.id, "release")}>
                      Release
                    </GhostButton>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
