import * as THREE from "three";

export interface ProceduralMaterialMaps {
  roughnessMap: THREE.CanvasTexture;
  normalMap: THREE.CanvasTexture;
  normalScale: number;
}

const TEXTURE_SIZE = 512;

interface MaterialTextureCacheEntry {
  maps: ProceduralMaterialMaps;
  refs: number;
}

interface MatcapCacheEntry {
  texture: THREE.CanvasTexture;
  refs: number;
}

const textureCache = new Map<string, MaterialTextureCacheEntry>();
let matcapCache: MatcapCacheEntry | null = null;

/**
 * Tracks every procedural texture owned by this module's shared caches.
 * Subtree disposal (SceneRegistry.disposeObjectSubtree) consults
 * `isSharedCachedTexture` so individual node unmounts never dispose a texture
 * that the global studio cache (or another material) is still using.
 */
const sharedCachedTextures = new WeakSet<THREE.Texture>();
const sharedTextureRefCounts = new WeakMap<THREE.Texture, number>();

function registerSharedTexture<T extends THREE.Texture>(tex: T): T {
  sharedCachedTextures.add(tex);
  if (!sharedTextureRefCounts.has(tex)) {
    sharedTextureRefCounts.set(tex, 0);
  }
  return tex;
}

/** Returns true when `tex` is owned by a shared/cached procedural texture entry. */
export function isSharedCachedTexture(tex: THREE.Texture | null | undefined): boolean {
  return tex !== null && tex !== undefined && sharedCachedTextures.has(tex);
}

function disposeSharedTexture(tex: THREE.Texture | null | undefined): boolean {
  if (!tex) return false;
  const wasTracked = sharedCachedTextures.delete(tex);
  sharedTextureRefCounts.delete(tex);
  if (wasTracked) {
    tex.dispose();
    return true;
  }
  return false;
}

function disposeMaterialMaps(maps: ProceduralMaterialMaps): void {
  disposeSharedTexture(maps.roughnessMap);
  disposeSharedTexture(maps.normalMap);
}

function findOwningRefCount(tex: THREE.Texture): number | null {
  for (const entry of textureCache.values()) {
    if (entry.maps.roughnessMap === tex || entry.maps.normalMap === tex) {
      return entry.refs;
    }
  }
  if (matcapCache && matcapCache.texture === tex) {
    return matcapCache.refs;
  }
  return null;
}

function evictTextureFromCaches(tex: THREE.Texture): void {
  for (const [preset, entry] of Array.from(textureCache.entries())) {
    if (entry.maps.roughnessMap === tex || entry.maps.normalMap === tex) {
      textureCache.delete(preset);
      disposeMaterialMaps(entry.maps);
      return;
    }
  }
  if (matcapCache && matcapCache.texture === tex) {
    matcapCache = null;
    disposeSharedTexture(tex);
  }
}

/**
 * Increments the ref-count for a shared/cached procedural texture. Owning
 * meshes should retain on mount and release on unmount so a single unmount
 * never disposes a texture still in use.
 */
export function retainSharedTexture<T extends THREE.Texture | null | undefined>(tex: T): T {
  if (tex && sharedCachedTextures.has(tex)) {
    sharedTextureRefCounts.set(tex, (sharedTextureRefCounts.get(tex) ?? 0) + 1);
  }
  return tex;
}

/**
 * Decrements the ref-count for a shared/cached procedural texture. The texture
 * is only disposed (and evicted from the cache so it can be regenerated) when
 * its direct ref-count reaches zero and no preset entry still holds a lease.
 */
export function releaseSharedTexture(tex: THREE.Texture | null | undefined): boolean {
  if (!tex || !sharedCachedTextures.has(tex)) return false;
  const current = sharedTextureRefCounts.get(tex) ?? 0;
  if (current <= 0) return false;
  const next = current - 1;
  sharedTextureRefCounts.set(tex, next);
  if (next > 0) return false;
  const ownerRefs = findOwningRefCount(tex);
  if (ownerRefs !== null && ownerRefs > 0) return false;
  evictTextureFromCaches(tex);
  return true;
}

