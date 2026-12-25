import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import * as THREE from "three";
import { describe, expect, it, vi } from "vitest";
import type { SceneGraphNode } from "../../../store/useSceneDocStore";
import {
  DEFAULT_PRIMITIVE_PARAMS,
  type PrimitiveType,
} from "../../../sync/yjsSceneBinding";
import {
  invalidateRoomEnvironmentPmrem,
  releaseRoomEnvironmentPmrem,
} from "./EnvironmentRig";
import {
  buildCanonicalExportScene,
  createSanitizedExportClone,
  exportSceneNodesToGlb,
} from "./GlbExporter";
import {
  disposeAllProceduralTextures,
  getMaterialTextures,
  getStudioMatcapTexture,
} from "./ProceduralTextures";
import {
  buildPrimitiveGeometry,
  disposeObjectSubtree,
  evaluateCsgGeometry,
  installBvhAcceleration,
  isBvhInstalled,
  MAX_SEGMENTS,
  SceneRegistryProvider,
  StudioSceneRegistry,
  studioSceneRegistry,
  useSceneRegistry,
} from "./SceneRegistry";
import {
  STUDIO_VIEWPORT_DPR,
  STUDIO_VIEWPORT_GL_OPTIONS,
} from "./StudioViewport";

vi.mock("./ProceduralTextures", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./ProceduralTextures")>();
  return {
    ...actual,
    isSharedCachedTexture: (tex: THREE.Texture | null | undefined) =>
      tex?.userData?.tesseraTestSharedCache === true || actual.isSharedCachedTexture(tex),
  };
});

function makeNode(
  overrides: Partial<SceneGraphNode> &
    Pick<SceneGraphNode, "id" | "kind" | "name">
): SceneGraphNode {
  const transform = overrides.transform ?? [0, 0, 0, 0, 0, 0, 1, 1, 1];
  return {
    depth: 0,
    parentId: null,
    position: [transform[0], transform[1], transform[2]],
    rotation: [transform[3], transform[4], transform[5]],
    scale: [transform[6], transform[7], transform[8]],
    transform,
    material: {
      preset: "carbon_weave",
      color: "#22242C",
      metalness: 0.5,
      roughness: 0.4,
    },
    lighting: null,
    primitive: null,
    csg: null,
    glbNodePath: null,
    meshOps: null,
    visible: true,
    lockedBy: null,
    ...overrides,
  };
}

function buildTestSceneNodes(): SceneGraphNode[] {
  return [
    makeNode({
      id: "node/prim",
      kind: "primitive",
      name: "canonical_cube",
      primitive: { type: "box", params: { width: 1, height: 1, depth: 1 } },
    }),
    makeNode({
      id: "node/hidden",
      kind: "primitive",
      name: "hidden_cube",
      visible: false,
      primitive: { type: "box", params: { width: 1, height: 1, depth: 1 } },
    }),
    makeNode({
      id: "node/csg",
      kind: "csg",
      name: "csg_result",
      transform: [0.5, 0, 0, 0, 0, 0, 1, 1, 1],
      csg: { op: "union", childOrder: ["node/csg/a", "node/csg/b"] },
    }),
    makeNode({
      id: "node/csg/a",
      parentId: "node/csg",
      kind: "primitive",
      name: "csg_operand_a",
      primitive: { type: "box", params: { width: 2, height: 2, depth: 2 } },
    }),
    makeNode({
      id: "node/csg/b",
      parentId: "node/csg",
      kind: "primitive",
      name: "csg_operand_b",
      transform: [0.8, 0.3, 0.2, 0, 0, 0, 1, 1, 1],
      primitive: { type: "box", params: { width: 2, height: 2, depth: 2 } },
    }),
    makeNode({
      id: "node/light",
      kind: "light",
      name: "key_light",
      transform: [1, 2, 3, 0, 0, 0, 1, 1, 1],
      lighting: { lightType: "point", color: "#ffccaa", intensity: 2, distance: 10 },
    }),
  ];
}

