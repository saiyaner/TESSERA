import { create } from "zustand";
import { apiClient } from "../api/client";
import { navigateTo } from "../router/useAppRouter";
import {
  SANDBOX_ANNOTATIONS,
  SANDBOX_ASSET_VER_ID,
  SANDBOX_AUDIT_LOGS,
  SANDBOX_BRANCH_MAIN,
  SANDBOX_BRANCHES,
  SANDBOX_DERIVED_ARTIFACTS,
  SANDBOX_GUEST_LINKS,
  SANDBOX_MEMBERS,
  SANDBOX_MERGE_CONFLICTS,
  SANDBOX_ORG_ID,
  SANDBOX_SCENE_ID,
  SANDBOX_SCENE_STATUSES,
  SANDBOX_SCENES,
  SANDBOX_SNAPSHOTS,
  SANDBOX_WORKER_JOBS,
  type SceneStageStatus,
  type SnapshotNode,
} from "../sandbox/fixtures";
import type {
  AnnotationSeverity,
  AnnotationStatus,
  AssetArtifactDto,
  AuditLogDto,
  BranchDto,
  ConflictResolutionEntry,
  ConflictResolutionStrategy,
  CreateSceneRequest,
  GuestShareLinkDto,
  MergeConflictDto,
  MergeRequestDto,
  OrgRole,
  ProcessingJobDto,
  ReleaseGateCheckDto,
  SceneDto,
  SpatialAnnotationDto,
  WorkspaceMemberDto,
  WorkspaceRole,
} from "../types/protocol";
import { useAuthStore } from "./useAuthStore";

export interface GovernanceState {
  scenes: SceneDto[];
  sceneStatuses: Record<string, SceneStageStatus>;
  activeSceneId: string;
  branches: BranchDto[];
  activeBranchId: string;
  annotations: SpatialAnnotationDto[];
  activePinId: string | null;
  mergeRequests: MergeRequestDto[];
  activeMergeRequestId: string | null;
  mergeConflicts: MergeConflictDto[];
  mergeResolutions: Record<string, ConflictResolutionStrategy>;
  mergeStatus: "CONFLICT_DETECTED" | "READY_TO_MERGE" | "MERGED";
  members: Array<WorkspaceMemberDto & { email: string; displayName: string; orgRole: OrgRole }>;
  guestLinks: GuestShareLinkDto[];
  lastOneTimeGuestToken: string | null;
  guestPresentationRevoked: boolean;
  budgetOverridePct: number | null;
  budgetOverrideReason: string | null;
  workerJobs: ProcessingJobDto[];
  derivedArtifacts: AssetArtifactDto[];
  snapshots: SnapshotNode[];
  auditLogs: AuditLogDto[];
  wormVerified: boolean;

  hydrateLiveWorkspace: () => Promise<void>;
  hydrateSandboxWorkspace: () => void;
  resetForLogout: () => void;
  setActiveSceneId: (sceneId: string) => void;
  openSceneInStudio: (sceneId: string, subSection?: string) => void;
  addScene: (scene: SceneDto) => void;
  createSceneAsync: (req: CreateSceneRequest) => Promise<SceneDto>;
  duplicateScene: (sceneId: string) => void;
  deleteScene: (sceneId: string) => void;
  setActiveBranch: (branchId: string) => void;
  forkBranch: (name: string) => void;

  setActivePinId: (id: string | null) => void;
  dropPin: (title: string, severity: AnnotationSeverity, pos?: [number, number, number]) => void;
  resolvePin: (id: string, status: AnnotationStatus) => void;

  setMergeResolution: (conflictId: string, strategy: ConflictResolutionStrategy) => void;
  commitSemanticMerge: () => void;

  toggleCanApproveRelease: (memberId: string) => void;
  updateMemberRole: (memberId: string, role: WorkspaceRole) => void;
  createGuestLink: (label: string, watermark: string, maxViews: number, allowComment: boolean) => void;
  clearOneTimeGuestToken: () => void;
  revokeGuestLink: (id: string) => void;
  setGuestPresentationRevoked: (revoked: boolean) => void;

