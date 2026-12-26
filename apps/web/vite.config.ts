import { defineConfig, loadEnv } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

function resolveHost(value: string | undefined, fallback: string): string {
  const trimmed = value?.trim();
  return trimmed && trimmed.length > 0 ? trimmed : fallback;
}

function resolvePort(value: string | undefined, fallback: number): number {
  const parsed = Number.parseInt(value ?? "", 10);
  return Number.isFinite(parsed) && parsed > 0 && parsed <= 65535 ? parsed : fallback;
}

export default defineConfig(({ mode }) => {
  // Load `.env` files plus process env so dev/preview bind addresses are configurable locally.
  const env = loadEnv(mode, process.cwd(), "");
  const devHost = resolveHost(env.VITE_DEV_HOST, "127.0.0.1");
  const previewHost = resolveHost(env.VITE_PREVIEW_HOST, devHost);
  const previewPort = resolvePort(env.VITE_PREVIEW_PORT, 4173);

  return {
    plugins: [react(), tailwindcss()],
    server: {
      host: devHost,
      port: 5173,
      strictPort: true,
    },
    preview: {
      host: previewHost,
      port: previewPort,
      strictPort: true,
    },
    worker: {
      format: "es",
    },
    build: {
      chunkSizeWarningLimit: 750,
      rollupOptions: {
        output: {
          manualChunks(id) {
            const normalized = id.replace(/\\/g, "/");
            if (!normalized.includes("/node_modules/")) return undefined;

            if (/\/node_modules\/(three-mesh-bvh|three-bvh-csg)\//.test(normalized)) {
              return "vendor-bvh";
            }
            if (/\/node_modules\/(yjs|lib0)\//.test(normalized)) {
              return "vendor-yjs";
            }
            if (/\/node_modules\/three\/examples\//.test(normalized)) {
              return "vendor-three-addons";
            }
            if (/\/node_modules\/three-stdlib\//.test(normalized)) {
              return "vendor-three-addons";
            }
            if (/\/node_modules\/three\//.test(normalized)) {
              return "vendor-three-core";
            }
            if (/\/node_modules\/postprocessing\//.test(normalized)) {
              return "vendor-postprocessing";
            }
            if (/\/node_modules\/(@react-three|maath|n8ao|its-fine|react-use-measure|suspend-react)\//.test(normalized)) {
              return "vendor-r3f";
            }
            if (/\/node_modules\/lucide-react\//.test(normalized)) {
              return "vendor-icons";
            }
            if (/\/node_modules\/(react|react-dom|scheduler|zustand|use-sync-external-store)\//.test(normalized)) {
              return "vendor-react";
            }
            return undefined;
          },
        },
      },
    },
  };
});
