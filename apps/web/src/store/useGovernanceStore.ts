import { create } from "zustand";
import { apiClient, type WorkspaceMemberRecord } from "../api/client";
import { navigateTo } from "../router/useAppRouter";
import { getLoadedSandboxFixtures, isSandboxEnabled } from "../sandbox/runtime";
import type { SceneStageStatus, SnapshotNode } from "../sandbox/types";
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
import { registerGovernanceBridge } from "./storeBridge";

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
  serverReleaseGates: ReleaseGateCheckDto[] | null;

  hydrateLiveWorkspace: (orgId?: string) => Promise<boolean>;
  hydrateSandboxWorkspace: (orgId?: string) => void;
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
  commitSemanticMerge: () => Promise<string | null>;

  toggleCanApproveRelease: (memberId: string) => Promise<string | null>;
  updateMemberRole: (memberId: string, role: WorkspaceRole) => Promise<string | null>;
  createGuestLink: (
    label: string,
    watermark: string,
    maxViews: number,
    allowComment: boolean,
    ttlHours?: number
  ) => Promise<string | null>;
  clearOneTimeGuestToken: () => void;
  revokeGuestLink: (id: string) => Promise<string | null>;
  setGuestPresentationRevoked: (revoked: boolean) => void;

  applyBoundedOverride: (pct: number, reason: string) => Promise<string | null>;
  releaseGates: () => ReleaseGateCheckDto[];
  finalizeReleaseLockAsync: (totpCode: string) => Promise<string | null>;

  verifyWormChain: () => Promise<void>;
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
  | "serverReleaseGates"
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
  serverReleaseGates: null,
};

let hydrateSequence = 0;

function createEmptyGovernanceCollections(): typeof EMPTY_GOVERNANCE_COLLECTIONS {
  return {
    ...EMPTY_GOVERNANCE_COLLECTIONS,
    scenes: [],
    sceneStatuses: {},
    branches: [],
    annotations: [],
    mergeRequests: [],
    mergeConflicts: [],
    mergeResolutions: {},
    members: [],
    guestLinks: [],
    workerJobs: [],
    derivedArtifacts: [],
    snapshots: [],
    auditLogs: [],
    serverReleaseGates: null,
  };
}

function mergeMemberRecord(
  existing: GovernanceState["members"][number],
  record: Partial<WorkspaceMemberRecord> | null | undefined
): GovernanceState["members"][number] {
  if (!record) return existing;
  return {
    ...existing,
    ...record,
    id: record.id ?? existing.id,
    org_id: record.org_id ?? existing.org_id,
    workspace_id: record.workspace_id ?? existing.workspace_id,
    user_id: record.user_id ?? existing.user_id,
    role: record.role ?? existing.role,
    can_approve_release: record.can_approve_release ?? existing.can_approve_release,
    status: record.status ?? existing.status,
    email: record.email ?? existing.email,
    displayName: record.displayName ?? record.display_name ?? existing.displayName,
    orgRole: record.org_role ?? existing.orgRole,
  };
}

function mapMemberRecord(
  record: WorkspaceMemberRecord,
  fallbackOrgRole: OrgRole
): GovernanceState["members"][number] {
  return {
    id: record.id,
    org_id: record.org_id,
    workspace_id: record.workspace_id,
    user_id: record.user_id,
    role: record.role,
    can_approve_release: record.can_approve_release,
    status: record.status,
    email: record.email ?? record.user_id,
    displayName: record.displayName ?? record.display_name ?? record.user_id,
    orgRole: record.org_role ?? fallbackOrgRole,
  };
}

