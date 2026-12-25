import { create } from "zustand";
import { navigateTo } from "../router/useAppRouter";
import type { PreFlightAuditReport } from "../types/protocol";
import { useGovernanceStore } from "./useGovernanceStore";
import { registerViewportBridge } from "./storeBridge";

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

export type ShadingMode = "Lit PBR" | "MatCap" | "Clay" | "Wireframe" | "Normals" | "LOD0" | "LOD1" | "LOD2";
export type CameraMode = "Orbit" | "Fly";
export type GizmoAxis = "X" | "Y" | "Z" | null;
export type StudioTool = "select" | "translate" | "rotate" | "scale";
export type TransformSpace = "world" | "local";
export type EditorMode = "object" | "edit";
export type EditSubMode = "vertex" | "edge" | "face";

export interface LiveViewportStats {
  triangles: number;
  vertices: number;
  drawCalls: number;
  meshes: number;
  estimatedVramMb: number;
}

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

export interface ViewportState {
  activeScreen: ScreenRoute;
  studioViewportMode: "desktop" | "tablet" | "mobile";
  activeTool: StudioTool;
  transformSpace: TransformSpace;
  editorMode: EditorMode;
  editSubMode: EditSubMode;
  selectedVertexIds: number[];
  selectedEdgeIds: number[];
  selectedFaceIds: number[];
  editToolParam: number;
  shadingMode: ShadingMode;
  cameraMode: CameraMode;
  activeGizmoAxis: GizmoAxis;
  snapEnabled: boolean;
  gridSnapSize: number;
  angleSnapDeg: number;
  surfaceSnap: boolean;
  followUserId: string | null;
  leftPanelOpen: boolean;
  rightPanelOpen: boolean;
  commandPaletteOpen: boolean;
  assetStreamStage: "RAW_GLB_FALLBACK" | "MESHOPT_KTX2_HOTSWAPPED";
  lastAuditReport: PreFlightAuditReport | null;
  liveStats: LiveViewportStats;

  setActiveScreen: (screen: ScreenRoute) => void;
  setStudioViewportMode: (mode: "desktop" | "tablet" | "mobile") => void;
  setActiveTool: (tool: StudioTool) => void;
  setTransformSpace: (space: TransformSpace) => void;
  setEditorMode: (mode: EditorMode) => void;
  setEditSubMode: (mode: EditSubMode) => void;
  selectEditElement: (kind: EditSubMode, id: number, additive?: boolean) => void;
  clearEditSelection: () => void;
  setEditToolParam: (val: number) => void;
  setShadingMode: (mode: ShadingMode) => void;
  setCameraMode: (mode: CameraMode) => void;
  setActiveGizmoAxis: (axis: GizmoAxis) => void;
  setSnapEnabled: (enabled: boolean) => void;
  setGridSnapSize: (size: number) => void;
  setAngleSnapDeg: (deg: number) => void;
  setSurfaceSnap: (enabled: boolean) => void;
  setFollowUserId: (userId: string | null) => void;
  toggleLeftPanel: () => void;
  toggleRightPanel: () => void;
  setLeftPanelOpen: (open: boolean) => void;
  setRightPanelOpen: (open: boolean) => void;
  setCommandPaletteOpen: (open: boolean) => void;
  triggerHotSwap: () => void;
  setLastAuditReport: (r: PreFlightAuditReport | null) => void;
  setLiveStats: (stats: LiveViewportStats) => void;
  resetForLogout: () => void;
}

