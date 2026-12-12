/// <reference lib="webworker" />
import initWasm, { inspect_glb_wasm } from "../wasm/wasm_inspector";
import type { PreFlightAuditReport, TechnicalBudgetSpec } from "../types/protocol";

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
    wasmReady = initWasm();
  }
  await wasmReady;
}

self.onmessage = async (event: MessageEvent<WasmAuditWorkerRequest>) => {
  const { id, buffer, budget } = event.data;
  const started = performance.now();

  try {
    await ensureWasmInitialized();
    const bytes = new Uint8Array(buffer);
    const budgetJson = budget ? JSON.stringify(budget) : undefined;
    const report = inspect_glb_wasm(bytes, budgetJson) as PreFlightAuditReport;

    const response: WasmAuditWorkerResponse = {
      id,
      ok: true,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      report,
    };
    self.postMessage(response);
  } catch (err) {
    const response: WasmAuditWorkerResponse = {
      id,
      ok: false,
      elapsedMs: Math.round((performance.now() - started) * 10) / 10,
      error: err instanceof Error ? err.message : String(err),
    };
    self.postMessage(response);
  }
};