function parseGlbJson(buffer: ArrayBuffer): Record<string, unknown> {
  const view = new DataView(buffer);
  expect(view.getUint32(0, true)).toBe(0x46546c67);
  const jsonLength = view.getUint32(12, true);
  expect(view.getUint32(16, true)).toBe(0x4e4f534a);
  const jsonBytes = new Uint8Array(buffer, 20, jsonLength);
  return JSON.parse(new TextDecoder().decode(jsonBytes)) as Record<string, unknown>;
}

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

  it("isolates per-canvas registries via SceneRegistryProvider and falls back to the singleton", () => {
    const seen: StudioSceneRegistry[] = [];
    function Probe() {
      seen.push(useSceneRegistry());
      return null;
    }

    renderToStaticMarkup(
      createElement(
        "div",
        null,
        createElement(SceneRegistryProvider, null, createElement(Probe)),
        createElement(SceneRegistryProvider, null, createElement(Probe))
      )
    );

    expect(seen).toHaveLength(2);
    const [canvasA, canvasB] = seen as [StudioSceneRegistry, StudioSceneRegistry];
    expect(canvasA).not.toBe(canvasB);
    expect(canvasA).not.toBe(studioSceneRegistry);
    expect(canvasB).not.toBe(studioSceneRegistry);

    const objA = new THREE.Group();
    const objB = new THREE.Group();
    canvasA.registerObject("shared/id", objA);
    canvasB.registerObject("shared/id", objB);
    expect(canvasA.getObject("shared/id")).toBe(objA);
    expect(canvasB.getObject("shared/id")).toBe(objB);
    expect(studioSceneRegistry.getObject("shared/id")).toBeNull();

    const explicit = new StudioSceneRegistry();
    let explicitSeen: StudioSceneRegistry | null = null;
    function ExplicitProbe() {
      explicitSeen = useSceneRegistry();
      return null;
    }
    renderToStaticMarkup(
      createElement(SceneRegistryProvider, {
        registry: explicit,
        children: createElement(ExplicitProbe),
      })
    );
    expect(explicitSeen).toBe(explicit);

    let outsideSeen: StudioSceneRegistry | null = null;
    function OutsideProbe() {
      outsideSeen = useSceneRegistry();
      return null;
    }
    renderToStaticMarkup(createElement(OutsideProbe));
    expect(outsideSeen).toBe(studioSceneRegistry);
  });

  it("guards unregisterObject with expectedObject against stale cleanup races", () => {
    const registry = new StudioSceneRegistry();
    const first = new THREE.Group();
    const second = new THREE.Group();

    registry.registerObject("node/race", first);
    registry.registerObject("node/race", second);
    // Stale cleanup from first mount must not remove second mount's object.
    registry.unregisterObject("node/race", first);
    expect(registry.getObject("node/race")).toBe(second);

    registry.unregisterObject("node/race", second);
    expect(registry.getObject("node/race")).toBeNull();
  });

  it("disposes geometry, materials, origMaterial, skeleton and private textures while preserving shared cached textures", () => {
    installBvhAcceleration();
    const registry = new StudioSceneRegistry();
    const root = new THREE.Group();

    const sharedTexture = new THREE.Texture();
    sharedTexture.userData.tesseraTestSharedCache = true;
    const sharedDispose = vi.spyOn(sharedTexture, "dispose");

    const privateTexture = new THREE.Texture();
    const privateDispose = vi.spyOn(privateTexture, "dispose");
    const origTexture = new THREE.Texture();
    const origTextureDispose = vi.spyOn(origTexture, "dispose");

    const previewMaterial = new THREE.MeshBasicMaterial({ map: privateTexture });
    const previewDispose = vi.spyOn(previewMaterial, "dispose");
    const origMaterial = new THREE.MeshPhysicalMaterial({
      map: origTexture,
      emissiveMap: sharedTexture,
    });
    const origMaterialDispose = vi.spyOn(origMaterial, "dispose");

    const geometry = buildPrimitiveGeometry({
      type: "box",
      params: { width: 1, height: 1, depth: 1 },
    });
    const geometryDispose = vi.spyOn(geometry, "dispose");
    const boundsDispose = vi.spyOn(geometry, "disposeBoundsTree");

    const mesh = new THREE.Mesh(geometry, previewMaterial);
    mesh.userData.origMaterial = origMaterial;
    root.add(mesh);

    const lineGeometry = new THREE.BufferGeometry();
    lineGeometry.setAttribute(
      "position",
      new THREE.BufferAttribute(new Float32Array([0, 0, 0, 1, 0, 0]), 3)
    );
    const lineMaterial = new THREE.LineBasicMaterial();
    const lineGeomDispose = vi.spyOn(lineGeometry, "dispose");
    const lineMatDispose = vi.spyOn(lineMaterial, "dispose");
    root.add(new THREE.Line(lineGeometry, lineMaterial));

    const pointsGeometry = new THREE.BufferGeometry();
    pointsGeometry.setAttribute(
      "position",
      new THREE.BufferAttribute(new Float32Array([0, 0, 0]), 3)
    );
    const pointsMaterial = new THREE.PointsMaterial();
    const pointsGeomDispose = vi.spyOn(pointsGeometry, "dispose");
    const pointsMatDispose = vi.spyOn(pointsMaterial, "dispose");
    root.add(new THREE.Points(pointsGeometry, pointsMaterial));

    const skinnedGeometry = new THREE.BufferGeometry();
    const skinned = new THREE.SkinnedMesh(skinnedGeometry, new THREE.MeshBasicMaterial());
    const skeleton = new THREE.Skeleton([new THREE.Bone()]);
    const boneTexture = new THREE.DataTexture(new Float32Array(4), 1, 1);
    skeleton.boneTexture = boneTexture;
    const boneTextureDispose = vi.spyOn(boneTexture, "dispose");
    (skinned as unknown as { skeleton: THREE.Skeleton }).skeleton = skeleton;
    root.add(skinned);

    registry.disposeObjectSubtree(root);

    expect(geometryDispose).toHaveBeenCalledTimes(1);
    expect(boundsDispose).toHaveBeenCalledTimes(1);
    expect(previewDispose).toHaveBeenCalledTimes(1);
    expect(origMaterialDispose).toHaveBeenCalledTimes(1);
    expect(privateDispose).toHaveBeenCalledTimes(1);
    expect(origTextureDispose).toHaveBeenCalledTimes(1);
    expect(sharedDispose).not.toHaveBeenCalled();
    expect(lineGeomDispose).toHaveBeenCalledTimes(1);
    expect(lineMatDispose).toHaveBeenCalledTimes(1);
    expect(pointsGeomDispose).toHaveBeenCalledTimes(1);
    expect(pointsMatDispose).toHaveBeenCalledTimes(1);
    expect(boneTextureDispose).toHaveBeenCalledTimes(1);

    const standaloneGeom = new THREE.BoxGeometry(1, 1, 1);
    const standaloneMat = new THREE.MeshBasicMaterial();
    const standaloneGeomDispose = vi.spyOn(standaloneGeom, "dispose");
    const standaloneMatDispose = vi.spyOn(standaloneMat, "dispose");
    disposeObjectSubtree(new THREE.Mesh(standaloneGeom, standaloneMat));
    expect(standaloneGeomDispose).toHaveBeenCalledTimes(1);
    expect(standaloneMatDispose).toHaveBeenCalledTimes(1);
  });

  it("excludes invisible/helper subtrees from computeLiveSceneStats and clamps segment resolution", () => {
    const registry = new StudioSceneRegistry();
    const root = new THREE.Group();
    const visibleMesh = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshBasicMaterial()
    );
    root.add(visibleMesh);

    const hiddenGroup = new THREE.Group();
    hiddenGroup.visible = false;
    hiddenGroup.add(new THREE.Mesh(new THREE.BoxGeometry(1, 1, 1), new THREE.MeshBasicMaterial()));
    root.add(hiddenGroup);

    const helperGroup = new THREE.Group();
    helperGroup.userData.isStudioHelper = true;
    helperGroup.add(new THREE.Mesh(new THREE.BoxGeometry(1, 1, 1), new THREE.MeshBasicMaterial()));
    root.add(helperGroup);

    const stats = registry.computeLiveSceneStats(root, 3);
    expect(stats.meshes).toBe(1);
    expect(stats.triangles).toBe(12);

    expect(MAX_SEGMENTS).toBe(256);
    const sphere = buildPrimitiveGeometry({
      type: "sphere",
      params: { radius: 1, widthSegments: 9999, heightSegments: 9999 },
    });
    expect(sphere.getAttribute("position").count).toBe(
      (MAX_SEGMENTS + 1) * (MAX_SEGMENTS + 1)
    );
    sphere.disposeBoundsTree?.();
    sphere.dispose();
  });

  it("builds canonical export scenes with PBR materials, metadata and no helpers/preview overrides", () => {
    const registry = new StudioSceneRegistry();
    const nodes = [
      ...buildTestSceneNodes(),
      makeNode({
        id: "node/edit",
        kind: "editable_mesh",
        name: "editable_mesh_node",
        material: {
          preset: "brushed_aluminum",
          color: "#C8CDD4",
          metalness: 0.92,
          roughness: 0.28,
          opacity: 0.6,
        },
      }),
    ];
    const evaluatedEditGeom = new THREE.BoxGeometry(2, 1, 1);
    registry.setEvaluatedGeometry("node/edit", evaluatedEditGeom);

    const liveRoot = new THREE.Group();
    const helper = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshBasicMaterial({ color: "#ff0000", wireframe: true })
    );
    helper.userData.isStudioHelper = true;
    const previewMesh = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshNormalMaterial()
    );
    previewMesh.userData.origMaterial = new THREE.MeshPhysicalMaterial({ color: "#ffffff" });
    liveRoot.add(helper, previewMesh);
    registry.setExportRoot(liveRoot);

    const built = buildCanonicalExportScene(nodes, {
      sceneName: "canonical-test",
      registry,
    });

    expect(built.root.userData.tesseraExport).toBe(true);
    expect(built.root.userData.tesseraSceneName).toBe("canonical-test");

    const meshes: THREE.Mesh[] = [];
    const lights: THREE.Light[] = [];
    let leakedUserData = false;
    built.root.traverse((obj) => {
      if (obj instanceof THREE.Mesh) meshes.push(obj);
      if (obj instanceof THREE.Light) lights.push(obj);
      for (const key of Object.keys(obj.userData ?? {})) {
        if (!key.startsWith("tessera") || key === "isStudioHelper" || key === "origMaterial") {
          leakedUserData = true;
        }
      }
    });

    expect(leakedUserData).toBe(false);
    expect(lights).toHaveLength(1);
    expect(lights[0]).toBeInstanceOf(THREE.PointLight);
    expect(lights[0]?.name).toBe("key_light");

    const meshNames = meshes.map((mesh) => mesh.name).sort();
    expect(meshNames).toEqual(["canonical_cube", "csg_result", "editable_mesh_node"]);
    for (const mesh of meshes) {
      expect(mesh.material).toBeInstanceOf(THREE.MeshPhysicalMaterial);
      expect((mesh.material as THREE.MeshPhysicalMaterial).wireframe).toBe(false);
      expect(mesh.userData.tesseraNodeId).toBeTruthy();
    }

    const cube = meshes.find((mesh) => mesh.name === "canonical_cube");
    expect(cube?.userData.tesseraNodeId).toBe("node/prim");
    expect(cube?.userData.tesseraMaterialPreset).toBe("carbon_weave");

    const editable = meshes.find((mesh) => mesh.name === "editable_mesh_node");
    expect(editable).toBeDefined();
    if (editable) {
      const box = new THREE.Box3().setFromObject(editable);
      expect(box.getSize(new THREE.Vector3()).x).toBeCloseTo(2, 5);
    }

    const geometrySpies = meshes.map((mesh) => vi.spyOn(mesh.geometry, "dispose"));
    const materialSpies = meshes.map((mesh) =>
      vi.spyOn(mesh.material as THREE.Material, "dispose")
    );
    built.dispose();
    built.dispose();
    for (const spy of geometrySpies) expect(spy).toHaveBeenCalledTimes(1);
    for (const spy of materialSpies) expect(spy).toHaveBeenCalledTimes(1);

    // Live preview/helper resources must be untouched by canonical export disposal.
    expect(liveRoot.children).toHaveLength(2);
    expect(helper.userData.isStudioHelper).toBe(true);
    liveRoot.traverse((obj) => {
      if (obj instanceof THREE.Mesh) {
        obj.geometry.dispose();
        (obj.material as THREE.Material).dispose();
      }
    });
  });

  it("omits hidden sandbox fixture chassis nodes when a loaded GLB preview root is active", () => {
    const registry = new StudioSceneRegistry();
    const loadedRoot = new THREE.Group();
    loadedRoot.name = "loaded_preview_root";
    const loadedMesh = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshStandardMaterial({ color: "#ffffff" })
    );
    loadedMesh.name = "loaded_glb_mesh";
    loadedRoot.add(loadedMesh);
    registry.setLoadedGlbRoot(loadedRoot);

    const nodes: SceneGraphNode[] = [
      makeNode({
        id: "root/chassis",
        kind: "primitive",
        name: "fixture_chassis_root",
        primitive: { type: "box", params: { width: 1.48, height: 0.46, depth: 3.35 } },
      }),
      makeNode({
        id: "root/chassis/canopy",
        parentId: "root/chassis",
        kind: "primitive",
        name: "fixture_chassis_canopy",
        primitive: { type: "box", params: { width: 1.18, height: 0.4, depth: 1.66 } },
      }),
      makeNode({
        id: "root/extra_part",
        kind: "primitive",
        name: "non_chassis_primitive",
        primitive: { type: "box", params: { width: 1, height: 1, depth: 1 } },
      }),
    ];

    const withGlb = buildCanonicalExportScene(nodes, {
      sceneName: "glb-preview-export",
      registry,
    });
    const withGlbNames: string[] = [];
    let withGlbMeshCount = 0;
    withGlb.root.traverse((obj) => {
      if (obj.name) withGlbNames.push(obj.name);
      if (obj instanceof THREE.Mesh) withGlbMeshCount += 1;
    });
    expect(withGlbNames).toContain("loaded_glb_mesh");
    expect(withGlbNames).toContain("non_chassis_primitive");
    expect(withGlbNames).not.toContain("fixture_chassis_root");
    expect(withGlbNames).not.toContain("fixture_chassis_canopy");
    expect(withGlbMeshCount).toBe(2);
    withGlb.dispose();

    // Without a loaded GLB preview, fixture chassis nodes export normally.
    registry.clearLoadedGlbRoot(loadedRoot);
    const withoutGlb = buildCanonicalExportScene(nodes, { registry });
    const withoutGlbNames: string[] = [];
    withoutGlb.root.traverse((obj) => {
      if (obj.name) withoutGlbNames.push(obj.name);
    });
    expect(withoutGlbNames).toContain("fixture_chassis_root");
    expect(withoutGlbNames).toContain("fixture_chassis_canopy");
    expect(withoutGlbNames).not.toContain("loaded_glb_mesh");
    withoutGlb.dispose();

    loadedMesh.geometry.dispose();
    (loadedMesh.material as THREE.Material).dispose();
  });

  it("sanitizes live export clones by pruning helpers, preview materials and internal userData", () => {
    const liveTexture = new THREE.Texture();
    const liveTextureDispose = vi.spyOn(liveTexture, "dispose");
    const liveGeometry = new THREE.BoxGeometry(1, 1, 1);
    const liveGeometryDispose = vi.spyOn(liveGeometry, "dispose");
    const liveOrigMaterial = new THREE.MeshStandardMaterial({
      color: "#123456",
      map: liveTexture,
    });
    const liveOrigDispose = vi.spyOn(liveOrigMaterial, "dispose");
    const livePreviewMaterial = new THREE.MeshNormalMaterial();
    const livePreviewDispose = vi.spyOn(livePreviewMaterial, "dispose");

    const root = new THREE.Group();
    root.userData.tesseraSceneName = "live-scene";
    root.userData.internalSecret = "should-not-leak";

    const mesh = new THREE.Mesh(liveGeometry, livePreviewMaterial);
    mesh.name = "live_mesh";
    mesh.userData.origMaterial = liveOrigMaterial;
    mesh.userData.tesseraNodeId = "live/node";
    mesh.userData.internalSecret = "should-not-leak";
    root.add(mesh);

    const helperGroup = new THREE.Group();
    helperGroup.userData.isStudioHelper = true;
    const helperMesh = new THREE.Mesh(
      new THREE.BoxGeometry(1, 1, 1),
      new THREE.MeshBasicMaterial({ wireframe: true })
    );
    helperMesh.userData.isStudioHelper = true;
    helperGroup.add(helperMesh);
    root.add(helperGroup);

    const clone = createSanitizedExportClone(root);
    const clonedMeshes: THREE.Mesh[] = [];
    let forbiddenUserData = false;
    clone.root.traverse((obj) => {
      if (obj instanceof THREE.Mesh) clonedMeshes.push(obj);
      for (const key of Object.keys(obj.userData ?? {})) {
        if (!key.startsWith("tessera") || key === "isStudioHelper" || key === "origMaterial") {
          forbiddenUserData = true;
        }
      }
    });

    expect(forbiddenUserData).toBe(false);
    expect(clone.root.userData.internalSecret).toBeUndefined();
    expect(clone.root.userData.tesseraSceneName).toBe("live-scene");
    expect(clonedMeshes).toHaveLength(1);

    const clonedMesh = clonedMeshes[0] as THREE.Mesh;
    expect(clonedMesh.name).toBe("live_mesh");
    expect(clonedMesh.userData.tesseraNodeId).toBe("live/node");
    expect(clonedMesh.userData.origMaterial).toBeUndefined();
    expect(clonedMesh.userData.internalSecret).toBeUndefined();
    expect(clonedMesh.geometry).not.toBe(liveGeometry);
    expect(clonedMesh.material).toBeInstanceOf(THREE.MeshStandardMaterial);
    expect(clonedMesh.material).not.toBe(liveOrigMaterial);
    expect(clonedMesh.material).not.toBe(livePreviewMaterial);

    const clonedMaterial = clonedMesh.material as THREE.MeshStandardMaterial;
    expect(clonedMaterial.color.getHexString()).toBe("123456");
    expect(clonedMaterial.map).toBeInstanceOf(THREE.Texture);
    expect(clonedMaterial.map).not.toBe(liveTexture);

    const clonedGeometryDispose = vi.spyOn(clonedMesh.geometry, "dispose");
    const clonedMaterialDispose = vi.spyOn(clonedMaterial, "dispose");
    const clonedTextureDispose = vi.spyOn(clonedMaterial.map as THREE.Texture, "dispose");
    clone.dispose();
    expect(clonedGeometryDispose).toHaveBeenCalledTimes(1);
    expect(clonedMaterialDispose).toHaveBeenCalledTimes(1);
    expect(clonedTextureDispose).toHaveBeenCalledTimes(1);
    expect(liveGeometryDispose).not.toHaveBeenCalled();
    expect(liveOrigDispose).not.toHaveBeenCalled();
    expect(liveTextureDispose).not.toHaveBeenCalled();
    expect(livePreviewDispose).not.toHaveBeenCalled();
  });

  it("exports canonical GLB bytes with tessera metadata and without viewport internals", async () => {
    const nodes = buildTestSceneNodes();
    const registry = new StudioSceneRegistry();

    const originalFileReader = (globalThis as { FileReader?: unknown }).FileReader;
    if (typeof originalFileReader === "undefined") {
      class NodeFileReader {
        result: ArrayBuffer | string | null = null;
        onloadend: (() => void) | null = null;
        readAsArrayBuffer(blob: Blob): void {
          void blob.arrayBuffer().then((buffer) => {
            this.result = buffer;
            this.onloadend?.();
          });
        }
      }
      (globalThis as { FileReader?: unknown }).FileReader = NodeFileReader;
    }

    try {
      const buffer = await exportSceneNodesToGlb(nodes, {
        sceneName: "glb-test",
        registry,
      });
      expect(buffer.byteLength).toBeGreaterThan(20);
      const json = parseGlbJson(buffer);
      const gltfText = JSON.stringify(json);
      expect(gltfText).not.toContain("isStudioHelper");
      expect(gltfText).not.toContain("origMaterial");
      expect(gltfText).not.toContain("hidden_cube");
      expect(gltfText).not.toContain("csg_operand_a");

      const gltfNodes = json.nodes as Array<{ name?: string; extras?: Record<string, unknown> }>;
      expect(gltfNodes.some((node) => node.name === "canonical_cube")).toBe(true);
      expect(gltfNodes.some((node) => node.name === "csg_result")).toBe(true);
      expect(gltfNodes.some((node) => node.name === "key_light")).toBe(true);
      const rootNode = gltfNodes.find((node) => node.name === "tessera_export_root");
      expect(rootNode?.extras?.tesseraSceneName).toBe("glb-test");
      const materials = json.materials as Array<{ extras?: Record<string, unknown> }>;
      expect(materials.length).toBeGreaterThan(0);
      expect(materials.some((material) => material.extras?.tesseraMaterialPreset === "carbon_weave")).toBe(
        true
      );
    } finally {
      if (typeof originalFileReader === "undefined") {
        delete (globalThis as { FileReader?: unknown }).FileReader;
      } else {
        (globalThis as { FileReader?: unknown }).FileReader = originalFileReader;
      }
    }
  });
});
