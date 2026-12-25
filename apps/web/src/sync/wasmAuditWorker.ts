/// <reference lib="webworker" />
import initWasm, { inspect_glb_wasm } from "../wasm/wasm_inspector";
import type { PreFlightAuditReport, TechnicalBudgetSpec } from "../types/protocol";

/**
 * Hard browser-side ceiling for a GLB/glTF audit payload. Keeps the worker
 * from copying multi-hundred-megabyte files into a single ArrayBuffer while
 * still allowing realistic studio assets.
 */
export const MAX_ASSET_BYTES = 64 * 1024 * 1024;
const MAX_ERROR_LENGTH = 512;

export interface WasmAuditWorkerRequest {
  id: string;
  buffer: ArrayBuffer;
  budget?: TechnicalBudgetSpec;
}

export interface WasmAuditWorkerResponse {
  id: string;
  ok: boolean;
  elapsedMs: number;
  report?: PreFlightAuditReport;
  error?: string;
}

let wasmReady: Promise<unknown> | null = null;

async function ensureWasmInitialized(): Promise<void> {
  if (!wasmReady) {
    wasmReady = initWasm().catch((err: unknown) => {
      wasmReady = null;
      throw err;
    });
  }
  await wasmReady;
}

function safeErrorMessage(err: unknown): string {
  let message: string;
  if (err instanceof Error) {
    message = err.message || err.name || "WASM audit worker failed";
  } else if (typeof err === "string") {
    message = err;
  } else {
    try {
      message = JSON.stringify(err) ?? "WASM audit worker failed";
    } catch {
      message = "WASM audit worker failed";
    }
  }
  if (message.length > MAX_ERROR_LENGTH) {
    return `${message.slice(0, MAX_ERROR_LENGTH)}...`;
  }
  return message;
}

function elapsedSince(started: number): number {
  return Math.round((performance.now() - started) * 10) / 10;
}

/** Returns an error string when the request is malformed or over budget. */
export function validateAuditRequest(
  data: unknown,
  maxAssetBytes: number = MAX_ASSET_BYTES
): string | null {
  if (!data || typeof data !== "object") {
    return "Invalid audit worker request";
  }
  const req = data as Partial<WasmAuditWorkerRequest>;
  if (typeof req.id !== "string" || req.id.length === 0) {
    return "Invalid audit worker request: missing id";
  }
  const buffer = req.buffer as unknown;
  if (!(buffer instanceof ArrayBuffer) && !ArrayBuffer.isView(buffer)) {
    return "Invalid audit worker request: missing buffer payload";
  }
  const byteLength = (buffer as ArrayBuffer | ArrayBufferView).byteLength;
  if (byteLength <= 0) {
    return "Invalid asset buffer: empty payload";
  }
  if (byteLength > maxAssetBytes) {
    return `Asset too large: ${byteLength} bytes exceeds MAX_ASSET_BYTES (${maxAssetBytes})`;
  }
  return null;
}

export async function handleWasmAuditRequest(
  raw: unknown
): Promise<WasmAuditWorkerResponse> {
  const started = performance.now();
  const req = (raw ?? null) as Partial<WasmAuditWorkerRequest> | null;
  const id = typeof req?.id === "string" ? req.id : "";
  try {
    const invalid = validateAuditRequest(req);
    if (invalid) {
      return { id, ok: false, elapsedMs: elapsedSince(started), error: invalid };
    }
    const request = req as WasmAuditWorkerRequest;
    const rawBuffer = request.buffer as unknown;
    const bytes =
      rawBuffer instanceof ArrayBuffer
        ? new Uint8Array(rawBuffer)
        : ArrayBuffer.isView(rawBuffer)
          ? new Uint8Array(rawBuffer.buffer, rawBuffer.byteOffset, rawBuffer.byteLength)
          : new Uint8Array(0);
    await ensureWasmInitialized();
    const budgetJson = request.budget ? JSON.stringify(request.budget) : undefined;
    const report = inspect_glb_wasm(bytes, budgetJson) as PreFlightAuditReport;
    if (!report || typeof report !== "object") {
      throw new Error("WASM inspector returned an invalid report");
    }
    return {
      id,
      ok: true,
      elapsedMs: elapsedSince(started),
      report,
    };
  } catch (err) {
    return {
      id,
      ok: false,
      elapsedMs: elapsedSince(started),
      error: safeErrorMessage(err),
    };
  }
}

if (
  typeof self !== "undefined" &&
  typeof (self as unknown as { postMessage?: unknown }).postMessage === "function"
) {
  self.onmessage = async (event: MessageEvent<WasmAuditWorkerRequest>) => {
    const response = await handleWasmAuditRequest(event.data);
    try {
      self.postMessage(response);
    } catch {
      // Channel closed; nothing useful to report.
    }
  };
}
