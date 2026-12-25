import { useEffect, useRef, useState, type ChangeEvent } from "react";
import { Cpu, FileBox, UploadCloud } from "lucide-react";
import { apiClient } from "../../api/client";
import {
  GhostButton,
  HairlineKvRow,
  PrimaryButton,
  SectionHeader,
  StatusDot,
} from "../../components/ui";
import { useStudioStore } from "../../store/useStudioStore";
import type {
  WasmAuditWorkerRequest,
  WasmAuditWorkerResponse,
} from "../../sync/wasmAuditWorker";
import type { CompletedPartEtag } from "../../types/protocol";

const MULTIPART_CHUNK_BYTES = 5 * 1024 * 1024;
const MAX_LOCAL_GLB_BYTES = 256 * 1024 * 1024;
const WASM_AUDIT_TIMEOUT_MS = 30_000;

/** Builds a small valid synthetic GLB in-browser so engineers can verify the Rust WASM Web Worker & GLTFLoader live. */
function buildSyntheticDemoGlb(): ArrayBuffer {
  const verts = new Float32Array([0, 0, 0, 1.4, 0, 0, 0.7, 1.1, 0]);
  const indices = new Uint16Array([0, 1, 2, 0]);
  const binLen = verts.byteLength + indices.byteLength;
  const bin = new Uint8Array(binLen);
  bin.set(new Uint8Array(verts.buffer), 0);
  bin.set(new Uint8Array(indices.buffer), verts.byteLength);

  const jsonObj = {
    asset: { version: "2.0", generator: "tessera-web-demo" },
    scene: 0,
    scenes: [{ nodes: [0] }],
    nodes: [{ name: "demo_panel", mesh: 0 }],
    buffers: [{ byteLength: bin.byteLength }],
    bufferViews: [
      { buffer: 0, byteOffset: 0, byteLength: verts.byteLength, target: 34962 },
      { buffer: 0, byteOffset: verts.byteLength, byteLength: indices.byteLength, target: 34963 },
    ],
    accessors: [
      { bufferView: 0, componentType: 5126, count: 3, type: "VEC3", min: [0, 0, 0], max: [1.4, 1.1, 0] },
      { bufferView: 1, componentType: 5123, count: 3, type: "SCALAR" },
    ],
    meshes: [{ primitives: [{ attributes: { POSITION: 0 }, indices: 1 }] }],
  };

  const encoder = new TextEncoder();
  const rawJson = encoder.encode(JSON.stringify(jsonObj));
  const jsonPad = (4 - (rawJson.byteLength % 4)) % 4;
  const jsonChunk = new Uint8Array(rawJson.byteLength + jsonPad);
  jsonChunk.set(rawJson);
  jsonChunk.fill(0x20, rawJson.byteLength);

  const binPad = (4 - (bin.byteLength % 4)) % 4;
  const binChunk = new Uint8Array(bin.byteLength + binPad);
  binChunk.set(bin);

  const totalLen = 12 + 8 + jsonChunk.byteLength + 8 + binChunk.byteLength;
  const glb = new Uint8Array(totalLen);
  const view = new DataView(glb.buffer);
  view.setUint32(0, 0x46546c67, true); // "glTF"
  view.setUint32(4, 2, true);
  view.setUint32(8, totalLen, true);
  view.setUint32(12, jsonChunk.byteLength, true);
  view.setUint32(16, 0x4e4f534a, true); // "JSON"
  glb.set(jsonChunk, 20);
  const binHeaderOffset = 20 + jsonChunk.byteLength;
  view.setUint32(binHeaderOffset, binChunk.byteLength, true);
  view.setUint32(binHeaderOffset + 4, 0x004e4942, true); // "BIN\0"
  glb.set(binChunk, binHeaderOffset + 8);
  return glb.buffer;
}

