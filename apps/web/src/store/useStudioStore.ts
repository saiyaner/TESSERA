import type { TechnicalBudgetSpec } from "../types/protocol";
import type {
  ActiveSessionItem,
  OfflineOpItem,
  RemoteCursor,
  SceneStageStatus,
  SnapshotNode,
  UserAccount,
} from "../sandbox/fixtures";
import { useAuthStore, type AuthState } from "./useAuthStore";
import { useGovernanceStore, type GovernanceState } from "./useGovernanceStore";
import {
  useSceneDocStore,
  type SceneDocState,
  type SceneGraphNode,
} from "./useSceneDocStore";
import {
  useViewportStore,
  type CameraMode,
  type GizmoAxis,
  type ScreenRoute,
  type ShadingMode,
  type ViewportState,
} from "./useViewportStore";

export type {
  ActiveSessionItem,
  CameraMode,
  GizmoAxis,
  OfflineOpItem,
  RemoteCursor,
  SceneGraphNode,
  SceneStageStatus,
  ScreenRoute,
  ShadingMode,
  SnapshotNode,
  UserAccount,
};

export type StudioState = AuthState & ViewportState & SceneDocState & GovernanceState;

function getCombinedState(): StudioState {
  return {
    ...useAuthStore.getState(),
    ...useViewportStore.getState(),
    ...useSceneDocStore.getState(),
    ...useGovernanceStore.getState(),
  };
}

/**
 * Slim compatibility facade merging `useAuthStore`, `useViewportStore`,
 * `useSceneDocStore`, and `useGovernanceStore`.
 *
 * Prefer subscribing directly to the targeted store in performance-sensitive
 * 3D viewport and HUD components to avoid unrelated re-renders.
 */
function useStudioStoreHook(): StudioState {
  const auth = useAuthStore();
  const viewport = useViewportStore();
  const sceneDoc = useSceneDocStore();
  const governance = useGovernanceStore();
  return {
    ...auth,
    ...viewport,
    ...sceneDoc,
    ...governance,
  };
}

export const useStudioStore = Object.assign(useStudioStoreHook, {
  getState: getCombinedState,
});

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
