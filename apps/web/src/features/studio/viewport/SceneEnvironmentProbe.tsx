import { useEffect, useRef, useState } from "react";
import { useThree } from "@react-three/fiber";
import * as THREE from "three";
import type { SceneEnvironmentData } from "../../../sync/yjsSceneBinding";
import {
  buildStudioLightformerScene,
  capShadowCastingLights,
} from "./EnvironmentRig";

const PROBE_RESOLUTION = 256;
const PROBE_DEBOUNCE_MS = 420;
const PROBE_LAYER = 2;
const PROBE_POSITION: [number, number, number] = [0, 0.55, 0];

interface HiddenHelper {
  obj: THREE.Object3D;
  prevVisible: boolean;
}

function hideProbeHelpers(scene: THREE.Scene, hidden: HiddenHelper[]): void {
  const walk = (obj: THREE.Object3D) => {
    if (
      obj.userData &&
      obj.userData.isStudioHelper === true &&
      obj.userData.keepInProbe !== true
    ) {
      hidden.push({ obj, prevVisible: obj.visible });
      obj.visible = false;
      return;
    }
    for (const child of obj.children) walk(child);
  };
  for (const child of scene.children) walk(child);
}

function restoreHiddenHelpers(hidden: HiddenHelper[]): void {
  for (const h of hidden) h.obj.visible = h.prevVisible;
}

/**
 * Runs one cube-camera capture of the live scene with studio helper geometry
 * hidden and softbox lightformers injected on a probe-only layer. All scene
 * mutations (visibility, temporary probe group, shadow-map flags) are restored
 * in `finally`, even if WebGL throws mid-render.
 *
 * Returns the PMREM-filtered environment target, or null on failure (leaving
 * the previously active environment untouched).
 */
export function captureSceneEnvironmentProbe(
  gl: THREE.WebGLRenderer,
  scene: THREE.Scene,
  cubeCamera: THREE.CubeCamera,
  pmrem: THREE.PMREMGenerator,
  preset: SceneEnvironmentData["preset"]
): THREE.WebGLRenderTarget | null {
  const hidden: HiddenHelper[] = [];
  let probeGroup: THREE.Group | null = null;
  let disposeFormers: (() => void) | null = null;
  const prevShadowAutoUpdate = gl.shadowMap.autoUpdate;
  let captured = false;

  try {
    // 1. Hide helper geometry (grid, gizmos, cursors, pins, planar reflector)
    //    but keep the studio floor backdrop so captured reflections carry it.
    hideProbeHelpers(scene, hidden);

    // 2. Put the studio softbox lightformers into the scene on a probe-only
    //    layer so the captured environment keeps HDR specular highlights.
    const { scene: envScene, dispose: disposeEnvScene } = buildStudioLightformerScene(preset);
    disposeFormers = disposeEnvScene;
    probeGroup = new THREE.Group();
    probeGroup.name = "tessera_probe_lightformers";
    while (envScene.children.length > 0) {
      const child = envScene.children[0];
      if (!child) break;
      probeGroup.add(child);
    }
    probeGroup.traverse((o) => o.layers.set(PROBE_LAYER));
    scene.add(probeGroup);

    // 3. Render the cube map once with shadows frozen (reuse last shadow map).
    gl.shadowMap.autoUpdate = false;
    cubeCamera.update(gl, scene);
    captured = true;
  } catch {
    captured = false;
  } finally {
    gl.shadowMap.autoUpdate = prevShadowAutoUpdate;
    if (probeGroup) scene.remove(probeGroup);
    if (disposeFormers) {
      try {
        disposeFormers();
      } catch {
        // Disposal must never prevent restoration of scene state below.
      }
    }
    restoreHiddenHelpers(hidden);
  }

  if (!captured) return null;

  // 4. PMREM-filter the captured cube map for use as scene.environment.
  try {
    return pmrem.fromCubemap(cubeCamera.renderTarget.texture);
  } catch {
    return null;
  }
}

/**
 * Light-probe approximation inspired by Blender Eevee's Reflection/World Probe:
 *
 * Captures the live scene (objects + studio floor + softboxes) into a cube map
 * from the scene center and PMREM-filters it into `scene.environment`. This makes
 * objects reflect EACH OTHER and the floor (color bleed / contact reflection),
 * whereas the plain studio HDRI only lets them reflect the empty environment.
 *
 * Capture is debounced after scene changes and deferred while orbiting/dragging,
 * so interactive movement stays cheap (one cube capture per settled edit).
 */
