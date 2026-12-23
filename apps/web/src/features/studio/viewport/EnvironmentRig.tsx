import { useThree } from "@react-three/fiber";
import { useEffect } from "react";
import * as THREE from "three";
import { RoomEnvironment } from "three/examples/jsm/environments/RoomEnvironment.js";
import type { SceneEnvironmentData } from "../../../sync/yjsSceneBinding";

interface EnvPresetConfig {
  bg: string;
  ambientIntensity: number;
  ambientColor: string;
  keyIntensity: number;
  keyColor: string;
  keyPos: [number, number, number];
  rimIntensity: number;
  rimColor: string;
  rimPos: [number, number, number];
  envIntensity: number;
  gridPrimary: string;
  gridSecondary: string;
}

const ENV_PRESETS: Record<SceneEnvironmentData["preset"], EnvPresetConfig> = {
  studio_softbox: {
    bg: "#111113",
    ambientIntensity: 0.45,
    ambientColor: "#F4F4F6",
    keyIntensity: 1.5,
    keyColor: "#FFFBF5",
    keyPos: [5, 8, 5],
    rimIntensity: 0.6,
    rimColor: "#9ED9FF",
    rimPos: [-5, 4, -5],
    envIntensity: 0.9,
    gridPrimary: "#2A2A32",
    gridSecondary: "#1A1A1E",
  },
  automotive_rim: {
    bg: "#0B0C10",
    ambientIntensity: 0.25,
    ambientColor: "#D8E4F8",
    keyIntensity: 1.85,
    keyColor: "#FFFFFF",
    keyPos: [6, 6, 3],
    rimIntensity: 1.1,
    rimColor: "#22D3EE",
    rimPos: [-5, 3, -5],
    envIntensity: 1.15,
    gridPrimary: "#24303C",
    gridSecondary: "#151920",
  },
  daylight: {
    bg: "#262B33",
    ambientIntensity: 0.72,
    ambientColor: "#EBF3FF",
    keyIntensity: 2.1,
    keyColor: "#FFF6E6",
    keyPos: [8, 12, 6],
    rimIntensity: 0.45,
    rimColor: "#B3D4FC",
    rimPos: [-6, 5, -4],
    envIntensity: 1.1,
    gridPrimary: "#444C58",
    gridSecondary: "#323842",
  },
  dark_clay: {
    bg: "#0E0E10",
    ambientIntensity: 0.35,
    ambientColor: "#ECECE8",
    keyIntensity: 1.35,
    keyColor: "#F2EFEA",
    keyPos: [4, 7, 5],
    rimIntensity: 0.5,
    rimColor: "#F2542D",
    rimPos: [-5, 3, -4],
    envIntensity: 0.5,
    gridPrimary: "#222226",
    gridSecondary: "#161618",
  },
};

const PMREM_DISPOSE_DELAY_MS = 200;

interface CachedPmremEntry {
  target: THREE.WebGLRenderTarget;
  refs: number;
  disposeTimer: ReturnType<typeof setTimeout> | null;
}

const pmremCache = new WeakMap<THREE.WebGLRenderer, CachedPmremEntry>();

export function acquireRoomEnvironmentPmrem(
  gl: THREE.WebGLRenderer
): THREE.WebGLRenderTarget {
  const existing = pmremCache.get(gl);
  if (existing) {
    if (existing.disposeTimer !== null) {
      clearTimeout(existing.disposeTimer);
      existing.disposeTimer = null;
    }
    existing.refs += 1;
    return existing.target;
  }

  const pmrem = new THREE.PMREMGenerator(gl);
  const roomEnv = new RoomEnvironment();
  const target = pmrem.fromScene(roomEnv, 0.04);
  roomEnv.dispose();
  pmrem.dispose();

  pmremCache.set(gl, {
    target,
    refs: 1,
    disposeTimer: null,
  });
  return target;
}

export function releaseRoomEnvironmentPmrem(gl: THREE.WebGLRenderer): void {
  const existing = pmremCache.get(gl);
  if (!existing) return;
  existing.refs = Math.max(0, existing.refs - 1);
  if (existing.refs === 0 && existing.disposeTimer === null) {
    existing.disposeTimer = setTimeout(() => {
      const current = pmremCache.get(gl);
      if (current === existing && current.refs === 0) {
        pmremCache.delete(gl);
        current.target.dispose();
      }
    }, PMREM_DISPOSE_DELAY_MS);
  }
}

export function invalidateRoomEnvironmentPmrem(gl: THREE.WebGLRenderer): void {
  const existing = pmremCache.get(gl);
  if (!existing) return;
  if (existing.disposeTimer !== null) {
    clearTimeout(existing.disposeTimer);
    existing.disposeTimer = null;
  }
  pmremCache.delete(gl);
  existing.target.dispose();
}

export function EnvironmentRig({
  environment,
}: {
  environment: SceneEnvironmentData;
}) {
  const { gl, scene, invalidate } = useThree();
  const cfg = ENV_PRESETS[environment.preset] ?? ENV_PRESETS.studio_softbox;

  useEffect(() => {
    const renderTarget = acquireRoomEnvironmentPmrem(gl);
    const prevEnv = scene.environment;
    scene.environment = renderTarget.texture;
    invalidate();

    return () => {
      if (scene.environment === renderTarget.texture) {
        scene.environment = prevEnv;
      }
      releaseRoomEnvironmentPmrem(gl);
    };
  }, [gl, scene, invalidate]);

  useEffect(() => {
    gl.toneMappingExposure = environment.exposure;
    if ("environmentIntensity" in scene) {
      scene.environmentIntensity = cfg.envIntensity;
    }
    invalidate();
  }, [gl, scene, environment.exposure, cfg.envIntensity, invalidate]);

  return (
    <>
      <color attach="background" args={[cfg.bg]} />
      <ambientLight intensity={cfg.ambientIntensity} color={cfg.ambientColor} />
      <directionalLight
        position={cfg.keyPos}
        intensity={cfg.keyIntensity}
        color={cfg.keyColor}
        castShadow
        shadow-mapSize={[1024, 1024]}
        shadow-camera-near={0.5}
        shadow-camera-far={30}
        shadow-camera-left={-8}
        shadow-camera-right={8}
        shadow-camera-top={8}
        shadow-camera-bottom={-8}
        shadow-bias={-0.0005}
      />
      <directionalLight
        position={cfg.rimPos}
        intensity={cfg.rimIntensity}
        color={cfg.rimColor}
      />
      {environment.gridVisible ? (
        <gridHelper
          args={[24, 24, cfg.gridPrimary, cfg.gridSecondary]}
          position={[0, -0.72, 0]}
          userData={{ isStudioHelper: true }}
        />
      ) : null}
    </>
  );
}