export const useViewportStore = create<ViewportState>((set, get) => ({
  activeScreen: "07_catalog_dashboard",
  studioViewportMode: "desktop",
  activeTool: "translate",
  transformSpace: "world",
  editorMode: "object",
  editSubMode: "face",
  selectedVertexIds: [],
  selectedEdgeIds: [],
  selectedFaceIds: [],
  editToolParam: 0.35,
  shadingMode: "Lit PBR",
  cameraMode: "Orbit",
  activeGizmoAxis: null,
  snapEnabled: false,
  gridSnapSize: 0.25,
  angleSnapDeg: 15,
  surfaceSnap: false,
  followUserId: null,
  leftPanelOpen: true,
  rightPanelOpen: true,
  commandPaletteOpen: false,
  assetStreamStage: "RAW_GLB_FALLBACK",
  lastAuditReport: null,
  liveStats: {
    triangles: 0,
    vertices: 0,
    drawCalls: 0,
    meshes: 0,
    estimatedVramMb: 0,
  },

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
    navigateTo(screenToPath(activeScreen, useGovernanceStore.getState().activeSceneId));
  },
  setStudioViewportMode: (studioViewportMode) => set({ studioViewportMode }),
  setActiveTool: (activeTool) => set({ activeTool }),
  setTransformSpace: (transformSpace) => set({ transformSpace }),
  setEditorMode: (editorMode) =>
    set({
      editorMode,
      selectedVertexIds: [],
      selectedEdgeIds: [],
      selectedFaceIds: [],
    }),
  setEditSubMode: (editSubMode) => set({ editSubMode }),
  selectEditElement: (kind, id, additive = false) =>
    set((s) => {
      const key =
        kind === "vertex"
          ? "selectedVertexIds"
          : kind === "edge"
            ? "selectedEdgeIds"
            : "selectedFaceIds";
      const current = s[key];
      const next = additive
        ? current.includes(id)
          ? current.filter((x) => x !== id)
          : [...current, id]
        : [id];
      return { [key]: next } as Partial<ViewportState>;
    }),
  clearEditSelection: () =>
    set({
      selectedVertexIds: [],
      selectedEdgeIds: [],
      selectedFaceIds: [],
    }),
  setEditToolParam: (editToolParam) => set({ editToolParam }),
  setShadingMode: (shadingMode) => set({ shadingMode }),
  setCameraMode: (cameraMode) => set({ cameraMode }),
  setActiveGizmoAxis: (activeGizmoAxis) => set({ activeGizmoAxis }),
  setSnapEnabled: (snapEnabled) => set({ snapEnabled }),
  setGridSnapSize: (gridSnapSize) => set({ gridSnapSize }),
  setAngleSnapDeg: (angleSnapDeg) => set({ angleSnapDeg }),
  setSurfaceSnap: (surfaceSnap) => set({ surfaceSnap }),
  setFollowUserId: (followUserId) => set({ followUserId }),
  toggleLeftPanel: () => set((s) => ({ leftPanelOpen: !s.leftPanelOpen })),
  toggleRightPanel: () => set((s) => ({ rightPanelOpen: !s.rightPanelOpen })),
  setLeftPanelOpen: (leftPanelOpen) => set({ leftPanelOpen }),
  setRightPanelOpen: (rightPanelOpen) => set({ rightPanelOpen }),
  setCommandPaletteOpen: (commandPaletteOpen) => set({ commandPaletteOpen }),
  triggerHotSwap: () => set({ assetStreamStage: "MESHOPT_KTX2_HOTSWAPPED" }),
  setLastAuditReport: (lastAuditReport) => set({ lastAuditReport }),
  setLiveStats: (liveStats) => set({ liveStats }),
  resetForLogout: () =>
    set({
      selectedVertexIds: [],
      selectedEdgeIds: [],
      selectedFaceIds: [],
      activeGizmoAxis: null,
      editorMode: "object",
      followUserId: null,
      assetStreamStage: "RAW_GLB_FALLBACK",
      lastAuditReport: null,
      liveStats: {
        triangles: 0,
        vertices: 0,
        drawCalls: 0,
        meshes: 0,
        estimatedVramMb: 0,
      },
    }),
}));

registerViewportBridge({
  resetForLogout: () => useViewportStore.getState().resetForLogout(),
});
