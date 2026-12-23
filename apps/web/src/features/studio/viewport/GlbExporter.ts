import type * as THREE from "three";
import { GLTFExporter } from "three/examples/jsm/exporters/GLTFExporter.js";
import { studioSceneRegistry } from "./SceneRegistry";

/**
 * Exports a Three.js object subtree to a binary `.glb` `ArrayBuffer`.
 */
export async function exportObjectToGlb(root: THREE.Object3D): Promise<ArrayBuffer> {
  const exporter = new GLTFExporter();
  const result = await exporter.parseAsync(root, {
    binary: true,
    onlyVisible: true,
    embedImages: true,
  });
  if (result instanceof ArrayBuffer) {
    return result;
  }
  throw new Error("GLTFExporter did not return a binary ArrayBuffer.");
}

/**
 * Triggers a browser download for a binary `.glb` buffer and revokes the Object URL cleanly.
 */
export function downloadGlbBuffer(buffer: ArrayBuffer, filename = "tessera-scene.glb"): void {
  const safeName = filename.endsWith(".glb") ? filename : `${filename}.glb`;
  const blob = new Blob([buffer], { type: "model/gltf-binary" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = safeName;
  anchor.style.display = "none";
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
  window.setTimeout(() => {
    URL.revokeObjectURL(url);
  }, 1500);
}

/**
 * Exports the currently active studio export root from `studioSceneRegistry`.
 */
export async function exportCurrentStudioGlb(sceneName = "tessera-scene"): Promise<boolean> {
  const root = studioSceneRegistry.getExportRoot();
  if (!root) return false;
  const buffer = await exportObjectToGlb(root);
  const slug = sceneName
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "");
  downloadGlbBuffer(buffer, `${slug || "tessera-scene"}.glb`);
  return true;
}
