import type { OrgRole } from "../types/protocol";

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