function hash2D(x: number, y: number, seed: number): number {
  const n = Math.sin(x * 127.1 + y * 311.7 + seed * 74.7) * 43758.5453123;
  return n - Math.floor(n);
}

function configureRepeatTexture(
  canvas: HTMLCanvasElement,
  repeatX: number,
  repeatY: number
): THREE.CanvasTexture {
  const tex = new THREE.CanvasTexture(canvas);
  tex.wrapS = THREE.RepeatWrapping;
  tex.wrapT = THREE.RepeatWrapping;
  tex.repeat.set(repeatX, repeatY);
  tex.anisotropy = 8;
  tex.needsUpdate = true;
  return registerSharedTexture(tex);
}

function makeCanvas(size = TEXTURE_SIZE): {
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D;
} {
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new Error("Unable to create 2D canvas context for procedural PBR texture.");
  }
  return { canvas, ctx };
}

/**
 * Derives a tangent-space normal map from a grayscale height ImageData via
 * wrapped central differences (Sobel-lite). Produces crisp specular breakup on
 * brushed metal / carbon weave / painted surfaces under the studio HDRI, much
 * closer to Blender's bump→normal workflow.
 *
 * UV handedness: CanvasTexture flipY maps canvas +y to -v, so
 *   nx = -dH/du = -dH/dx_canvas
 *   ny = -dH/dv = +dH/dy_canvas
 */
function buildNormalCanvasFromHeight(
  heightImg: ImageData,
  size: number,
  strength: number
): HTMLCanvasElement {
  const { canvas, ctx } = makeCanvas(size);
  const out = ctx.createImageData(size, size);
  const h = heightImg.data;
  const heightAt = (x: number, y: number): number => (h[(y * size + x) * 4] ?? 0) / 255;

  for (let y = 0; y < size; y += 1) {
    const ym = (y - 1 + size) % size;
    const yp = (y + 1) % size;
    for (let x = 0; x < size; x += 1) {
      const xm = (x - 1 + size) % size;
      const xp = (x + 1) % size;
      const dx = (heightAt(xp, y) - heightAt(xm, y)) * strength;
      const dy = (heightAt(x, yp) - heightAt(x, ym)) * strength;

      let nx = -dx;
      const ny = dy;
      let nz = 1;
      const len = Math.hypot(nx, ny, nz) || 1;
      nx /= len;
      const nyN = ny / len;
      nz /= len;

      const idx = (y * size + x) * 4;
      out.data[idx] = Math.round((nx * 0.5 + 0.5) * 255);
      out.data[idx + 1] = Math.round((nyN * 0.5 + 0.5) * 255);
      out.data[idx + 2] = Math.round((nz * 0.5 + 0.5) * 255);
      out.data[idx + 3] = 255;
    }
  }
  ctx.putImageData(out, 0, 0);
  return canvas;
}

function generateCarbonWeave(): ProceduralMaterialMaps {
  const size = TEXTURE_SIZE;
  const height = makeCanvas(size);
  const rough = makeCanvas(size);
  const heightImg = height.ctx.createImageData(size, size);
  const roughImg = rough.ctx.createImageData(size, size);

  // 2x2 diagonal twill carbon weave tile (cell scales with texture resolution)
  const cell = (16 * size) / 256;
  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      const gx = Math.floor(x / cell);
      const gy = Math.floor(y / cell);
      const lx = (x % cell) / cell;
      const ly = (y % cell) / cell;

      const phase = (gx + gy) % 4;
      const isWarp = phase < 2;

      const across = isWarp ? lx : ly;
      const along = isWarp ? ly : lx;
      const strandProfile = Math.sin(across * Math.PI);
      const weaveOverlap = 0.65 + 0.35 * Math.sin(along * Math.PI);
      const microFiber = 0.5 + 0.5 * Math.sin((isWarp ? ly : lx) * Math.PI * 10);
      const edgeGroove = Math.min(1, Math.sin(across * Math.PI) * 1.35);

      const heightValue = Math.max(
        0,
        Math.min(1, strandProfile * weaveOverlap * (0.85 + 0.15 * microFiber))
      );
      const bVal = Math.round(heightValue * 255);
      // Raised weave strands reflect crisper (lower roughness); grooves stay rougher
      const rBase = isWarp ? 0.58 : 0.78;
      const rVal = Math.round(
        Math.max(0, Math.min(1, rBase + (1 - edgeGroove) * 0.25)) * 255
      );

      const idx = (y * size + x) * 4;
      heightImg.data[idx] = bVal;
      heightImg.data[idx + 1] = bVal;
      heightImg.data[idx + 2] = bVal;
      heightImg.data[idx + 3] = 255;

      roughImg.data[idx] = rVal;
      roughImg.data[idx + 1] = rVal;
      roughImg.data[idx + 2] = rVal;
      roughImg.data[idx + 3] = 255;
    }
  }

  height.ctx.putImageData(heightImg, 0, 0);
  rough.ctx.putImageData(roughImg, 0, 0);
  const normalCanvas = buildNormalCanvasFromHeight(heightImg, size, 2.4);

  return {
    roughnessMap: configureRepeatTexture(rough.canvas, 6, 6),
    normalMap: configureRepeatTexture(normalCanvas, 6, 6),
    normalScale: 0.85,
  };
}

