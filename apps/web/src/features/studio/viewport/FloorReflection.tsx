import { useEffect, useMemo, useRef } from "react";
import { useThree } from "@react-three/fiber";
import * as THREE from "three";
import { Reflector } from "three/examples/jsm/objects/Reflector.js";

/**
 * Custom Reflector shader for a polished studio floor:
 * - 9-tap blurred reflection (avoids harsh mirror look, hides RT aliasing)
 * - radial world-space fade so reflection only appears near the scene center
 * - subtle tint + alpha blending over the backdrop floor
 */
const FloorReflectionShader = {
  name: "TesseraFloorReflection",
  uniforms: {
    color: { value: null },
    tDiffuse: { value: null },
    textureMatrix: { value: null },
    uOpacity: { value: 0.34 },
    uBlur: { value: 0.0045 },
    uFadeInner: { value: 2.6 },
    uFadeOuter: { value: 11.5 },
  },
  vertexShader: /* glsl */ `
    uniform mat4 textureMatrix;
    varying vec4 vUv;
    varying vec3 vWorldPos;

    void main() {
      vUv = textureMatrix * vec4(position, 1.0);
      vec4 wp = modelMatrix * vec4(position, 1.0);
      vWorldPos = wp.xyz;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
    }
  `,
  fragmentShader: /* glsl */ `
    uniform vec3 color;
    uniform sampler2D tDiffuse;
    uniform float uOpacity;
    uniform float uBlur;
    uniform float uFadeInner;
    uniform float uFadeOuter;
    varying vec4 vUv;
    varying vec3 vWorldPos;

    vec3 blurredSample(vec2 uv, float b) {
      vec3 acc = vec3(0.0);
      acc += texture2D(tDiffuse, uv + vec2( 0.0,  0.0)).rgb * 0.24;
      acc += texture2D(tDiffuse, uv + vec2(   b,  0.0)).rgb * 0.12;
      acc += texture2D(tDiffuse, uv + vec2(  -b,  0.0)).rgb * 0.12;
      acc += texture2D(tDiffuse, uv + vec2( 0.0,    b)).rgb * 0.12;
      acc += texture2D(tDiffuse, uv + vec2( 0.0,   -b)).rgb * 0.12;
      acc += texture2D(tDiffuse, uv + vec2(   b,    b)).rgb * 0.07;
      acc += texture2D(tDiffuse, uv + vec2(  -b,    b)).rgb * 0.07;
      acc += texture2D(tDiffuse, uv + vec2(   b,   -b)).rgb * 0.07;
      acc += texture2D(tDiffuse, uv + vec2(  -b,   -b)).rgb * 0.07;
      return acc;
    }

    void main() {
      vec2 baseUv = vUv.xy / max(vUv.w, 0.0001);
      vec3 reflection = blurredSample(baseUv, uBlur);

      float dist = length(vWorldPos.xz);
      float fade = 1.0 - smoothstep(uFadeInner, uFadeOuter, dist);

      vec3 tinted = reflection * color;
      gl_FragColor = vec4(tinted, uOpacity * fade);

      #include <tonemapping_fragment>
      #include <colorspace_fragment>
    }
  `,
};

/** Stable default tint — module-scoped so default props never churn memo deps. */
export const DEFAULT_TINT: [number, number, number] = [0.92, 0.94, 0.98];
export const MAX_FLOOR_REFLECTION_RT_SIZE = 512;
const MIN_FLOOR_REFLECTION_RT_SIZE = 256;
const REFLECTION_PLANE_SIZE = 28;

/**
 * Planar reflection render target is capped at 512px (instead of the previous
 * 2048² HalfFloat target) and bounded by device pixel ratio.
 */
export function resolveFloorReflectionRtSize(pixelRatio: number): number {
  const dpr = Number.isFinite(pixelRatio) && pixelRatio > 0 ? pixelRatio : 1;
  return Math.min(
    MAX_FLOOR_REFLECTION_RT_SIZE,
    Math.max(MIN_FLOOR_REFLECTION_RT_SIZE, Math.round(MAX_FLOOR_REFLECTION_RT_SIZE * dpr))
  );
}

/**
 * StrictMode-safe disposal: a cleanup schedules disposal on the next tick and
 * a remount of the same reflector (React 18/19 StrictMode double-invoke)
 * cancels it, so a live RT/geometry is never torn down between simulated
 * unmount/remount.
 */
