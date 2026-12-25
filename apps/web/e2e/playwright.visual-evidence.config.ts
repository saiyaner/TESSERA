import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "@playwright/test";

const e2eDir = path.dirname(fileURLToPath(import.meta.url));
const webDir = path.resolve(e2eDir, "..");

const previewHost = "127.0.0.1";
const previewPort = 4173;
const previewURL = `http://${previewHost}:${previewPort}`;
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
 * Dedicated config for bounded visual-evidence capture (Wave 10) so
 * `playwright.config.ts` stays untouched. With `CAPTURE_VISUAL_EVIDENCE=1`
 * the spec writes viewport-only PNGs into repo-root
 * `docs/audit-evidence/part2/`; no video or trace capture is configured.
 */
export default defineConfig({
  testDir: e2eDir,
  testMatch: /visual-evidence\.spec\.ts$/,
  timeout: 60_000,
  expect: { timeout: 10_000 },
  fullyParallel: false,
  workers: 1,
  retries: 0,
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
      name: "visual-evidence",
      testMatch: /visual-evidence\.spec\.ts$/,
      use: { baseURL: previewURL },
    },
  ],
  webServer: {
    command: `npm run build && npx vite preview --host ${previewHost} --port ${previewPort} --strictPort`,
    cwd: webDir,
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
