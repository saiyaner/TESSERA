import { useThree } from "@react-three/fiber";
import { useEffect, useMemo, useRef } from "react";
import * as THREE from "three";
import type { SceneEnvironmentData } from "../../../sync/yjsSceneBinding";
import { FloorReflection } from "./FloorReflection";

interface EnvPresetConfig {
  bg: string;
  floorInner: string;
  hemiSky: string;
  hemiGround: string;
  hemiIntensity: number;
  keyIntensity: number;
  keyColor: string;
  keyPos: [number, number, number];
  rimIntensity: number;
  rimColor: string;
  rimPos: [number, number, number];
  fillIntensity: number;
  fillColor: string;
  fillPos: [number, number, number];
  envIntensity: number;
  shadowOpacity: number;
  gridMinor: string;
  gridMajor: string;
  domeBg: string;
  softboxTop: [number, number, number];
  softboxLeft: [number, number, number];
  softboxRight: [number, number, number];
  softboxHorizon: [number, number, number];
}

const ENV_PRESETS: Record<SceneEnvironmentData["preset"], EnvPresetConfig> = {
  studio_softbox: {
    bg: "#111114",
    floorInner: "#1E1F25",
    hemiSky: "#E8EEF8",
    hemiGround: "#1C1C22",
    hemiIntensity: 0.42,
    keyIntensity: 2.35,
    keyColor: "#FFF6EA",
    keyPos: [5.5, 8.0, 5.0],
    rimIntensity: 1.05,
    rimColor: "#B7E1FF",
    rimPos: [-5.5, 4.2, -5.0],
    fillIntensity: 0.48,
    fillColor: "#8EA9C9",
    fillPos: [-4.5, 2.2, 5.5],
    envIntensity: 1.15,
    shadowOpacity: 0.52,
    gridMinor: "#23242B",
    gridMajor: "#353742",
    domeBg: "#070709",
    softboxTop: [4.2, 4.0, 3.8],
    softboxLeft: [3.2, 2.7, 2.2],
    softboxRight: [1.6, 2.4, 3.6],
    softboxHorizon: [1.1, 1.15, 1.35],
  },
  automotive_rim: {
    bg: "#090B0F",
    floorInner: "#131922",
    hemiSky: "#C4DCFA",
    hemiGround: "#0B0E14",
    hemiIntensity: 0.28,
    keyIntensity: 2.6,
    keyColor: "#FFFFFF",
    keyPos: [6.0, 6.2, 3.4],
    rimIntensity: 1.55,
    rimColor: "#22D3EE",
    rimPos: [-5.8, 3.4, -5.2],
    fillIntensity: 0.42,
    fillColor: "#5C91B8",
    fillPos: [3.5, 1.8, -5.5],
    envIntensity: 1.35,
    shadowOpacity: 0.65,
    gridMinor: "#182029",
    gridMajor: "#283948",
    domeBg: "#040508",
    softboxTop: [4.8, 4.9, 5.2],
    softboxLeft: [1.0, 3.2, 4.2],
    softboxRight: [3.8, 3.3, 2.6],
    softboxHorizon: [0.6, 1.65, 2.3],
  },
  daylight: {
    bg: "#232933",
    floorInner: "#37404E",
    hemiSky: "#EEF5FF",
    hemiGround: "#3B3731",
    hemiIntensity: 0.85,
    keyIntensity: 2.7,
    keyColor: "#FFF2D6",
    keyPos: [8.0, 11.0, 6.0],
    rimIntensity: 0.72,
    rimColor: "#BFE0FF",
    rimPos: [-6.0, 5.0, -4.5],
    fillIntensity: 0.52,
    fillColor: "#BED4EC",
    fillPos: [-5.0, 2.0, 5.0],
    envIntensity: 1.25,
    shadowOpacity: 0.42,
    gridMinor: "#38414E",
    gridMajor: "#515C6D",
    domeBg: "#1F2A38",
    softboxTop: [4.6, 4.4, 4.0],
    softboxLeft: [3.6, 3.1, 2.5],
    softboxRight: [2.0, 2.5, 3.2],
    softboxHorizon: [1.6, 1.8, 2.1],
  },
  dark_clay: {
    bg: "#0D0D10",
    floorInner: "#1A181A",
    hemiSky: "#E8E2DC",
    hemiGround: "#151212",
    hemiIntensity: 0.34,
    keyIntensity: 2.15,
    keyColor: "#FFF0E6",
    keyPos: [4.5, 7.2, 5.0],
    rimIntensity: 1.0,
    rimColor: "#F2542D",
    rimPos: [-5.2, 3.2, -4.4],
    fillIntensity: 0.32,
    fillColor: "#B8AEA8",
    fillPos: [-4.0, 2.0, 4.5],
    envIntensity: 0.78,
    shadowOpacity: 0.6,
    gridMinor: "#1E1D21",
    gridMajor: "#302B2E",
    domeBg: "#060507",
    softboxTop: [3.2, 3.0, 2.9],
    softboxLeft: [2.6, 2.1, 1.8],
    softboxRight: [3.4, 1.2, 0.75],
    softboxHorizon: [0.9, 0.72, 0.7],
  },
};