const pendingReflectorDisposals = new WeakMap<Reflector, ReturnType<typeof setTimeout>>();

function cancelReflectorDisposal(reflector: Reflector): void {
  const timer = pendingReflectorDisposals.get(reflector);
  if (timer !== undefined) {
    clearTimeout(timer);
    pendingReflectorDisposals.delete(reflector);
  }
}

function scheduleReflectorDisposal(reflector: Reflector): void {
  if (pendingReflectorDisposals.has(reflector)) return;
  const timer = setTimeout(() => {
    pendingReflectorDisposals.delete(reflector);
    reflector.dispose();
    reflector.geometry.dispose();
  }, 0);
  pendingReflectorDisposals.set(reflector, timer);
}

export interface FloorReflectionProps {
  /** Reflection tint / brightness multiplier (default slightly cool studio floor). */
  tint?: [number, number, number];
  /** Max reflection opacity (0..1). */
  opacity?: number;
  /** Incremented when the WebGL context is restored; rebuilds the reflector RT. */
  contextEpoch?: number;
  /** While orbiting, planar reflection rendering is paused to keep frames cheap. */
  isOrbiting?: boolean;
}

export function FloorReflection({
  tint = DEFAULT_TINT,
  opacity = 0.34,
  contextEpoch = 0,
  isOrbiting = false,
}: FloorReflectionProps) {
  const gl = useThree((state) => state.gl);
  const invalidate = useThree((state) => state.invalidate);

  const isOrbitingRef = useRef(isOrbiting);
  isOrbitingRef.current = isOrbiting;

  // Reflector (geometry + HalfFloat WebGLRenderTarget + shader material) is
  // rebuilt ONLY when the renderer or context epoch changes.
  const reflector = useMemo(() => {
    const geometry = new THREE.PlaneGeometry(REFLECTION_PLANE_SIZE, REFLECTION_PLANE_SIZE);
    const rtSize = resolveFloorReflectionRtSize(gl.getPixelRatio());
    const r = new Reflector(geometry, {
      clipBias: 0.003,
      textureWidth: rtSize,
      textureHeight: rtSize,
      color: 0xffffff,
      multisample: 0,
      shader: FloorReflectionShader,
    });
    const mat = r.material as THREE.ShaderMaterial;
    mat.transparent = true;
    mat.depthWrite = false;

    // Pause the extra planar scene pass while the user is orbiting; the last
    // captured reflection remains on screen and refreshes once orbit settles.
    const baseOnBeforeRender = r.onBeforeRender.bind(r);
    r.onBeforeRender = (renderer, scene, camera, geom, material, group) => {
      if (isOrbitingRef.current) return;
      baseOnBeforeRender(renderer, scene, camera, geom, material, group);
    };

    r.rotation.x = -Math.PI / 2;
    r.position.set(0, -0.7215, 0);
    r.userData = { isStudioHelper: true };
    r.name = "tessera_floor_reflection";
    return r;
  }, [gl, contextEpoch]);

  // Uniform-only updates: never touches RT lifecycle, and depends on tint
  // primitives so fresh-but-equal tint arrays from parents are a no-op.
  const tintR = tint[0];
  const tintG = tint[1];
  const tintB = tint[2];
  useEffect(() => {
    const mat = reflector.material as THREE.ShaderMaterial;
    const opacityUniform = mat.uniforms.uOpacity;
    if (opacityUniform) opacityUniform.value = opacity;
    const colorUniform = mat.uniforms.color;
    const color = colorUniform?.value;
    if (color && typeof color === "object" && "setRGB" in color) {
      (color as THREE.Color).setRGB(tintR, tintG, tintB);
    }
    invalidate();
  }, [reflector, opacity, tintR, tintG, tintB, invalidate]);

  // Unmount/rebuild-only disposal, keyed strictly on the reflector instance.
  useEffect(() => {
    cancelReflectorDisposal(reflector);
    return () => {
      scheduleReflectorDisposal(reflector);
    };
  }, [reflector]);

  // Refresh the frozen reflection once orbiting ends (demand render loop).
  useEffect(() => {
    if (!isOrbiting) invalidate();
  }, [isOrbiting, invalidate]);

  return <primitive object={reflector} />;
}
