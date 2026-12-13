import { create } from "zustand";
import { apiClient, ApiClientError } from "../api/client";
import { navigateTo } from "../router/useAppRouter";
import type {
  AnnotationSeverity,
  AnnotationStatus,
  AssetArtifactDto,
  AuditLogDto,
  BranchDto,
  ConflictResolutionStrategy,
  CreateSceneRequest,
  GuestShareLinkDto,
  MergeConflictDto,
  OrgRole,
  OrganizationDto,
  PreFlightAuditReport,
  ProcessingJobDto,
  ReleaseGateCheckDto,
  SceneDto,
  SpatialAnnotationDto,
  TechnicalBudgetSpec,
  WorkspaceDto,
  WorkspaceMemberDto,
  WorkspaceRole,
} from "../types/protocol";
import {
  LiveBranchWsClient,
  type LiveWsConnectionState,
  type SelectiveRollbackNotice,
} from "../sync/wsClient";

export interface UserAccount {
  id: string;
  displayName: string;
  email: string;
  passwordHash: string;
  orgId: string;
  orgName: string;
  role: OrgRole;
  mfaEnabled: boolean;
  avatarColor: string;
  initials: string;
  createdAt: string;
}

export type SceneStageStatus = "WIP" | "QA_GATE" | "APPROVED";

const AUTH_STORAGE_KEY = "tessera_v3_auth_session_v1";
const ACCOUNTS_STORAGE_KEY = "tessera_v3_accounts_v1";