/**
 * Cached soft radial falloff luminance map for studio softbox lightformers.
 * Real photographic softboxes have a bright core that fades smoothly to their
 * housing edges — flat colored quads produce hard-edged "sticker" reflections
 * on metal and clearcoat. This texture is multiplied by the HDR panel color.
 */
let softboxGradientTex: THREE.CanvasTexture | null = null;
let softboxGradientAttempted = false;

function getSoftboxGradientTexture(): THREE.CanvasTexture | null {
  if (softboxGradientTex) return softboxGradientTex;
  if (softboxGradientAttempted || typeof document === "undefined") {
    softboxGradientAttempted = true;
    return null;
  }
  softboxGradientAttempted = true;
  const size = 128;
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;

  const g = ctx.createRadialGradient(size / 2, size / 2, 0, size / 2, size / 2, size / 2);
  g.addColorStop(0, "rgb(255,255,255)");
  g.addColorStop(0.42, "rgb(214,214,214)");
  g.addColorStop(0.72, "rgb(104,104,104)");
  g.addColorStop(0.9, "rgb(28,28,28)");
  g.addColorStop(1, "rgb(0,0,0)");
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, size, size);

  const tex = new THREE.CanvasTexture(canvas);
  // Luminance falloff is linear data, not sRGB-encoded.
  tex.colorSpace = THREE.NoColorSpace;
  tex.wrapS = THREE.ClampToEdgeWrapping;
  tex.wrapT = THREE.ClampToEdgeWrapping;
  tex.needsUpdate = true;
  softboxGradientTex = tex;
  return tex;
}

/** Tests can clear the cached gradient texture between environments. */
export function disposeEnvironmentGradientTextures(): void {
  if (softboxGradientTex) {
    softboxGradientTex.dispose();
    softboxGradientTex = null;
  }
  softboxGradientAttempted = false;
}

function hexToRgbTuple(hex: string): [number, number, number] {
  const c = new THREE.Color(hex);
  return [c.r, c.g, c.b];
}

function mixRgbTuple(
  a: [number, number, number],
  b: [number, number, number],
  t: number
): [number, number, number] {
  return [
    a[0] + (b[0] - a[0]) * t,
    a[1] + (b[1] - a[1]) * t,
    a[2] + (b[2] - a[2]) * t,
  ];
}

/**
 * Vertical gradient studio wall dome: brighter bounce near the horizon,
 * dim at zenith, slightly lifted floor bounce below. Approximates the smooth
 * continuous gradient of a real photo-studio HDRI rather than a flat color.
 */