export const useGovernanceStore = create<GovernanceState>((set, get) => ({
  ...createEmptyGovernanceCollections(),

  hydrateLiveWorkspace: async (orgId) => {
    // Reset tenant collections before hydration so stale demo/live data can never
    // leak across user or organization switches (`AUDIT-P1-34`).
    const sequence = ++hydrateSequence;
    set(createEmptyGovernanceCollections());
    try {
      const [orgsRes, workspacesRes, scenesRes, branchesRes, auditRes] = await Promise.allSettled([
        apiClient.listOrganizations(),
        apiClient.listWorkspaces(),
        apiClient.listScenes(),
        apiClient.listBranches(),
        apiClient.listAuditLogs(),
      ]);

      const coreResults = [orgsRes, workspacesRes, scenesRes, branchesRes];
      const allCoreFailed = coreResults.every((r) => r.status === "rejected");
      if (sequence !== hydrateSequence) return false;
      const organizations = orgsRes.status === "fulfilled" ? orgsRes.value : [];
      const workspaces = workspacesRes.status === "fulfilled" ? workspacesRes.value : [];
      const scenes = scenesRes.status === "fulfilled" ? scenesRes.value : [];
      const branches = branchesRes.status === "fulfilled" ? branchesRes.value : [];
      const auditLogsAll = auditRes.status === "fulfilled" ? auditRes.value : [];

      // Never fall back to sandbox orgs/workspaces when the server returns an empty list.
      useAuthStore.getState().setOrganizationsAndWorkspaces(organizations, workspaces);
      const authState = useAuthStore.getState();
      const targetOrgId = orgId || authState.activeOrgId || organizations[0]?.id || "";

      const orgWorkspaces = targetOrgId
        ? workspaces.filter((w) => w.org_id === targetOrgId)
        : workspaces;
      const targetWorkspaceId =
        authState.activeWorkspaceId || orgWorkspaces[0]?.id || workspaces[0]?.id || "";
      const orgScenes = targetOrgId ? scenes.filter((s) => s.org_id === targetOrgId) : scenes;
      const sceneIds = new Set(orgScenes.map((s) => s.id));
      const orgBranches = targetOrgId
        ? branches.filter((b) => sceneIds.has(b.scene_id))
        : branches;
      const auditLogs = targetOrgId
        ? auditLogsAll.filter((log) => log.org_id === targetOrgId)
        : auditLogsAll;

      const firstScene = orgScenes[0];
      const firstBranch =
        orgBranches.find((b) => b.scene_id === firstScene?.id && b.is_main) ??
        orgBranches.find((b) => b.scene_id === firstScene?.id) ??
        orgBranches[0];

      const sceneStatuses: Record<string, SceneStageStatus> = {};
      for (const scene of orgScenes) {
        const sceneBranch =
          orgBranches.find((b) => b.scene_id === scene.id && b.is_main) ??
          orgBranches.find((b) => b.scene_id === scene.id);
        sceneStatuses[scene.id] =
          sceneBranch?.review_status === "APPROVED"
            ? "APPROVED"
            : sceneBranch &&
                (sceneBranch.review_status === "QA_GATE" ||
                  sceneBranch.review_status === "CLIENT_REVIEW")
              ? "QA_GATE"
              : "WIP";
      }

      const [annotationsRes, mrsRes, membersRes, guestLinksRes, gateRes] =
        await Promise.allSettled([
          firstBranch ? apiClient.listAnnotations(firstBranch.id) : Promise.resolve([]),
          apiClient.listMergeRequests(firstScene?.id),
          targetWorkspaceId
            ? apiClient.listWorkspaceMembers(targetWorkspaceId)
            : Promise.resolve([] as WorkspaceMemberRecord[]),
          firstBranch ? apiClient.listGuestLinks(firstBranch.id) : Promise.resolve([]),
          firstBranch ? apiClient.getReleaseGate(firstBranch.id) : Promise.resolve(null),
        ]);
      if (sequence !== hydrateSequence) return false;

      const annotations = annotationsRes.status === "fulfilled" && Array.isArray(annotationsRes.value) ? annotationsRes.value : [];
      const mergeRequests = mrsRes.status === "fulfilled" && Array.isArray(mrsRes.value) ? mrsRes.value : [];
      const members =
        membersRes.status === "fulfilled" && Array.isArray(membersRes.value)
          ? membersRes.value.map((record) => mapMemberRecord(record, "MEMBER"))
          : [];
      const guestLinks =
        guestLinksRes.status === "fulfilled" && Array.isArray(guestLinksRes.value)
          ? guestLinksRes.value
          : [];
      const serverReleaseGates =
        gateRes.status === "fulfilled" && gateRes.value && Array.isArray(gateRes.value.checks)
          ? gateRes.value.checks
          : null;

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
        scenes: orgScenes,
        sceneStatuses,
        activeSceneId: firstScene?.id ?? "",
        branches: orgBranches,
        activeBranchId: firstBranch?.id ?? "",
        annotations,
        mergeRequests,
        activeMergeRequestId: activeMr?.id ?? null,
        mergeConflicts,
        mergeResolutions: {},
        mergeStatus,
        members,
        guestLinks,
        serverReleaseGates,
        auditLogs,
      });

      if (allCoreFailed) {
        useAuthStore
          .getState()
          .showToast("Gagal memuat data workspace live dari sync-server. Periksa koneksi Anda.");
      }
      return !allCoreFailed;
    } catch (err) {
      if (sequence !== hydrateSequence) return false;
      // Collections stay empty on failure; never fall back to sandbox fixtures.
      useAuthStore
        .getState()
        .showToast(err instanceof Error ? err.message : "Gagal memuat workspace live.");
      return false;
    }
  },

  hydrateSandboxWorkspace: (orgId) => {
    hydrateSequence += 1;
    const fx = isSandboxEnabled() ? getLoadedSandboxFixtures() : null;
    if (!fx) {
      set(createEmptyGovernanceCollections());
      return;
    }
    const targetOrgId = orgId || useAuthStore.getState().activeOrgId || fx.SANDBOX_ORG_ID;
    const sameOrg = targetOrgId === fx.SANDBOX_ORG_ID;
    if (!sameOrg) {
      const empty = createEmptyGovernanceCollections();
      set({
        ...empty,
        members: [],
        guestLinks: [],
        workerJobs: [],
        derivedArtifacts: [],
        snapshots: [],
        auditLogs: [],
      });
      return;
    }
    set({
      scenes: [...fx.SANDBOX_SCENES],
      sceneStatuses: { ...fx.SANDBOX_SCENE_STATUSES },
      activeSceneId: fx.SANDBOX_SCENE_ID,
      branches: [...fx.SANDBOX_BRANCHES],
      activeBranchId: fx.SANDBOX_BRANCH_MAIN,
      annotations: [...fx.SANDBOX_ANNOTATIONS],
      activePinId: "pin-02",
      mergeRequests: [],
      activeMergeRequestId: null,
      mergeConflicts: [...fx.SANDBOX_MERGE_CONFLICTS],
      mergeResolutions: {},
      mergeStatus: "CONFLICT_DETECTED",
      members: [...fx.SANDBOX_MEMBERS],
      guestLinks: [...fx.SANDBOX_GUEST_LINKS],
      lastOneTimeGuestToken: null,
      guestPresentationRevoked: false,
      budgetOverridePct: null,
      budgetOverrideReason: null,
      workerJobs: [...fx.SANDBOX_WORKER_JOBS],
      derivedArtifacts: [...fx.SANDBOX_DERIVED_ARTIFACTS],
      snapshots: [...fx.SANDBOX_SNAPSHOTS],
      auditLogs: [...fx.SANDBOX_AUDIT_LOGS],
      wormVerified: false,
      serverReleaseGates: null,
    });
  },

  resetForLogout: () => {
    hydrateSequence += 1;
    set(createEmptyGovernanceCollections());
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
    const activeAssetId =
      activeBranch?.active_asset_version_id ??
      getLoadedSandboxFixtures()?.SANDBOX_ASSET_VER_ID ??
      "";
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

  commitSemanticMerge: async () => {
    const s = get();
    const auth = useAuthStore.getState();

    if (auth.connectionMode === "LIVE_BACKEND") {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk merge.";
        auth.showToast(msg);
        return msg;
      }
      if (!s.activeMergeRequestId) {
        const msg =
          "Tidak ada Merge Request aktif di server. Buat atau muat ulang merge request terlebih dahulu.";
        auth.showToast(msg);
        return msg;
      }
      const resolutions: ConflictResolutionEntry[] = Object.entries(s.mergeResolutions).map(
        ([conflict_id, strategy]) => ({ conflict_id, strategy, custom_value: null })
      );
      const mergeRequestId = s.activeMergeRequestId;
      try {
        const merged = await apiClient.mergeBranch(mergeRequestId, { resolutions });
        set((state) => ({
          mergeStatus: "MERGED",
          mergeRequests: state.mergeRequests.map((mr) =>
            mr.id === mergeRequestId ? merged : mr
          ),
        }));
        useAuthStore
          .getState()
          .showToast("3-Way semantic merge committed on sync-server.");
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Merge gagal di server.";
        useAuthStore.getState().showToast(msg);
        return msg;
      }
    }

    if (!auth.isDemoSandbox) {
      const msg = "Merge semantik memerlukan koneksi sync-server atau UI Sandbox Mode.";
      auth.showToast(msg);
      return msg;
    }
    const fx = isSandboxEnabled() ? getLoadedSandboxFixtures() : null;
    if (!fx) {
      const msg = "Fixture UI Sandbox Mode tidak tersedia.";
      auth.showToast(msg);
      return msg;
    }

    // Demo/sandbox optimistic merge simulation (non-production only).
    set((state) => ({
      mergeStatus: "MERGED",
      auditLogs: [
        {
          id: `audit-${Date.now()}`,
          org_id: fx.SANDBOX_ORG_ID,
          chain_sequence: state.auditLogs.length + 1,
          actor_type: "USER",
          actor_user_id: "u-director",
          actor_guest_link_id: null,
          action: "BRANCH_MERGED",
          resource_type: "branch_merge_request",
          resource_id: "mr-001",
          branch_id: fx.SANDBOX_BRANCH_MAIN,
          before_state: { head_snapshot_id: "snap-004", conflicts: 3 },
          after_state: { head_snapshot_id: "snap-006", status: "MERGED" },
          prev_hash: state.auditLogs[state.auditLogs.length - 1]?.event_hash ?? "0".repeat(64),
          event_hash: "f418c902a7b63d90118ef2219c0a8b44e5d201a7c8b8e3129a7f6c1109e2d4a1",
          created_at: new Date().toISOString(),
        },
        ...state.auditLogs,
      ],
    }));
    return null;
  },

  toggleCanApproveRelease: async (memberId) => {
    const s = get();
    const member = s.members.find((m) => m.id === memberId);
    if (!member) return "Anggota workspace tidak ditemukan.";
    const nextValue = !member.can_approve_release;
    const auth = useAuthStore.getState();

    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk mengubah izin rilis.";
        auth.showToast(msg);
        return msg;
      }
      if (!auth.activeWorkspaceId) return "Workspace aktif tidak ditemukan untuk update RBAC.";
      try {
        const updated = await apiClient.updateWorkspaceMember(auth.activeWorkspaceId, memberId, {
          role: member.role,
          can_approve_release: nextValue,
        });
        set((state) => ({
          members: state.members.map((m) =>
            m.id === memberId
              ? mergeMemberRecord(m, {
                  ...updated,
                  can_approve_release: updated?.can_approve_release ?? nextValue,
                })
              : m
          ),
        }));
        useAuthStore.getState().showToast("Izin can_approve_release tersimpan di server.");
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Gagal memperbarui izin rilis di server.";
        auth.showToast(msg);
        return msg;
      }
    }

    if (!auth.isDemoSandbox) {
      const msg = "Perubahan RBAC memerlukan koneksi sync-server atau UI Sandbox Mode.";
      auth.showToast(msg);
      return msg;
    }
    set((state) => ({
      members: state.members.map((m) =>
        m.id === memberId ? { ...m, can_approve_release: nextValue } : m
      ),
    }));
    return null;
  },

  updateMemberRole: async (memberId, role) => {
    const s = get();
    const member = s.members.find((m) => m.id === memberId);
    if (!member) return "Anggota workspace tidak ditemukan.";
    const auth = useAuthStore.getState();

    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk mengubah role workspace.";
        auth.showToast(msg);
        return msg;
      }
      if (!auth.activeWorkspaceId) return "Workspace aktif tidak ditemukan untuk update RBAC.";
      try {
        const updated = await apiClient.updateWorkspaceMember(auth.activeWorkspaceId, memberId, {
          role,
          can_approve_release: member.can_approve_release,
        });
        set((state) => ({
          members: state.members.map((m) =>
            m.id === memberId
              ? mergeMemberRecord(m, { ...updated, role: updated?.role ?? role })
              : m
          ),
        }));
        useAuthStore.getState().showToast(`Role workspace diubah ke ${role} di server.`);
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Gagal memperbarui role di server.";
        auth.showToast(msg);
        return msg;
      }
    }

    if (!auth.isDemoSandbox) {
      const msg = "Perubahan RBAC memerlukan koneksi sync-server atau UI Sandbox Mode.";
      auth.showToast(msg);
      return msg;
    }
    set((state) => ({
      members: state.members.map((m) => (m.id === memberId ? { ...m, role } : m)),
    }));
    return null;
  },

  createGuestLink: async (label, watermark, maxViews, allowComment, ttlHours = 168) => {
    const trimmedLabel = label.trim();
    const trimmedWatermark = watermark.trim();
    if (trimmedLabel.length < 2 || trimmedLabel.length > 80) {
      return "Label klien wajib 2–80 karakter.";
    }
    if (trimmedWatermark.length < 2 || trimmedWatermark.length > 80) {
      return "Watermark wajib 2–80 karakter.";
    }
    if (!Number.isInteger(maxViews) || maxViews < 1 || maxViews > 10_000) {
      return "max_views harus bilangan bulat antara 1 dan 10.000.";
    }
    if (!Number.isInteger(ttlHours) || ttlHours < 1 || ttlHours > 720) {
      return "Masa berlaku guest link harus bilangan bulat 1–720 jam.";
    }

    const branchId = get().activeBranchId;
    const auth = useAuthStore.getState();
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk membuat guest link.";
        auth.showToast(msg);
        return msg;
      }
      if (!branchId) return "Tidak ada branch aktif untuk guest link.";
      try {
        const res = await apiClient.createGuestLink(branchId, {
          label: trimmedLabel,
          watermark_text: trimmedWatermark,
          allow_commenting: allowComment,
          max_views: maxViews,
          ttl_hours: ttlHours,
        });
        set((s) => ({
          guestLinks: [res.link, ...s.guestLinks],
          lastOneTimeGuestToken: res.raw_token,
        }));
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Gagal membuat guest link.";
        auth.showToast(msg);
        return msg;
      }
    }

    if (!auth.isDemoSandbox) {
      const msg = "Pembuatan guest link memerlukan koneksi sync-server atau UI Sandbox Mode.";
      auth.showToast(msg);
      return msg;
    }

    const rand = new Uint8Array(32);
    crypto.getRandomValues(rand);
    const rawToken = Array.from(rand, (b) => b.toString(16).padStart(2, "0")).join("");
    const link: GuestShareLinkDto = {
      id: `glink-${Date.now()}`,
      branch_id: branchId,
      label: trimmedLabel,
      watermark_text: trimmedWatermark,
      allow_commenting: allowComment,
      max_views: maxViews,
      view_count: 0,
      expires_at: new Date(Date.now() + ttlHours * 3600_000).toISOString(),
      revoked_at: null,
    };
    set((s) => ({
      guestLinks: [link, ...s.guestLinks],
      lastOneTimeGuestToken: rawToken,
    }));
    return null;
  },

  clearOneTimeGuestToken: () => set({ lastOneTimeGuestToken: null }),

  revokeGuestLink: async (id) => {
    const auth = useAuthStore.getState();
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        const msg = "Sesi live berakhir; silakan masuk kembali untuk mencabut guest link.";
        auth.showToast(msg);
        return msg;
      }
      try {
        await apiClient.revokeGuestLink(id);
        set((s) => ({
          guestLinks: s.guestLinks.map((g) =>
            g.id === id ? { ...g, revoked_at: new Date().toISOString() } : g
          ),
        }));
        useAuthStore.getState().showToast("Guest share link dicabut di server.");
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Gagal mencabut guest link.";
        auth.showToast(msg);
        return msg;
      }
    }
    if (!auth.isDemoSandbox) {
      const msg = "Pencabutan guest link memerlukan koneksi sync-server atau UI Sandbox Mode.";
      auth.showToast(msg);
      return msg;
    }
    set((s) => ({
      guestLinks: s.guestLinks.map((g) =>
        g.id === id ? { ...g, revoked_at: new Date().toISOString() } : g
      ),
    }));
    return null;
  },

  setGuestPresentationRevoked: (guestPresentationRevoked) => set({ guestPresentationRevoked }),

  applyBoundedOverride: async (pct, reason) => {
    if (!Number.isFinite(pct) || pct <= 0 || pct > 25) {
      return "Override ceiling exceeded: maximum allowed is +25.00%.";
    }
    const trimmedReason = reason.trim();
    if (trimmedReason.length < 20) return "Written justification must be at least 20 characters.";
    if (trimmedReason.length > 1000) return "Written justification must be 1000 characters or fewer.";

    const activeBranch = get().branches.find((b) => b.id === get().activeBranchId);
    const auth = useAuthStore.getState();
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        return "Sesi live berakhir; silakan masuk kembali untuk mengajukan bounded override.";
      }
      if (!activeBranch?.active_asset_version_id) {
        return "Tidak ada asset version aktif pada branch ini untuk bounded override.";
      }
      // Await server acceptance before flipping Gate 3 state (`AUDIT-P1-36`).
      try {
        await apiClient.applyBudgetOverride(activeBranch.active_asset_version_id, {
          override_pct: pct,
          reason: trimmedReason,
        });
        set((state) => ({
          budgetOverridePct: pct,
          budgetOverrideReason: trimmedReason,
          serverReleaseGates: state.serverReleaseGates
            ? state.serverReleaseGates.map((gate) =>
                gate.gate_number === 3
                  ? {
                      ...gate,
                      passed: true,
                      detail: `BOUNDED_OVERRIDE (+${pct}% <= +25% cap)`,
                    }
                  : gate
              )
            : null,
        }));
        useAuthStore
          .getState()
          .showToast(`Bounded override +${pct}% tercatat di server.`);
        return null;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Override ditolak server.";
        useAuthStore.getState().showToast(msg);
        return msg;
      }
    }

    if (!auth.isDemoSandbox) {
      return "Bounded override memerlukan koneksi sync-server atau UI Sandbox Mode.";
    }
    set({ budgetOverridePct: pct, budgetOverrideReason: trimmedReason });
    return null;
  },

  releaseGates: () => {
    const s = get();
    const auth = useAuthStore.getState();
    if (!auth.isDemoSandbox && s.serverReleaseGates && s.serverReleaseGates.length > 0) {
      return s.serverReleaseGates.map((gate) => ({ ...gate }));
    }
    const openBlockers = s.annotations.filter(
      (a) => a.severity === "BLOCKER" && (a.status === "OPEN" || a.status === "IN_PROGRESS")
    ).length;
    const openMrs =
      s.mergeRequests.length > 0
        ? s.mergeRequests.filter((mr) => mr.status !== "MERGED" && mr.status !== "CLOSED").length
        : s.mergeStatus === "MERGED"
          ? 0
          : 1;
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
          : "Technical triangle budget exceeds cap — requires Bounded Admin Override (<= +25%)",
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

    if (!auth.isDemoSandbox || !isSandboxEnabled()) {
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

  verifyWormChain: async () => {
    if (isLiveMode()) {
      if (!isLiveAuthenticated()) {
        set({ wormVerified: false });
        useAuthStore
          .getState()
          .showToast("Sesi live berakhir; tidak dapat memverifikasi audit chain.");
        return;
      }
      try {
        const res = await apiClient.verifyAuditChain();
        const valid = res.contiguous && res.hash_chain_valid && res.worm_anchor_verified;
        set({ wormVerified: valid });
        useAuthStore
          .getState()
          .showToast(
            valid
              ? `Audit chain terverifikasi (${res.verified_events} event, head #${res.head_chain_sequence}).`
              : "Peringatan: Integritas audit hash chain / WORM gagal verifikasi!"
          );
      } catch (err) {
        set({ wormVerified: false });
        useAuthStore
          .getState()
          .showToast(err instanceof Error ? err.message : "Gagal memverifikasi audit chain.");
      }
      return;
    }
    if (useAuthStore.getState().isDemoSandbox && isSandboxEnabled()) {
      // Explicit UI Sandbox verification simulacrum only; never runs in live mode.
      set({ wormVerified: get().auditLogs.length > 0 });
      useAuthStore
        .getState()
        .showToast("UI Sandbox Preview: verifikasi hash chain & WORM disimulasikan lokal (non-production).");
      return;
    }
    set({ wormVerified: false });
    useAuthStore
      .getState()
      .showToast("Verifikasi WORM memerlukan koneksi live ke sync-server.");
  },
}));

registerGovernanceBridge({
  hydrateLiveWorkspace: (orgId) =>
    useGovernanceStore.getState().hydrateLiveWorkspace(orgId),
  hydrateSandboxWorkspace: (orgId) =>
    useGovernanceStore.getState().hydrateSandboxWorkspace(orgId),
  resetForLogout: () => useGovernanceStore.getState().resetForLogout(),
});
