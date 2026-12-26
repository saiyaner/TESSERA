/**
 * Dependency-free bridge between the auth store (top-level credential/session
 * lifecycle owner) and the tenant-scoped governance/scene stores (`SA7-23`).
 *
 * `useAuthStore` must orchestrate resets and hydration in the governance and
 * scene-document stores without importing their modules (which in turn need the
 * auth store), so those stores register their lifecycle handlers here at module
 * load. Handlers are safe no-ops when a store module has not been loaded.
 */

export interface GovernanceBridge {
  hydrateLiveWorkspace: (orgId?: string) => Promise<boolean>;
  hydrateSandboxWorkspace: (orgId?: string) => void;
  resetForLogout: () => void;
}

export interface SceneBridge {
  disconnectLiveBranchWs: () => void;
  resetTenantSceneState: () => void;
  resetForLogout: () => void;
  hydrateSandboxScene: () => void;
}

export interface ViewportBridge {
  resetForLogout: () => void;
}

let governanceBridge: GovernanceBridge | null = null;
let sceneBridge: SceneBridge | null = null;
let viewportBridge: ViewportBridge | null = null;

export function registerGovernanceBridge(bridge: GovernanceBridge): void {
  governanceBridge = bridge;
}

export function registerSceneBridge(bridge: SceneBridge): void {
  sceneBridge = bridge;
}

export function registerViewportBridge(bridge: ViewportBridge): void {
  viewportBridge = bridge;
}

const NOOP_GOVERNANCE_BRIDGE: GovernanceBridge = {
  hydrateLiveWorkspace: async () => false,
  hydrateSandboxWorkspace: () => undefined,
  resetForLogout: () => undefined,
};

const NOOP_SCENE_BRIDGE: SceneBridge = {
  disconnectLiveBranchWs: () => undefined,
  resetTenantSceneState: () => undefined,
  resetForLogout: () => undefined,
  hydrateSandboxScene: () => undefined,
};

const NOOP_VIEWPORT_BRIDGE: ViewportBridge = {
  resetForLogout: () => undefined,
};

export function getGovernanceBridge(): GovernanceBridge {
  return governanceBridge ?? NOOP_GOVERNANCE_BRIDGE;
}

export function getSceneBridge(): SceneBridge {
  return sceneBridge ?? NOOP_SCENE_BRIDGE;
}

export function getViewportBridge(): ViewportBridge {
  return viewportBridge ?? NOOP_VIEWPORT_BRIDGE;
}