/** Screen 10 — Asset Upload & Rust WASM Web Worker Pre-Flight Auditor + Live Presigned S3 Multipart. */
export function AssetUploadPage() {
  const {
    connectionMode,
    scenes,
    activeSceneId,
    activeBranchId,
    openSceneInStudio,
    setActiveGlb,
    lastAuditReport,
    setLastAuditReport,
    showToast,
  } = useStudioStore();

  const [fileName, setFileName] = useState<string>("No file selected");
  const [elapsedMs, setElapsedMs] = useState<number | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [auditing, setAuditing] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [uploadStatusBadge, setUploadStatusBadge] = useState<string | null>(null);
  const [uploadMode, setUploadMode] = useState<"live" | "demo" | null>(null);
  const [uploadPartsProgress, setUploadPartsProgress] = useState<number[]>([]);
  const lastGlbBytesRef = useRef<Uint8Array | null>(null);
  const activeWorkerRef = useRef<Worker | null>(null);

  // Terminate any in-flight audit worker if the page unmounts.
  useEffect(
    () => () => {
      activeWorkerRef.current?.terminate();
      activeWorkerRef.current = null;
    },
    []
  );

  const liveUploadAvailable =
    connectionMode === "LIVE_BACKEND" && Boolean(apiClient.getAccessToken());

  const activeScene = scenes.find((s) => s.id === activeSceneId) ?? scenes[0];
  const budget = activeScene?.budget ?? {
    max_poly_budget: 150000,
    max_vram_mb: 128,
    max_draw_calls: 120,
    max_texture_res: 2048,
  };

  const runWasmAudit = async (name: string, buffer: ArrayBuffer) => {
    setFileName(name);
    setErrorMsg(null);
    setAuditing(true);
    setElapsedMs(null);
    setUploadPartsProgress([]);
    setUploadStatusBadge(null);
    setUploadMode(null);

    // Keep an intact copy for S3 multipart upload & immediate GLTFLoader rendering
    const copyBytes = new Uint8Array(buffer.slice(0));
    lastGlbBytesRef.current = copyBytes;

    let auditWorker: Worker | null = null;
    try {
      // Never allow two concurrent audit workers; terminate a stale worker first.
      activeWorkerRef.current?.terminate();
      const worker = new Worker(new URL("../../sync/wasmAuditWorker.ts", import.meta.url), {
        type: "module",
      });
      auditWorker = worker;
      activeWorkerRef.current = worker;

      const result = await new Promise<WasmAuditWorkerResponse>((resolve, reject) => {
        let settled = false;
        let timeoutId: number | undefined;

        const cleanup = () => {
          if (timeoutId !== undefined) window.clearTimeout(timeoutId);
          worker.onmessage = null;
          worker.onerror = null;
          worker.onmessageerror = null;
        };
        const fail = (message: string) => {
          if (settled) return;
          settled = true;
          cleanup();
          worker.terminate();
          reject(new Error(message));
        };

        timeoutId = window.setTimeout(
          () => fail(`WASM pre-flight audit timed out after ${WASM_AUDIT_TIMEOUT_MS / 1000}s.`),
          WASM_AUDIT_TIMEOUT_MS
        );
        worker.onmessage = (ev: MessageEvent<WasmAuditWorkerResponse>) => {
          if (settled) return;
          settled = true;
          cleanup();
          worker.terminate();
          resolve(ev.data);
        };
        worker.onerror = (ev) => {
          fail(ev.message || "WASM Web Worker crashed unexpectedly.");
        };
        worker.onmessageerror = () => {
          fail("WASM Web Worker message could not be deserialized.");
        };
        try {
          const req: WasmAuditWorkerRequest = {
            id: crypto.randomUUID(),
            buffer,
            budget,
          };
          worker.postMessage(req, [buffer]);
        } catch (err) {
          fail(err instanceof Error ? err.message : "Failed to start WASM Web Worker.");
        }
      });

      setElapsedMs(result.elapsedMs);
      if (result.ok && result.report) {
        setLastAuditReport(result.report);
        // Load real uploaded .glb into the 3D Viewport immediately via Object URL
        const blobUrl = URL.createObjectURL(
          new Blob([copyBytes], { type: "model/gltf-binary" })
        );
        setActiveGlb(blobUrl, name);
      } else {
        setLastAuditReport(null);
        setErrorMsg(result.error ?? "WASM pre-flight audit rejected file.");
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      // Guarantee worker termination on timeout, crash, or postMessage failure.
      auditWorker?.terminate();
      if (auditWorker && activeWorkerRef.current === auditWorker) {
        activeWorkerRef.current = null;
      }
      setAuditing(false);
    }
  };

  const onFileSelected = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    // Reset the picker so selecting the same file again still fires onChange.
    e.target.value = "";
    if (!file) return;
    if (file.size > MAX_LOCAL_GLB_BYTES) {
      setErrorMsg(
        `File "${file.name}" exceeds the ${Math.round(
          MAX_LOCAL_GLB_BYTES / (1024 * 1024)
        )} MiB local pre-flight limit (${file.size.toLocaleString()} bytes).`
      );
      return;
    }
    if (file.size === 0) {
      setErrorMsg(`File "${file.name}" is empty (0 bytes).`);
      return;
    }
    try {
      // Size cap is enforced above BEFORE reading the file into browser RAM.
      const buf = await file.arrayBuffer();
      await runWasmAudit(file.name, buf);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to read selected file.");
    }
  };

  const startChunkedMultipartUpload = async () => {
    if (!lastAuditReport) return;
    const rawBytes = lastGlbBytesRef.current;
    const partCount = Math.max(1, Math.ceil(lastAuditReport.byte_length / MULTIPART_CHUNK_BYTES));
    setUploading(true);
    setErrorMsg(null);
    setUploadMode(null);
    setUploadPartsProgress(Array.from({ length: partCount }, () => 0));

    try {
      if (
        connectionMode === "LIVE_BACKEND" &&
        apiClient.getAccessToken() &&
        rawBytes
      ) {
        setUploadMode("live");
        // Real end-to-end flow: initiate -> Presigned PUT chunks -> complete (streaming SHA-256)
        const initRes = await apiClient.initiateUpload(activeBranchId, {
          original_filename: fileName,
          expected_size_bytes: rawBytes.byteLength,
          expected_sha256: lastAuditReport.sha256_hash,
          part_size_bytes: MULTIPART_CHUNK_BYTES,
        });

        const completedParts: CompletedPartEtag[] = [];
        for (let i = 0; i < initRes.parts.length; i++) {
          const partSpec = initRes.parts[i];
          if (!partSpec) continue;
          const start = (partSpec.part_number - 1) * initRes.part_size_bytes;
          const end = Math.min(rawBytes.byteLength, start + initRes.part_size_bytes);
          const chunk = rawBytes.subarray(start, end);

          const etag = await apiClient.uploadPresignedPart(partSpec.put_url, chunk);
          completedParts.push({ part_number: partSpec.part_number, etag });
          setUploadPartsProgress((prev) =>
            prev.map((val, idx) => (idx === i ? 100 : val))
          );
        }

        const assetVersion = await apiClient.completeUpload(initRes.session_id, {
          parts: completedParts,
        });

        setUploadStatusBadge(
          `LIVE S3 • STREAMING SHA-256 VERIFIED (v${assetVersion.version_number})`
        );
        showToast(
          `Aset "${fileName}" terverifikasi streaming SHA-256 di server & antre di asset-worker.`
        );
      } else {
        // Explicit local/demo fallback when backend is offline — never claim S3 production status.
        setUploadMode("demo");
        setUploadPartsProgress(Array.from({ length: partCount }, () => 100));
        setUploadStatusBadge("DEMO PREVIEW ONLY • NOT UPLOADED TO S3");
        showToast(`Aset "${fileName}" dimuat ke 3D Viewport (mode Demo/Offline, tanpa upload S3).`);
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Multipart S3 upload failed");
    } finally {
      setUploading(false);
    }
  };

  return (
    <div className="grid h-full grid-cols-1 divide-y divide-[#242429] overflow-y-auto bg-[#111113] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
      {/* Left: Dropzone & Multipart S3 Progress */}
      <div className="flex flex-col divide-y divide-[#242429] bg-[#161619] lg:col-span-6">
        <div className="p-5">
          <div className="flex items-center justify-between font-telemetry text-label text-[#9898A0] uppercase">
            <span>Screen 10 &bull; Client-Side Rust WASM Pre-Flight (Web Worker)</span>
            <StatusDot
              tone={liveUploadAvailable ? "sage" : "ochre"}
              label={
                liveUploadAvailable
                  ? "LIVE S3 PIPELINE"
                  : "DEMO / SANDBOX — NO S3 UPLOAD"
              }
            />
          </div>
          <h1 className="mt-1 text-[18px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            Asset Upload &amp; Presigned Multipart S3
          </h1>
          <p className="mt-1 text-label text-[#9898A0]">
            Executes `apps/web/src/wasm` off main thread, computes full-object SHA-256, uploads 5 MiB chunks via Presigned S3 URLs, and loads the real `.glb` directly into Three.js `GLTFLoader`.
          </p>
          {!liveUploadAvailable ? (
            <div
              role="status"
              className="mt-3 rounded-[4px] border border-[#FBBF24]/40 bg-[#111113] p-3 font-telemetry text-label text-[#FBBF24]"
            >
              Demo/sandbox mode: the WASM pre-flight audit and 3D viewport preview run locally only — no bytes are uploaded to S3.
            </div>
          ) : null}
        </div>

        <div className="p-5">
          <label className="flex cursor-pointer flex-col items-center justify-center rounded-[4px] border border-dashed border-[#323238] bg-[#111113] px-6 py-10 text-center transition-colors hover:border-[#F2542D]">
            <UploadCloud className="h-7 w-7 text-[#9898A0]" />
            <span className="mt-2 text-body font-medium text-[#EDEDEC]">
              Drop `.glb` / `.gltf` binary or click to inspect in Web Worker
            </span>
            <span className="mt-1 font-telemetry text-label text-[#9898A0]">
              Current: {fileName}
            </span>
            <input type="file" accept=".glb,.gltf" onChange={onFileSelected} className="hidden" />
          </label>

          <div className="mt-3 flex flex-wrap items-center gap-2">
            <GhostButton
              onClick={() => void runWasmAudit("synthetic_chassis_demo.glb", buildSyntheticDemoGlb())}
              disabled={auditing || uploading}
            >
              <Cpu className="h-3.5 w-3.5" />
              {auditing ? "Auditing in Web Worker..." : "Run Real WASM Audit on Synthetic .GLB"}
            </GhostButton>
            <PrimaryButton
              disabled={!lastAuditReport || uploading}
              title={
                liveUploadAvailable
                  ? "Upload 5 MiB multipart chunks to presigned S3 URLs"
                  : "Demo/sandbox preview only — no S3 upload will occur"
              }
              onClick={() => void startChunkedMultipartUpload()}
            >
              <FileBox className="h-3.5 w-3.5" />
              {uploading
                ? liveUploadAvailable
                  ? "Uploading Parts to S3..."
                  : "Preparing Demo Preview..."
                : liveUploadAvailable
                  ? "Commit Presigned Multipart Upload"
                  : "Load Demo Preview (No Upload)"}
            </PrimaryButton>
          </div>

          {errorMsg ? (
            <div className="mt-3 rounded-[4px] border border-[#F87171]/40 bg-[#111113] p-3 font-telemetry text-label text-[#F87171]">
              {errorMsg}
            </div>
          ) : null}

          {uploadPartsProgress.length > 0 ? (
            <div className="mt-4 border-t border-[#242429] pt-3">
              <div className="mb-2 flex flex-wrap items-center justify-between gap-2 font-telemetry text-label">
                <span className="text-[#9898A0]">
                  {uploadMode === "live"
                    ? "MinIO Multipart Chunks (>= 5 MiB)"
                    : "Local Demo Preview Chunks (Not Uploaded to S3)"}
                </span>
                {uploadStatusBadge ? (
                  <StatusDot
                    tone={uploadMode === "live" ? "sage" : "ochre"}
                    label={uploadStatusBadge}
                  />
                ) : null}
              </div>
              <div className="space-y-1.5">
                {uploadPartsProgress.map((pct, i) => (
                  <div key={i} className="flex items-center gap-2 font-telemetry text-label">
                    <span className="w-16 text-[#9898A0]">Part #{i + 1}</span>
                    <div className="h-[2px] flex-1 bg-[#242429]">
                      <div className="h-full bg-[#34D399]" style={{ width: `${pct}%` }} />
                    </div>
                    <span className="text-[#EDEDEC]">{pct}%</span>
                  </div>
                ))}
              </div>
              <div className="mt-3">
                <GhostButton onClick={() => openSceneInStudio(activeScene?.id ?? activeSceneId)}>
                  Inspect Uploaded Asset in 3D Studio &rarr;
                </GhostButton>
              </div>
            </div>
          ) : null}
        </div>
      </div>

      {/* Right: Rust WASM Pre-Flight Audit Report */}
      <div className="flex flex-col lg:col-span-6">
        <SectionHeader
          title="Rust WASM Pre-Flight Audit Telemetry"
          right={
            elapsedMs !== null ? (
              <span className="font-telemetry text-label text-[#34D399]">{elapsedMs} ms</span>
            ) : null
          }
        />
        {lastAuditReport ? (
          <div>
            <HairlineKvRow
              label="Budget Evaluation"
              value={lastAuditReport.budget_status}
              tone={
                lastAuditReport.budget_status === "PASSED"
                  ? "sage"
                  : lastAuditReport.budget_status === "WARNING"
                    ? "ochre"
                    : "crimson"
              }
            />
            <HairlineKvRow
              label="Triangles"
              value={`${lastAuditReport.triangle_count.toLocaleString()} / ${budget.max_poly_budget.toLocaleString()}`}
              progressPct={(lastAuditReport.triangle_count / budget.max_poly_budget) * 100}
            />
            <HairlineKvRow
              label="Vertices / Draw Calls"
              value={`${lastAuditReport.vertex_count.toLocaleString()} / ${lastAuditReport.draw_calls}`}
            />
            <HairlineKvRow
              label="Estimated VRAM"
              value={`${lastAuditReport.estimated_vram_mb.toFixed(2)} / ${budget.max_vram_mb} MB`}
              progressPct={(lastAuditReport.estimated_vram_mb / budget.max_vram_mb) * 100}
            />
            <HairlineKvRow
              label="Max Texture Resolution"
              value={`${lastAuditReport.max_texture_dimension}px`}
            />
            <HairlineKvRow
              label="Skinning / Morph Targets"
              value={`${lastAuditReport.has_skinning ? "YES" : "NO"} / ${lastAuditReport.has_morph_targets ? "YES" : "NO"}`}
            />
            <HairlineKvRow
              label="Adaptive Compression"
              value={lastAuditReport.recommended_compression}
              tone="cyan"
            />
            <div className="border-b border-[#242429] px-3 py-2.5">
              <div className="text-label text-[#9898A0]">Full-Object SHA-256</div>
              <div className="mt-1 break-all font-telemetry text-label text-[#34D399]">
                {lastAuditReport.sha256_hash}
              </div>
            </div>
          </div>
        ) : (
          <div className="p-6 font-telemetry text-label text-[#9898A0]">
            Awaiting `.glb` drop or synthetic WASM worker audit...
          </div>
        )}
      </div>
    </div>
  );
}
