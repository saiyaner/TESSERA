import { createStore, useStore } from "zustand";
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
 * Unified reactive snapshot of the four modular stores.
 *
 * Components that only need a slice should pass a selector:
 * `useStudioStore((s) => s.activeGizmoAxis)`. This preserves the legacy
 * `useStudioStore()` full-state API while avoiding whole-app re-renders when a
 * narrow selector is supplied (`AUDIT-P2-21`).
 */
const combinedStore = createStore<StudioState>(() => getCombinedState());
combinedStore.setState(getCombinedState(), true);

function syncCombinedState(): void {
  combinedStore.setState(getCombinedState(), true);
}

useAuthStore.subscribe(syncCombinedState);
useViewportStore.subscribe(syncCombinedState);
useSceneDocStore.subscribe(syncCombinedState);
useGovernanceStore.subscribe(syncCombinedState);

interface UseStudioStoreHook {
  (): StudioState;
  <T>(selector: (state: StudioState) => T): T;
  getState: () => StudioState;
}

function useStudioStoreImpl<T>(selector?: (state: StudioState) => T): T {
  return useStore(combinedStore, selector ?? ((state) => state as unknown as T));
}

export const useStudioStore: UseStudioStoreHook = Object.assign(
  useStudioStoreImpl as UseStudioStoreHook,
  {
    getState: () => combinedStore.getState(),
  }
);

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
