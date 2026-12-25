import { create } from "zustand";
import { apiClient, ApiClientError } from "../api/client";
import { navigateTo } from "../router/useAppRouter";
import { isSandboxEnabled, loadSandboxFixtures } from "../sandbox/runtime";
import type { ActiveSessionItem, UserAccount } from "../sandbox/types";
import type {
  OrgRole,
  OrganizationDto,
  SessionDto,
  WorkspaceDto,
} from "../types/protocol";
import { useGovernanceStore } from "./useGovernanceStore";
import { useSceneDocStore } from "./useSceneDocStore";

// Purge any legacy client-side auth storage entries if present from earlier builds.
try {
  if (typeof window !== "undefined") {
    window.localStorage.removeItem("tessera_v3_auth_session_v1");
    window.localStorage.removeItem("tessera_v3_accounts_v1");
  }
} catch {
  // Ignore restricted storage environments
}

function makeInitials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  const first = parts[0];
  const last = parts[parts.length - 1];
  if (!first) return "TS";
  if (parts.length === 1 || !last) return first.slice(0, 2).toUpperCase();
  return ((first[0] ?? "T") + (last[0] ?? "S")).toUpperCase();
}

function mapSessionDtosToItems(sessions: SessionDto[]): ActiveSessionItem[] {
  const ordered = [...sessions].sort(
    (a, b) => Date.parse(b.issued_at) - Date.parse(a.issued_at)
  );
  return ordered.map((session, index) => ({
    sessionId: session.session_id,
    device: `Web Session • ${session.org_role}`,
    ip: session.org_id.slice(0, 8),
    mfaVerified: session.mfa_verified,
    lastSeen: `expires ${session.expires_at}`,
    current: index === 0,
  }));
}

interface LiveIdentityContext {
  organizations: OrganizationDto[];
  workspaces: WorkspaceDto[];
  sessions: ActiveSessionItem[];
  role: OrgRole;
  orgId: string;
  orgName: string;
  workspaceId: string;
}

/**
 * Hydrates actual tenant identity from server endpoints instead of trusting
 * hardcoded sandbox orgs or a fabricated `ORG_OWNER` role (`SA7-15`, `SA7-25`).
 * Empty server lists are preserved as empty — never replaced by sandbox arrays.
 */
async function loadLiveIdentityContext(): Promise<LiveIdentityContext> {
  const [orgsRes, workspacesRes, sessionsRes] = await Promise.allSettled([
    apiClient.listOrganizations(),
    apiClient.listWorkspaces(),
    apiClient.listSessions(),
  ]);

  const organizations = orgsRes.status === "fulfilled" ? orgsRes.value : [];
  const workspaces = workspacesRes.status === "fulfilled" ? workspacesRes.value : [];
  const sessionDtos = sessionsRes.status === "fulfilled" ? sessionsRes.value.sessions : [];
  const sessions = mapSessionDtosToItems(sessionDtos);

  const newestSession = [...sessionDtos].sort(
    (a, b) => Date.parse(b.issued_at) - Date.parse(a.issued_at)
  )[0];
  const org =
    organizations.find((o) => o.id === newestSession?.org_id) ??
    organizations[0];
  const orgId = org?.id ?? newestSession?.org_id ?? "";
  const role: OrgRole = newestSession?.org_role ?? "MEMBER";
  const workspace =
    workspaces.find((w) => w.org_id === orgId) ?? workspaces[0];

  return {
    organizations,
    workspaces,
    sessions,
    role,
    orgId,
    orgName: org?.name ?? "",
    workspaceId: workspace?.id ?? "",
  };
}

export interface AuthState {
  connectionMode: "LIVE_BACKEND" | "DEMO_OFFLINE";
  isDemoSandbox: boolean;
  currentUser: UserAccount | null;
  organizations: OrganizationDto[];
  workspaces: WorkspaceDto[];
  activeOrgId: string;
  activeWorkspaceId: string;
  mfaVerified: boolean;
  totpEnrolled: boolean;
  mfaEnrollUri: string | null;
  toastMessage: string | null;
  sessions: ActiveSessionItem[];

  loginAccountAsync: (email: string, password: string, totpCode?: string) => Promise<string | null>;
  registerAccountAsync: (input: {
    displayName: string;
    email: string;
    password: string;
    orgName: string;
    enableMfa: boolean;
  }) => Promise<string | null>;
  enterDemoSandbox: () => Promise<void>;
  exitDemoSandbox: () => void;
  enrollMfaAsync: () => Promise<string | null>;
  verifyMfaAsync: (totpCode: string) => Promise<string | null>;
  clearMfaEnrollUri: () => void;
  logoutAccount: () => void;
  setActiveOrg: (orgId: string) => Promise<string | null>;
  setOrganizationsAndWorkspaces: (orgs: OrganizationDto[], workspaces: WorkspaceDto[]) => void;
  showToast: (message: string) => void;
  clearToast: () => void;
  refreshSessions: () => Promise<string | null>;
  revokeSession: (sessionId: string) => Promise<string | null>;
}

