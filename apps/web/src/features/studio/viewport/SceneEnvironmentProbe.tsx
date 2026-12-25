import { useEffect, useMemo, useRef } from "react";
import { useThree } from "@react-three/fiber";
import * as THREE from "three";
import type { SceneEnvironmentData } from "../../../sync/yjsSceneBinding";
import { buildStudioLightformerScene } from "./EnvironmentRig";

const PROBE_RESOLUTION = 256;
const PROBE_DEBOUNCE_MS = 420;
const PROBE_LAYER = 2;
const PROBE_POSITION: [number, number, number] = [0, 0.55, 0];

/**
 * Light-probe approximation inspired by Blender Eevee's Reflection/World Probe:
 *
 * Captures the live scene (objects + studio floor + softboxes) into a cube map
 * from the scene center and PMREM-filters it into `scene.environment`. This makes
 * objects reflect EACH OTHER and the floor (color bleed / contact reflection),
 * whereas the plain studio HDRI only lets them reflect the empty environment.
 *
 * Capture is debounced after scene changes and skipped for camera movement, so
 * interactive orbiting stays cheap (one cube capture per settled edit).
 */
export function SceneEnvironmentProbe({
  preset,
  sceneVersion,
  nodes,
}: {
  preset: SceneEnvironmentData["preset"];
  sceneVersion: number;
  /** Scene node snapshot reference — any edit (transform/material/add/delete) changes identity. */
  nodes: unknown[];
}) {
  const { gl, scene, invalidate } = useThree();

  const cubeCamera = useMemo(() => {
    const rt = new THREE.WebGLCubeRenderTarget(PROBE_RESOLUTION, {
      type: THREE.HalfFloatType,
      generateMipmaps: false,
      minFilter: THREE.LinearFilter,
      magFilter: THREE.LinearFilter,
    });
    const cam = new THREE.CubeCamera(0.1, 80, rt);
    cam.position.set(PROBE_POSITION[0], PROBE_POSITION[1], PROBE_POSITION[2]);
    cam.layers.enable(PROBE_LAYER);
    return cam;
  }, []);

  const pmrem = useMemo(() => new THREE.PMREMGenerator(gl), [gl]);
  const envTargetRef = useRef<THREE.WebGLRenderTarget | null>(null);
  const presetRef = useRef(preset);
  presetRef.current = preset;

  useEffect(() => {
    const timer = window.setTimeout(() => {
      // --- 1. Hide helper geometry (grid, gizmos, cursors, pins, planar reflector)
      //        but keep the studio floor backdrop so captured reflections carry it.
      const hidden: Array<{ obj: THREE.Object3D; prevVisible: boolean }> = [];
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

      // --- 2. Put the studio softbox lightformers into the scene on a probe-only
      //        layer so the captured environment keeps HDR specular highlights.
      const { scene: envScene, dispose: disposeFormers } = buildStudioLightformerScene(
        presetRef.current
      );
      const probeGroup = new THREE.Group();
      probeGroup.name = "tessera_probe_lightformers";
      while (envScene.children.length > 0) {
        probeGroup.add(envScene.children[0]!);
      }
      probeGroup.traverse((o) => o.layers.set(PROBE_LAYER));
      scene.add(probeGroup);

      // --- 3. Render the cube map once with shadows frozen (reuse last shadow map).
      const prevShadowAutoUpdate = gl.shadowMap.autoUpdate;
      gl.shadowMap.autoUpdate = false;
      try {
        cubeCamera.update(gl, scene);
      } finally {
        gl.shadowMap.autoUpdate = prevShadowAutoUpdate;
      }

      // --- 4. Cleanup temporary capture rig.
      scene.remove(probeGroup);
      disposeFormers();
      for (const h of hidden) h.obj.visible = h.prevVisible;

      // --- 5. PMREM-filter the captured cube map into scene.environment.
      try {
        const newEnvTarget = pmrem.fromCubemap(cubeCamera.renderTarget.texture);
        if (envTargetRef.current) envTargetRef.current.dispose();
        envTargetRef.current = newEnvTarget;
        scene.environment = newEnvTarget.texture;
        // Captured environment is already world-aligned — no rotation.
        scene.environmentRotation.set(0, 0, 0);
        invalidate();
      } catch {
        // Keep whatever environment was previously active.
      }
    }, PROBE_DEBOUNCE_MS);

    return () => window.clearTimeout(timer);
  }, [preset, sceneVersion, nodes, scene, gl, cubeCamera, pmrem, invalidate]);

  // Dispose GPU resources on unmount.
  useEffect(() => {
    return () => {
      if (scene.environment && envTargetRef.current) {
        if (scene.environment === envTargetRef.current.texture) {
          scene.environment = null;
        }
        envTargetRef.current.dispose();
        envTargetRef.current = null;
      }
      cubeCamera.renderTarget.dispose();
      pmrem.dispose();
    };
  }, [scene, cubeCamera, pmrem]);

  return null;
}
