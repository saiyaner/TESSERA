import type {
  AssetArtifactDto,
  AuditLogDto,
  BranchDto,
  GuestShareLinkDto,
  MergeConflictDto,
  OrgRole,
  OrganizationDto,
  ProcessingJobDto,
  SceneDto,
  SpatialAnnotationDto,
  WorkspaceDto,
  WorkspaceMemberDto,
} from "../types/protocol";
import type { SceneNodeData } from "../sync/yjsSceneBinding";

export interface UserAccount {
  id: string;
  displayName: string;
  email: string;
  orgId: string;
  orgName: string;
  role: OrgRole;
  mfaEnabled: boolean;
  avatarColor: string;
  initials: string;
  createdAt: string;
}

export type SceneStageStatus = "WIP" | "QA_GATE" | "APPROVED";

export interface NodeLockBadge {
  displayName: string;
  fencingToken: number;
  color: string;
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

export const SANDBOX_ORG_ID = "org-0001-tessera-automotive";
export const SANDBOX_WS_ID = "ws-0001-ev-powertrain";
export const SANDBOX_SCENE_ID = "scene-0001-chassis-v8";
export const SANDBOX_BRANCH_MAIN = "branch-0001-main";
export const SANDBOX_BRANCH_AERO = "branch-0002-feat-aero";
export const SANDBOX_ASSET_VER_ID = "av-0003-chassis-v3";

export const SANDBOX_PERSONA: UserAccount = {
  id: "u-sandbox-preview",
  displayName: "UI Sandbox Preview",
  email: "sandbox@non-production.local",
  orgId: SANDBOX_ORG_ID,
  orgName: "Kinetix Automotive Lab (UI Sandbox)",
  role: "ORG_OWNER",
  mfaEnabled: false,
  avatarColor: "#F2542D",
  initials: "SB",
  createdAt: "2026-01-14T08:00:00Z",
};

export const SANDBOX_ORGANIZATIONS: OrganizationDto[] = [
  {
    id: SANDBOX_ORG_ID,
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
];

export const SANDBOX_WORKSPACES: WorkspaceDto[] = [
  {
    id: SANDBOX_WS_ID,
    org_id: SANDBOX_ORG_ID,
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
];

export const SANDBOX_SCENES: SceneDto[] = [
  {
    id: SANDBOX_SCENE_ID,
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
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
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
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
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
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
];

export const SANDBOX_SCENE_STATUSES: Record<string, SceneStageStatus> = {
  [SANDBOX_SCENE_ID]: "QA_GATE",
  "scene-0002-rotor-hub": "APPROVED",
  "scene-0003-cockpit-hmi": "WIP",
};

export const SANDBOX_BRANCHES: BranchDto[] = [
  {
    id: SANDBOX_BRANCH_MAIN,
    org_id: SANDBOX_ORG_ID,
    scene_id: SANDBOX_SCENE_ID,
    name: "main",
    is_main: true,
    parent_branch_id: null,
    base_snapshot_id: "snap-001",
    head_snapshot_id: "snap-004",
    active_asset_version_id: SANDBOX_ASSET_VER_ID,
    status: "OPEN",
    review_status: "QA_GATE",
    is_release_locked: false,
    release_locked_at: null,
  },
  {
    id: SANDBOX_BRANCH_AERO,
    org_id: SANDBOX_ORG_ID,
    scene_id: SANDBOX_SCENE_ID,
    name: "feat/active-diffuser-v2",
    is_main: false,
    parent_branch_id: SANDBOX_BRANCH_MAIN,
    base_snapshot_id: "snap-002",
    head_snapshot_id: "snap-005",
    active_asset_version_id: SANDBOX_ASSET_VER_ID,
    status: "OPEN",
    review_status: "WIP",
    is_release_locked: false,
    release_locked_at: null,
  },
];

export const SANDBOX_SCENE_NODES: SceneNodeData[] = [
  {
    id: "root/chassis",
    parent_id: null,
    name: "chassis_monocoque",
    kind: "primitive",
    // Main tub bottom sits at -0.53 (0.19m above floor y=-0.72); top sits at -0.07
    transform: [0, -0.3, 0, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#22242C",
      metalness: 0.55,
      roughness: 0.42,
      clearcoat: 0.65,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.48, height: 0.46, depth: 3.35, bevel: 0.14, bevelSegments: 4 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/canopy",
    parent_id: "root/chassis",
    name: "aero_glass_canopy",
    kind: "primitive",
    transform: [0, 0.31, 0.04, -0.05, 0, 0, 1, 1, 1],
    material: {
      preset: "frosted_glass",
      color: "#1B2838",
      metalness: 0.25,
      roughness: 0.08,
      clearcoat: 1.0,
      opacity: 0.84,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.18, height: 0.4, depth: 1.66, bevel: 0.18, bevelSegments: 4 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/side_pod_l",
    parent_id: "root/chassis",
    name: "aero_sidepod_left",
    kind: "primitive",
    transform: [-0.82, -0.08, 0.02, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#292B34",
      metalness: 0.48,
      roughness: 0.44,
      clearcoat: 0.55,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 0.28, height: 0.26, depth: 1.32, bevel: 0.08, bevelSegments: 3 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/side_pod_r",
    parent_id: "root/chassis",
    name: "aero_sidepod_right",
    kind: "primitive",
    transform: [0.82, -0.08, 0.02, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#292B34",
      metalness: 0.48,
      roughness: 0.44,
      clearcoat: 0.55,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 0.28, height: 0.26, depth: 1.32, bevel: 0.08, bevelSegments: 3 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  // All 4 tires rest exactly on studio floor y=-0.72:
  // chassis.y (-0.30) + wheel.y (-0.06) - radius (0.36) = -0.72
  {
    id: "root/chassis/wheel_fl",
    parent_id: "root/chassis",
    name: "wheel_assembly_fl",
    kind: "primitive",
    transform: [-0.88, -0.06, 1.08, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "matte_rubber",
      color: "#1B1C20",
      metalness: 0.06,
      roughness: 0.86,
      clearcoat: 0.05,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.36, radiusBottom: 0.36, height: 0.26, radialSegments: 36 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_fl_rim",
    parent_id: "root/chassis",
    name: "wheel_rim_fl",
    kind: "primitive",
    transform: [-0.88, -0.06, 1.08, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "brushed_aluminum",
      color: "#C8CDD6",
      metalness: 0.92,
      roughness: 0.24,
      clearcoat: 0.2,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.23, radiusBottom: 0.23, height: 0.275, radialSegments: 28 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_fr",
    parent_id: "root/chassis",
    name: "wheel_assembly_fr",
    kind: "primitive",
    transform: [0.88, -0.06, 1.08, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "matte_rubber",
      color: "#1B1C20",
      metalness: 0.06,
      roughness: 0.86,
      clearcoat: 0.05,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.36, radiusBottom: 0.36, height: 0.26, radialSegments: 36 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_fr_rim",
    parent_id: "root/chassis",
    name: "wheel_rim_fr",
    kind: "primitive",
    transform: [0.88, -0.06, 1.08, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "brushed_aluminum",
      color: "#C8CDD6",
      metalness: 0.92,
      roughness: 0.24,
      clearcoat: 0.2,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.23, radiusBottom: 0.23, height: 0.275, radialSegments: 28 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_rl",
    parent_id: "root/chassis",
    name: "wheel_assembly_rl",
    kind: "primitive",
    transform: [-0.9, -0.06, -1.06, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "matte_rubber",
      color: "#1B1C20",
      metalness: 0.06,
      roughness: 0.86,
      clearcoat: 0.05,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.36, radiusBottom: 0.36, height: 0.3, radialSegments: 36 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_rl_rim",
    parent_id: "root/chassis",
    name: "wheel_rim_rl",
    kind: "primitive",
    transform: [-0.9, -0.06, -1.06, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "brushed_aluminum",
      color: "#C8CDD6",
      metalness: 0.92,
      roughness: 0.24,
      clearcoat: 0.2,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.23, radiusBottom: 0.23, height: 0.315, radialSegments: 28 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_rr",
    parent_id: "root/chassis",
    name: "wheel_assembly_rr",
    kind: "primitive",
    transform: [0.9, -0.06, -1.06, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "matte_rubber",
      color: "#1B1C20",
      metalness: 0.06,
      roughness: 0.86,
      clearcoat: 0.05,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.36, radiusBottom: 0.36, height: 0.3, radialSegments: 36 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/wheel_rr_rim",
    parent_id: "root/chassis",
    name: "wheel_rim_rr",
    kind: "primitive",
    transform: [0.9, -0.06, -1.06, 0, 0, Math.PI / 2, 1, 1, 1],
    material: {
      preset: "brushed_aluminum",
      color: "#C8CDD6",
      metalness: 0.92,
      roughness: 0.24,
      clearcoat: 0.2,
    },
    lighting: null,
    primitive: {
      type: "cylinder",
      params: { radiusTop: 0.23, radiusBottom: 0.23, height: 0.315, radialSegments: 28 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/spoiler_pylon_l",
    parent_id: "root/chassis",
    name: "spoiler_pylon_left",
    kind: "primitive",
    transform: [-0.42, 0.4, -1.44, -0.14, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#1D1F26",
      metalness: 0.62,
      roughness: 0.38,
      clearcoat: 0.5,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 0.06, height: 0.46, depth: 0.24, bevel: 0.015, bevelSegments: 2 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/spoiler_pylon_r",
    parent_id: "root/chassis",
    name: "spoiler_pylon_right",
    kind: "primitive",
    transform: [0.42, 0.4, -1.44, -0.14, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#1D1F26",
      metalness: 0.62,
      roughness: 0.38,
      clearcoat: 0.5,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 0.06, height: 0.46, depth: 0.24, bevel: 0.015, bevelSegments: 2 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/spoiler_rear",
    parent_id: "root/chassis",
    name: "aero_spoiler_rear",
    kind: "primitive",
    transform: [0, 0.62, -1.48, 0.14, 0, 0, 1, 1, 1],
    material: {
      preset: "car_paint",
      color: "#F2542D",
      metalness: 0.48,
      roughness: 0.2,
      clearcoat: 0.96,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.88, height: 0.075, depth: 0.38, bevel: 0.025, bevelSegments: 3 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/intake_duct",
    parent_id: "root/chassis",
    name: "front_intake_duct",
    kind: "primitive",
    transform: [0, -0.2, 1.56, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "carbon_weave",
      color: "#1B1D24",
      metalness: 0.42,
      roughness: 0.48,
      clearcoat: 0.45,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.72, height: 0.12, depth: 0.54, bevel: 0.04, bevelSegments: 3 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/drl_bar",
    parent_id: "root/chassis",
    name: "front_drl_lightbar",
    kind: "primitive",
    transform: [0, 0.11, 1.66, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "emissive_neon",
      color: "#E0F7FF",
      metalness: 0.05,
      roughness: 0.15,
      clearcoat: 0.9,
      emissive: "#60E1FF",
      emissiveIntensity: 2.2,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.24, height: 0.036, depth: 0.05, bevel: 0.015, bevelSegments: 2 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/chassis/taillight_bar",
    parent_id: "root/chassis",
    name: "rear_taillight_blade",
    kind: "primitive",
    transform: [0, 0.12, -1.66, 0, 0, 0, 1, 1, 1],
    material: {
      preset: "emissive_neon",
      color: "#FFD4C8",
      metalness: 0.05,
      roughness: 0.15,
      clearcoat: 0.9,
      emissive: "#F2542D",
      emissiveIntensity: 2.4,
    },
    lighting: null,
    primitive: {
      type: "box",
      params: { width: 1.32, height: 0.042, depth: 0.05, bevel: 0.015, bevelSegments: 2 },
    },
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
  {
    id: "root/lighting/key_rig",
    parent_id: null,
    name: "studio_key_light_rig",
    kind: "light",
    transform: [2.8, 3.0, 2.2, 0, 0, 0, 1, 1, 1],
    material: null,
    lighting: {
      lightType: "directional",
      color: "#FFFFFF",
      intensity: 0.7,
      distance: 0,
      castShadow: false,
    },
    primitive: null,
    csg: null,
    glb_node_path: null,
    mesh_ops: null,
    visible: true,
    deleted: false,
  },
];

export const SANDBOX_INITIAL_LOCKS: Record<string, NodeLockBadge> = {
  "root/chassis/wheel_fl": { displayName: "Raka", fencingToken: 42, color: "#22D3EE" },
  "root/chassis/intake_duct": { displayName: "Sinta", fencingToken: 47, color: "#FBBF24" },
};

export const SANDBOX_REMOTE_CURSORS: RemoteCursor[] = [
  { userId: "u-raka", displayName: "Raka", color: "#22D3EE", position: [-1.05, -0.05, 1.08] },
  { userId: "u-sinta", displayName: "Sinta", color: "#FBBF24", position: [0.95, 0.35, -1.32] },
];

export const SANDBOX_ANNOTATIONS: SpatialAnnotationDto[] = [
  {
    id: "pin-01",
    branch_id: SANDBOX_BRANCH_MAIN,
    asset_version_id: SANDBOX_ASSET_VER_ID,
    pin_number: 1,
    position: { x: 0.28, y: 0.38, z: -1.42 },
    normal: { x: 0, y: 1, z: 0 },
    camera_position: { x: 2.6, y: 1.9, z: -2.8 },
    camera_target: { x: 0, y: 0.32, z: -1.4 },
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
    branch_id: SANDBOX_BRANCH_MAIN,
    asset_version_id: SANDBOX_ASSET_VER_ID,
    pin_number: 2,
    position: { x: -0.95, y: -0.32, z: 1.05 },
    normal: { x: -1, y: 0, z: 0 },
    camera_position: { x: -3.2, y: 0.8, z: 2.6 },
    camera_target: { x: -0.95, y: -0.32, z: 1.05 },
    title: "Brake duct clearance clipping",
    body: "Caliper housing clips inner fender at full steering lock. Must resolve before QA sign-off.",
    severity: "BLOCKER",
    status: "OPEN",
    author_user_id: "u-director",
    author_guest_link_id: null,
    guest_display_name: null,
    created_at: "2026-12-12T09:02:00Z",
  },
];

export const SANDBOX_OFFLINE_OPS: OfflineOpItem[] = [
  {
    clientOpId: "019b12a0-4f82-7b11-8c04-9e2a1f44b901",
    nodeUuidPath: "root/chassis/spoiler_rear",
    fencingToken: 48,
    payloadHash: "8f94e2c1...c91a",
    status: "PENDING",
    reason: null,
    createdAt: "18:24:11",
  },
];

export const SANDBOX_MERGE_CONFLICTS: MergeConflictDto[] = [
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
];

export const SANDBOX_MEMBERS: Array<
  WorkspaceMemberDto & { email: string; displayName: string; orgRole: OrgRole }
> = [
  {
    id: "mem-1",
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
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
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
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
    org_id: SANDBOX_ORG_ID,
    workspace_id: SANDBOX_WS_ID,
    user_id: "u-sinta",
    email: "sinta@kinetix.studio",
    displayName: "Sinta Mahendra",
    orgRole: "ORG_ADMIN",
    role: "REVIEWER",
    can_approve_release: true,
    status: "ACTIVE",
  },
];

export const SANDBOX_GUEST_LINKS: GuestShareLinkDto[] = [
  {
    id: "glink-1",
    branch_id: SANDBOX_BRANCH_MAIN,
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
    branch_id: SANDBOX_BRANCH_AERO,
    label: "External CFD Contractor",
    watermark_text: "NDA-2026 • DO NOT REDISTRIBUTE",
    allow_commenting: false,
    max_views: 10,
    view_count: 10,
    expires_at: "2026-12-15T12:00:00Z",
    revoked_at: "2026-12-11T16:40:00Z",
  },
];

export const SANDBOX_WORKER_JOBS: ProcessingJobDto[] = [
  {
    id: "job-01",
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
];

export const SANDBOX_DERIVED_ARTIFACTS: AssetArtifactDto[] = [
  {
    id: "art-01",
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
    asset_version_id: SANDBOX_ASSET_VER_ID,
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
    asset_version_id: SANDBOX_ASSET_VER_ID,
    artifact_type: "LOD1",
    storage_key: "kinetix/ev09/v3/lod1_manifest.json",
    size_bytes: 5_210_112,
    sha256_hash: "9a02e71144cd9081b33290ff1a84c2017d9a4410bc8812f309e112ab44098810",
    compression_codec: "meshopt-simplifier",
    lod_level: 1,
    created_at: "2026-12-12T09:12:31Z",
  },
];

export const SANDBOX_SNAPSHOTS: SnapshotNode[] = [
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
];

export const SANDBOX_AUDIT_LOGS: AuditLogDto[] = [
  {
    id: "audit-892",
    org_id: SANDBOX_ORG_ID,
    chain_sequence: 892,
    actor_type: "USER",
    actor_user_id: "u-director",
    actor_guest_link_id: null,
    action: "BOUNDED_BUDGET_OVERRIDE_REQUESTED",
    resource_type: "asset_version",
    resource_id: SANDBOX_ASSET_VER_ID,
    branch_id: SANDBOX_BRANCH_MAIN,
    before_state: { budget_status: "EXCEEDED", triangle_count: 162400 },
    after_state: { budget_status: "OVERRIDDEN", override_pct: 10.0 },
    prev_hash: "2b90c811f4e1098a3c44b7120091e8aa7120c994a1f88201e77c901244ab8101",
    event_hash: "8f94e2a10c918b73f011e822a449d012bc77810e9a4412b0c881092a1f44c91a",
    created_at: "2026-12-12T10:04:12Z",
  },
  {
    id: "audit-891",
    org_id: SANDBOX_ORG_ID,
    chain_sequence: 891,
    actor_type: "USER",
    actor_user_id: "u-raka",
    actor_guest_link_id: null,
    action: "ASSET_UPLOAD_VERIFIED",
    resource_type: "asset_version",
    resource_id: SANDBOX_ASSET_VER_ID,
    branch_id: SANDBOX_BRANCH_MAIN,
    before_state: { status: "UPLOADING", parts_completed: 6 },
    after_state: { status: "COMPLETED", sha256_verified: true, actual_size_bytes: 31457280 },
    prev_hash: "7a11e904d2c8810b5f22a0918830d771e204b819c77012a4f9910c8412aa0029",
    event_hash: "2b90c811f4e1098a3c44b7120091e8aa7120c994a1f88201e77c901244ab8101",
    created_at: "2026-12-12T09:11:48Z",
  },
  {
    id: "audit-890",
    org_id: SANDBOX_ORG_ID,
    chain_sequence: 890,
    actor_type: "USER",
    actor_user_id: "u-director",
    actor_guest_link_id: null,
    action: "GUEST_SHARE_LINK_CREATED",
    resource_type: "guest_share_link",
    resource_id: "glink-1",
    branch_id: SANDBOX_BRANCH_MAIN,
    before_state: null,
    after_state: { max_views: 25, allow_commenting: true, watermark: "CONFIDENTIAL" },
    prev_hash: "0000000000000000000000000000000000000000000000000000000000000000",
    event_hash: "7a11e904d2c8810b5f22a0918830d771e204b819c77012a4f9910c8412aa0029",
    created_at: "2026-12-11T17:30:00Z",
  },
];

export const SANDBOX_SESSIONS: ActiveSessionItem[] = [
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
];
