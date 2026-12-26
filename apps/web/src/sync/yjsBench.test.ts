import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  DEFAULT_PRIMITIVE_PARAMS,
  type MaterialSpec,
  type PrimitiveType,
  type SceneNodeData,
  YjsSceneBinding,
} from "./yjsSceneBinding";

/**
 * Wave 9 non-DB Yjs performance & compaction benchmark.
 *
 * Exercises 600 sequential CRDT mutations over a 120-node scene via
 * `YjsSceneBinding`, periodic full-state compaction (`encodeStateAsUpdate`)
 * every 50 ops, restart rehydration into a fresh `Y.Doc` from the compacted
 * snapshot plus tail deltas, full semantic node extraction and byte-identical
 * determinism across repeated runs.
 */

const FIXED_CLIENT_ID = 0x7f5e55a1;
const NODE_COUNT = 120;
const TOTAL_MUTATIONS = 600;
const COMPACT_EVERY = 50;
const COMPACT_AT = 500;
const LATENCY_P95_BUDGET_MS = 50;

const PRIMITIVE_TYPES: PrimitiveType[] = [
  "box",
  "sphere",
  "cylinder",
  "cone",
  "torus",
  "plane",
  "capsule",
];

/** Deterministic SplitMix64-style RNG (no OS entropy). */
function makeRng(seed: bigint): () => number {
  let state = seed & 0xffffffffffffffffn;
  const mask = 0xffffffffffffffffn;
  return () => {
    state = (state + 0x9e3779b97f4a7c15n) & mask;
    let z = state;
    z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & mask;
    z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & mask;
    z = z ^ (z >> 31n);
    return Number(z & 0xffffffffn);
  };
}

function nodeId(index: number): string {
  return `node_${String(index).padStart(4, "0")}`;
}

function makeSeedNodes(count: number): SceneNodeData[] {
  const nodes: SceneNodeData[] = [];
  for (let i = 0; i < count; i++) {
    const isLight = i % 12 === 11;
    const type = PRIMITIVE_TYPES[i % PRIMITIVE_TYPES.length] ?? "box";
    const baseParams = DEFAULT_PRIMITIVE_PARAMS[type];
    const material: MaterialSpec = {
      preset: "matte_clay",
      color: `#${((0x336699 + i * 0x101010) & 0xffffff).toString(16).padStart(6, "0").toUpperCase()}`,
      metalness: (i % 10) / 10,
      roughness: ((i * 7) % 10) / 10,
      opacity: 1,
    };
    nodes.push({
      id: nodeId(i),
      parent_id: i > 0 && i % 5 === 0 ? nodeId(0) : null,
      name: `Node ${i}`,
      kind: isLight ? "light" : "primitive",
      transform: [i * 0.5, 0.5, -i * 0.25, 0, 0, 0, 1, 1, 1],
      material: isLight ? null : material,
      lighting: isLight
        ? {
            lightType: i % 3 === 0 ? "spot" : i % 3 === 1 ? "point" : "directional",
            color: "#FFFFFF",
            intensity: 10 + i,
            castShadow: true,
          }
        : null,
      primitive: isLight
        ? null
        : {
            type,
            params: { ...baseParams, width: 1 + (i % 5) * 0.25 },
          },
      csg: null,
      glb_node_path: null,
      mesh_ops: null,
      visible: true,
      deleted: false,
    });
  }
  return nodes;
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(
    sorted.length - 1,
    Math.max(0, Math.round((sorted.length - 1) * p))
  );
  return sorted[idx] ?? 0;
}

function p50(samples: number[]): number {
  return percentile([...samples].sort((a, b) => a - b), 0.5);
}

function p95(samples: number[]): number {
  return percentile([...samples].sort((a, b) => a - b), 0.95);
}