function generateBrushedAluminum(): ProceduralMaterialMaps {
  const size = TEXTURE_SIZE;
  const height = makeCanvas(size);
  const rough = makeCanvas(size);
  const heightImg = height.ctx.createImageData(size, size);
  const roughImg = rough.ctx.createImageData(size, size);

  for (let y = 0; y < size; y += 1) {
    const rowSeed = hash2D(0, y, 13);
    const rowDrift = hash2D(1, Math.floor(y / 2), 37);
    for (let x = 0; x < size; x += 1) {
      const wave =
        0.5 +
        0.5 * Math.sin((x / size) * Math.PI * 2 * (1 + Math.floor(rowDrift * 3)) + rowSeed * 6.28);
      const streak = rowSeed * 0.7 + wave * 0.2 + hash2D(x, y, 5) * 0.1;
      const bVal = Math.round(Math.max(0, Math.min(1, streak)) * 255);
      // Roughness map multiplier centered ~0.85..1.0 so metal retains satin sheen
      const rVal = Math.round((0.76 + streak * 0.24) * 255);

      const idx = (y * size + x) * 4;
      heightImg.data[idx] = bVal;
      heightImg.data[idx + 1] = bVal;
      heightImg.data[idx + 2] = bVal;
      heightImg.data[idx + 3] = 255;

      roughImg.data[idx] = rVal;
      roughImg.data[idx + 1] = rVal;
      roughImg.data[idx + 2] = rVal;
      roughImg.data[idx + 3] = 255;
    }
  }

  height.ctx.putImageData(heightImg, 0, 0);
  rough.ctx.putImageData(roughImg, 0, 0);
  const normalCanvas = buildNormalCanvasFromHeight(heightImg, size, 1.5);

  return {
    roughnessMap: configureRepeatTexture(rough.canvas, 4, 4),
    normalMap: configureRepeatTexture(normalCanvas, 4, 4),
    normalScale: 0.75,
  };
}