function buildDomeGradientTexture(cfg: EnvPresetConfig): THREE.CanvasTexture | null {
  if (typeof document === "undefined") return null;
  const w = 4;
  const h = 256;
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;

  const zenith = hexToRgbTuple(cfg.domeBg);
  const horizon = hexToRgbTuple(cfg.gridMajor);
  const bounce = hexToRgbTuple(cfg.floorInner);
  // Canvas top row maps to UV.y=1 (north pole / zenith) with flipY=true.
  const grad = ctx.createLinearGradient(0, 0, 0, h);
  grad.addColorStop(0.0, `rgb(${zenith.map((x) => Math.round(x * 255)).join(",")})`);
  grad.addColorStop(0.42, `rgb(${mixRgbTuple(zenith, horizon, 0.35).map((x) => Math.round(x * 255)).join(",")})`);
  grad.addColorStop(0.56, `rgb(${mixRgbTuple(zenith, horizon, 0.85).map((x) => Math.round(x * 255)).join(",")})`);
  grad.addColorStop(0.68, `rgb(${mixRgbTuple(horizon, bounce, 0.55).map((x) => Math.round(x * 255)).join(",")})`);
  grad.addColorStop(1.0, `rgb(${bounce.map((x) => Math.round(x * 255)).join(",")})`);
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, w, h);

  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.wrapS = THREE.RepeatWrapping;
  tex.wrapT = THREE.ClampToEdgeWrapping;
  tex.needsUpdate = true;
  return tex;
}

export function buildStudioLightformerScene(preset: SceneEnvironmentData["preset"]): {
  scene: THREE.Scene;
  dispose: () => void;
} {
  const cfg = ENV_PRESETS[preset] ?? ENV_PRESETS.studio_softbox;
  const envScene = new THREE.Scene();
  const disposables: Array<{ dispose: () => void }> = [];

  const track = <T extends { dispose: () => void }>(item: T): T => {
    disposables.push(item);
    return item;
  };

  const softboxTex = getSoftboxGradientTexture();

  const makePanel = (
    w: number,
    h: number,
    pos: [number, number, number],
    rgb: [number, number, number]
  ) => {
    const geom = track(new THREE.PlaneGeometry(w, h));
    // Soft gradient falloff + HDR (values > 1) panel color → photographic softbox.
    const mat = track(
      new THREE.MeshBasicMaterial({
        side: THREE.DoubleSide,
        map: softboxTex ?? undefined,
      })
    );
    mat.color.setRGB(rgb[0], rgb[1], rgb[2]);
    const mesh = new THREE.Mesh(geom, mat);
    mesh.position.set(pos[0], pos[1], pos[2]);
    mesh.lookAt(0, 0, 0);
    envScene.add(mesh);
  };

  // Matte dark studio dome with soft vertical studio-wall gradient
  const domeGeom = track(new THREE.SphereGeometry(24, 32, 24));
  const domeTex = buildDomeGradientTexture(cfg);
  const domeMat = track(
    new THREE.MeshBasicMaterial({
      color: domeTex ? "#ffffff" : cfg.domeBg,
      map: domeTex ?? undefined,
      side: THREE.BackSide,
    })
  );
  if (domeTex) track(domeTex);
  envScene.add(new THREE.Mesh(domeGeom, domeMat));

  // Overhead automotive linear softbox + secondary fill strip
  makePanel(15, 2.8, [0, 9.5, -0.5], cfg.softboxTop);
  makePanel(12, 1.2, [0, 9.0, 3.8], [
    cfg.softboxTop[0] * 0.65,
    cfg.softboxTop[1] * 0.65,
    cfg.softboxTop[2] * 0.65,
  ]);

  // Warm key softbox (left/front-upper)
  makePanel(6.5, 4.5, [-8.5, 4.4, 4.8], cfg.softboxLeft);
  // Crisp rim strip (right/rear)
  makePanel(12, 2.0, [9.2, 2.9, -5.2], cfg.softboxRight);
  // Horizon accent band for sharp silhouette wrap across curved bodywork
  makePanel(18, 1.3, [0, 1.5, -10.5], cfg.softboxHorizon);
  makePanel(10, 1.4, [0, -2.8, 9.5], [
    cfg.softboxHorizon[0] * 0.45,
    cfg.softboxHorizon[1] * 0.45,
    cfg.softboxHorizon[2] * 0.45,
  ]);

  // Subtle kicker cards: break up flat reflections with low-intensity bounce cards.
  makePanel(5.0, 3.4, [8.4, 5.2, 6.6], [
    cfg.softboxLeft[0] * 0.3,
    cfg.softboxLeft[1] * 0.3,
    cfg.softboxLeft[2] * 0.3,
  ]);
  makePanel(4.2, 5.0, [-4.6, 1.8, -8.2], [
    cfg.softboxRight[0] * 0.28,
    cfg.softboxRight[1] * 0.28,
    cfg.softboxRight[2] * 0.28,
  ]);

  return {
    scene: envScene,
    dispose: () => {
      for (const item of disposables) item.dispose();
    },
  };
}

