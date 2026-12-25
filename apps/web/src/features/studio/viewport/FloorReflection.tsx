import { useEffect, useMemo } from "react";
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

export interface FloorReflectionProps {
  /** Reflection tint / brightness multiplier (default slightly cool studio floor). */
  tint?: [number, number, number];
  /** Max reflection opacity (0..1). */
  opacity?: number;
}

export function FloorReflection({
  tint = [0.92, 0.94, 0.98],
  opacity = 0.34,
}: FloorReflectionProps) {
  const { gl } = useThree();

  const reflector = useMemo(() => {
    const geometry = new THREE.PlaneGeometry(28, 28);
    const size = 1024;
    const r = new Reflector(geometry, {
      clipBias: 0.003,
      textureWidth: size * Math.max(1, gl.getPixelRatio()),
      textureHeight: size * Math.max(1, gl.getPixelRatio()),
      color: 0xffffff,
      multisample: 0,
      shader: FloorReflectionShader,
    });
    r.rotation.x = -Math.PI / 2;
    r.position.set(0, -0.7215, 0);
    r.userData = { isStudioHelper: true };
    r.name = "tessera_floor_reflection";
    return r;
  }, [gl]);

  useEffect(() => {
    const mat = reflector.material as THREE.ShaderMaterial;
    mat.transparent = true;
    mat.depthWrite = false;
    mat.uniforms.uOpacity!.value = opacity;
    const c = mat.uniforms.color!.value as THREE.Color | null;
    if (c) c.setRGB(tint[0], tint[1], tint[2]);
    return () => {
      reflector.dispose();
      reflector.geometry.dispose();
    };
  }, [reflector, opacity, tint]);

  return <primitive object={reflector} />;
}
