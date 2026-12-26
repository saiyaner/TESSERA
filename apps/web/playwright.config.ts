import { defineConfig } from "@playwright/test";

const previewHost = "127.0.0.1";
const previewPort = 4173;
const previewURL = `http://${previewHost}:${previewPort}`;
const liveBackendEnabled = process.env.E2E_LIVE_BACKEND === "1";
const chromiumExecutable = process.env.E2E_CHROMIUM_EXECUTABLE?.trim();

const apiBaseURL = (
  process.env.E2E_API_BASE_URL ??
  process.env.VITE_API_BASE_URL ??
  "http://127.0.0.1:8080/api/v1"
).replace(/\/+$/, "");

const wsBaseURL = (
  process.env.E2E_WS_BASE_URL ??
  process.env.VITE_WS_BASE_URL ??
  "ws://127.0.0.1:8080/ws/v1"
).replace(/\/+$/, "");

const inheritedEnv: Record<string, string> = {};
for (const [key, value] of Object.entries(process.env)) {
  if (typeof value === "string") {
    inheritedEnv[key] = value;
  }
}

/**
 * Playwright E2E configuration for TESSERA v3.1.
 *
 * Two explicit projects:
 * - `sandbox-smoke`: offline UI sandbox smoke suite built with
 *   `VITE_ENABLE_SANDBOX=true` (no client credentials; zero backend required).
 * - `live-backend`: full-stack live backend suite (AC-01..AC-10, auth + MFA +
 *   password reset, multi-context Yjs collab/Undo, node-lock rejection, LookDev
 *   persistence, real HTTP 410 Gone guest links). Enabled only when
 *   `E2E_LIVE_BACKEND=1`.
 *
 * The preview server always binds loopback `127.0.0.1:4173` (matching backend
 * CORS defaults in `.env.example`) and rebuilds from source so a stale or
 * wrong-flag bundle can never be reused accidentally.
 */
export default defineConfig({
  testDir: "./e2e",
  timeout: process.env.CI ? 120_000 : 60_000,
  expect: { timeout: process.env.CI ? 20_000 : 10_000 },
  fullyParallel: false,
  workers: 1,
  retries: process.env.CI ? 1 : 0,
  reporter: "list",
  use: {
    baseURL: previewURL,
    headless: true,
    launchOptions: {
      ...(chromiumExecutable ? { executablePath: chromiumExecutable } : {}),
      args: ["--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader"],
    },
  },
  projects: [
    {
      name: "sandbox-smoke",
      testMatch: /sandbox-smoke\.spec\.ts$/,
      use: { baseURL: previewURL },
    },
    {
      name: "live-backend",
      testMatch: /live-backend\.spec\.ts$/,
      testIgnore: liveBackendEnabled ? undefined : /live-backend\.spec\.ts$/,
      timeout: 120_000,
      use: { baseURL: previewURL },
    },
  ],
  webServer: {
    command: `npm run build && npx vite preview --host ${previewHost} --port ${previewPort} --strictPort`,
    url: previewURL,
    reuseExistingServer: false,
    timeout: 180_000,
    env: {
      ...inheritedEnv,
      VITE_ENABLE_SANDBOX: "true",
      VITE_API_BASE_URL: apiBaseURL,
      VITE_WS_BASE_URL: wsBaseURL,
    },
  },
});