const PMREM_DISPOSE_DELAY_MS = 200;

interface CachedPmremEntry {
  target: THREE.WebGLRenderTarget;
  refs: number;
  disposeTimer: ReturnType<typeof setTimeout> | null;
}

const pmremCache = new WeakMap<THREE.WebGLRenderer, Map<string, CachedPmremEntry>>();

export function acquireRoomEnvironmentPmrem(
  gl: THREE.WebGLRenderer,
  preset: SceneEnvironmentData["preset"] = "studio_softbox"
): THREE.WebGLRenderTarget {
  let byPreset = pmremCache.get(gl);
  if (!byPreset) {
    byPreset = new Map<string, CachedPmremEntry>();
    pmremCache.set(gl, byPreset);
  }

  const existing = byPreset.get(preset);
  if (existing) {
    if (existing.disposeTimer !== null) {
      clearTimeout(existing.disposeTimer);
      existing.disposeTimer = null;
    }
    existing.refs += 1;
    return existing.target;
  }

  const pmrem = new THREE.PMREMGenerator(gl);
  const { scene: lightformerScene, dispose } = buildStudioLightformerScene(preset);
  // Softboxes now carry gradient falloff, so only minimal PMREM blur is needed
  // for crisp yet smooth photographic reflections.
  const target = pmrem.fromScene(lightformerScene, 0.025);
  dispose();
  pmrem.dispose();

  byPreset.set(preset, {
    target,
    refs: 1,
    disposeTimer: null,
  });
  return target;
}

export function releaseRoomEnvironmentPmrem(
  gl: THREE.WebGLRenderer,
  preset: SceneEnvironmentData["preset"] = "studio_softbox"
): void {
  const byPreset = pmremCache.get(gl);
  const existing = byPreset?.get(preset);
  if (!byPreset || !existing) return;

  existing.refs = Math.max(0, existing.refs - 1);
  if (existing.refs === 0 && existing.disposeTimer === null) {
    existing.disposeTimer = setTimeout(() => {
      const currentMap = pmremCache.get(gl);
      const current = currentMap?.get(preset);
      if (currentMap && current === existing && current.refs === 0) {
        currentMap.delete(preset);
        current.target.dispose();
        if (currentMap.size === 0) {
          pmremCache.delete(gl);
        }
      }
    }, PMREM_DISPOSE_DELAY_MS);
  }
}

export function invalidateRoomEnvironmentPmrem(
  gl: THREE.WebGLRenderer,
  preset?: SceneEnvironmentData["preset"]
): void {
  const byPreset = pmremCache.get(gl);
  if (!byPreset) return;

  if (preset) {
    const entry = byPreset.get(preset);
    if (!entry) return;
    if (entry.disposeTimer !== null) {
      clearTimeout(entry.disposeTimer);
      entry.disposeTimer = null;
    }
    byPreset.delete(preset);
    entry.target.dispose();
    if (byPreset.size === 0) pmremCache.delete(gl);
    return;
  }

  for (const entry of byPreset.values()) {
    if (entry.disposeTimer !== null) {
      clearTimeout(entry.disposeTimer);
      entry.disposeTimer = null;
    }
    entry.target.dispose();
  }
  byPreset.clear();
  pmremCache.delete(gl);
}

