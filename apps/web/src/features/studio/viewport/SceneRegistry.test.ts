import * as THREE from "three";
import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_PRIMITIVE_PARAMS,
  type PrimitiveType,
} from "../../../sync/yjsSceneBinding";
import {
  invalidateRoomEnvironmentPmrem,
  releaseRoomEnvironmentPmrem,
} from "./EnvironmentRig";
import {
  disposeAllProceduralTextures,
  getMaterialTextures,
  getStudioMatcapTexture,
} from "./ProceduralTextures";
import {
  buildPrimitiveGeometry,
  evaluateCsgGeometry,
  installBvhAcceleration,
  isBvhInstalled,
  StudioSceneRegistry,
} from "./SceneRegistry";
import {
  STUDIO_VIEWPORT_DPR,
  STUDIO_VIEWPORT_GL_OPTIONS,
} from "./StudioViewport";

describe("SceneRegistry", () => {
  it("builds all 7 primitives with BVH boundsTree attached", () => {
    installBvhAcceleration();
    expect(isBvhInstalled()).toBe(true);

    const types: PrimitiveType[] = [
      "box",
      "sphere",
      "cylinder",
      "cone",
      "torus",
      "plane",
      "capsule",
    ];

    for (const type of types) {
      const geom = buildPrimitiveGeometry({
        type,
        params: { ...DEFAULT_PRIMITIVE_PARAMS[type] },
      });
      expect(geom.boundsTree).toBeDefined();
      const pos = geom.getAttribute("position");
      expect(pos).toBeDefined();
      expect(pos.count).toBeGreaterThan(0);
      geom.disposeBoundsTree?.();
      geom.dispose();
    }
  });

  it("ref-counts cached geometries and disposes cleanly at zero refs", () => {
    const registry = new StudioSceneRegistry();
    const spec = {
      type: "box" as const,
      params: { width: 1, height: 2, depth: 3 },
    };

    const g1 = registry.acquireGeometry(spec);
    const g2 = registry.acquireGeometry(spec);
    expect(g1).toBe(g2);
    expect(registry.getCachedGeometryCount()).toBe(1);

    const disposeSpy = vi.spyOn(g1, "dispose");
    registry.releaseGeometry(spec);
    expect(registry.getCachedGeometryCount()).toBe(1);
    expect(disposeSpy).not.toHaveBeenCalled();

    registry.releaseGeometry(spec);
    expect(registry.getCachedGeometryCount()).toBe(0);
    expect(disposeSpy).toHaveBeenCalledTimes(1);
  });

  it("evaluates CSG union, subtract, and intersect on overlapping boxes", () => {
    const operands = [
      {
        spec: { type: "box" as const, params: { width: 2, height: 2, depth: 2 } },
        transform: [0, 0, 0, 0, 0, 0, 1, 1, 1] as [
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
        ],
      },
      {
        spec: { type: "box" as const, params: { width: 2, height: 2, depth: 2 } },
        transform: [0.8, 0.3, 0.2, 0, 0, 0, 1, 1, 1] as [
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
        ],
      },
    ];

    for (const op of ["union", "subtract", "intersect"] as const) {
      const result = evaluateCsgGeometry(op, operands);
      expect(result.boundsTree).toBeDefined();
      const pos = result.getAttribute("position");
      const normal = result.getAttribute("normal");
      expect(pos).toBeDefined();
      expect(normal).toBeDefined();
      expect(pos.count).toBeGreaterThan(0);
      const triCount = result.index ? result.index.count / 3 : pos.count / 3;
      expect(triCount).toBeGreaterThan(0);
      result.disposeBoundsTree?.();
      result.dispose();
    }
  });

  it("applies imperative transforms, invokes invalidate, and computes live stats excluding helpers", () => {
    const registry = new StudioSceneRegistry();
    const invalidate = vi.fn();
    registry.setInvalidateFn(invalidate);

    const root = new THREE.Group();
    const nodeObj = new THREE.Group();
    const mesh = new THREE.Mesh(
      buildPrimitiveGeometry({ type: "box", params: { width: 1, height: 1, depth: 1 } }),
      new THREE.MeshStandardMaterial()
    );
    const helperMesh = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshBasicMaterial()
    );
    helperMesh.userData.isStudioHelper = true;
    nodeObj.add(mesh);
    nodeObj.add(helperMesh);
    root.add(nodeObj);

    registry.registerObject("node/test", nodeObj);
    const ok = registry.applyImperativeTransform("node/test", [
      1.5,
      2.0,
      -3.0,
      0.1,
      0.2,
      0.3,
      2,
      2,
      2,
    ]);
    expect(ok).toBe(true);
    expect(invalidate).toHaveBeenCalledTimes(1);
    expect(nodeObj.position.toArray()).toEqual([1.5, 2.0, -3.0]);
    expect(nodeObj.scale.toArray()).toEqual([2, 2, 2]);

    const stats = registry.computeLiveSceneStats(root, 7);
    expect(stats.meshes).toBe(1);
    expect(stats.triangles).toBe(12);
    expect(stats.drawCalls).toBe(7);
    expect(stats.estimatedVramMb).toBeGreaterThanOrEqual(0);

    registry.disposeObjectSubtree(root);
    registry.unregisterObject("node/test", nodeObj);
    expect(registry.getObject("node/test")).toBeNull();
  });

  it("uses hybrid-GPU-safe WebGL defaults with AgX tone mapping and guards PMREM release/invalidation", () => {
    expect(STUDIO_VIEWPORT_GL_OPTIONS.powerPreference).toBe("high-performance");
    expect(STUDIO_VIEWPORT_GL_OPTIONS.toneMapping).toBe(THREE.AgXToneMapping);
    expect(STUDIO_VIEWPORT_GL_OPTIONS.shadowMapType).toBe(THREE.PCFSoftShadowMap);
    expect(STUDIO_VIEWPORT_DPR[0]).toBe(1);
    expect(STUDIO_VIEWPORT_DPR[1]).toBeLessThanOrEqual(2);

    const mockRenderer = {} as THREE.WebGLRenderer;
    expect(() => releaseRoomEnvironmentPmrem(mockRenderer)).not.toThrow();
    expect(() => invalidateRoomEnvironmentPmrem(mockRenderer)).not.toThrow();
  });

  it("builds RoundedBoxGeometry when bevel > 0 while preserving 12-triangle default box", () => {
    const sharp = buildPrimitiveGeometry({
      type: "box",
      params: { width: 1, height: 1, depth: 1 },
    });
    const sharpTris = sharp.index
      ? sharp.index.count / 3
      : sharp.getAttribute("position").count / 3;
    expect(sharpTris).toBe(12);
    expect(sharp.boundsTree).toBeDefined();
    sharp.disposeBoundsTree?.();
    sharp.dispose();

    const beveled = buildPrimitiveGeometry({
      type: "box",
      params: { width: 1.6, height: 0.5, depth: 3.0, bevel: 0.1, bevelSegments: 3 },
    });
    const beveledTris = beveled.index
      ? beveled.index.count / 3
      : beveled.getAttribute("position").count / 3;
    expect(beveledTris).toBeGreaterThan(12);
    expect(beveled.boundsTree).toBeDefined();
    beveled.disposeBoundsTree?.();
    beveled.dispose();
  });

  it("guards procedural PBR and MatCap texture helpers cleanly in Node environments", () => {
    expect(getMaterialTextures("carbon_weave")).toBeNull();
    expect(getStudioMatcapTexture()).toBeNull();
    expect(() => disposeAllProceduralTextures()).not.toThrow();
  });
});