function generateGrainMap(
  seed: number,
  roughMin: number,
  roughMax: number,
  repeat: number,
  coarseBlend = 0,
  normalStrength = 1.4
): ProceduralMaterialMaps {
  const size = TEXTURE_SIZE;
  const height = makeCanvas(size);
  const rough = makeCanvas(size);
  const heightImg = height.ctx.createImageData(size, size);
  const roughImg = rough.ctx.createImageData(size, size);

  // Coarse-cell grid scales with texture resolution to preserve tile structure.
  const coarseCell = (4 * size) / 256;
  const coarseCount = size / coarseCell;

  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      const fine = hash2D(x, y, seed);
      let val = fine;
      if (coarseBlend > 0) {
        const cx = Math.floor(x / coarseCell);
        const cy = Math.floor(y / coarseCell);
        const n00 = hash2D(cx, cy, seed + 17);
        const n10 = hash2D((cx + 1) % coarseCount, cy, seed + 17);
        const n01 = hash2D(cx, (cy + 1) % coarseCount, seed + 17);
        const n11 = hash2D((cx + 1) % coarseCount, (cy + 1) % coarseCount, seed + 17);
        const tx = (x % coarseCell) / coarseCell;
        const ty = (y % coarseCell) / coarseCell;
        const top = n00 * (1 - tx) + n10 * tx;
        const bot = n01 * (1 - tx) + n11 * tx;
        const coarse = top * (1 - ty) + bot * ty;
        val = fine * (1 - coarseBlend) + coarse * coarseBlend;
      }

      const bVal = Math.round(val * 255);
      const rVal = Math.round((roughMin + val * (roughMax - roughMin)) * 255);

      const idx = (y * size + x) * 4;
      heightImg.data[idx] = bVal;
      heightImg.data[idx + 1] = bVal;
      heightImg.data[idx + 2] = bVal;
      heightImg.data[idx + 3] = 255;

      roughImg.data[idx] = rVal;
      roughImg.data[idx + 1] = rVal;
      roughImg.data[idx + 2] = rVal;
      roughImg.data[idx + 3] = 255;
    }
  }

  height.ctx.putImageData(heightImg, 0, 0);
  rough.ctx.putImageData(roughImg, 0, 0);
  const normalCanvas = buildNormalCanvasFromHeight(heightImg, size, normalStrength);

  return {
    roughnessMap: configureRepeatTexture(rough.canvas, repeat, repeat),
    normalMap: configureRepeatTexture(normalCanvas, repeat, repeat),
    normalScale: 0.8,
  };
}

export function getMaterialTextures(
  preset: string | undefined
): ProceduralMaterialMaps | null {
  if (typeof document === "undefined" || !preset) return null;
  const cached = textureCache.get(preset);
  if (cached) return cached.maps;

  let created: ProceduralMaterialMaps | null = null;
  switch (preset) {
    case "carbon_weave":
      created = generateCarbonWeave();
      break;
    case "brushed_aluminum":
      created = generateBrushedAluminum();
      break;
    case "anodized_aluminum":
      created = generateGrainMap(21, 0.84, 1.0, 4, 0.25, 1.1);
      break;
    case "matte_rubber":
      created = generateGrainMap(43, 0.82, 1.0, 5, 0.6, 1.9);
      break;
    case "car_paint":
      created = generateGrainMap(71, 0.88, 1.0, 8, 0.15, 0.55);
      break;
    case "matte_clay":
      created = generateGrainMap(97, 0.86, 1.0, 4, 0.45, 1.3);
      break;
    default:
      return null;
  }

  textureCache.set(preset, { maps: created, refs: 0 });
  return created;
}

/**
 * Ref-counted acquisition for a cached PBR texture set. Callers that own GPU
 * usage (e.g. a mounted mesh) should pair this with `releaseMaterialTextures`
 * so the shared textures outlive any single mesh but are still reclaimed.
 */
export function retainMaterialTextures(
  preset: string | undefined
): ProceduralMaterialMaps | null {
  const maps = getMaterialTextures(preset);
  if (!maps || !preset) return null;
  const entry = textureCache.get(preset);
  if (entry) entry.refs += 1;
  return maps;
}

export function releaseMaterialTextures(preset: string | undefined): boolean {
  if (!preset) return false;
  const entry = textureCache.get(preset);
  if (!entry || entry.refs <= 0) return false;
  entry.refs -= 1;
  if (entry.refs > 0) return false;
  textureCache.delete(preset);
  disposeMaterialMaps(entry.maps);
  return true;
}

/**
 * Generates a Blender Workbench-inspired sculpted clay/ceramic MatCap sphere texture
 * with warm key highlight, cool fill bounce, equatorial contrast band, and crisp Fresnel rim.
 */