const BACKDROP_VERT = /* glsl */ `
  varying vec2 vWorldXZ;
  void main() {
    vec4 wp = modelMatrix * vec4(position, 1.0);
    vWorldXZ = wp.xz;
    gl_Position = projectionMatrix * viewMatrix * wp;
  }
`;

const BACKDROP_FRAG = /* glsl */ `
  uniform vec3 uInnerColor;
  uniform vec3 uOuterColor;
  varying vec2 vWorldXZ;
  void main() {
    float dist = length(vWorldXZ);
    float fade = smoothstep(0.0, 11.5, dist);
    vec3 col = mix(uInnerColor, uOuterColor, fade);
    gl_FragColor = vec4(col, 1.0);
    #include <colorspace_fragment>
  }
`;

const GRID_VERT = /* glsl */ `
  varying vec3 vWorldPos;
  void main() {
    vec4 wp = modelMatrix * vec4(position, 1.0);
    vWorldPos = wp.xyz;
    gl_Position = projectionMatrix * viewMatrix * wp;
  }
`;

const GRID_FRAG = /* glsl */ `
  uniform vec3 uMinorColor;
  uniform vec3 uMajorColor;
  uniform vec3 uAxisXColor;
  uniform vec3 uAxisZColor;
  varying vec3 vWorldPos;

  float gridLine(vec2 coord, float stepSize, float thickness) {
    vec2 scaled = coord / stepSize;
    vec2 grid = abs(fract(scaled - 0.5) - 0.5) / max(fwidth(scaled), vec2(0.0001));
    float line = min(grid.x, grid.y);
    return 1.0 - min(line / thickness, 1.0);
  }

  void main() {
    float dist = length(vWorldPos.xz);
    float fade = smoothstep(14.5, 2.2, dist);
    if (fade <= 0.005) discard;

    float minor = gridLine(vWorldPos.xz, 0.25, 0.9);
    float major = gridLine(vWorldPos.xz, 1.0, 1.15);

    vec2 fw = max(fwidth(vWorldPos.xz), vec2(0.0001));
    float axisX = 1.0 - min(abs(vWorldPos.z) / (fw.y * 1.45), 1.0);
    float axisZ = 1.0 - min(abs(vWorldPos.x) / (fw.x * 1.45), 1.0);

    vec3 col = mix(uMinorColor, uMajorColor, major);
    float alpha = max(minor * 0.28, major * 0.56);

    if (axisX > 0.01) {
      col = mix(col, uAxisXColor, axisX * 0.72);
      alpha = max(alpha, axisX * 0.65);
    }
    if (axisZ > 0.01) {
      col = mix(col, uAxisZColor, axisZ * 0.72);
      alpha = max(alpha, axisZ * 0.65);
    }

    gl_FragColor = vec4(col, alpha * fade);
    #include <colorspace_fragment>
  }
`;

export const MAX_SHADOW_CASTING_LIGHTS = 2;

/**
 * Caps simultaneously active shadow-casting lights so scene edits cannot
 * trigger unbounded shadow-map work (especially 6-face point lights). The
 * studio key light always keeps its slot and expensive point lights are
 * deprioritized behind directional/spot lights.
 */
export function capShadowCastingLights(
  root: THREE.Object3D,
  maxLights: number = MAX_SHADOW_CASTING_LIGHTS
): number {
  const candidates: THREE.Light[] = [];
  root.traverse((obj) => {
    if ((obj as THREE.Light).isLight !== true) return;
    const light = obj as THREE.Light;
    if (!light.castShadow) return;
    if (light.userData?.isStudioProbeOnly === true) return;
    candidates.push(light);
  });
  if (candidates.length <= maxLights) return 0;

  const priority = (light: THREE.Light): number => {
    if (light.userData?.isStudioKeyLight === true) return 0;
    if ((light as THREE.PointLight).isPointLight === true) return 2;
    return 1;
  };
  candidates.sort((a, b) => priority(a) - priority(b));

  let disabled = 0;
  for (let i = Math.max(0, maxLights); i < candidates.length; i += 1) {
    const light = candidates[i];
    if (light && light.castShadow) {
      light.castShadow = false;
      disabled += 1;
    }
  }
  return disabled;
}

