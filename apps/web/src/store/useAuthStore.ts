import { create } from "zustand";
import { apiClient, ApiClientError } from "../api/client";
import { navigateTo } from "../router/useAppRouter";
import {
  SANDBOX_ORG_ID,
  SANDBOX_ORGANIZATIONS,
  SANDBOX_PERSONA,
  SANDBOX_SESSIONS,
  SANDBOX_WORKSPACES,
  SANDBOX_WS_ID,
  type ActiveSessionItem,
  type UserAccount,
} from "../sandbox/fixtures";
import type { OrganizationDto, WorkspaceDto } from "../types/protocol";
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
  enterDemoSandbox: () => void;
  exitDemoSandbox: () => void;
  enrollMfaAsync: () => Promise<string | null>;
  verifyMfaAsync: (totpCode: string) => Promise<string | null>;
  logoutAccount: () => void;
  setActiveOrg: (orgId: string) => void;
  setOrganizationsAndWorkspaces: (orgs: OrganizationDto[], workspaces: WorkspaceDto[]) => void;
  showToast: (message: string) => void;
  clearToast: () => void;
  revokeSession: (sessionId: string) => void;
}

export const useAuthStore = create<AuthState>((set, get) => ({
  connectionMode: "DEMO_OFFLINE",
  isDemoSandbox: false,
  currentUser: null,
  organizations: SANDBOX_ORGANIZATIONS,
  workspaces: SANDBOX_WORKSPACES,
  activeOrgId: SANDBOX_ORG_ID,
  activeWorkspaceId: SANDBOX_WS_ID,
  mfaVerified: false,
  totpEnrolled: false,
  mfaEnrollUri: null,
  toastMessage: null,
  sessions: SANDBOX_SESSIONS,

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
        orgId: get().activeOrgId,
        orgName: "Live Studio Workspace",
        role: "ORG_OWNER",
        mfaEnabled: res.user.totp_enabled,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      set({
        connectionMode: "LIVE_BACKEND",
        isDemoSandbox: false,
        currentUser: liveAccount,
        mfaVerified: res.mfa_verified || !res.mfa_required,
        totpEnrolled: res.user.totp_enabled,
        mfaEnrollUri: null,
        toastMessage: `Terhubung ke sync-server sebagai ${res.user.display_name}.`,
      });
      await useGovernanceStore.getState().hydrateLiveWorkspace();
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
      const liveAccount: UserAccount = {
        id: res.user.id,
        displayName: res.user.display_name,
        email: res.user.email,
        orgId: get().activeOrgId,
        orgName: input.orgName.trim(),
        role: "ORG_OWNER",
        mfaEnabled: res.user.totp_enabled,
        avatarColor: "#F2542D",
        initials: makeInitials(res.user.display_name),
        createdAt: res.user.created_at,
      };
      set({
        connectionMode: "LIVE_BACKEND",
        isDemoSandbox: false,
        currentUser: liveAccount,
        mfaVerified: res.mfa_verified || !res.mfa_required,
        totpEnrolled: res.user.totp_enabled,
        mfaEnrollUri: null,
        toastMessage: `Workspace "${input.orgName.trim()}" berhasil dibuat di PostgreSQL!`,
      });
      await useGovernanceStore.getState().hydrateLiveWorkspace();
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

  enterDemoSandbox: () => {
    useSceneDocStore.getState().disconnectLiveBranchWs();
    apiClient.setAccessToken(null);
    set({
      connectionMode: "DEMO_OFFLINE",
      isDemoSandbox: true,
      currentUser: SANDBOX_PERSONA,
      activeOrgId: SANDBOX_ORG_ID,
      activeWorkspaceId: SANDBOX_WS_ID,
      mfaVerified: false,
      totpEnrolled: false,
      mfaEnrollUri: null,
      toastMessage: "UI Sandbox Mode — Non-Production aktif (simulasi lokal tanpa autentikasi nyata).",
    });
  },

  exitDemoSandbox: () => {
    useSceneDocStore.getState().disconnectLiveBranchWs();
    apiClient.setAccessToken(null);
    set({
      connectionMode: "DEMO_OFFLINE",
      isDemoSandbox: false,
      currentUser: null,
      mfaVerified: false,
      totpEnrolled: false,
      mfaEnrollUri: null,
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
        currentUser: s.currentUser ? { ...s.currentUser, mfaEnabled: res.mfa_enabled } : null,
        toastMessage: "Verifikasi TOTP MFA dikonfirmasi oleh sync-server.",
      }));
      return null;
    } catch (err) {
      return err instanceof Error ? err.message : "Kode TOTP MFA tidak valid.";
    }
  },

  logoutAccount: () => {
    useSceneDocStore.getState().disconnectLiveBranchWs();
    apiClient.setAccessToken(null);
    set({
      currentUser: null,
      isDemoSandbox: false,
      connectionMode: "DEMO_OFFLINE",
      mfaVerified: false,
      totpEnrolled: false,
      mfaEnrollUri: null,
      toastMessage: "Anda telah keluar dari sesi TESSERA Studio.",
    });
    navigateTo("/");
  },

  setActiveOrg: (activeOrgId) => set({ activeOrgId }),
  setOrganizationsAndWorkspaces: (orgs, workspaces) =>
    set((s) => ({
      organizations: orgs.length > 0 ? orgs : s.organizations,
      activeOrgId: orgs[0]?.id ?? s.activeOrgId,
      workspaces: workspaces.length > 0 ? workspaces : s.workspaces,
      activeWorkspaceId: workspaces[0]?.id ?? s.activeWorkspaceId,
    })),
  showToast: (toastMessage) => set({ toastMessage }),
  clearToast: () => set({ toastMessage: null }),
  revokeSession: (sessionId) =>
    set((s) => ({ sessions: s.sessions.filter((x) => x.sessionId !== sessionId) })),
}));