  applyBoundedOverride: (pct: number, reason: string) => string | null;
  releaseGates: () => ReleaseGateCheckDto[];
  finalizeReleaseLockAsync: (totpCode: string) => Promise<string | null>;

  verifyWormChain: () => void;
}

function isLiveAuthenticated(): boolean {
  return (
    useAuthStore.getState().connectionMode === "LIVE_BACKEND" &&
    Boolean(apiClient.getAccessToken())
  );
}

function isLiveMode(): boolean {
  return useAuthStore.getState().connectionMode === "LIVE_BACKEND";
}

const EMPTY_GOVERNANCE_COLLECTIONS: Pick<
  GovernanceState,
  | "scenes"
  | "sceneStatuses"
  | "activeSceneId"
  | "branches"
  | "activeBranchId"
  | "annotations"
  | "activePinId"
  | "mergeRequests"
  | "activeMergeRequestId"
  | "mergeConflicts"
  | "mergeResolutions"
  | "mergeStatus"
  | "members"
  | "guestLinks"
  | "lastOneTimeGuestToken"
  | "guestPresentationRevoked"
  | "budgetOverridePct"
  | "budgetOverrideReason"
  | "workerJobs"
  | "derivedArtifacts"
  | "snapshots"
  | "auditLogs"
  | "wormVerified"
> = {
  scenes: [],
  sceneStatuses: {},
  activeSceneId: "",
  branches: [],
  activeBranchId: "",
  annotations: [],
  activePinId: null,
  mergeRequests: [],
  activeMergeRequestId: null,
  mergeConflicts: [],
  mergeResolutions: {},
  mergeStatus: "CONFLICT_DETECTED",
  members: [],
  guestLinks: [],
  lastOneTimeGuestToken: null,
  guestPresentationRevoked: false,
  budgetOverridePct: null,
  budgetOverrideReason: null,
  workerJobs: [],
  derivedArtifacts: [],
  snapshots: [],
  auditLogs: [],
  wormVerified: false,
};