function maxOf(samples: number[]): number {
  return samples.length === 0 ? 0 : Math.max(...samples);
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

interface BenchResult {
  mutationMs: number[];
  compactionMs: number[];
  extractionMs: number[];
  rehydrationMs: number;
  rehydrateViaBindingMs: number;
  rawDeltaBytes: number;
  seedSnapshotBytes: number;
  compactedSnapshotBytes: number;
  finalSnapshot: Uint8Array;
  rehydratedSnapshot: Uint8Array;
  finalNodesJson: string;
  finalNodesCount: number;
  failedOps: number;
  rehydratedMatchesLive: boolean;
  bindingRehydratedMatchesLive: boolean;
}

function runSimulation(measureExtraction: boolean): BenchResult {
  const rawUpdates: Uint8Array[] = [];
  let rawDeltaBytes = 0;
  const binding = new YjsSceneBinding({
    onLocalUpdate: ({ update }) => {
      rawDeltaBytes += update.byteLength;
      rawUpdates.push(update);
    },
  });
  binding.doc.clientID = FIXED_CLIENT_ID;
  binding.seedNodes(makeSeedNodes(NODE_COUNT));

  const seedSnapshotBytes = binding.encodeFullStateV1().byteLength;
  const primitiveIds = Array.from({ length: NODE_COUNT }, (_, i) => nodeId(i)).filter(
    (_, i) => i % 12 !== 11
  );
  const lightIds = Array.from({ length: NODE_COUNT }, (_, i) => nodeId(i)).filter(
    (_, i) => i % 12 === 11
  );

  const rng = makeRng(0x9e3779b97f4a7c15n);
  const mutationMs: number[] = [];
  const compactionMs: number[] = [];
  const extractionMs: number[] = [];
  let failedOps = 0;

  let midSnapshot: Uint8Array | null = null;
  let tailStartIndex = 0;
  let compactedSnapshotBytes = 0;

  for (let step = 0; step < TOTAL_MUTATIONS; step++) {
    const kind = rng() % 8;
    const primId = primitiveIds[rng() % primitiveIds.length] ?? primitiveIds[0]!;
    const lightId = lightIds[rng() % lightIds.length] ?? lightIds[0]!;
    const val = rng() % 1000;

    const t0 = performance.now();
    let ok = false;
    switch (kind) {
      case 0:
      case 1: {
        ok = binding.updateNodeTransform(primId, [
          (val % 100) / 10,
          ((val * 3) % 100) / 10,
          ((val * 7) % 100) / 10,
          (val % 7) / 10,
          ((val * 3) % 7) / 10,
          ((val * 5) % 7) / 10,
          1,
          1,
          (1 + (val % 5)) / 4,
        ]);
        break;
      }
      case 2: {
        ok = binding.updateNodeMaterial(primId, {
          color: `#${(val * 0x12345 & 0xffffff).toString(16).padStart(6, "0").toUpperCase()}`,
          metalness: (val % 100) / 100,
          roughness: ((val * 3) % 100) / 100,
        });
        break;
      }
      case 3: {
        ok = binding.renameNode(primId, `Renamed ${step} (${val})`);
        break;
      }
      case 4: {
        ok = binding.setNodeVisibility(primId, val % 2 === 0);
        break;
      }
      case 5:
      case 6: {
        ok = binding.updateNodePrimitiveParams(primId, {
          width: 0.5 + (val % 50) / 10,
          height: 0.5 + ((val * 3) % 50) / 10,
        });
        break;
      }
      default: {
        if (step % 3 === 0) {
          ok = binding.appendMeshOp(primId, {
            op: "extrude",
            distance: 0.1 + (val % 20) / 10,
          });
        } else {
          ok = binding.updateNodeLighting(lightId, {
            intensity: 5 + (val % 100),
            castShadow: val % 2 === 0,
          });
        }
        break;
      }
    }
    const mutationElapsed = performance.now() - t0;
    mutationMs.push(mutationElapsed);
    if (!ok) failedOps += 1;

    if (measureExtraction) {
      const tExtract = performance.now();
      const extracted = binding.getNodesSnapshot();
      extractionMs.push(performance.now() - tExtract);
      if (extracted.length !== NODE_COUNT) failedOps += 1;
    }

    const completed = step + 1;
    if (completed % COMPACT_EVERY === 0) {
      const tCompact = performance.now();
      const snapshot = Y.encodeStateAsUpdate(binding.doc);
      compactionMs.push(performance.now() - tCompact);
      compactedSnapshotBytes = snapshot.byteLength;
      if (completed === COMPACT_AT) {
        midSnapshot = snapshot;
        tailStartIndex = rawUpdates.length;
      }
    }
  }

  expect(midSnapshot).not.toBeNull();
  const finalSnapshot = binding.encodeFullStateV1();
  const tailUpdates = rawUpdates.slice(tailStartIndex);
  expect(tailUpdates.length).toBe(TOTAL_MUTATIONS - COMPACT_AT);

  // Restart rehydration: compacted snapshot at op 500 + 100 tail deltas into a fresh Y.Doc.
  const tRehydrate = performance.now();
  const freshDoc = new Y.Doc();
  Y.applyUpdate(freshDoc, midSnapshot!);
  for (const tail of tailUpdates) {
    Y.applyUpdate(freshDoc, tail);
  }
  const rehydratedSnapshot = Y.encodeStateAsUpdate(freshDoc);
  const rehydrationMs = performance.now() - tRehydrate;

  // The live doc retains overwritten values in its UndoManager undo stack; a
  // restarted doc has no undo history, so normalize the live snapshot by
  // loading it into a fresh doc (GC pass) before byte-comparing both states.
  const normalizedLiveDoc = new Y.Doc();
  Y.applyUpdate(normalizedLiveDoc, finalSnapshot);
  const normalizedLiveSnapshot = Y.encodeStateAsUpdate(normalizedLiveDoc);
  normalizedLiveDoc.destroy();
  const rehydratedMatchesLive = bytesEqual(rehydratedSnapshot, normalizedLiveSnapshot);

  // Full restart into a fresh binding via authoritative snapshot replacement.
  const tBinding = performance.now();
  const freshBinding = new YjsSceneBinding();
  freshBinding.replaceWithRemoteState(finalSnapshot);
  const freshNodes = freshBinding.getNodesSnapshot();
  const rehydrateViaBindingMs = performance.now() - tBinding;
  const finalNodes = binding.getNodesSnapshot();
  const finalNodesJson = JSON.stringify(finalNodes);
  const bindingRehydratedMatchesLive =
    freshBinding.getNodesSnapshot().length === finalNodes.length &&
    JSON.stringify(freshNodes) === finalNodesJson;

  freshBinding.destroy();
  freshDoc.destroy();
  binding.destroy();

  return {
    mutationMs,
    compactionMs,
    extractionMs,
    rehydrationMs,
    rehydrateViaBindingMs,
    rawDeltaBytes,
    seedSnapshotBytes,
    compactedSnapshotBytes,
    finalSnapshot,
    rehydratedSnapshot,
    finalNodesJson,
    finalNodesCount: finalNodes.length,
    failedOps,
    rehydratedMatchesLive,
    bindingRehydratedMatchesLive,
  };
}

describe("YjsSceneBinding large-doc mutation, compaction & latency benchmark", () => {
  it("sustains 600 mutations over a 120-node scene with <=50ms p95 latency and byte-identical compaction/rehydration", () => {
    const totalStart = performance.now();
    const run = runSimulation(true);

    const uncompactedPayloadBytes = run.seedSnapshotBytes + run.rawDeltaBytes;
    const compactionRatio = uncompactedPayloadBytes === 0
      ? 0
      : run.compactedSnapshotBytes / uncompactedPayloadBytes;

    const mutationP50 = p50(run.mutationMs);
    const mutationP95 = p95(run.mutationMs);
    const compactionP50 = p50(run.compactionMs);
    const compactionP95 = p95(run.compactionMs);
    const extractionP50 = p50(run.extractionMs);
    const extractionP95 = p95(run.extractionMs);

    // eslint-disable-next-line no-console
    console.log(
      `[bench][ts][yjs] mutations n=${run.mutationMs.length} nodes=${run.finalNodesCount} ` +
        `p50=${mutationP50.toFixed(3)}ms p95=${mutationP95.toFixed(3)}ms max=${maxOf(run.mutationMs).toFixed(3)}ms`
    );
    // eslint-disable-next-line no-console
    console.log(
      `[bench][ts][yjs] compaction n=${run.compactionMs.length} interval=${COMPACT_EVERY} ` +
        `p50=${compactionP50.toFixed(3)}ms p95=${compactionP95.toFixed(3)}ms max=${maxOf(run.compactionMs).toFixed(3)}ms`
    );
    // eslint-disable-next-line no-console
    console.log(
      `[bench][ts][yjs] extractSceneNodes(getNodesSnapshot) n=${run.extractionMs.length} ` +
        `p50=${extractionP50.toFixed(3)}ms p95=${extractionP95.toFixed(3)}ms max=${maxOf(run.extractionMs).toFixed(3)}ms`
    );
    // eslint-disable-next-line no-console
    console.log(
      `[bench][ts][yjs] rehydrate snapshot+${TOTAL_MUTATIONS - COMPACT_AT} tail deltas=${run.rehydrationMs.toFixed(3)}ms ` +
        `bindingReplace=${run.rehydrateViaBindingMs.toFixed(3)}ms`
    );
    // eslint-disable-next-line no-console
    console.log(
      `[bench][ts][yjs] bytes seedSnapshot=${run.seedSnapshotBytes} rawDeltaLog=${run.rawDeltaBytes} ` +
        `uncompactedTotal=${uncompactedPayloadBytes} compactedSnapshot=${run.compactedSnapshotBytes} ` +
        `ratio=${compactionRatio.toFixed(4)}`
    );

    expect(run.failedOps).toBe(0);
    expect(run.finalNodesCount).toBe(NODE_COUNT);
    expect(run.rehydratedMatchesLive).toBe(true);
    expect(run.bindingRehydratedMatchesLive).toBe(true);
    expect(run.compactedSnapshotBytes).toBeGreaterThan(0);
    expect(mutationP95).toBeLessThan(LATENCY_P95_BUDGET_MS);
    expect(compactionP95).toBeLessThan(LATENCY_P95_BUDGET_MS);
    expect(extractionP95).toBeLessThan(LATENCY_P95_BUDGET_MS);
    // Single-sample cold rehydration allows CI/CPU-contention jitter headroom (normally ~10-15ms).
    expect(run.rehydrationMs).toBeLessThan(LATENCY_P95_BUDGET_MS * 3);
    expect(run.rehydrateViaBindingMs).toBeLessThan(LATENCY_P95_BUDGET_MS * 3);

    // Determinism: replay the exact same seeded mutation stream on a fresh binding.
    const replay = runSimulation(false);
    expect(replay.failedOps).toBe(0);
    expect(bytesEqual(replay.finalSnapshot, run.finalSnapshot)).toBe(true);
    expect(bytesEqual(replay.rehydratedSnapshot, run.rehydratedSnapshot)).toBe(true);
    expect(replay.finalNodesJson).toBe(run.finalNodesJson);
    expect(replay.compactedSnapshotBytes).toBe(run.compactedSnapshotBytes);

    const totalMs = performance.now() - totalStart;
    // eslint-disable-next-line no-console
    console.log(`[bench][ts][yjs] totalRuntime=${totalMs.toFixed(1)}ms`);
    expect(totalMs).toBeLessThan(5000);
  });
});
