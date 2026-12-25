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
import { getGovernanceBridge, getSceneBridge, getViewportBridge } from "./storeBridge";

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

function decodeBase64UrlSegment(segment: string): string | null {
  try {
    const normalized = segment.replace(/-/g, "+").replace(/_/g, "/");
    const padding = (4 - (normalized.length % 4)) % 4;
    const binary = atob(normalized + "=".repeat(padding));
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return new TextDecoder().decode(bytes);
  } catch {
    return null;
  }
}

function parseJwtClaims(token: string | null | undefined): Record<string, unknown> | null {
  if (!token) return null;
  const parts = token.split(".");
  if (parts.length < 2) return null;
  const payloadText = decodeBase64UrlSegment(parts[1] ?? "");
  if (!payloadText) return null;
  try {
    const parsed: unknown = JSON.parse(payloadText);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch {
    // Malformed JWT payload; treat as no claims.
  }
  return null;
}

function getActiveSessionIdFromToken(token: string | null | undefined): string | null {
  const claims = parseJwtClaims(token);
  if (!claims) return null;
  const sessionId = claims.session_id ?? claims.sid;
  return typeof sessionId === "string" && sessionId.length > 0 ? sessionId : null;
}

function isTokenMfaVerified(token: string | null | undefined): boolean {
  return parseJwtClaims(token)?.mfa_verified === true;
}

function mapSessionDtosToItems(
  sessions: SessionDto[],
  activeSessionId: string | null
): ActiveSessionItem[] {
  const ordered = [...sessions].sort(
    (a, b) => Date.parse(b.issued_at) - Date.parse(a.issued_at)
  );
  return ordered.map((session) => ({
    sessionId: session.session_id,
    device: `Web Session • ${session.org_role}`,
    ip: session.org_id.slice(0, 8),
    mfaVerified: session.mfa_verified,
    lastSeen: `expires ${session.expires_at}`,
    current: activeSessionId !== null && session.session_id === activeSessionId,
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
  const activeSessionId = getActiveSessionIdFromToken(apiClient.getAccessToken());
  const sessions = mapSessionDtosToItems(sessionDtos, activeSessionId);

  const currentSession =
    (activeSessionId
      ? sessionDtos.find((s) => s.session_id === activeSessionId)
      : undefined) ??
    [...sessionDtos].sort((a, b) => Date.parse(b.issued_at) - Date.parse(a.issued_at))[0];
  const org =
    organizations.find((o) => o.id === currentSession?.org_id) ??
    organizations[0];
  const orgId = org?.id ?? currentSession?.org_id ?? "";
  const role: OrgRole = currentSession?.org_role ?? "MEMBER";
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
      await getGovernanceBridge().hydrateLiveWorkspace(identity.orgId);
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
      await getGovernanceBridge().hydrateLiveWorkspace(identity.orgId);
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
    getSceneBridge().disconnectLiveBranchWs();
    getViewportBridge().resetForLogout();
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
    getSceneBridge().hydrateSandboxScene();
    getGovernanceBridge().hydrateSandboxWorkspace(fixtures.SANDBOX_ORG_ID);
  },

  exitDemoSandbox: () => {
    orgSwitchSequence += 1;
    getSceneBridge().disconnectLiveBranchWs();
    getSceneBridge().resetForLogout();
    getGovernanceBridge().resetForLogout();
    getViewportBridge().resetForLogout();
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
      await apiClient.verifyMfa({ totp_code: code });
      const tokenBeforeRefresh = apiClient.getAccessToken();
      let activeToken = tokenBeforeRefresh;
      // Verifying TOTP only enrolls/activates MFA server-side; the existing JWT
      // still carries the old `mfa_verified` claim. Try one silent refresh to
      // obtain fresh claims, but never trust `mfa_enabled` as MFA verification.
      if (tokenBeforeRefresh && !isTokenMfaVerified(tokenBeforeRefresh)) {
        try {
          const refreshedToken = await apiClient.refreshAccessToken(tokenBeforeRefresh);
          if (refreshedToken) activeToken = refreshedToken;
        } catch {
          // Refresh is best-effort; fall through to the active JWT claim.
        }
      }
      const jwtMfaVerified = isTokenMfaVerified(activeToken ?? apiClient.getAccessToken());
      if (get().connectionMode !== "LIVE_BACKEND" || !get().currentUser) {
        return "Sesi berakhir setelah verifikasi TOTP; silakan masuk ulang dengan kode TOTP untuk Release Sign-Off (Gate 5).";
      }
      set((s) => ({
        mfaVerified: jwtMfaVerified,
        totpEnrolled: true,
        mfaEnrollUri: null,
        currentUser: s.currentUser ? { ...s.currentUser, mfaEnabled: true } : null,
        toastMessage: jwtMfaVerified
          ? "Verifikasi TOTP MFA dikonfirmasi oleh sync-server."
          : "TOTP MFA aktif, tetapi klaim JWT sesi ini belum mfa_verified. Silakan keluar lalu masuk ulang dengan kode TOTP agar Release Sign-Off (Gate 5) dapat disetujui.",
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
    getSceneBridge().resetTenantSceneState();
    getSceneBridge().resetForLogout();
    getGovernanceBridge().resetForLogout();
    getViewportBridge().resetForLogout();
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
    getSceneBridge().resetTenantSceneState();
    getGovernanceBridge().resetForLogout();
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
      getGovernanceBridge().hydrateSandboxWorkspace(activeOrgId);
      return null;
    }

    if (state.connectionMode === "LIVE_BACKEND" && apiClient.getAccessToken()) {
      try {
        const ok = await getGovernanceBridge().hydrateLiveWorkspace(activeOrgId);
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
      const activeSessionId = getActiveSessionIdFromToken(apiClient.getAccessToken());
      set({ sessions: mapSessionDtosToItems(res.sessions, activeSessionId) });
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
    const activeSessionId = getActiveSessionIdFromToken(apiClient.getAccessToken());
    const isActiveSession =
      (activeSessionId !== null && sessionId === activeSessionId) || target?.current === true;
    if (!target && !isActiveSession) return "Sesi tidak ditemukan.";
    if (state.connectionMode === "LIVE_BACKEND" && apiClient.getAccessToken()) {
      if (isActiveSession) {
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
          const refreshTokenActiveId = getActiveSessionIdFromToken(apiClient.getAccessToken());
          set({ sessions: mapSessionDtosToItems(res.sessions, refreshTokenActiveId) });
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
  getSceneBridge().resetForLogout();
  getGovernanceBridge().resetForLogout();
  getViewportBridge().resetForLogout();
  orgSwitchSequence += 1;
  useAuthStore.setState({
    connectionMode: "DEMO_OFFLINE",
    isDemoSandbox: false,
    ...emptySessionState(),
    toastMessage: "Sesi berakhir — silakan masuk kembali.",
  });
  navigateTo("/login");
});