export function getStudioMatcapTexture(): THREE.CanvasTexture | null {
  if (typeof document === "undefined") return null;
  if (matcapCache) return matcapCache.texture;

  const size = 256;
  const { canvas, ctx } = makeCanvas(size);
  const img = ctx.createImageData(size, size);
  const half = size / 2;

  // Normalized key / rim / fill light vectors matching studio lighting feel
  const keyDir: readonly [number, number, number] = [0.46, 0.62, 0.63];
  const fillDir: readonly [number, number, number] = [-0.62, -0.35, 0.7];
  const rimDir: readonly [number, number, number] = [-0.32, 0.56, -0.76];

  for (let y = 0; y < size; y += 1) {
    const ny = 1 - (y + 0.5) / half;
    for (let x = 0; x < size; x += 1) {
      const nx = (x + 0.5) / half - 1;
      const r2 = nx * nx + ny * ny;
      const lenSq = Math.min(1, r2);
      const nz = Math.sqrt(Math.max(0, 1 - lenSq));
      const scaleXY = r2 > 1 ? 1 / Math.sqrt(r2) : 1;
      const vx = nx * scaleXY;
      const vy = ny * scaleXY;
      const vz = r2 > 1 ? 0 : nz;

      const dotKey = Math.max(0, vx * keyDir[0] + vy * keyDir[1] + vz * keyDir[2]);
      const dotFill = Math.max(0, vx * fillDir[0] + vy * fillDir[1] + vz * fillDir[2]);
      const dotRim = Math.max(0, vx * rimDir[0] + vy * rimDir[1] + vz * rimDir[2]);

      // Specular lobe (Blinn-Phong half vector toward viewer [0,0,1])
      const hx = keyDir[0];
      const hy = keyDir[1];
      const hz = keyDir[2] + 1;
      const hLen = Math.hypot(hx, hy, hz);
      const spec = Math.pow(
        Math.max(0, (vx * hx + vy * hy + vz * hz) / hLen),
        34
      );

      // Fresnel grazing silhouette rim
      const fresnel = Math.pow(1 - Math.max(0, vz), 3.0);
      // Soft equatorial contrast band for sculpted silhouette readability
      const equatorBand = 1 - 0.14 * Math.exp(-Math.pow((vy + 0.18) * 3.4, 2));

      // Combine warm clay base + key + cool fill + rim + specular
      const r = 0.24 * equatorBand + dotKey * 0.58 + dotFill * 0.11 + dotRim * 0.18 + spec * 0.55 + fresnel * 0.24;
      const g = 0.23 * equatorBand + dotKey * 0.54 + dotFill * 0.14 + dotRim * 0.22 + spec * 0.52 + fresnel * 0.27;
      const b = 0.22 * equatorBand + dotKey * 0.50 + dotFill * 0.19 + dotRim * 0.28 + spec * 0.49 + fresnel * 0.32;

      // Subtle soft vignette at extreme edge to avoid harsh halo aliasing
      const clamp = (v: number) => Math.round(Math.max(0, Math.min(1, v)) * 255);
      const idx = (y * size + x) * 4;
      img.data[idx] = clamp(r);
      img.data[idx + 1] = clamp(g);
      img.data[idx + 2] = clamp(b);
      img.data[idx + 3] = 255;
    }
  }

  ctx.putImageData(img, 0, 0);
  const tex = registerSharedTexture(new THREE.CanvasTexture(canvas));
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.needsUpdate = true;
  matcapCache = { texture: tex, refs: 0 };
  return tex;
}

/** Ref-counted MatCap acquisition; pair with `releaseStudioMatcapTexture`. */
export function retainStudioMatcapTexture(): THREE.CanvasTexture | null {
  const texture = getStudioMatcapTexture();
  if (!texture || !matcapCache) return null;
  matcapCache.refs += 1;
  return texture;
}

export function releaseStudioMatcapTexture(): boolean {
  if (!matcapCache || matcapCache.refs <= 0) return false;
  matcapCache.refs -= 1;
  if (matcapCache.refs > 0) return false;
  const { texture } = matcapCache;
  matcapCache = null;
  disposeSharedTexture(texture);
  return true;
}

/** Force-releases every cached procedural texture (viewport teardown / tests). */
export function disposeAllProceduralTextures(): void {
  for (const entry of textureCache.values()) {
    disposeMaterialMaps(entry.maps);
  }
  textureCache.clear();
  if (matcapCache) {
    disposeSharedTexture(matcapCache.texture);
    matcapCache = null;
  }
}