export function EnvironmentRig({
  environment,
  contextEpoch = 0,
  isOrbiting = false,
}: {
  environment: SceneEnvironmentData;
  /** Incremented on `webglcontextrestored` so PMREM/HDRI resources rebuild. */
  contextEpoch?: number;
  /** Forwarded to the planar reflection so it pauses its scene pass on orbit. */
  isOrbiting?: boolean;
}) {
  const gl = useThree((state) => state.gl);
  const scene = useThree((state) => state.scene);
  const invalidate = useThree((state) => state.invalidate);
  const cfg = ENV_PRESETS[environment.preset] ?? ENV_PRESETS.studio_softbox;

  const presetRef = useRef(environment.preset);
  presetRef.current = environment.preset;

  // Declared BEFORE the acquire effect: on a contextEpoch change React runs all
  // cleanups first (old PMREM released) and then setups in order, so this
  // disposes the stale cached target before a fresh PMREM is acquired below.
  useEffect(() => {
    invalidateRoomEnvironmentPmrem(gl, presetRef.current);
  }, [gl, contextEpoch]);

  useEffect(() => {
    const preset = environment.preset;
    const renderTarget = acquireRoomEnvironmentPmrem(gl, preset);
    const prevEnv = scene.environment;
    scene.environment = renderTarget.texture;
    // Rotate env so the key softbox sits camera-left like a real studio shot.
    scene.environmentRotation.set(0, 0.65, 0);
    invalidate();

    return () => {
      if (scene.environment === renderTarget.texture) {
        scene.environment = prevEnv;
        scene.environmentRotation.set(0, 0, 0);
      }
      releaseRoomEnvironmentPmrem(gl, preset);
    };
  }, [gl, scene, environment.preset, contextEpoch, invalidate]);

  // Shadow maps render on demand rather than every frame.
  useEffect(() => {
    const shadowMap = gl.shadowMap;
    const prevAutoUpdate = shadowMap.autoUpdate;
    shadowMap.autoUpdate = false;
    shadowMap.needsUpdate = true;
    return () => {
      shadowMap.autoUpdate = prevAutoUpdate;
    };
  }, [gl]);

  // Light rig / context changes invalidate the frozen shadow map; cap shadow
  // casters so user point lights cannot blow past the shadow pass budget.
  useEffect(() => {
    capShadowCastingLights(scene);
    gl.shadowMap.autoUpdate = false;
    gl.shadowMap.needsUpdate = true;
    invalidate();
  }, [gl, scene, environment.preset, contextEpoch, invalidate]);

  useEffect(() => {
    gl.toneMappingExposure = environment.exposure;
    if ("environmentIntensity" in scene) {
      scene.environmentIntensity = cfg.envIntensity;
    }
    invalidate();
  }, [gl, scene, environment.exposure, cfg.envIntensity, invalidate]);

  const backdropMaterial = useMemo(
    () =>
      new THREE.ShaderMaterial({
        vertexShader: BACKDROP_VERT,
        fragmentShader: BACKDROP_FRAG,
        uniforms: {
          uInnerColor: { value: new THREE.Color(cfg.floorInner) },
          uOuterColor: { value: new THREE.Color(cfg.bg) },
        },
        depthWrite: true,
      }),
    []
  );

  useEffect(() => {
    const uInner = backdropMaterial.uniforms.uInnerColor;
    const uOuter = backdropMaterial.uniforms.uOuterColor;
    if (uInner) uInner.value.set(cfg.floorInner);
    if (uOuter) uOuter.value.set(cfg.bg);
    invalidate();
  }, [backdropMaterial, cfg.floorInner, cfg.bg, invalidate]);

  useEffect(() => {
    return () => backdropMaterial.dispose();
  }, [backdropMaterial]);

  const gridMaterial = useMemo(
    () =>
      new THREE.ShaderMaterial({
        vertexShader: GRID_VERT,
        fragmentShader: GRID_FRAG,
        uniforms: {
          uMinorColor: { value: new THREE.Color(cfg.gridMinor) },
          uMajorColor: { value: new THREE.Color(cfg.gridMajor) },
          uAxisXColor: { value: new THREE.Color("#F2542D") },
          uAxisZColor: { value: new THREE.Color("#22D3EE") },
        },
        transparent: true,
        depthWrite: false,
      }),
    []
  );

  useEffect(() => {
    const uMinor = gridMaterial.uniforms.uMinorColor;
    const uMajor = gridMaterial.uniforms.uMajorColor;
    if (uMinor) uMinor.value.set(cfg.gridMinor);
    if (uMajor) uMajor.value.set(cfg.gridMajor);
    invalidate();
  }, [gridMaterial, cfg.gridMinor, cfg.gridMajor, invalidate]);

  useEffect(() => {
    return () => gridMaterial.dispose();
  }, [gridMaterial]);

  return (
    <>
      <color attach="background" args={[cfg.bg]} />
      <hemisphereLight
        args={[cfg.hemiSky, cfg.hemiGround, cfg.hemiIntensity]}
      />
      <directionalLight
        position={cfg.keyPos}
        intensity={cfg.keyIntensity}
        color={cfg.keyColor}
        castShadow
        userData={{ isStudioKeyLight: true }}
        shadow-mapSize={[2048, 2048]}
        shadow-camera-near={0.5}
        shadow-camera-far={28}
        shadow-camera-left={-6}
        shadow-camera-right={6}
        shadow-camera-top={6}
        shadow-camera-bottom={-6}
        shadow-bias={-0.0004}
        shadow-normalBias={0.02}
        shadow-radius={3}
      />
      <directionalLight
        position={cfg.rimPos}
        intensity={cfg.rimIntensity}
        color={cfg.rimColor}
      />
      <directionalLight
        position={cfg.fillPos}
        intensity={cfg.fillIntensity}
        color={cfg.fillColor}
      />

      {/* Subtle studio sweep floor disc blending smoothly into background */}
      <mesh
        rotation={[-Math.PI / 2, 0, 0]}
        position={[0, -0.722, 0]}
        material={backdropMaterial}
        userData={{ isStudioHelper: true, keepInProbe: true }}
      >
        <circleGeometry args={[20, 48]} />
      </mesh>

      {/* Blurred planar floor reflection (polished studio floor, Blender-like contact reflection) */}
      <FloorReflection
        opacity={Math.min(0.42, cfg.shadowOpacity * 0.65)}
        contextEpoch={contextEpoch}
        isOrbiting={isOrbiting}
      />

      {/* Real ground shadow catcher anchoring objects to the studio floor */}
      <mesh
        rotation={[-Math.PI / 2, 0, 0]}
        position={[0, -0.721, 0]}
        receiveShadow
        userData={{ isStudioHelper: true }}
      >
        <planeGeometry args={[28, 28]} />
        <shadowMaterial
          transparent
          opacity={cfg.shadowOpacity}
          color="#000000"
          depthWrite={false}
        />
      </mesh>

      {/* Anti-aliased infinite metric grid with X/Z origin axes */}
      {environment.gridVisible ? (
        <mesh
          rotation={[-Math.PI / 2, 0, 0]}
          position={[0, -0.72, 0]}
          material={gridMaterial}
          userData={{ isStudioHelper: true }}
        >
          <planeGeometry args={[40, 40]} />
        </mesh>
      ) : null}
    </>
  );
}