let orgSwitchSequence = 0;

function emptySessionState() {
  return {
    currentUser: null,
    organizations: [] as OrganizationDto[],
    workspaces: [] as WorkspaceDto[],
    activeOrgId: "",
    activeWorkspaceId: "",
    sessions: [] as ActiveSessionItem[],
    mfaVerified: false,
    totpEnrolled: false,
    mfaEnrollUri: null,
  };
}

export const useAuthStore = create<AuthState>((set, get) => ({
  connectionMode: "DEMO_OFFLINE",
  isDemoSandbox: false,
  currentUser: null,
  organizations: [],
  workspaces: [],
  activeOrgId: "",
  activeWorkspaceId: "",
  mfaVerified: false,
  totpEnrolled: false,
  mfaEnrollUri: null,
  toastMessage: null,
  sessions: [],

  loginAccountAsync: async (email, password, totpCode) => {
    try {
      const res = await apiClient.login({
        email: email.trim(),
        password,
        totp_code: totpCode && totpCode.trim().length > 0 ? totpCode.trim() : null,
      });
      const identity = await loadLiveIdentityContext();
      const liveAccount: UserAccount = {
        id: res.user.id,
        displayName: res.user.display_name,
        email: res.user.email,
        orgId: identity.orgId,
        orgName: identity.orgName,
        role: identity.role,
        mfaEnabled: res.user.totp_enabled,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      set({
        connectionMode: "LIVE_BACKEND",
        isDemoSandbox: false,
        currentUser: liveAccount,
        organizations: identity.organizations,
        workspaces: identity.workspaces,
        activeOrgId: identity.orgId,
        activeWorkspaceId: identity.workspaceId,
        sessions: identity.sessions,
        mfaVerified: res.mfa_verified || !res.mfa_required,
        totpEnrolled: res.user.totp_enabled,
        mfaEnrollUri: null,
        toastMessage: `Terhubung ke sync-server sebagai ${res.user.display_name}.`,
      });
      await useGovernanceStore.getState().hydrateLiveWorkspace(identity.orgId);
      return null;
    } catch (err) {
      if (err instanceof ApiClientError) {
        return err.isNetworkError
          ? "sync-server tidak terjangkau. Jalankan server atau masuk lewat UI Sandbox Mode (Offline Preview)."
          : err.message;
      }
      return "Gagal menghubungi server autentikasi.";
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
      const identity = await loadLiveIdentityContext();
      const liveAccount: UserAccount = {
        id: res.user.id,
        displayName: res.user.display_name,
        email: res.user.email,
        orgId: identity.orgId,
        orgName: identity.orgName || input.orgName.trim(),
        role: identity.role,
        mfaEnabled: res.user.totp_enabled,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      set({
        connectionMode: "LIVE_BACKEND",
        isDemoSandbox: false,
        currentUser: liveAccount,
        organizations: identity.organizations,
        workspaces: identity.workspaces,
        activeOrgId: identity.orgId,
        activeWorkspaceId: identity.workspaceId,
        sessions: identity.sessions,
        mfaVerified: res.mfa_verified || !res.mfa_required,
        totpEnrolled: res.user.totp_enabled,
        mfaEnrollUri: null,
        toastMessage: `Workspace "${input.orgName.trim()}" berhasil dibuat di PostgreSQL!`,
      });
      await useGovernanceStore.getState().hydrateLiveWorkspace(identity.orgId);
      return null;
    } catch (err) {
      if (err instanceof ApiClientError) {
        return err.isNetworkError
          ? "sync-server tidak terjangkau. Registrasi akun nyata memerlukan backend aktif."
          : err.message;
      }
      return "Gagal mendaftarkan akun di sync-server.";
    }
  },

  enterDemoSandbox: async () => {
    if (!isSandboxEnabled()) {
      get().showToast("UI Sandbox Mode dinonaktifkan pada build produksi ini.");
      return;
    }
    const fixtures = await loadSandboxFixtures();
    if (!fixtures) {
      get().showToast("Fixture UI Sandbox Mode gagal dimuat.");
      return;
    }
    useSceneDocStore.getState().disconnectLiveBranchWs();
    apiClient.setAccessToken(null);
    set({
      connectionMode: "DEMO_OFFLINE",
      isDemoSandbox: true,
      currentUser: fixtures.SANDBOX_PERSONA,
      organizations: fixtures.SANDBOX_ORGANIZATIONS,
      workspaces: fixtures.SANDBOX_WORKSPACES,
      activeOrgId: fixtures.SANDBOX_ORG_ID,
      activeWorkspaceId: fixtures.SANDBOX_WS_ID,
      sessions: fixtures.SANDBOX_SESSIONS,
      mfaVerified: false,
      totpEnrolled: false,
      mfaEnrollUri: null,
      toastMessage: "UI Sandbox Mode — Non-Production aktif (simulasi lokal tanpa autentikasi nyata).",
    });
    useSceneDocStore.getState().hydrateSandboxScene();
    useGovernanceStore.getState().hydrateSandboxWorkspace(fixtures.SANDBOX_ORG_ID);
  },

  exitDemoSandbox: () => {
    orgSwitchSequence += 1;
    useSceneDocStore.getState().disconnectLiveBranchWs();
    useSceneDocStore.getState().resetForLogout();
    useGovernanceStore.getState().resetForLogout();
    apiClient.setAccessToken(null);
    set({
      connectionMode: "DEMO_OFFLINE",
      isDemoSandbox: false,
      ...emptySessionState(),
      toastMessage: "Keluar dari UI Sandbox Mode.",
    });
    navigateTo("/");
  },

  enrollMfaAsync: async () => {
    if (get().isDemoSandbox || get().connectionMode !== "LIVE_BACKEND") {
      return "TOTP MFA enrollment hanya tersedia saat terhubung ke sync-server.";
    }
    try {
      const res = await apiClient.enrollMfa();
      set({
        mfaEnrollUri: res.otpauth_uri,
        totpEnrolled: true,
        toastMessage: "Secret TOTP MFA dibuat di server (terenkripsi AES-256-GCM).",
      });
      return null;
    } catch (err) {
      return err instanceof Error ? err.message : "Gagal memulai enrollment TOTP MFA.";
    }
  },

  verifyMfaAsync: async (totpCode) => {
    const code = totpCode.trim();
    if (!/^\d{6}$/.test(code)) {
      return "Kode TOTP MFA harus berupa 6 digit angka (RFC 6238).";
    }
    if (get().isDemoSandbox || get().connectionMode !== "LIVE_BACKEND") {
      return "Verifikasi TOTP MFA nyata memerlukan koneksi ke sync-server.";
    }
    try {
      const res = await apiClient.verifyMfa({ totp_code: code });
      set((s) => ({
        mfaVerified: res.mfa_enabled,
        totpEnrolled: res.mfa_enabled,
        mfaEnrollUri: null,
        currentUser: s.currentUser ? { ...s.currentUser, mfaEnabled: res.mfa_enabled } : null,
        toastMessage: "Verifikasi TOTP MFA dikonfirmasi oleh sync-server.",
      }));
      return null;
    } catch (err) {
      return err instanceof Error ? err.message : "Kode TOTP MFA tidak valid.";
    }
  },

  clearMfaEnrollUri: () => set({ mfaEnrollUri: null }),

  logoutAccount: () => {
    const wasLive = get().connectionMode === "LIVE_BACKEND";
    if (wasLive) {
      // Invoke before clearing the in-memory access token so the request captures
      // the Authorization header synchronously, then purge all tenant state.
      void apiClient.logoutSession().catch(() => undefined);
    }
    apiClient.setAccessToken(null);
    orgSwitchSequence += 1;
    useSceneDocStore.getState().resetTenantSceneState();
    useSceneDocStore.getState().resetForLogout();
    useGovernanceStore.getState().resetForLogout();
    set({
      isDemoSandbox: false,
      connectionMode: "DEMO_OFFLINE",
      ...emptySessionState(),
      toastMessage: "Anda telah keluar dari sesi TESSERA Studio.",
    });
    navigateTo("/");
  },

  setActiveOrg: async (activeOrgId) => {
    const state = get();
    const targetOrg = state.organizations.find((o) => o.id === activeOrgId);
    if (!targetOrg) {
      const msg = "Organisasi tujuan tidak ditemukan.";
      state.showToast(msg);
      return msg;
    }
    if (activeOrgId === state.activeOrgId) return null;

    const sequence = ++orgSwitchSequence;
    const activeWorkspaceId =
      state.workspaces.find((w) => w.org_id === activeOrgId)?.id ?? "";

    // Clear every org-scoped collection and the scene document/WS/GLB before
    // switching so the previous tenant can never flash while the new tenant
    // context is loading (including orgs with 0 branches or failed hydration).
    useSceneDocStore.getState().resetTenantSceneState();
    useGovernanceStore.getState().resetForLogout();
    set({ activeOrgId, activeWorkspaceId });

    if (state.isDemoSandbox) {
      if (!isSandboxEnabled()) {
        const msg = "UI Sandbox Mode tidak tersedia pada build produksi.";
        state.showToast(msg);
        return msg;
      }
      const fixtures = await loadSandboxFixtures();
      if (sequence !== orgSwitchSequence) return null;
      if (!fixtures) {
        const msg = "Fixture UI Sandbox Mode gagal dimuat.";
        state.showToast(msg);
        return msg;
      }
      const sandboxWorkspaceId =
        fixtures.SANDBOX_WORKSPACES.find((w) => w.org_id === activeOrgId)?.id ?? "";
      set({ activeWorkspaceId: sandboxWorkspaceId });
      useGovernanceStore.getState().hydrateSandboxWorkspace(activeOrgId);
      return null;
    }

    if (state.connectionMode === "LIVE_BACKEND" && apiClient.getAccessToken()) {
      try {
        const ok = await useGovernanceStore.getState().hydrateLiveWorkspace(activeOrgId);
        if (sequence !== orgSwitchSequence) return null;
        if (!ok) return "Gagal memuat data organisasi dari server.";
        return null;
      } catch (err) {
        if (sequence !== orgSwitchSequence) return null;
        const msg = err instanceof Error ? err.message : "Gagal memuat data organisasi.";
        state.showToast(msg);
        return msg;
      }
    }
    return null;
  },

  setOrganizationsAndWorkspaces: (organizations, workspaces) =>
    set((s) => {
      const activeOrg =
        organizations.find((o) => o.id === s.activeOrgId) ?? organizations[0];
      const activeOrgId = activeOrg?.id ?? "";
      const orgWorkspaces = activeOrgId
        ? workspaces.filter((w) => w.org_id === activeOrgId)
        : workspaces;
      const activeWorkspace =
        orgWorkspaces.find((w) => w.id === s.activeWorkspaceId) ?? orgWorkspaces[0];
      return {
        organizations,
        activeOrgId,
        workspaces,
        activeWorkspaceId: activeWorkspace?.id ?? "",
      };
    }),

  showToast: (toastMessage) => set({ toastMessage }),
  clearToast: () => set({ toastMessage: null }),

  refreshSessions: async () => {
    const state = get();
    if (state.connectionMode !== "LIVE_BACKEND" || !apiClient.getAccessToken()) return null;
    try {
      const res = await apiClient.listSessions();
      set({ sessions: mapSessionDtosToItems(res.sessions) });
      return null;
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Gagal memuat daftar sesi aktif.";
      state.showToast(msg);
      return msg;
    }
  },

  revokeSession: async (sessionId) => {
    const state = get();
    const target = state.sessions.find((s) => s.sessionId === sessionId);
    if (!target) return "Sesi tidak ditemukan.";
    if (state.connectionMode === "LIVE_BACKEND" && apiClient.getAccessToken()) {
      if (target.current) {
        get().logoutAccount();
        return null;
      }
      try {
        await apiClient.revokeSessionById(sessionId);
        set((s) => ({ sessions: s.sessions.filter((x) => x.sessionId !== sessionId) }));
        return null;
      } catch (err) {
        // Backend may only expose DELETE /auth/sessions (current session). Re-sync
        // the authoritative session list instead of mutating local state.
        try {
          const res = await apiClient.listSessions();
          set({ sessions: mapSessionDtosToItems(res.sessions) });
        } catch {
          // Keep the current list when the refresh call also fails.
        }
        if (err instanceof ApiClientError && (err.status === 404 || err.status === 405)) {
          const msg =
            "Server hanya mendukung pencabutan sesi aktif saat ini; daftar sesi dimuat ulang.";
          state.showToast(msg);
          return msg;
        }
        const msg = err instanceof Error ? err.message : "Gagal mencabut sesi.";
        state.showToast(msg);
        return msg;
      }
    }
    if (state.isDemoSandbox) {
      set((s) => ({ sessions: s.sessions.filter((x) => x.sessionId !== sessionId) }));
      return null;
    }
    const msg = "Pencabutan sesi memerlukan koneksi sync-server atau UI Sandbox Mode.";
    state.showToast(msg);
    return msg;
  },
}));

apiClient.setOnAuthLost(() => {
  const state = useAuthStore.getState();
  if (state.connectionMode !== "LIVE_BACKEND" && !state.currentUser) return;
  useSceneDocStore.getState().resetForLogout();
  useGovernanceStore.getState().resetForLogout();
  orgSwitchSequence += 1;
  useAuthStore.setState({
    connectionMode: "DEMO_OFFLINE",
    isDemoSandbox: false,
    ...emptySessionState(),
    toastMessage: "Sesi berakhir — silakan masuk kembali.",
  });
  navigateTo("/login");
});