function safeReadJson<T>(key: string, fallback: T): T {
  try {
    if (typeof window === "undefined") return fallback;
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

function safeWriteJson(key: string, value: unknown): void {
  try {
    if (typeof window === "undefined") return;
    if (value === null) {
      window.localStorage.removeItem(key);
    } else {
      window.localStorage.setItem(key, JSON.stringify(value));
    }
  } catch {
    // Ignore storage quota / SSR errors
  }
}

function makeInitials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  const first = parts[0];
  const last = parts[parts.length - 1];
  if (!first) return "TS";
  if (parts.length === 1 || !last) return first.slice(0, 2).toUpperCase();
  return ((first[0] ?? "T") + (last[0] ?? "S")).toUpperCase();
}

const DEFAULT_DEMO_ACCOUNT: UserAccount = {
  id: "u-director",
  displayName: "Nadia Kusuma",
  email: "nadia@kinetix.studio",
  passwordHash: "tessera123",
  orgId: "org-0001-tessera-automotive",
  orgName: "Kinetix Automotive Lab",
  role: "ORG_OWNER",
  mfaEnabled: true,
  avatarColor: "#F2542D",
  initials: "NK",
  createdAt: "2026-01-14T08:00:00Z",
};

function loadInitialAccounts(): UserAccount[] {
  const saved = safeReadJson<UserAccount[]>(ACCOUNTS_STORAGE_KEY, []);
  const hasDemo = saved.some((a) => a.email.toLowerCase() === DEFAULT_DEMO_ACCOUNT.email);
  return hasDemo ? saved : [DEFAULT_DEMO_ACCOUNT, ...saved];
}

function loadInitialSession(): UserAccount | null {
  return safeReadJson<UserAccount | null>(AUTH_STORAGE_KEY, null);
}

export type ScreenRoute =
  | "01_design_system"
  | "02_studio_desktop"
  | "03_studio_tablet"
  | "04_studio_mobile"
  | "05_branch_merge"
  | "06_auth_tenant"
  | "07_catalog_dashboard"
  | "08_team_rbac_guest"
  | "09_onboarding_wizard"
  | "10_asset_upload"
  | "11_branch_lineage"
  | "12_guest_review"
  | "13_release_signoff"
  | "14_worker_artifacts"
  | "15_audit_ledger"
  | "16_security_offline";

export type ShadingMode = "Lit PBR" | "Wireframe" | "Normals" | "LOD0" | "LOD1" | "LOD2";
export type CameraMode = "Orbit" | "Fly";
export type GizmoAxis = "X" | "Y" | "Z" | null;

export interface SceneGraphNode {
  id: string;
  name: string;
  depth: number;
  parentId: string | null;
  position: [number, number, number];
  lockedBy: { displayName: string; fencingToken: number; color: string } | null;
}

export interface RemoteCursor {
  userId: string;
  displayName: string;
  color: string;
  position: [number, number, number];
}

export interface SnapshotNode {
  id: string;
  branchName: string;
  sequence: number;
  reason: "INITIAL" | "PERIODIC" | "PRE_MERGE" | "POST_MERGE" | "RELEASE_LOCK";
  sha256Short: string;
  createdAt: string;
  author: string;
}

export interface OfflineOpItem {
  clientOpId: string;
  nodeUuidPath: string;
  fencingToken: number;
  payloadHash: string;
  status: "PENDING" | "ROLLED_BACK" | "PAYLOAD_MISMATCH";
  reason: string | null;
  createdAt: string;
}

export interface ActiveSessionItem {
  sessionId: string;
  device: string;
  ip: string;
  mfaVerified: boolean;
  lastSeen: string;
  current: boolean;
}

interface StudioState {
  activeScreen: ScreenRoute;
  setActiveScreen: (screen: ScreenRoute) => void;
  studioViewportMode: "desktop" | "tablet" | "mobile";
  setStudioViewportMode: (mode: "desktop" | "tablet" | "mobile") => void;

  // Live Backend & Binary WebSocket State
  connectionMode: "LIVE_BACKEND" | "DEMO_OFFLINE";
  liveWsState: LiveWsConnectionState;
  connectLiveBranchWs: (branchId: string) => Promise<void>;
  disconnectLiveBranchWs: () => void;
  sendLiveCursor: (pos: [number, number, number]) => void;

  // Authentication & Registered Accounts
  accounts: UserAccount[];
  currentUser: UserAccount | null;
  loginAccount: (email: string, password: string, totpCode?: string) => string | null;
  loginAccountAsync: (email: string, password: string, totpCode?: string) => Promise<string | null>;
  loginDemoAccount: () => void;
  registerAccount: (input: {
    displayName: string;
    email: string;
    password: string;
    orgName: string;
    enableMfa: boolean;
  }) => string | null;
  registerAccountAsync: (input: {
    displayName: string;
    email: string;
    password: string;
    orgName: string;
    enableMfa: boolean;
  }) => Promise<string | null>;
  hydrateLiveWorkspace: () => Promise<void>;
  logoutAccount: () => void;

  // Toast Feedback
  toastMessage: string | null;
  showToast: (message: string) => void;
  clearToast: () => void;

  // Auth & Multi-Tenant
  organizations: OrganizationDto[];
  workspaces: WorkspaceDto[];
  activeWorkspaceId: string;
  activeOrgId: string;
  setActiveOrg: (orgId: string) => void;
  mfaVerified: boolean;
  setMfaVerified: (v: boolean) => void;
  totpEnrolled: boolean;
  setTotpEnrolled: (v: boolean) => void;

  // Scenes & Branches
  scenes: SceneDto[];
  sceneStatuses: Record<string, SceneStageStatus>;
  activeSceneId: string;
  setActiveSceneId: (sceneId: string) => void;
  openSceneInStudio: (sceneId: string, subSection?: string) => void;
  addScene: (scene: SceneDto) => void;
  createSceneAsync: (req: CreateSceneRequest) => Promise<SceneDto>;
  duplicateScene: (sceneId: string) => void;
  deleteScene: (sceneId: string) => void;
  branches: BranchDto[];
  activeBranchId: string;
  setActiveBranch: (branchId: string) => void;
  forkBranch: (name: string) => void;

  // 3D Viewport, Real GLB Asset, Gizmo, Locks, Cursors & Hot-Swap
  activeGlbUrl: string | null;
  activeGlbFileName: string | null;
  setActiveGlb: (url: string | null, fileName: string | null) => void;
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  selectNode: (id: string) => void;
  toggleNodeLock: (id: string) => void;
  nextFencingToken: number;
  updateNodePosition: (id: string, axis: "X" | "Y" | "Z", delta: number) => void;
  setNodePosition: (id: string, position: [number, number, number]) => void;
  shadingMode: ShadingMode;
  setShadingMode: (mode: ShadingMode) => void;
  cameraMode: CameraMode;
  setCameraMode: (mode: CameraMode) => void;
  activeGizmoAxis: GizmoAxis;
  setActiveGizmoAxis: (axis: GizmoAxis) => void;
  assetStreamStage: "RAW_GLB_FALLBACK" | "MESHOPT_KTX2_HOTSWAPPED";
  triggerHotSwap: () => void;
  remoteCursors: RemoteCursor[];

  // Spatial Annotations & Camera Bookmark
  annotations: SpatialAnnotationDto[];
  activePinId: string | null;
  setActivePinId: (id: string | null) => void;
  dropPin: (title: string, severity: AnnotationSeverity, pos?: [number, number, number]) => void;
  resolvePin: (id: string, status: AnnotationStatus) => void;

  // Offline Sync & Selective Rollback
  isOffline: boolean;
  toggleOffline: () => void;
  serverAckCursor: number;
  offlineOps: OfflineOpItem[];
  rollbackBanner: SelectiveRollbackNotice | null;
  dismissRollbackBanner: () => void;
  simulateStaleLockRollback: () => void;
  flushOfflineQueue: () => void;

  // 3-Way Semantic Merge
  mergeConflicts: MergeConflictDto[];
  mergeResolutions: Record<string, ConflictResolutionStrategy>;
  setMergeResolution: (conflictId: string, strategy: ConflictResolutionStrategy) => void;
  mergeStatus: "CONFLICT_DETECTED" | "READY_TO_MERGE" | "MERGED";
  commitSemanticMerge: () => void;

  // Team RBAC & Guest Links
  members: Array<WorkspaceMemberDto & { email: string; displayName: string; orgRole: OrgRole }>;
  toggleCanApproveRelease: (memberId: string) => void;
  updateMemberRole: (memberId: string, role: WorkspaceRole) => void;
  guestLinks: GuestShareLinkDto[];
  lastOneTimeGuestToken: string | null;
  createGuestLink: (label: string, watermark: string, maxViews: number, allowComment: boolean) => void;
  clearOneTimeGuestToken: () => void;
  revokeGuestLink: (id: string) => void;
  guestPresentationRevoked: boolean;
  setGuestPresentationRevoked: (revoked: boolean) => void;

  // 6-Gate Release Sign-Off & Bounded Override
  budgetOverridePct: number | null;
  budgetOverrideReason: string | null;
  applyBoundedOverride: (pct: number, reason: string) => string | null;
  finalizeReleaseLock: (totpCode: string) => string | null;
  releaseGates: () => ReleaseGateCheckDto[];

  // Asset Upload WASM Pre-Flight
  lastAuditReport: PreFlightAuditReport | null;
  setLastAuditReport: (r: PreFlightAuditReport | null) => void;

  // Worker Lease & Derived Artifacts
  workerJobs: ProcessingJobDto[];
  derivedArtifacts: AssetArtifactDto[];
  snapshots: SnapshotNode[];

  // Audit Ledger & WORM Verifier
  auditLogs: AuditLogDto[];
  wormVerified: boolean;
  verifyWormChain: () => void;

  // Security Sessions
  sessions: ActiveSessionItem[];
  revokeSession: (sessionId: string) => void;
}

const ORG_ID = "org-0001-tessera-automotive";
const WS_ID = "ws-0001-ev-powertrain";
const SCENE_ID = "scene-0001-chassis-v8";
const BRANCH_MAIN = "branch-0001-main";
const BRANCH_AERO = "branch-0002-feat-aero";
const ASSET_VER_ID = "av-0003-chassis-v3";

const initialSession = loadInitialSession();
const initialAccounts = loadInitialAccounts();

function screenToPath(screen: ScreenRoute, activeSceneId: string): string {
  const sid = encodeURIComponent(activeSceneId);
  switch (screen) {
    case "01_design_system":
      return "/dashboard/design-system";
    case "02_studio_desktop":
    case "03_studio_tablet":
    case "04_studio_mobile":
      return `/studio/${sid}`;
    case "05_branch_merge":
      return `/studio/${sid}/merge`;
    case "06_auth_tenant":
      return "/dashboard/tenants";
    case "07_catalog_dashboard":
      return "/dashboard";
    case "08_team_rbac_guest":
      return "/dashboard/team";
    case "09_onboarding_wizard":
      return "/dashboard/new-scene";
    case "10_asset_upload":
      return `/studio/${sid}/upload`;
    case "11_branch_lineage":
      return `/studio/${sid}/branches`;
    case "12_guest_review":
      return "/guest-preview";
    case "13_release_signoff":
      return `/studio/${sid}/release`;
    case "14_worker_artifacts":
      return "/dashboard/workers";
    case "15_audit_ledger":
      return "/dashboard/audit";
    case "16_security_offline":
      return "/dashboard/account";
  }
}

let liveWsClientInstance: LiveBranchWsClient | null = null;
const LIVE_SESSION_ID = crypto.randomUUID();

export const useStudioStore = create<StudioState>((set, get) => ({
  activeScreen: "07_catalog_dashboard",
  setActiveScreen: (activeScreen) => {
    const mode =
      activeScreen === "03_studio_tablet"
        ? "tablet"
        : activeScreen === "04_studio_mobile"
          ? "mobile"
          : activeScreen === "02_studio_desktop"
            ? "desktop"
            : get().studioViewportMode;
    set({ activeScreen, studioViewportMode: mode });
    navigateTo(screenToPath(activeScreen, get().activeSceneId));
  },
  studioViewportMode: "desktop",
  setStudioViewportMode: (studioViewportMode) => set({ studioViewportMode }),

  connectionMode: "DEMO_OFFLINE",
  liveWsState: "DISCONNECTED",
  connectLiveBranchWs: async (branchId) => {
    if (get().connectionMode !== "LIVE_BACKEND" || !apiClient.getAccessToken()) return;
    liveWsClientInstance?.disconnect();
    const client = new LiveBranchWsClient({
      onStateChange: (liveWsState) => set({ liveWsState }),
      onEvent: (evt) => {
        if (evt.event === "NodeLockAcquired") {
          const { node_uuid_path, holder_user_id, fencing_token } = evt.data;
          set((s) => {
            const memberName =
              s.currentUser?.id === holder_user_id
                ? s.currentUser.displayName.split(" ")[0]
                : s.members.find((m) => m.user_id === holder_user_id)?.displayName.split(" ")[0];
            const displayName = memberName ?? holder_user_id.slice(0, 6);
            return {
              nodes: s.nodes.map((n) =>
                n.id === node_uuid_path
                  ? {
                      ...n,
                      lockedBy: {
                        displayName,
                        fencingToken: fencing_token,
                        color: "#22D3EE",
                      },
                    }
                  : n
              ),
            };
          });
        } else if (evt.event === "NodeLockReleased" || evt.event === "NodeLockExpired") {
          const { node_uuid_path } = evt.data;
          set((s) => ({
            nodes: s.nodes.map((n) =>
              n.id === node_uuid_path ? { ...n, lockedBy: null } : n
            ),
          }));
        } else if (evt.event === "CursorMovement") {
          const { user_id, position } = evt.data;
          set((s) => {
            const exists = s.remoteCursors.some((c) => c.userId === user_id);
            const nextPos: [number, number, number] = [position.x, position.y, position.z];
            if (exists) {
              return {
                remoteCursors: s.remoteCursors.map((c) =>
                  c.userId === user_id ? { ...c, position: nextPos } : c
                ),
              };
            }
            return {
              remoteCursors: [
                ...s.remoteCursors,
                {
                  userId: user_id,
                  displayName: user_id.slice(0, 6),
                  color: "#22D3EE",
                  position: nextPos,
                },
              ],
            };
          });
        } else if (evt.event === "CrdtUpdate") {
          set((s) => ({ serverAckCursor: s.serverAckCursor + 1 }));
        }
      },
      onAck: (ack) => {
        if (ack.accepted && ack.branch_sequence > 0) {
          set((s) => ({
            serverAckCursor: Math.max(s.serverAckCursor, ack.branch_sequence),
          }));
        }
      },
    });
    liveWsClientInstance = client;
    await client.connect(branchId);
  },
  disconnectLiveBranchWs: () => {
    liveWsClientInstance?.disconnect();
    liveWsClientInstance = null;
    set({ liveWsState: "DISCONNECTED" });
  },
  sendLiveCursor: (pos) => {
    const user = get().currentUser;
    if (!user || !liveWsClientInstance || get().liveWsState !== "CONNECTED") return;
    liveWsClientInstance.sendCursorMovement(
      user.id,
      LIVE_SESSION_ID,
      { x: pos[0], y: pos[1], z: pos[2] },
      { x: 0, y: 0, z: 0 }
    );
  },

  accounts: initialAccounts,
  currentUser: initialSession,
  hydrateLiveWorkspace: async () => {
    try {
      const [orgs, workspaces, scenes, branches] = await Promise.all([
        apiClient.listOrganizations(),
        apiClient.listWorkspaces(),
        apiClient.listScenes(),
        apiClient.listBranches(),
      ]);
      const firstOrg = orgs[0];
      const firstWs = workspaces[0];
      const firstScene = scenes[0];
      const firstBranch = branches[0];
      set((s) => ({
        connectionMode: "LIVE_BACKEND",
        organizations: orgs.length > 0 ? orgs : s.organizations,
        activeOrgId: firstOrg?.id ?? s.activeOrgId,
        workspaces: workspaces.length > 0 ? workspaces : s.workspaces,
        activeWorkspaceId: firstWs?.id ?? s.activeWorkspaceId,
        scenes: scenes.length > 0 ? scenes : s.scenes,
        activeSceneId: firstScene?.id ?? s.activeSceneId,
        branches: branches.length > 0 ? branches : s.branches,
        activeBranchId: firstBranch?.id ?? s.activeBranchId,
      }));
    } catch {
      // Keep current hydrated state if partial fetch fails
    }
  },
  loginAccountAsync: async (email, password, totpCode) => {
    try {
      const res = await apiClient.login({
        email: email.trim(),
        password,
        totp_code: totpCode && totpCode.trim().length > 0 ? totpCode.trim() : null,
      });
      const liveAccount: UserAccount = {
        id: res.user.id,
        displayName: res.user.display_name,
        email: res.user.email,
        passwordHash: "",
        orgId: get().activeOrgId,
        orgName: "Live Studio Workspace",
        role: "ORG_OWNER",
        mfaEnabled: res.user.totp_enabled,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      safeWriteJson(AUTH_STORAGE_KEY, liveAccount);
      set({
        connectionMode: "LIVE_BACKEND",
        currentUser: liveAccount,
        mfaVerified: res.mfa_verified || !res.mfa_required,
        totpEnrolled: res.user.totp_enabled,
        toastMessage: `Terhubung ke sync-server sebagai ${res.user.display_name}.`,
      });
      await get().hydrateLiveWorkspace();
      return null;
    } catch (err) {
      // Explicit fallback ONLY when backend is unreachable or Demo account is used locally
      if (err instanceof ApiClientError && !err.isNetworkError) {
        if (email.trim().toLowerCase() !== DEFAULT_DEMO_ACCOUNT.email) {
          return err.message;
        }
      }
      const localErr = get().loginAccount(email, password, totpCode);
      if (!localErr) {
        set({
          connectionMode: "DEMO_OFFLINE",
          toastMessage: "Backend tidak terjangkau — berjalan pada mode Demo/Offline lokal.",
        });
      }
      return localErr;
    }
  },
  registerAccountAsync: async (input) => {
    try {
      const res = await apiClient.register({
        display_name: input.displayName.trim(),
        email: input.email.trim().toLowerCase(),
        password: input.password,
        org_name: input.orgName.trim(),
        enable_mfa: input.enableMfa,
      });
      const liveAccount: UserAccount = {
        id: res.user.id,
        displayName: res.user.display_name,
        email: res.user.email,
        passwordHash: "",
        orgId: get().activeOrgId,
        orgName: input.orgName.trim(),
        role: "ORG_OWNER",
        mfaEnabled: input.enableMfa,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      safeWriteJson(AUTH_STORAGE_KEY, liveAccount);
      set({
        connectionMode: "LIVE_BACKEND",
        currentUser: liveAccount,
        mfaVerified: true,
        totpEnrolled: input.enableMfa,
        toastMessage: `Workspace "${input.orgName.trim()}" berhasil dibuat di PostgreSQL!`,
      });
      await get().hydrateLiveWorkspace();
      return null;
    } catch (err) {
      if (err instanceof ApiClientError && !err.isNetworkError) {
        return err.message;
      }
      const localErr = get().registerAccount(input);
      if (!localErr) {
        set({
          connectionMode: "DEMO_OFFLINE",
          toastMessage: `Workspace "${input.orgName.trim()}" dibuat pada mode Demo/Offline lokal.`,
        });
      }
      return localErr;
    }
  },
  loginAccount: (email, password, totpCode) => {
    const cleanEmail = email.trim().toLowerCase();
    if (!cleanEmail || !password.trim()) {
      return "Email dan password wajib diisi.";
    }
    const account = get().accounts.find((a) => a.email.toLowerCase() === cleanEmail);
    if (!account) {
      return "Akun tidak ditemukan. Silakan daftar terlebih dahulu atau gunakan Demo Studio Login.";
    }
    if (account.passwordHash !== password) {
      return "Password tidak cocok. Periksa kembali kredensial Anda.";
    }
    if (account.mfaEnabled && totpCode !== undefined && totpCode.trim().length > 0 && !/^\d{6}$/.test(totpCode.trim())) {
      return "Kode TOTP MFA harus berupa 6 digit angka (RFC 6238).";
    }
    safeWriteJson(AUTH_STORAGE_KEY, account);
    set({
      currentUser: account,
      activeOrgId: account.orgId,
      mfaVerified: true,
      totpEnrolled: account.mfaEnabled,
      toastMessage: `Selamat datang kembali, ${account.displayName}.`,
    });
    return null;
  },
  loginDemoAccount: () => {
    safeWriteJson(AUTH_STORAGE_KEY, DEFAULT_DEMO_ACCOUNT);
    set({
      currentUser: DEFAULT_DEMO_ACCOUNT,
      activeOrgId: DEFAULT_DEMO_ACCOUNT.orgId,
      mfaVerified: true,
      totpEnrolled: true,
      toastMessage: "Masuk sebagai Nadia Kusuma (Kinetix Automotive Lab).",
    });
  },
  registerAccount: ({ displayName, email, password, orgName, enableMfa }) => {
    const name = displayName.trim();
    const cleanEmail = email.trim().toLowerCase();
    const orgTitle = orgName.trim();
    if (name.length < 2) return "Nama lengkap minimal 2 karakter.";
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(cleanEmail)) return "Format email tidak valid.";
    if (password.length < 6) return "Password minimal 6 karakter.";
    if (orgTitle.length < 2) return "Nama organisasi / studio minimal 2 karakter.";

    const existing = get().accounts.find((a) => a.email.toLowerCase() === cleanEmail);
    if (existing) {
      return "Email sudah terdaftar. Silakan masuk melalui halaman Login.";
    }

    const slug = orgTitle
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-|-$/g, "") || "studio";
    const newOrgId = `org-${Date.now()}`;
    const newUserId = `u-${Date.now()}`;
    const newAccount: UserAccount = {
      id: newUserId,
      displayName: name,
      email: cleanEmail,
      passwordHash: password,
      orgId: newOrgId,
      orgName: orgTitle,
      role: "ORG_OWNER",
      mfaEnabled: enableMfa,
      avatarColor: "#F2542D",
      initials: makeInitials(name),
      createdAt: new Date().toISOString(),
    };

    const newOrg: OrganizationDto = {
      id: newOrgId,
      name: orgTitle,
      slug,
      tier: "PRO",
      status: "ACTIVE",
      storage_quota_bytes: 100 * 1024 * 1024 * 1024,
      storage_used_bytes: 4 * 1024 * 1024 * 1024,
      created_at: new Date().toISOString(),
    };

    const starterSceneId = `scene-starter-${Date.now()}`;
    const starterScene: SceneDto = {
      id: starterSceneId,
      org_id: newOrgId,
      workspace_id: `ws-${Date.now()}`,
      name: `${orgTitle} — Hero Prototype v1`,
      slug: `${slug}-hero-v1`,
      description: "Starter 3D production scene provisioned automatically on studio registration.",
      budget: {
        max_poly_budget: 150000,
        max_vram_mb: 128,
        max_draw_calls: 120,
        max_texture_res: 2048,
      },
      created_at: new Date().toISOString(),
    };

    const nextAccounts = [newAccount, ...get().accounts];
    safeWriteJson(ACCOUNTS_STORAGE_KEY, nextAccounts);
    safeWriteJson(AUTH_STORAGE_KEY, newAccount);

    set((s) => ({
      accounts: nextAccounts,
      currentUser: newAccount,
      organizations: [newOrg, ...s.organizations],
      activeOrgId: newOrgId,
      scenes: [starterScene, ...s.scenes],
      sceneStatuses: { ...s.sceneStatuses, [starterSceneId]: "WIP" },
      activeSceneId: starterSceneId,
      mfaVerified: true,
      totpEnrolled: enableMfa,
      toastMessage: `Workspace "${orgTitle}" siap digunakan!`,
    }));
    return null;
  },
  logoutAccount: () => {
    liveWsClientInstance?.disconnect();
    liveWsClientInstance = null;
    apiClient.setAccessToken(null);
    safeWriteJson(AUTH_STORAGE_KEY, null);
    set({
      currentUser: null,
      connectionMode: "DEMO_OFFLINE",
      liveWsState: "DISCONNECTED",
      toastMessage: "Anda telah keluar dari sesi TESSERA Studio.",
    });
    navigateTo("/");
  },

  toastMessage: null,
  showToast: (toastMessage) => set({ toastMessage }),
  clearToast: () => set({ toastMessage: null }),

  organizations: [
    {
      id: ORG_ID,
      name: "Kinetix Automotive Lab",
      slug: "kinetix-auto",
      tier: "ENTERPRISE",
      status: "ACTIVE",
      storage_quota_bytes: 500 * 1024 * 1024 * 1024,
      storage_used_bytes: 184 * 1024 * 1024 * 1024,
      created_at: "2026-01-14T08:00:00Z",
    },
    {
      id: "org-0002-orbital-robotics",
      name: "Orbital Robotics CAD",
      slug: "orbital-robotics",
      tier: "PRO",
      status: "ACTIVE",
      storage_quota_bytes: 100 * 1024 * 1024 * 1024,
      storage_used_bytes: 62 * 1024 * 1024 * 1024,
      created_at: "2026-04-02T10:30:00Z",
    },
  ],
  activeOrgId: initialSession?.orgId ?? ORG_ID,
  workspaces: [
    {
      id: WS_ID,
      org_id: ORG_ID,
      name: "EV Powertrain Studio",
      slug: "ev-powertrain",
      default_budget: {
        max_poly_budget: 150000,
        max_vram_mb: 128,
        max_draw_calls: 120,
        max_texture_res: 2048,
      },
      created_at: "2026-01-14T08:05:00Z",
    },
  ],
  activeWorkspaceId: WS_ID,
  setActiveOrg: (activeOrgId) => set({ activeOrgId }),
  mfaVerified: true,
  setMfaVerified: (mfaVerified) => set({ mfaVerified }),
  totpEnrolled: initialSession?.mfaEnabled ?? true,
  setTotpEnrolled: (totpEnrolled) => set({ totpEnrolled }),

  scenes: [
    {
      id: SCENE_ID,
      org_id: ORG_ID,
      workspace_id: WS_ID,
      name: "EV-09 Carbon Monocoque Chassis",
      slug: "ev09-monocoque-chassis",
      description: "Production wind-tunnel PBR hero assembly with active aero diffuser.",
      budget: {
        max_poly_budget: 150000,
        max_vram_mb: 128,
        max_draw_calls: 120,
        max_texture_res: 2048,
      },
      created_at: "2026-11-18T09:15:00Z",
    },
    {
      id: "scene-0002-rotor-hub",
      org_id: ORG_ID,
      workspace_id: WS_ID,
      name: "Titanium Brake Rotor & Caliper",
      slug: "titanium-brake-rotor",
      description: "High-precision ventilated disc assembly for interactive configurator.",
      budget: {
        max_poly_budget: 85000,
        max_vram_mb: 64,
        max_draw_calls: 48,
        max_texture_res: 2048,
      },
      created_at: "2026-12-01T14:22:00Z",
    },
    {
      id: "scene-0003-cockpit-hmi",
      org_id: ORG_ID,
      workspace_id: WS_ID,
      name: "Tactile Cockpit Console Unit",
      slug: "tactile-cockpit-console",
      description: "Anodized aluminum rotary dials and OLED cluster housing.",
      budget: {
        max_poly_budget: 120000,
        max_vram_mb: 96,
        max_draw_calls: 80,
        max_texture_res: 2048,
      },
      created_at: "2026-12-08T11:05:00Z",
    },
  ],
  sceneStatuses: {
    [SCENE_ID]: "QA_GATE",
    "scene-0002-rotor-hub": "APPROVED",
    "scene-0003-cockpit-hmi": "WIP",
  },
  activeSceneId: SCENE_ID,
  setActiveSceneId: (activeSceneId) => set({ activeSceneId }),
  openSceneInStudio: (sceneId, subSection) => {
    set({ activeSceneId: sceneId });
    const encoded = encodeURIComponent(sceneId);
    navigateTo(subSection ? `/studio/${encoded}/${subSection}` : `/studio/${encoded}`);
  },
  addScene: (scene) =>
    set((s) => ({
      scenes: [scene, ...s.scenes],
      sceneStatuses: { ...s.sceneStatuses, [scene.id]: "WIP" },
      activeSceneId: scene.id,
      toastMessage: `Scene "${scene.name}" berhasil dibuat dengan branch main.`,
    })),
  createSceneAsync: async (req) => {
    if (get().connectionMode === "LIVE_BACKEND" && apiClient.getAccessToken()) {
      try {
        const created = await apiClient.createScene(req);
        const updatedBranches = await apiClient.listBranches(created.id);
        set((s) => ({
          scenes: [created, ...s.scenes],
          sceneStatuses: { ...s.sceneStatuses, [created.id]: "WIP" },
          activeSceneId: created.id,
          branches: updatedBranches.length > 0 ? updatedBranches : s.branches,
          activeBranchId: updatedBranches[0]?.id ?? s.activeBranchId,
          toastMessage: `Scene "${created.name}" berhasil disimpan ke PostgreSQL.`,
        }));
        return created;
      } catch {
        // Fallback locally if server rejects or disconnects
      }
    }
    const localScene: SceneDto = {
      id: `scene-${Date.now()}`,
      org_id: get().activeOrgId,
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
  duplicateScene: (sceneId) =>
    set((s) => {
      const orig = s.scenes.find((x) => x.id === sceneId);
      if (!orig) return s;
      const copyId = `scene-copy-${Date.now()}`;
      const copy: SceneDto = {
        ...orig,
        id: copyId,
        name: `${orig.name} (Copy)`,
        slug: `${orig.slug}-copy`,
        created_at: new Date().toISOString(),
      };
      return {
        scenes: [copy, ...s.scenes],
        sceneStatuses: { ...s.sceneStatuses, [copyId]: "WIP" },
        toastMessage: `Duplikat "${copy.name}" dibuat.`,
      };
    }),
  deleteScene: (sceneId) =>
    set((s) => {
      if (s.scenes.length <= 1) {
        return { toastMessage: "Minimal satu scene harus tetap ada di workspace." };
      }
      const nextScenes = s.scenes.filter((x) => x.id !== sceneId);
      const nextActive =
        s.activeSceneId === sceneId ? (nextScenes[0]?.id ?? s.activeSceneId) : s.activeSceneId;
      return {
        scenes: nextScenes,
        activeSceneId: nextActive,
        toastMessage: "Scene dihapus dari katalog workspace.",
      };
    }),

  branches: [
    {
      id: BRANCH_MAIN,
      org_id: ORG_ID,
      scene_id: SCENE_ID,
      name: "main",
      is_main: true,
      parent_branch_id: null,
      base_snapshot_id: "snap-001",
      head_snapshot_id: "snap-004",
      active_asset_version_id: ASSET_VER_ID,
      status: "OPEN",
      review_status: "QA_GATE",
      is_release_locked: false,
      release_locked_at: null,
    },
    {
      id: BRANCH_AERO,
      org_id: ORG_ID,
      scene_id: SCENE_ID,
      name: "feat/active-diffuser-v2",
      is_main: false,
      parent_branch_id: BRANCH_MAIN,
      base_snapshot_id: "snap-002",
      head_snapshot_id: "snap-005",
      active_asset_version_id: ASSET_VER_ID,
      status: "OPEN",
      review_status: "WIP",
      is_release_locked: false,
      release_locked_at: null,
    },
  ],
  activeBranchId: BRANCH_MAIN,
  setActiveBranch: (activeBranchId) => set({ activeBranchId }),
  forkBranch: (name) =>
    set((s) => {
      const parent = s.branches.find((b) => b.id === s.activeBranchId) ?? s.branches[0];
      if (!parent) return s;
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
      return {
        branches: [...s.branches, forked],
        activeBranchId: forked.id,
        toastMessage: `Branch "${name}" berhasil di-fork dari ${parent.name}.`,
      };
    }),

  activeGlbUrl: null,
  activeGlbFileName: null,
  setActiveGlb: (activeGlbUrl, activeGlbFileName) => set({ activeGlbUrl, activeGlbFileName }),
  nodes: [
    {
      id: "root/chassis",
      name: "chassis_monocoque",
      depth: 0,
      parentId: null,
      position: [0, 0, 0],
      lockedBy: null,
    },
    {
      id: "root/chassis/wheel_fl",
      name: "wheel_assembly_fl",
      depth: 1,
      parentId: "root/chassis",
      position: [-1.15, -0.45, 0.95],
      lockedBy: { displayName: "Raka", fencingToken: 42, color: "#22D3EE" },
    },
    {
      id: "root/chassis/spoiler_rear",
      name: "aero_spoiler_rear",
      depth: 1,
      parentId: "root/chassis",
      position: [0, 0.72, -1.25],
      lockedBy: null,
    },
    {
      id: "root/chassis/intake_duct",
      name: "front_intake_duct",
      depth: 1,
      parentId: "root/chassis",
      position: [0, -0.1, 1.2],
      lockedBy: { displayName: "Sinta", fencingToken: 47, color: "#FBBF24" },
    },
    {
      id: "root/lighting/key_rig",
      name: "studio_key_light_rig",
      depth: 0,
      parentId: null,
      position: [2.4, 3.2, 2.0],
      lockedBy: null,
    },
  ],
  selectedNodeId: "root/chassis/spoiler_rear",
  selectNode: (selectedNodeId) => set({ selectedNodeId }),
  nextFencingToken: 49,
  toggleNodeLock: (id) =>
    set((s) => {
      const me = s.currentUser?.displayName.split(" ")[0] ?? "You";
      const target = s.nodes.find((n) => n.id === id);
      if (!target) return s;
      // If locked by someone else, refuse stealing
      if (target.lockedBy && target.lockedBy.displayName !== me) {
        return {
          toastMessage: `Node terkunci oleh ${target.lockedBy.displayName} (fencing token #${target.lockedBy.fencingToken}).`,
        };
      }
      if (target.lockedBy && target.lockedBy.displayName === me) {
        if (liveWsClientInstance && s.liveWsState === "CONNECTED") {
          liveWsClientInstance.sendReleaseNodeLock(id, target.lockedBy.fencingToken);
        }
        return {
          nodes: s.nodes.map((n) => (n.id === id ? { ...n, lockedBy: null } : n)),
          toastMessage: `Lock pada ${target.name} dilepas.`,
        };
      }
      const token = s.nextFencingToken;
      if (liveWsClientInstance && s.liveWsState === "CONNECTED") {
        liveWsClientInstance.sendAcquireNodeLock(id, crypto.randomUUID());
      }
      return {
        nextFencingToken: token + 1,
        nodes: s.nodes.map((n) =>
          n.id === id
            ? { ...n, lockedBy: { displayName: me, fencingToken: token, color: "#F2542D" } }
            : n
        ),
        toastMessage: `Lock diperoleh pada ${target.name} (token #${token}).`,
      };
    }),
  setNodePosition: (id, position) =>
    set((s) => {
      const rounded: [number, number, number] = [
        Math.round(position[0] * 100) / 100,
        Math.round(position[1] * 100) / 100,
        Math.round(position[2] * 100) / 100,
      ];
      const nodes = s.nodes.map((n) => (n.id === id ? { ...n, position: rounded } : n));
      if (liveWsClientInstance && s.liveWsState === "CONNECTED") {
        const target = s.nodes.find((n) => n.id === id);
        const bytes = new TextEncoder().encode(JSON.stringify({ id, position: rounded }));
        liveWsClientInstance.sendCrdtUpdate(
          crypto.randomUUID(),
          `${Date.now().toString(16)}`,
          bytes,
          target?.lockedBy
            ? [{ node_uuid_path: id, fencing_token: target.lockedBy.fencingToken }]
            : []
        );
      }
      return { nodes, serverAckCursor: s.serverAckCursor + 1 };
    }),
  updateNodePosition: (id, axis, delta) =>
    set((s) => {
      const idx = axis === "X" ? 0 : axis === "Y" ? 1 : 2;
      const nodes = s.nodes.map((n) => {
        if (n.id !== id) return n;
        const next: [number, number, number] = [...n.position];
        next[idx] = Math.round((next[idx] + delta) * 100) / 100;
        return { ...n, position: next };
      });
      if (s.isOffline) {
        const queued: OfflineOpItem = {
          clientOpId: `019b12a0-${Math.floor(Math.random() * 9000 + 1000)}-7abc-8def-${Date.now().toString(16).slice(-12)}`,
          nodeUuidPath: id,
          fencingToken: 48,
          payloadHash: `${Date.now().toString(16)}a84c9e01f2d7`,
          status: "PENDING",
          reason: null,
          createdAt: new Date().toISOString().slice(11, 19),
        };
        return { nodes, offlineOps: [...s.offlineOps, queued] };
      }
      return { nodes, serverAckCursor: s.serverAckCursor + 1 };
    }),
  shadingMode: "Lit PBR",
  setShadingMode: (shadingMode) => set({ shadingMode }),
  cameraMode: "Orbit",
  setCameraMode: (cameraMode) => set({ cameraMode }),
  activeGizmoAxis: "Y",
  setActiveGizmoAxis: (activeGizmoAxis) => set({ activeGizmoAxis }),
  assetStreamStage: "RAW_GLB_FALLBACK",
  triggerHotSwap: () => set({ assetStreamStage: "MESHOPT_KTX2_HOTSWAPPED" }),
  remoteCursors: [
    { userId: "u-raka", displayName: "Raka", color: "#22D3EE", position: [-1.1, 0.35, 0.9] },
    { userId: "u-sinta", displayName: "Sinta", color: "#FBBF24", position: [0.85, 0.5, -0.6] },
  ],

  annotations: [
    {
      id: "pin-01",
      branch_id: BRANCH_MAIN,
      asset_version_id: ASSET_VER_ID,
      pin_number: 1,
      position: { x: 0.2, y: 0.75, z: -1.1 },
      normal: { x: 0, y: 1, z: 0 },
      camera_position: { x: 2.6, y: 1.9, z: -2.8 },
      camera_target: { x: 0, y: 0.6, z: -1.1 },
      title: "Trailing edge carbon weave seam",
      body: "Check normal seam along rear spoiler flap under grazing rim light.",
      severity: "MINOR",
      status: "OPEN",
      author_user_id: "u-director",
      author_guest_link_id: null,
      guest_display_name: null,
      created_at: "2026-12-12T08:14:00Z",
    },
    {
      id: "pin-02",
      branch_id: BRANCH_MAIN,
      asset_version_id: ASSET_VER_ID,
      pin_number: 2,
      position: { x: -1.0, y: -0.25, z: 0.95 },
      normal: { x: -1, y: 0, z: 0 },
      camera_position: { x: -3.2, y: 0.8, z: 2.6 },
      camera_target: { x: -1.0, y: -0.25, z: 0.95 },
      title: "Brake duct clearance clipping",
      body: "Caliper housing clips inner fender at full steering lock. Must resolve before QA sign-off.",
      severity: "BLOCKER",
      status: "OPEN",
      author_user_id: "u-director",
      author_guest_link_id: null,
      guest_display_name: null,
      created_at: "2026-12-12T09:02:00Z",
    },
  ],
  activePinId: "pin-02",
  setActivePinId: (activePinId) => set({ activePinId }),
  dropPin: (title, severity, pos = [0.4, 0.45, 0.6]) =>
    set((s) => {
      const nextNum = s.annotations.length + 1;
      const pin: SpatialAnnotationDto = {
        id: `pin-0${nextNum}-${Date.now()}`,
        branch_id: s.activeBranchId,
        asset_version_id: ASSET_VER_ID,
        pin_number: nextNum,
        position: { x: pos[0], y: pos[1], z: pos[2] },
        normal: { x: 0, y: 1, z: 0 },
        camera_position: { x: pos[0] + 2.4, y: pos[1] + 1.4, z: pos[2] + 2.4 },
        camera_target: { x: pos[0], y: pos[1], z: pos[2] },
        title,
        body: "Anchored directly on mesh surface via raycast.",
        severity,
        status: "OPEN",
        author_user_id: "u-director",
        author_guest_link_id: null,
        guest_display_name: null,
        created_at: new Date().toISOString(),
      };
      return { annotations: [...s.annotations, pin], activePinId: pin.id };
    }),
  resolvePin: (id, status) =>
    set((s) => ({
      annotations: s.annotations.map((a) => (a.id === id ? { ...a, status } : a)),
    })),

  isOffline: false,
  toggleOffline: () => set((s) => ({ isOffline: !s.isOffline })),
  serverAckCursor: 1428,
  offlineOps: [
    {
      clientOpId: "019b12a0-4f82-7b11-8c04-9e2a1f44b901",
      nodeUuidPath: "root/chassis/spoiler_rear",
      fencingToken: 48,
      payloadHash: "8f94e2c1...c91a",
      status: "PENDING",
      reason: null,
      createdAt: "18:24:11",
    },
  ],
  rollbackBanner: null,
  dismissRollbackBanner: () => set({ rollbackBanner: null }),
  simulateStaleLockRollback: () =>
    set((s) => ({
      rollbackBanner: {
        clientOpId: "019b12a0-4f82-7b11-8c04-9e2a1f44b901",
        nodeUuidPath: "root/chassis/wheel_fl",
        errorCode: "ERR_STALE_FENCING_TOKEN",
        message:
          "Selective rollback applied to 'root/chassis/wheel_fl' — lock #41 expired and Raka holds #42. Other offline ops preserved.",
        occurredAtMs: Date.now(),
      },
      offlineOps: [
        ...s.offlineOps,
        {
          clientOpId: "019b12a0-9d01-7e22-a311-5b91e0aa1102",
          nodeUuidPath: "root/chassis/wheel_fl",
          fencingToken: 41,
          payloadHash: "3b19a0f4...8d2e",
          status: "ROLLED_BACK",
          reason: "ERR_STALE_FENCING_TOKEN (active holder: Raka • #42)",
          createdAt: "18:25:04",
        },
      ],
    })),
  flushOfflineQueue: () =>
    set((s) => {
      const pendingCount = s.offlineOps.filter((o) => o.status === "PENDING").length;
      return {
        isOffline: false,
        serverAckCursor: s.serverAckCursor + pendingCount,
        offlineOps: s.offlineOps.filter((o) => o.status !== "PENDING"),
      };
    }),

  mergeConflicts: [
    {
      conflict_id: "root/chassis/spoiler_rear::transform",
      node_uuid_path: "root/chassis/spoiler_rear",
      property_kind: "TRANSFORM",
      base_value: [0, 0.72, -1.25],
      source_value: [0, 0.84, -1.32],
      target_value: [0, 0.78, -1.25],
    },
    {
      conflict_id: "root/chassis/intake_duct::material",
      node_uuid_path: "root/chassis/intake_duct",
      property_kind: "MATERIAL",
      base_value: { roughness: 0.45, clearcoat: 0.2 },
      source_value: { roughness: 0.18, clearcoat: 0.9 },
      target_value: { roughness: 0.35, clearcoat: 0.5 },
    },
    {
      conflict_id: "scene::active_asset_version_id",
      node_uuid_path: "scene",
      property_kind: "ASSET_VERSION_DRIFT",
      base_value: "v2 (114,200 tris)",
      source_value: "v3-aero (118,400 tris)",
      target_value: "v3-main (116,900 tris)",
    },
  ],
  mergeResolutions: {},
  setMergeResolution: (conflictId, strategy) =>
    set((s) => {
      const next = { ...s.mergeResolutions, [conflictId]: strategy };
      const allResolved = s.mergeConflicts.every((c) => Boolean(next[c.conflict_id]));
      return {
        mergeResolutions: next,
        mergeStatus: allResolved ? "READY_TO_MERGE" : "CONFLICT_DETECTED",
      };
    }),
  mergeStatus: "CONFLICT_DETECTED",
  commitSemanticMerge: () =>
    set((s) => ({
      mergeStatus: "MERGED",
      serverAckCursor: s.serverAckCursor + 1,
      auditLogs: [
        {
          id: `audit-${Date.now()}`,
          org_id: ORG_ID,
          chain_sequence: s.auditLogs.length + 1,
          actor_type: "USER",
          actor_user_id: "u-director",
          actor_guest_link_id: null,
          action: "BRANCH_MERGED",
          resource_type: "branch_merge_request",
          resource_id: "mr-001",
          branch_id: BRANCH_MAIN,
          before_state: { head_snapshot_id: "snap-004", conflicts: 3 },
          after_state: { head_snapshot_id: "snap-006", status: "MERGED" },
          prev_hash: s.auditLogs[s.auditLogs.length - 1]?.event_hash ?? "0".repeat(64),
          event_hash: "f418c902a7b63d90118ef2219c0a8b44e5d201a7c8b4e3129a7f6c1109e2d4a1",
          created_at: new Date().toISOString(),
        },
        ...s.auditLogs,
      ],
    })),

  members: [
    {
      id: "mem-1",
      org_id: ORG_ID,
      workspace_id: WS_ID,
      user_id: "u-director",
      email: "nadia@kinetix.studio",
      displayName: "Nadia Kusuma",
      orgRole: "ORG_OWNER",
      role: "ADMIN",
      can_approve_release: true,
      status: "ACTIVE",
    },
    {
      id: "mem-2",
      org_id: ORG_ID,
      workspace_id: WS_ID,
      user_id: "u-raka",
      email: "raka@kinetix.studio",
      displayName: "Raka Pratama",
      orgRole: "MEMBER",
      role: "TECH_ARTIST",
      can_approve_release: false,
      status: "ACTIVE",
    },
    {
      id: "mem-3",
      org_id: ORG_ID,
      workspace_id: WS_ID,
      user_id: "u-sinta",
      email: "sinta@kinetix.studio",
      displayName: "Sinta Mahendra",
      orgRole: "ORG_ADMIN",
      role: "REVIEWER",
      can_approve_release: true,
      status: "ACTIVE",
    },
  ],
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

  guestLinks: [
    {
      id: "glink-1",
      branch_id: BRANCH_MAIN,
      label: "OEM Executive Review — Stuttgart",
      watermark_text: "CONFIDENTIAL • KINETIX OEM PREVIEW",
      allow_commenting: true,
      max_views: 25,
      view_count: 14,
      expires_at: "2026-12-20T23:59:59Z",
      revoked_at: null,
    },
    {
      id: "glink-2",
      branch_id: BRANCH_AERO,
      label: "External CFD Contractor",
      watermark_text: "NDA-2026 • DO NOT REDISTRIBUTE",
      allow_commenting: false,
      max_views: 10,
      view_count: 10,
      expires_at: "2026-12-15T12:00:00Z",
      revoked_at: "2026-12-11T16:40:00Z",
    },
  ],
  lastOneTimeGuestToken: null,
  createGuestLink: (label, watermark, maxViews, allowComment) =>
    set((s) => {
      const rand = new Uint8Array(32);
      crypto.getRandomValues(rand);
      const rawToken = Array.from(rand, (b) => b.toString(16).padStart(2, "0")).join("");
      const link: GuestShareLinkDto = {
        id: `glink-${Date.now()}`,
        branch_id: s.activeBranchId,
        label,
        watermark_text: watermark,
        allow_commenting: allowComment,
        max_views: maxViews,
        view_count: 0,
        expires_at: new Date(Date.now() + 7 * 86400_000).toISOString(),
        revoked_at: null,
      };
      return {
        guestLinks: [link, ...s.guestLinks],
        lastOneTimeGuestToken: rawToken,
      };
    }),
  clearOneTimeGuestToken: () => set({ lastOneTimeGuestToken: null }),
  revokeGuestLink: (id) =>
    set((s) => ({
      guestLinks: s.guestLinks.map((g) =>
        g.id === id ? { ...g, revoked_at: new Date().toISOString() } : g
      ),
    })),
  guestPresentationRevoked: false,
  setGuestPresentationRevoked: (guestPresentationRevoked) => set({ guestPresentationRevoked }),

  budgetOverridePct: null,
  budgetOverrideReason: null,
  applyBoundedOverride: (pct, reason) => {
    if (pct <= 0 || pct > 25) return "Override ceiling exceeded: maximum allowed is +25.00%.";
    if (reason.trim().length < 20) return "Written justification must be at least 20 characters.";
    set({ budgetOverridePct: pct, budgetOverrideReason: reason.trim() });
    return null;
  },
  releaseGates: () => {
    const s = get();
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
        passed: s.mfaVerified,
        detail: s.mfaVerified
          ? "can_approve_release = TRUE • TOTP MFA session verified"
          : "TOTP MFA verification required",
      },
      {
        gate_number: 6,
        gate_key: "ZERO_OPEN_MERGE_REQUESTS",
        passed: openMrs === 0,
        detail: `${openMrs} open merge request(s) targeting main`,
      },
    ];
  },
  finalizeReleaseLock: (totpCode) => {
    const s = get();
    if (!/^\d{6}$/.test(totpCode.trim())) return "Enter a valid 6-digit TOTP MFA code.";
    const gates = s.releaseGates();
    const failed = gates.filter((g) => !g.passed);
    if (failed.length > 0) {
      return `Release blocked: ${failed.length} gate(s) failed (${failed.map((f) => f.gate_key).join(", ")}).`;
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
    return null;
  },

  lastAuditReport: null,
  setLastAuditReport: (lastAuditReport) => set({ lastAuditReport }),

  workerJobs: [
    {
      id: "job-01",
      asset_version_id: ASSET_VER_ID,
      job_type: "SERVER_VALIDATE",
      status: "COMPLETED",
      attempt_count: 1,
      max_attempts: 3,
      worker_id: "tessera-worker-01",
      worker_attempt_id: "att-901a-44c1",
      lease_expires_at: null,
      error_message: null,
    },
    {
      id: "job-02",
      asset_version_id: ASSET_VER_ID,
      job_type: "GEOMETRY_COMPRESS",
      status: "COMPLETED",
      attempt_count: 1,
      max_attempts: 3,
      worker_id: "tessera-worker-01",
      worker_attempt_id: "att-901b-71e0",
      lease_expires_at: null,
      error_message: null,
    },
    {
      id: "job-03",
      asset_version_id: ASSET_VER_ID,
      job_type: "KTX2_TRANSCODE",
      status: "RUNNING",
      attempt_count: 1,
      max_attempts: 3,
      worker_id: "tessera-worker-02",
      worker_attempt_id: "att-902f-8a19",
      lease_expires_at: new Date(Date.now() + 34_000).toISOString(),
      error_message: null,
    },
    {
      id: "job-04",
      asset_version_id: ASSET_VER_ID,
      job_type: "LOD_GENERATE",
      status: "QUEUED",
      attempt_count: 0,
      max_attempts: 3,
      worker_id: null,
      worker_attempt_id: null,
      lease_expires_at: null,
      error_message: null,
    },
    {
      id: "job-05",
      asset_version_id: "av-0002-legacy",
      job_type: "THUMBNAIL_RENDER",
      status: "DEAD_LETTER",
      attempt_count: 3,
      max_attempts: 3,
      worker_id: null,
      worker_attempt_id: null,
      lease_expires_at: null,
      error_message: "worker lease expired 3/3; raw_storage_key preserved",
    },
  ],
  derivedArtifacts: [
    {
      id: "art-01",
      asset_version_id: ASSET_VER_ID,
      artifact_type: "MESHOPT_GLB",
      storage_key: "kinetix/ev09/v3/geometry_meshopt.glb",
      size_bytes: 11_420_800,
      sha256_hash: "8f94e2c177a918b34e01d8a55209f10b4c1a9d82e3f019447a6c118200f1c91a",
      compression_codec: "meshopt",
      lod_level: null,
      created_at: "2026-12-12T09:12:04Z",
    },
    {
      id: "art-02",
      asset_version_id: ASSET_VER_ID,
      artifact_type: "KTX2_TEXTURES",
      storage_key: "kinetix/ev09/v3/textures_ktx2_pack.json",
      size_bytes: 4_812_400,
      sha256_hash: "3c11a84901fe992b10c55409887aa21f4421bc90d31a88e02f1099c4a7b8221e",
      compression_codec: "ktx2-uastc",
      lod_level: null,
      created_at: "2026-12-12T09:12:19Z",
    },
    {
      id: "art-03",
      asset_version_id: ASSET_VER_ID,
      artifact_type: "LOD1",
      storage_key: "kinetix/ev09/v3/lod1_manifest.json",
      size_bytes: 5_210_112,
      sha256_hash: "9a02e71144cd9081b33290ff1a84c2017d9a4410bc8812f309e112ab44098810",
      compression_codec: "meshopt-simplifier",
      lod_level: 1,
      created_at: "2026-12-12T09:12:31Z",
    },
  ],

  snapshots: [
    {
      id: "snap-001",
      branchName: "main",
      sequence: 0,
      reason: "INITIAL",
      sha256Short: "1a04f9...88c1",
      createdAt: "2026-12-10 09:00",
      author: "Nadia Kusuma",
    },
    {
      id: "snap-002",
      branchName: "main",
      sequence: 612,
      reason: "PERIODIC",
      sha256Short: "4e91c2...10fa",
      createdAt: "2026-12-11 13:45",
      author: "Raka Pratama",
    },
    {
      id: "snap-003",
      branchName: "feat/active-diffuser-v2",
      sequence: 840,
      reason: "PRE_MERGE",
      sha256Short: "7c20b8...42dd",
      createdAt: "2026-12-12 07:30",
      author: "Raka Pratama",
    },
    {
      id: "snap-004",
      branchName: "main",
      sequence: 1428,
      reason: "PERIODIC",
      sha256Short: "9b81e4...d09e",
      createdAt: "2026-12-12 10:15",
      author: "Sinta Mahendra",
    },
  ],

  auditLogs: [
    {
      id: "audit-892",
      org_id: ORG_ID,
      chain_sequence: 892,
      actor_type: "USER",
      actor_user_id: "u-director",
      actor_guest_link_id: null,
      action: "BOUNDED_BUDGET_OVERRIDE_REQUESTED",
      resource_type: "asset_version",
      resource_id: ASSET_VER_ID,
      branch_id: BRANCH_MAIN,
      before_state: { budget_status: "EXCEEDED", triangle_count: 162400 },
      after_state: { budget_status: "OVERRIDDEN", override_pct: 10.0 },
      prev_hash: "2b90c811f4e1098a3c44b7120091e8aa7120c994a1f88201e77c901244ab8101",
      event_hash: "8f94e2a10c918b73f011e822a449d012bc77810e9a4412b0c881092a1f44c91a",
      created_at: "2026-12-12T10:04:12Z",
    },
    {
      id: "audit-891",
      org_id: ORG_ID,
      chain_sequence: 891,
      actor_type: "USER",
      actor_user_id: "u-raka",
      actor_guest_link_id: null,
      action: "ASSET_UPLOAD_VERIFIED",
      resource_type: "asset_version",
      resource_id: ASSET_VER_ID,
      branch_id: BRANCH_MAIN,
      before_state: { status: "UPLOADING", parts_completed: 6 },
      after_state: { status: "COMPLETED", sha256_verified: true, actual_size_bytes: 31457280 },
      prev_hash: "7a11e904d2c8810b5f22a0918830d771e204b819c77012a4f9910c8412aa0029",
      event_hash: "2b90c811f4e1098a3c44b7120091e8aa7120c994a1f88201e77c901244ab8101",
      created_at: "2026-12-12T09:11:48Z",
    },
    {
      id: "audit-890",
      org_id: ORG_ID,
      chain_sequence: 890,
      actor_type: "USER",
      actor_user_id: "u-director",
      actor_guest_link_id: null,
      action: "GUEST_SHARE_LINK_CREATED",
      resource_type: "guest_share_link",
      resource_id: "glink-1",
      branch_id: BRANCH_MAIN,
      before_state: null,
      after_state: { max_views: 25, allow_commenting: true, watermark: "CONFIDENTIAL" },
      prev_hash: "0000000000000000000000000000000000000000000000000000000000000000",
      event_hash: "7a11e904d2c8810b5f22a0918830d771e204b819c77012a4f9910c8412aa0029",
      created_at: "2026-12-11T17:30:00Z",
    },
  ],
  wormVerified: true,
  verifyWormChain: () => set({ wormVerified: true }),

  sessions: [
    {
      sessionId: "sess-a910",
      device: "Linux Workstation • Chrome 134",
      ip: "10.24.8.14",
      mfaVerified: true,
      lastSeen: "Active now",
      current: true,
    },
    {
      sessionId: "sess-b442",
      device: "iPad Pro Field Review • Safari",
      ip: "10.24.19.82",
      mfaVerified: true,
      lastSeen: "22m ago",
      current: false,
    },
  ],
  revokeSession: (sessionId) =>
    set((s) => ({ sessions: s.sessions.filter((x) => x.sessionId !== sessionId) })),
}));

export function createBudgetSpecFromForm(
  maxPoly: number,
  maxVram: number,
  maxDraws: number,
  maxTex: number
): TechnicalBudgetSpec {
  return {
    max_poly_budget: maxPoly,
    max_vram_mb: maxVram,
    max_draw_calls: maxDraws,
    max_texture_res: maxTex,
  };
}
