import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    host: "0.0.0.0",
    port: 5173,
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
          if (/[/\\]node_modules[/\\](three-mesh-bvh|three-bvh-csg)[/\\]/.test(id)) {
            return "vendor-bvh";
          }
          if (/[/\\]node_modules[/\\]yjs[/\\]/.test(id)) {
            return "vendor-yjs";
          }
          if (/[/\\]node_modules[/\\](three|@react-three)[/\\]/.test(id)) {
            return "vendor-three";
          }
          if (/[/\\]node_modules[/\\]lucide-react[/\\]/.test(id)) {
            return "vendor-icons";
          }
          if (/[/\\]node_modules[/\\](react|react-dom|scheduler|zustand)[/\\]/.test(id)) {
            return "vendor-react";
          }
          return undefined;
        },
      },
    },
  },
});