export function SceneEnvironmentProbe({
  preset,
  sceneVersion,
  nodes,
  contextEpoch = 0,
  isOrbiting = false,
}: {
  preset: SceneEnvironmentData["preset"];
  sceneVersion: number;
  /** Scene node snapshot reference — any edit (transform/material/add/delete) changes identity. */
  nodes: unknown[];
  /** Incremented on `webglcontextrestored`; rebuilds cube RT + PMREM resources. */
  contextEpoch?: number;
  /** While orbiting/dragging, defer probe captures until motion settles. */
  isOrbiting?: boolean;
}) {
  const gl = useThree((state) => state.gl);
  const scene = useThree((state) => state.scene);
  const invalidate = useThree((state) => state.invalidate);

  const cubeCameraRef = useRef<THREE.CubeCamera | null>(null);
  const pmremRef = useRef<THREE.PMREMGenerator | null>(null);
  const envTargetRef = useRef<THREE.WebGLRenderTarget | null>(null);
  const previousEnvRef = useRef<THREE.Texture | null>(null);
  const presetRef = useRef(preset);
  presetRef.current = preset;
  const isOrbitingRef = useRef(isOrbiting);
  isOrbitingRef.current = isOrbiting;
  const [resourceEpoch, setResourceEpoch] = useState(0);

  // 1. Own probe GPU resources per renderer + context epoch. Created inside an
  //    effect (not useMemo) so StrictMode's simulated unmount disposes the old
  //    instance and the remount builds a fresh one; epoch changes fully rebuild.
  useEffect(() => {
    const cubeTarget = new THREE.WebGLCubeRenderTarget(PROBE_RESOLUTION, {
      type: THREE.HalfFloatType,
      generateMipmaps: false,
      minFilter: THREE.LinearFilter,
      magFilter: THREE.LinearFilter,
    });
    const cubeCamera = new THREE.CubeCamera(0.1, 80, cubeTarget);
    cubeCamera.position.set(PROBE_POSITION[0], PROBE_POSITION[1], PROBE_POSITION[2]);
    cubeCamera.layers.enable(PROBE_LAYER);

    let pmrem: THREE.PMREMGenerator | null = null;
    try {
      pmrem = new THREE.PMREMGenerator(gl);
    } catch {
      pmrem = null;
    }

    cubeCameraRef.current = cubeCamera;
    pmremRef.current = pmrem;
    setResourceEpoch((epoch) => epoch + 1);

    return () => {
      if (cubeCameraRef.current === cubeCamera) cubeCameraRef.current = null;
      if (pmremRef.current === pmrem) pmremRef.current = null;

      const envTarget = envTargetRef.current;
      if (envTarget) {
        if (scene.environment === envTarget.texture) {
          scene.environment = previousEnvRef.current;
        }
        envTarget.dispose();
        envTargetRef.current = null;
        previousEnvRef.current = null;
      }
      cubeTarget.dispose();
      pmrem?.dispose();
    };
  }, [gl, scene, contextEpoch]);

  // 2. Scene edits invalidate the frozen shadow map and re-apply the shadow
  //    caster cap before the next render/probe capture.
  useEffect(() => {
    capShadowCastingLights(scene);
    gl.shadowMap.autoUpdate = false;
    gl.shadowMap.needsUpdate = true;
    invalidate();
  }, [gl, scene, nodes, sceneVersion, preset, contextEpoch, invalidate]);

  // 3. Debounced probe capture — skipped while orbiting/dragging and deferred
  //    until interaction settles; PMREM-filtered into scene.environment.
  useEffect(() => {
    if (isOrbiting) return;
    const timer = window.setTimeout(() => {
      if (isOrbitingRef.current) return;
      const cubeCamera = cubeCameraRef.current;
      const pmrem = pmremRef.current;
      if (!cubeCamera || !pmrem) return;

      const newEnvTarget = captureSceneEnvironmentProbe(
        gl,
        scene,
        cubeCamera,
        pmrem,
        presetRef.current
      );
      if (!newEnvTarget) return;

      const oldTarget = envTargetRef.current;
      if (!oldTarget) {
        previousEnvRef.current = scene.environment;
      }
      envTargetRef.current = newEnvTarget;
      scene.environment = newEnvTarget.texture;
      // Captured environment is already world-aligned — no rotation.
      scene.environmentRotation.set(0, 0, 0);
      if (oldTarget && oldTarget !== newEnvTarget) {
        oldTarget.dispose();
      }
      invalidate();
    }, PROBE_DEBOUNCE_MS);

    return () => window.clearTimeout(timer);
  }, [
    preset,
    sceneVersion,
    nodes,
    isOrbiting,
    contextEpoch,
    resourceEpoch,
    scene,
    gl,
    invalidate,
  ]);

  return null;
}