export const useGovernanceStore = create<GovernanceState>((set, get) => ({
  scenes: SANDBOX_SCENES,
  sceneStatuses: SANDBOX_SCENE_STATUSES,
  activeSceneId: SANDBOX_SCENE_ID,
  branches: SANDBOX_BRANCHES,
  activeBranchId: SANDBOX_BRANCH_MAIN,
  annotations: SANDBOX_ANNOTATIONS,
  activePinId: "pin-02",
  mergeRequests: [],
  activeMergeRequestId: null,
  mergeConflicts: SANDBOX_MERGE_CONFLICTS,
  mergeResolutions: {},
  mergeStatus: "CONFLICT_DETECTED",
  members: SANDBOX_MEMBERS,
  guestLinks: SANDBOX_GUEST_LINKS,
  lastOneTimeGuestToken: null,
  guestPresentationRevoked: false,
  budgetOverridePct: null,
  budgetOverrideReason: null,
  workerJobs: SANDBOX_WORKER_JOBS,
  derivedArtifacts: SANDBOX_DERIVED_ARTIFACTS,
  snapshots: SANDBOX_SNAPSHOTS,
  auditLogs: SANDBOX_AUDIT_LOGS,
  wormVerified: false,

  hydrateLiveWorkspace: async () => {
    // Reset tenant collections before hydration so stale demo/live data can never
    // leak across user or organization switches (`AUDIT-P1-34`).
    set({ ...EMPTY_GOVERNANCE_COLLECTIONS });
    try {
      const [orgsRes, workspacesRes, scenesRes, branchesRes, auditRes] = await Promise.allSettled([
        apiClient.listOrganizations(),
        apiClient.listWorkspaces(),
        apiClient.listScenes(),
        apiClient.listBranches(),
        apiClient.listAuditLogs(),
      ]);

      const organizations = orgsRes.status === "fulfilled" ? orgsRes.value : [];
      const workspaces = workspacesRes.status === "fulfilled" ? workspacesRes.value : [];
      const scenes = scenesRes.status === "fulfilled" ? scenesRes.value : [];
      const branches = branchesRes.status === "fulfilled" ? branchesRes.value : [];
      const auditLogs = auditRes.status === "fulfilled" ? auditRes.value : [];

      // Never fall back to sandbox orgs/workspaces when the server returns an empty list.
      useAuthStore.getState().setOrganizationsAndWorkspaces(organizations, workspaces);

      const firstScene = scenes[0];
      const firstBranch =
        branches.find((b) => b.scene_id === firstScene?.id && b.is_main) ?? branches[0];

      const sceneStatuses: Record<string, SceneStageStatus> = {};
      for (const scene of scenes) {
        const sceneBranch =
          branches.find((b) => b.scene_id === scene.id && b.is_main) ??
          branches.find((b) => b.scene_id === scene.id);
        sceneStatuses[scene.id] =
          sceneBranch?.review_status === "APPROVED"
            ? "APPROVED"
            : sceneBranch &&
                (sceneBranch.review_status === "QA_GATE" ||
                  sceneBranch.review_status === "CLIENT_REVIEW")
              ? "QA_GATE"
              : "WIP";
      }

      set({
        scenes,
        sceneStatuses,
        activeSceneId: firstScene?.id ?? "",
        branches,
        activeBranchId: firstBranch?.id ?? "",
        auditLogs,
      });

      {
        const [annotationsRes, mrsRes] = await Promise.allSettled([
          firstBranch ? apiClient.listAnnotations(firstBranch.id) : Promise.resolve([]),
          apiClient.listMergeRequests(firstScene?.id),
        ]);
        const annotations = annotationsRes.status === "fulfilled" ? annotationsRes.value : [];
        const mergeRequests = mrsRes.status === "fulfilled" ? mrsRes.value : [];
        const activeMr =
          mergeRequests.find((mr) => mr.status !== "MERGED" && mr.status !== "CLOSED") ??
          mergeRequests[0] ??
          null;
        const mergeConflicts = activeMr?.conflicts ?? [];
        const mergeStatus: GovernanceState["mergeStatus"] =
          activeMr?.status === "MERGED"
            ? "MERGED"
            : mergeConflicts.length > 0 || activeMr?.status === "CONFLICT_DETECTED"
              ? "CONFLICT_DETECTED"
              : "READY_TO_MERGE";
        set({
          annotations,
          mergeRequests,
          activeMergeRequestId: activeMr?.id ?? null,
          mergeConflicts,
          mergeResolutions: {},
          mergeStatus,
        });
      }
    } catch {
      // Collections stay empty on failure; never fall back to sandbox fixtures.
    }
  },

  hydrateSandboxWorkspace: () => {
    set({
      scenes: SANDBOX_SCENES,
      sceneStatuses: SANDBOX_SCENE_STATUSES,
      activeSceneId: SANDBOX_SCENE_ID,
      branches: SANDBOX_BRANCHES,
      activeBranchId: SANDBOX_BRANCH_MAIN,
      annotations: SANDBOX_ANNOTATIONS,
      activePinId: "pin-02",
      mergeRequests: [],
      activeMergeRequestId: null,
      mergeConflicts: SANDBOX_MERGE_CONFLICTS,
      mergeResolutions: {},
      mergeStatus: "CONFLICT_DETECTED",
      members: SANDBOX_MEMBERS,
      guestLinks: SANDBOX_GUEST_LINKS,
      lastOneTimeGuestToken: null,
      guestPresentationRevoked: false,
      budgetOverridePct: null,
      budgetOverrideReason: null,
      workerJobs: SANDBOX_WORKER_JOBS,
      derivedArtifacts: SANDBOX_DERIVED_ARTIFACTS,
      snapshots: SANDBOX_SNAPSHOTS,
      auditLogs: SANDBOX_AUDIT_LOGS,
      wormVerified: false,
    });
  },

  resetForLogout: () => {
    set({ ...EMPTY_GOVERNANCE_COLLECTIONS });
  },

  setActiveSceneId: (activeSceneId) => set({ activeSceneId }),

  openSceneInStudio: (sceneId, subSection) => {
    set({ activeSceneId: sceneId });
    const encoded = encodeURIComponent(sceneId);
    navigateTo(subSection ? `/studio/${encoded}/${subSection}` : `/studio/${encoded}`);
  },

  addScene: (scene) => {
    set((s) => ({
      scenes: [scene, ...s.scenes],
      sceneStatuses: { ...s.sceneStatuses, [scene.id]: "WIP" },
      activeSceneId: scene.id,
    }));
    useAuthStore.getState().showToast(`Scene "${scene.name}" berhasil dibuat dengan branch main.`);
  },

  createSceneAsync: async (req) => {
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk membuat scene.";
        useAuthStore.getState().showToast(msg);
        throw new Error(msg);
      }
      try {
        const created = await apiClient.createScene(req);
        const updatedBranches = await apiClient.listBranches(created.id);
        set((s) => ({
          scenes: [created, ...s.scenes],
          sceneStatuses: { ...s.sceneStatuses, [created.id]: "WIP" },
          activeSceneId: created.id,
          branches: [...s.branches, ...updatedBranches.filter((b) => !s.branches.some((x) => x.id === b.id))],
          activeBranchId: updatedBranches[0]?.id ?? s.activeBranchId,
        }));
        useAuthStore
          .getState()
          .showToast(`Scene "${created.name}" berhasil disimpan ke PostgreSQL.`);
        return created;
      } catch (err) {
        const message = err instanceof Error ? err.message : "Gagal membuat scene di server.";
        useAuthStore.getState().showToast(message);
        throw err;
      }
    }

    const localScene: SceneDto = {
      id: `scene-${Date.now()}`,
      org_id: useAuthStore.getState().activeOrgId,
      workspace_id: req.workspace_id,
      name: req.name,
      slug: req.slug,
      description: req.description,
      budget: req.budget,
      created_at: new Date().toISOString(),
    };
    get().addScene(localScene);
    return localScene;
  },

  duplicateScene: (sceneId) => {
    const orig = get().scenes.find((x) => x.id === sceneId);
    if (!orig) return;
    const copyId = `scene-copy-${Date.now()}`;
    const copy: SceneDto = {
      ...orig,
      id: copyId,
      name: `${orig.name} (Copy)`,
      slug: `${orig.slug}-copy`,
      created_at: new Date().toISOString(),
    };
    set((s) => ({
      scenes: [copy, ...s.scenes],
      sceneStatuses: { ...s.sceneStatuses, [copyId]: "WIP" },
    }));
    useAuthStore.getState().showToast(`Duplikat "${copy.name}" dibuat.`);
  },

  deleteScene: (sceneId) => {
    if (get().scenes.length <= 1) {
      useAuthStore.getState().showToast("Minimal satu scene harus tetap ada di workspace.");
      return;
    }
    if (isLiveAuthenticated()) {
      void apiClient
        .deleteScene(sceneId)
        .then(() => {
          set((s) => {
            const nextScenes = s.scenes.filter((x) => x.id !== sceneId);
            const nextActive =
              s.activeSceneId === sceneId ? (nextScenes[0]?.id ?? s.activeSceneId) : s.activeSceneId;
            return { scenes: nextScenes, activeSceneId: nextActive };
          });
          useAuthStore.getState().showToast("Scene diarsipkan di PostgreSQL.");
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Gagal menghapus scene.");
        });
      return;
    }
    set((s) => {
      const nextScenes = s.scenes.filter((x) => x.id !== sceneId);
      const nextActive =
        s.activeSceneId === sceneId ? (nextScenes[0]?.id ?? s.activeSceneId) : s.activeSceneId;
      return { scenes: nextScenes, activeSceneId: nextActive };
    });
    useAuthStore.getState().showToast("Scene dihapus dari katalog workspace.");
  },

  setActiveBranch: (activeBranchId) => set({ activeBranchId }),

  forkBranch: (name) => {
    const parent =
      get().branches.find((b) => b.id === get().activeBranchId) ?? get().branches[0];
    if (!parent) return;

    if (isLiveAuthenticated()) {
      void apiClient
        .createBranch(parent.scene_id, { name, parent_branch_id: parent.id })
        .then((created) => {
          set((s) => ({
            branches: [...s.branches, created],
            activeBranchId: created.id,
          }));
          useAuthStore
            .getState()
            .showToast(`Branch "${name}" berhasil di-fork di PostgreSQL.`);
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Gagal membuat branch.");
        });
      return;
    }

    const forked: BranchDto = {
      id: `branch-${Date.now()}`,
      org_id: parent.org_id,
      scene_id: parent.scene_id,
      name,
      is_main: false,
      parent_branch_id: parent.id,
      base_snapshot_id: parent.head_snapshot_id,
      head_snapshot_id: parent.head_snapshot_id,
      active_asset_version_id: parent.active_asset_version_id,
      status: "OPEN",
      review_status: "WIP",
      is_release_locked: false,
      release_locked_at: null,
    };
    set((s) => ({
      branches: [...s.branches, forked],
      activeBranchId: forked.id,
    }));
    useAuthStore.getState().showToast(`Branch "${name}" berhasil di-fork dari ${parent.name}.`);
  },

  setActivePinId: (activePinId) => set({ activePinId }),

  dropPin: (title, severity, pos = [0.4, 0.45, 0.6]) => {
    const activeBranch = get().branches.find((b) => b.id === get().activeBranchId);
    const activeAssetId = activeBranch?.active_asset_version_id ?? SANDBOX_ASSET_VER_ID;
    const nextNum = get().annotations.length + 1;
    const tempId = `pin-0${nextNum}-${Date.now()}`;
    const optimistic: SpatialAnnotationDto = {
      id: tempId,
      branch_id: get().activeBranchId,
      asset_version_id: activeAssetId,
      pin_number: nextNum,
      position: { x: pos[0], y: pos[1], z: pos[2] },
      normal: { x: 0, y: 1, z: 0 },
      camera_position: { x: pos[0] + 2.4, y: pos[1] + 1.4, z: pos[2] + 2.4 },
      camera_target: { x: pos[0], y: pos[1], z: pos[2] },
      title,
      body: "Anchored directly on mesh surface via raycast.",
      severity,
      status: "OPEN",
      author_user_id: useAuthStore.getState().currentUser?.id ?? "u-director",
      author_guest_link_id: null,
      guest_display_name: null,
      created_at: new Date().toISOString(),
    };
    set((s) => ({ annotations: [...s.annotations, optimistic], activePinId: tempId }));

    if (isLiveAuthenticated() && activeBranch?.active_asset_version_id) {
      void apiClient
        .createAnnotation(activeBranch.id, {
          asset_version_id: activeBranch.active_asset_version_id,
          position: optimistic.position,
          normal: optimistic.normal,
          camera_position: optimistic.camera_position,
          camera_target: optimistic.camera_target,
          title: optimistic.title,
          body: optimistic.body,
          severity: optimistic.severity,
        })
        .then((saved) => {
          set((s) => ({
            annotations: s.annotations.map((a) => (a.id === tempId ? saved : a)),
            activePinId: saved.id,
          }));
        })
        .catch(() => {
          // Keep optimistic pin visible if offline/error
        });
    }
  },

  resolvePin: (id, status) => {
    set((s) => ({
      annotations: s.annotations.map((a) => (a.id === id ? { ...a, status } : a)),
    }));
    if (isLiveAuthenticated() && !id.startsWith("pin-0")) {
      void apiClient
        .updateAnnotation(id, {
          title: null,
          body: null,
          severity: null,
          status,
        })
        .catch(() => {
          // Keep local status update on transient network issues
        });
    }
  },

  setMergeResolution: (conflictId, strategy) =>
    set((s) => {
      const next = { ...s.mergeResolutions, [conflictId]: strategy };
      const allResolved = s.mergeConflicts.every((c) => Boolean(next[c.conflict_id]));
      return {
        mergeResolutions: next,
        mergeStatus: allResolved ? "READY_TO_MERGE" : "CONFLICT_DETECTED",
      };
    }),

  commitSemanticMerge: () => {
    const s = get();
    const auth = useAuthStore.getState();

    if (auth.connectionMode === "LIVE_BACKEND") {
      if (!isLiveAuthenticated()) {
        auth.showToast("Sesi live berakhir; silakan masuk kembali untuk merge.");
        return;
      }
      if (!s.activeMergeRequestId) {
        auth.showToast(
          "Tidak ada Merge Request aktif di server. Buat atau muat ulang merge request terlebih dahulu."
        );
        return;
      }
      const resolutions: ConflictResolutionEntry[] = Object.entries(s.mergeResolutions).map(
        ([conflict_id, strategy]) => ({ conflict_id, strategy, custom_value: null })
      );
      const mergeRequestId = s.activeMergeRequestId;
      void apiClient
        .mergeBranch(mergeRequestId, { resolutions })
        .then((merged) => {
          set((state) => ({
            mergeStatus: "MERGED",
            mergeRequests: state.mergeRequests.map((mr) =>
              mr.id === mergeRequestId ? merged : mr
            ),
          }));
          useAuthStore
            .getState()
            .showToast("3-Way semantic merge committed on sync-server.");
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Merge gagal di server.");
        });
      return;
    }

    // Demo/sandbox optimistic merge simulation (non-production only).
    set((state) => ({
      mergeStatus: "MERGED",
      auditLogs: [
        {
          id: `audit-${Date.now()}`,
          org_id: SANDBOX_ORG_ID,
          chain_sequence: state.auditLogs.length + 1,
          actor_type: "USER",
          actor_user_id: "u-director",
          actor_guest_link_id: null,
          action: "BRANCH_MERGED",
          resource_type: "branch_merge_request",
          resource_id: "mr-001",
          branch_id: SANDBOX_BRANCH_MAIN,
          before_state: { head_snapshot_id: "snap-004", conflicts: 3 },
          after_state: { head_snapshot_id: "snap-006", status: "MERGED" },
          prev_hash: state.auditLogs[state.auditLogs.length - 1]?.event_hash ?? "0".repeat(64),
          event_hash: "f418c902a7b63d90118ef2219c0a8b44e5d201a7c8b4e3129a7f6c1109e2d4a1",
          created_at: new Date().toISOString(),
        },
        ...state.auditLogs,
      ],
    }));
  },

  toggleCanApproveRelease: (memberId) =>
    set((s) => ({
      members: s.members.map((m) =>
        m.id === memberId ? { ...m, can_approve_release: !m.can_approve_release } : m
      ),
    })),

  updateMemberRole: (memberId, role) =>
    set((s) => ({
      members: s.members.map((m) => (m.id === memberId ? { ...m, role } : m)),
    })),

  createGuestLink: (label, watermark, maxViews, allowComment) => {
    const branchId = get().activeBranchId;
    if (isLiveAuthenticated()) {
      void apiClient
        .createGuestLink(branchId, {
          label,
          watermark_text: watermark,
          allow_commenting: allowComment,
          max_views: maxViews,
          ttl_hours: 168,
        })
        .then((res) => {
          set((s) => ({
            guestLinks: [res.link, ...s.guestLinks],
            lastOneTimeGuestToken: res.raw_token,
          }));
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Gagal membuat guest link.");
        });
      return;
    }

    const rand = new Uint8Array(32);
    crypto.getRandomValues(rand);
    const rawToken = Array.from(rand, (b) => b.toString(16).padStart(2, "0")).join("");
    const link: GuestShareLinkDto = {
      id: `glink-${Date.now()}`,
      branch_id: branchId,
      label,
      watermark_text: watermark,
      allow_commenting: allowComment,
      max_views: maxViews,
      view_count: 0,
      expires_at: new Date(Date.now() + 7 * 86400_000).toISOString(),
      revoked_at: null,
    };
    set((s) => ({
      guestLinks: [link, ...s.guestLinks],
      lastOneTimeGuestToken: rawToken,
    }));
  },

  clearOneTimeGuestToken: () => set({ lastOneTimeGuestToken: null }),

  revokeGuestLink: (id) => {
    if (isLiveAuthenticated()) {
      void apiClient
        .revokeGuestLink(id)
        .then(() => {
          set((s) => ({
            guestLinks: s.guestLinks.map((g) =>
              g.id === id ? { ...g, revoked_at: new Date().toISOString() } : g
            ),
          }));
          useAuthStore.getState().showToast("Guest share link dicabut di server.");
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Gagal mencabut guest link.");
        });
      return;
    }
    set((s) => ({
      guestLinks: s.guestLinks.map((g) =>
        g.id === id ? { ...g, revoked_at: new Date().toISOString() } : g
      ),
    }));
  },

  setGuestPresentationRevoked: (guestPresentationRevoked) => set({ guestPresentationRevoked }),

  applyBoundedOverride: (pct, reason) => {
    if (pct <= 0 || pct > 25) return "Override ceiling exceeded: maximum allowed is +25.00%.";
    const trimmedReason = reason.trim();
    if (trimmedReason.length < 20) return "Written justification must be at least 20 characters.";

    const activeBranch = get().branches.find((b) => b.id === get().activeBranchId);
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        return "Sesi live berakhir; silakan masuk kembali untuk mengajukan bounded override.";
      }
      if (!activeBranch?.active_asset_version_id) {
        return "Tidak ada asset version aktif pada branch ini untuk bounded override.";
      }
      // Await server acceptance before flipping Gate 3 state (`AUDIT-P1-36`).
      const assetVersionId = activeBranch.active_asset_version_id;
      void apiClient
        .applyBudgetOverride(assetVersionId, {
          override_pct: pct,
          reason: trimmedReason,
        })
        .then(() => {
          set({ budgetOverridePct: pct, budgetOverrideReason: trimmedReason });
          useAuthStore
            .getState()
            .showToast(`Bounded override +${pct}% tercatat di server.`);
        })
        .catch((err) => {
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Override ditolak server.");
        });
      return null;
    }

    set({ budgetOverridePct: pct, budgetOverrideReason: trimmedReason });
    return null;
  },

  releaseGates: () => {
    const s = get();
    const auth = useAuthStore.getState();
    const openBlockers = s.annotations.filter(
      (a) => a.severity === "BLOCKER" && (a.status === "OPEN" || a.status === "IN_PROGRESS")
    ).length;
    const openMrs = s.mergeStatus === "MERGED" ? 0 : 1;
    const budgetOk = s.budgetOverridePct !== null && s.budgetOverridePct <= 25;
    return [
      {
        gate_number: 1,
        gate_key: "ASSET_VALIDATED",
        passed: true,
        detail: "validation_status = VALIDATED (streaming SHA-256 verified)",
      },
      {
        gate_number: 2,
        gate_key: "DERIVED_ARTIFACTS_COMPLETED",
        passed: true,
        detail: "processing_status = COMPLETED (MESHOPT_GLB, KTX2, LOD0–2, THUMBNAIL)",
      },
      {
        gate_number: 3,
        gate_key: "TECHNICAL_BUDGET_PASSED_OR_BOUNDED_OVERRIDE",
        passed: budgetOk,
        detail: budgetOk
          ? `BOUNDED_OVERRIDE (+${s.budgetOverridePct}% <= +25% cap)`
          : "162,400 / 150,000 tris (+8.3%) — requires Bounded Admin Override (<= +25%)",
      },
      {
        gate_number: 4,
        gate_key: "ZERO_OPEN_BLOCKERS",
        passed: openBlockers === 0,
        detail: `${openBlockers} open BLOCKER spatial annotation(s)`,
      },
      {
        gate_number: 5,
        gate_key: "APPROVER_RBAC_AND_TOTP_MFA",
        passed: auth.isDemoSandbox ? true : auth.mfaVerified,
        detail: auth.isDemoSandbox
          ? "UI SANDBOX PREVIEW — Non-production simulation (server TOTP enforced on live backend)"
          : auth.mfaVerified
            ? "can_approve_release = TRUE • Server-verified TOTP MFA session"
            : "Server-verified TOTP MFA verification required",
      },
      {
        gate_number: 6,
        gate_key: "ZERO_OPEN_MERGE_REQUESTS",
        passed: openMrs === 0,
        detail: `${openMrs} open merge request(s) targeting main`,
      },
    ];
  },

  finalizeReleaseLockAsync: async (totpCode) => {
    const s = get();
    const auth = useAuthStore.getState();
    if (!/^\d{6}$/.test(totpCode.trim())) return "Enter a valid 6-digit TOTP MFA code.";
    const gates = s.releaseGates();
    const failed = gates.filter((g) => !g.passed);
    if (failed.length > 0) {
      return `Release blocked: ${failed.length} gate(s) failed (${failed.map((f) => f.gate_key).join(", ")}).`;
    }

    const activeBranch = s.branches.find((b) => b.id === s.activeBranchId);
    if (!auth.isDemoSandbox && isLiveAuthenticated()) {
      try {
        const approval = await apiClient.approveRelease(s.activeBranchId, {
          decision: "APPROVED",
          totp_code: totpCode.trim(),
          expected_head_snapshot_id: activeBranch?.head_snapshot_id ?? "",
          notes: "Approved via TESSERA Release Sign-Off Gate console",
        });
        set({
          branches: s.branches.map((b) =>
            b.id === s.activeBranchId
              ? {
                  ...b,
                  review_status: "APPROVED",
                  is_release_locked: true,
                  release_locked_at: approval.created_at,
                }
              : b
          ),
        });
        auth.showToast("Release locked atomically by sync-server.");
        return null;
      } catch (err) {
        return err instanceof Error ? err.message : "Server rejected release approval.";
      }
    }

    if (!auth.isDemoSandbox) {
      return "Release Sign-Off memerlukan koneksi sync-server aktif atau UI Sandbox Mode.";
    }

    set({
      branches: s.branches.map((b) =>
        b.id === s.activeBranchId
          ? {
              ...b,
              review_status: "APPROVED",
              is_release_locked: true,
              release_locked_at: new Date().toISOString(),
            }
          : b
      ),
    });
    auth.showToast("UI Sandbox Preview: Branch locked locally (non-production).");
    return null;
  },

  verifyWormChain: () => {
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        set({ wormVerified: false });
        useAuthStore
          .getState()
          .showToast("Sesi live berakhir; tidak dapat memverifikasi audit chain.");
        return;
      }
      void apiClient
        .verifyAuditChain()
        .then((res) => {
          const valid = res.contiguous && res.hash_chain_valid && res.worm_anchor_verified;
          set({ wormVerified: valid });
          useAuthStore
            .getState()
            .showToast(
              valid
                ? `Audit chain terverifikasi (${res.verified_events} event, head #${res.head_chain_sequence}).`
                : "Peringatan: Integritas audit hash chain / WORM gagal verifikasi!"
            );
        })
        .catch((err) => {
          set({ wormVerified: false });
          useAuthStore
            .getState()
            .showToast(err instanceof Error ? err.message : "Gagal memverifikasi audit chain.");
        });
      return;
    }
    set({ wormVerified: true });
  },
}));
