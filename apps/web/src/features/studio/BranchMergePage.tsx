import { useMemo, useState } from "react";
import { GitMerge, RefreshCw } from "lucide-react";
import { GhostButton, PrimaryButton, SectionHeader, StatusDot } from "../../components/ui";
import { useStudioStore, type SceneGraphNode } from "../../store/useStudioStore";
import type { PrimitiveType, Transform9 } from "../../sync/yjsSceneBinding";
import type { ConflictResolutionStrategy, MergeConflictDto } from "../../types/protocol";
import { ViewportCanvas } from "./ViewportCanvas";

const SUPPORTED_PRIMITIVES = new Set<PrimitiveType>([
  "box",
  "sphere",
  "cylinder",
  "cone",
  "torus",
  "plane",
  "capsule",
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function clonePreviewNodes(nodes: SceneGraphNode[]): SceneGraphNode[] {
  return nodes.map((node) => ({
    ...node,
    transform: [...node.transform] as Transform9,
    material: node.material ? { ...node.material } : null,
    lighting: node.lighting ? { ...node.lighting } : null,
    primitive: node.primitive
      ? {
          ...node.primitive,
          type: SUPPORTED_PRIMITIVES.has(node.primitive.type) ? node.primitive.type : "box",
          params: { ...node.primitive.params },
        }
      : null,
    csg: node.csg ? { ...node.csg, childOrder: [...node.csg.childOrder] } : null,
    meshOps: node.meshOps ? node.meshOps.map((op) => ({ ...op })) : null,
  }));
}

function applyTransformConflict(node: SceneGraphNode, value: unknown): Transform9 {
  const next = [...node.transform] as Transform9;
  if (Array.isArray(value)) {
    const numeric = value.filter((entry): entry is number => typeof entry === "number" && Number.isFinite(entry));
    if (numeric.length >= 9) {
      for (let i = 0; i < 9; i += 1) next[i] = numeric[i] ?? next[i]!;
    } else if (numeric.length >= 3) {
      next[0] = numeric[0]!;
      next[1] = numeric[1]!;
      next[2] = numeric[2]!;
    }
    return next;
  }
  if (isRecord(value)) {
    const applyTriplet = (key: string, offset: 0 | 3 | 6) => {
      const raw = value[key];
      if (!Array.isArray(raw) || raw.length < 3) return;
      for (let i = 0; i < 3; i += 1) {
        const entry = raw[i];
        if (typeof entry === "number" && Number.isFinite(entry)) next[offset + i] = entry;
      }
    };
    applyTriplet("position", 0);
    applyTriplet("rotation", 3);
    applyTriplet("scale", 6);
  }
  return next;
}

/** Applies the `target_value` (OURS) or `source_value` (THEIRS) side of each semantic conflict onto preview nodes. */
function buildMergeSideNodes(
  nodes: SceneGraphNode[],
  conflicts: MergeConflictDto[],
  side: "target_value" | "source_value"
): SceneGraphNode[] {
  const result = clonePreviewNodes(nodes);
  for (const conflict of conflicts) {
    const value = conflict[side];
    const index = result.findIndex(
      (node) =>
        node.id === conflict.node_uuid_path || node.name === conflict.node_uuid_path
    );
    if (index === -1) continue;
    const node = result[index];
    if (!node) continue;
    const kind = conflict.property_kind.toUpperCase();
    let updated: SceneGraphNode = node;

    if (kind.includes("TRANSFORM")) {
      updated = { ...node, transform: applyTransformConflict(node, value) };
    } else if (kind.includes("MATERIAL") && isRecord(value) && node.material) {
      const material = { ...node.material };
      for (const [key, entry] of Object.entries(value)) {
        if (typeof entry === "number" && Number.isFinite(entry)) {
          (material as unknown as Record<string, unknown>)[key] = entry;
        } else if (typeof entry === "string") {
          (material as unknown as Record<string, unknown>)[key] = entry;
        }
      }
      updated = { ...node, material };
    } else if (
      (kind.includes("LIGHT") || kind.includes("LIGHTING")) &&
      isRecord(value) &&
      node.lighting
    ) {
      const lighting = { ...node.lighting };
      if (value.lightType === "point" || value.lightType === "spot" || value.lightType === "directional") {
        lighting.lightType = value.lightType;
      }
      if (typeof value.color === "string") lighting.color = value.color;
      if (typeof value.intensity === "number" && Number.isFinite(value.intensity)) {
        lighting.intensity = value.intensity;
      }
      if (typeof value.castShadow === "boolean") lighting.castShadow = value.castShadow;
      updated = { ...node, lighting };
    } else if ((kind.includes("PRIMITIVE") || kind.includes("GEOMETRY")) && isRecord(value)) {
      if (typeof value.type === "string" && !SUPPORTED_PRIMITIVES.has(value.type as PrimitiveType)) {
        continue;
      }
      const basePrimitive = node.primitive ?? { type: "box" as PrimitiveType, params: {} };
      const nextType =
        typeof value.type === "string" && SUPPORTED_PRIMITIVES.has(value.type as PrimitiveType)
          ? (value.type as PrimitiveType)
          : basePrimitive.type;
      const params = { ...basePrimitive.params };
      const rawParams = isRecord(value.params) ? value.params : value;
      for (const [key, entry] of Object.entries(rawParams)) {
        if (key === "type") continue;
        if (typeof entry === "number" && Number.isFinite(entry)) params[key] = entry;
      }
      updated = { ...node, primitive: { type: nextType, params } };
    } else if (kind.includes("VISIBILITY") && typeof value === "boolean") {
      updated = { ...node, visible: value };
    } else if (kind.includes("NAME") && typeof value === "string" && value.trim()) {
      updated = { ...node, name: value.trim() };
    }
    result[index] = updated;
  }
  return result;
}

/** Screen 05 — Split 3D Viewport Comparison & 3-Way Semantic Branch Merge Conflict Resolver. */
export function BranchMergePage() {
  const {
    nodes,
    selectedNodeId,
    mergeConflicts,
    mergeResolutions,
    setMergeResolution,
    mergeStatus,
    commitSemanticMerge,
    mergeRequests,
    activeMergeRequestId,
    activeSceneId,
    branches,
    isDemoSandbox,
    connectionMode,
    activeOrgId,
    hydrateLiveWorkspace,
    hydrateSandboxWorkspace,
  } = useStudioStore();
  const [committing, setCommitting] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const activeMergeRequest =
    mergeRequests.find((mr) => mr.id === activeMergeRequestId) ?? null;
  const targetBranch =
    branches.find((b) => b.id === activeMergeRequest?.target_branch_id) ??
    branches.find((b) => b.is_main) ??
    branches[0];
  const sourceBranch =
    branches.find((b) => b.id === activeMergeRequest?.source_branch_id) ??
    branches.find((b) => !b.is_main) ??
    branches[0];

  const { targetNodes, sourceNodes } = useMemo(
    () => ({
      targetNodes: buildMergeSideNodes(nodes, mergeConflicts, "target_value"),
      sourceNodes: buildMergeSideNodes(nodes, mergeConflicts, "source_value"),
    }),
    [nodes, mergeConflicts]
  );

  const resolvedCount = mergeConflicts.filter((c) => Boolean(mergeResolutions[c.conflict_id])).length;
  const mergeContextAvailable = isDemoSandbox || Boolean(activeMergeRequest);
  const targetLocked = Boolean(targetBranch?.is_release_locked);
  const canCommit =
    mergeContextAvailable &&
    mergeStatus === "READY_TO_MERGE" &&
    !targetLocked &&
    !committing &&
    branches.length > 0;
  const statusTone = !mergeContextAvailable
    ? "muted"
    : mergeStatus === "MERGED"
      ? "sage"
      : mergeStatus === "READY_TO_MERGE"
        ? "cyan"
        : "ochre";
  const statusLabel = !mergeContextAvailable
    ? "NO_MERGE_REQUEST"
    : `${mergeStatus} (${resolvedCount}/${mergeConflicts.length})`;

  const handleReload = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setLoadError(null);
    try {
      if (isDemoSandbox) {
        hydrateSandboxWorkspace(activeOrgId);
        return;
      }
      if (connectionMode !== "LIVE_BACKEND") {
        setLoadError("Tidak terhubung ke sync-server. Masuk kembali untuk memuat merge request.");
        return;
      }
      const ok = await hydrateLiveWorkspace(activeOrgId);
      if (!ok) {
        setLoadError("Gagal memuat ulang branch & merge request dari sync-server.");
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : "Gagal memuat ulang merge request.");
    } finally {
      setRefreshing(false);
    }
  };

  const handleCommit = async () => {
    if (committing) return;
    setMergeError(null);
    setCommitting(true);
    try {
      const err = await commitSemanticMerge();
      if (err) setMergeError(err);
    } catch (err) {
      setMergeError(err instanceof Error ? err.message : "Gagal men-commit merge di server.");
    } finally {
      setCommitting(false);
    }
  };

  const header = (
    <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-3">
      <div>
        <div className="font-telemetry text-label text-[#9898A0] uppercase">
          Screen 05 &bull; Off-Transaction 3-Way Semantic Diff + `ERR_MERGE_HEAD_DRIFT` Guard
        </div>
        <h1 className="text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
          Merge `{sourceBranch?.name ?? "source"}` &rarr; `{targetBranch?.name ?? "target"}`
        </h1>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {isDemoSandbox ? <StatusDot tone="ochre" label="SANDBOX PREVIEW" /> : null}
        <StatusDot tone={statusTone} label={statusLabel} />
        {targetLocked ? <StatusDot tone="ochre" label="TARGET LOCKED" /> : null}
        {!mergeContextAvailable ? (
          <GhostButton
            disabled={refreshing}
            onClick={() => void handleReload()}
            className="h-[30px] px-2.5 text-label"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            {refreshing ? "Memuat..." : "Muat Ulang"}
          </GhostButton>
        ) : null}
        <PrimaryButton disabled={!canCommit} onClick={() => void handleCommit()}>
          <GitMerge className="h-3.5 w-3.5" />
          {committing
            ? "Committing Merge..."
            : mergeStatus === "MERGED"
              ? "Merged Atomically"
              : "Commit Optimistic Merge"}
        </PrimaryButton>
        {mergeStatus === "MERGED" && mergeContextAvailable ? (
          <GhostButton onClick={() => useStudioStore.getState().setActiveScreen("13_release_signoff")}>
            Proceed to 6-Gate Release &rarr;
          </GhostButton>
        ) : null}
      </div>
    </div>
  );

  if (!mergeContextAvailable || branches.length === 0) {
    return (
      <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
        {header}
        {refreshing ? (
          <div role="status" className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]">
            Memuat ulang branch &amp; merge request dari server...
          </div>
        ) : null}
        {loadError ? (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
          >
            <span className="min-w-0 flex-1 break-words">{loadError}</span>
            <GhostButton
              type="button"
              disabled={refreshing}
              onClick={() => void handleReload()}
              className="h-[28px] px-2 text-label"
            >
              Coba Lagi
            </GhostButton>
          </div>
        ) : null}
        <div className="flex flex-1 flex-col items-center justify-center px-6 py-16 text-center">
          <GitMerge className="h-8 w-8 text-[#9898A0]" />
          <div className="mt-3 text-[14px] font-medium text-[#EDEDEC]">
            {branches.length === 0
              ? "Belum ada branch aktif untuk di-merge"
              : "Belum ada Merge Request aktif"}
          </div>
          <p className="mt-1 max-w-md text-label text-[#9898A0]">
            {branches.length === 0
              ? "Buat scene/branch terlebih dahulu atau muat ulang workspace dari sync-server."
              : "Branch belum memiliki Merge Request aktif di sync-server. Buat Merge Request dari branch lineage, lalu muat ulang halaman ini."}
          </p>
          <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
            <GhostButton disabled={refreshing} onClick={() => void handleReload()}>
              <RefreshCw className="h-3.5 w-3.5" />
              {refreshing ? "Memuat..." : "Muat Ulang Workspace"}
            </GhostButton>
            {activeSceneId ? (
              <GhostButton
                onClick={() => useStudioStore.getState().openSceneInStudio(activeSceneId, "branches")}
              >
                Buka Branch Lineage
              </GhostButton>
            ) : null}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col overflow-hidden bg-[#111113]">
      {header}
      {refreshing ? (
        <div role="status" className="border-b border-[#242429] bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]">
          Memuat ulang branch &amp; merge request dari server...
        </div>
      ) : null}
      {loadError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{loadError}</span>
          <GhostButton
            type="button"
            disabled={refreshing}
            onClick={() => void handleReload()}
            className="h-[28px] px-2 text-label"
          >
            Coba Lagi
          </GhostButton>
        </div>
      ) : null}
      {mergeError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[#F87171]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#F87171]"
        >
          <span className="min-w-0 flex-1 break-words">{mergeError}</span>
          <GhostButton
            type="button"
            disabled={committing || !canCommit}
            onClick={() => void handleCommit()}
            className="h-[28px] px-2 text-label"
          >
            Coba Lagi
          </GhostButton>
        </div>
      ) : null}
      {targetLocked ? (
        <div className="border-b border-[#FBBF24]/40 bg-[#161619] px-5 py-2 font-telemetry text-label text-[#FBBF24]">
          Branch tujuan sudah release-locked — merge tidak dapat di-commit ke target ini.
        </div>
      ) : null}

      {/* Split 3D Viewport Comparison (OURS target vs THEIRS source, resolved from distinct snapshots/conflicts) */}
      <div className="grid h-[44%] min-h-[220px] grid-cols-1 divide-y divide-[#242429] border-b border-[#242429] md:grid-cols-2 md:divide-x md:divide-y-0">
        <div className="relative" aria-label="Target branch viewport (OURS)">
          <div className="absolute top-2.5 left-2.5 z-10 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-2 py-1 font-telemetry text-label text-[#EDEDEC]">
            OURS &bull; target: {targetBranch?.name ?? "main"} (
            {activeMergeRequest?.target_snapshot_id ?? targetBranch?.head_snapshot_id ?? "—"})
          </div>
          <ViewportCanvas
            nodes={targetNodes}
            selectedNodeId={selectedNodeId}
            shadingMode="Lit PBR"
            activeGizmoAxis={null}
            tintAccent="#27272E"
          />
        </div>
        <div className="relative" aria-label="Source branch viewport (THEIRS)">
          <div className="absolute top-2.5 left-2.5 z-10 rounded-[4px] border border-[#22D3EE]/40 bg-[#161619]/90 px-2 py-1 font-telemetry text-label text-[#22D3EE]">
            THEIRS &bull; source: {sourceBranch?.name ?? "feature"} (
            {activeMergeRequest?.source_snapshot_id ?? sourceBranch?.head_snapshot_id ?? "—"})
          </div>
          <ViewportCanvas
            nodes={sourceNodes}
            selectedNodeId={selectedNodeId}
            shadingMode="Wireframe"
            activeGizmoAxis={null}
            tintAccent="#1F2A30"
          />
        </div>
      </div>

      {/* Per-Property Conflict Resolution Table (`OURS` / `THEIRS` / `CUSTOM`) */}
      <div className="min-h-0 flex-1 overflow-y-auto bg-[#161619]">
        <SectionHeader title="Semantic Property Conflicts (Transform, Material, Lighting, Delete-Modify, DAG Cycle, Asset Drift)" />
        {mergeConflicts.length === 0 ? (
          <div className="px-4 py-6 text-label text-[#9898A0]">
            {mergeStatus === "MERGED"
              ? "Merge sudah di-commit. Tidak ada konflik properti tersisa untuk diselesaikan."
              : "Tidak ada konflik properti pada Merge Request ini — siap untuk di-commit."}
          </div>
        ) : null}
        <div className="divide-y divide-[#242429]">
          {mergeConflicts.map((c) => {
            const chosen = mergeResolutions[c.conflict_id];
            return (
              <div
                key={c.conflict_id}
                className="grid grid-cols-1 items-center gap-3 px-4 py-3 hover:bg-[#1E1E22] lg:grid-cols-12"
              >
                <div className="lg:col-span-4">
                  <div className="font-telemetry text-label text-[#EDEDEC]">{c.node_uuid_path}</div>
                  <div className="font-telemetry text-label text-[#FBBF24]">{c.property_kind}</div>
                </div>
                <div className="grid grid-cols-2 gap-2 font-telemetry text-label lg:col-span-5">
                  <div className="rounded-[4px] border border-[#242429] bg-[#111113] p-2">
                    <div className="text-caption text-[#9898A0]">
                      OURS ({targetBranch?.name ?? "main"})
                    </div>
                    <div className="truncate text-[#EDEDEC]">{JSON.stringify(c.target_value)}</div>
                  </div>
                  <div className="rounded-[4px] border border-[#242429] bg-[#111113] p-2">
                    <div className="text-caption text-[#22D3EE]">
                      THEIRS ({sourceBranch?.name ?? "source"})
                    </div>
                    <div className="truncate text-[#EDEDEC]">{JSON.stringify(c.source_value)}</div>
                  </div>
                </div>
                <div className="flex items-center justify-end gap-1.5 lg:col-span-3">
                  {(["OURS", "THEIRS", "CUSTOM"] as ConflictResolutionStrategy[]).map((strat) => (
                    <GhostButton
                      key={strat}
                      active={chosen === strat}
                      aria-pressed={chosen === strat}
                      disabled={mergeStatus === "MERGED" || committing || targetLocked}
                      onClick={() => setMergeResolution(c.conflict_id, strat)}
                    >
                      {strat}
                    </GhostButton>
                  ))}
                </div>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
