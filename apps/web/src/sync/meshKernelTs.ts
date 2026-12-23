import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

/** Cosine of 42° matching `crates/wasm-mesh-kernel/src/mesh.rs`. */
export const AUTO_SMOOTH_COS = 0.7431448;

export interface EvaluatedMeshData {
  positions: Float32Array;
  normals: Float32Array;
  uvs: Float32Array;
  indices: Uint32Array;
  triFaceIds: Uint32Array;
  controlVertices: Float32Array;
  edgeSegments: Float32Array;
  edgeVertexPairs: Uint32Array;
  faceCenters: Float32Array;
  faceNormals: Float32Array;
  faceVertOffsets: Uint32Array;
  faceVertIndices: Uint32Array;
  vertexCount: number;
  edgeCount: number;
  faceCount: number;
  triangleCount: number;
}

type Vec3Tuple = [number, number, number];

function edgeKey(a: number, b: number): string {
  return a <= b ? `${a},${b}` : `${b},${a}`;
}

function canonEdge(a: number, b: number): [number, number] {
  return a <= b ? [a, b] : [b, a];
}

function pairKey(a: number, b: number): string {
  return `${a},${b}`;
}

function add3(a: Vec3Tuple, b: Vec3Tuple): Vec3Tuple {
  return [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
}

function sub3(a: Vec3Tuple, b: Vec3Tuple): Vec3Tuple {
  return [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
}

function scale3(a: Vec3Tuple, s: number): Vec3Tuple {
  return [a[0] * s, a[1] * s, a[2] * s];
}

function lerp3(a: Vec3Tuple, b: Vec3Tuple, t: number): Vec3Tuple {
  return [
    a[0] + (b[0] - a[0]) * t,
    a[1] + (b[1] - a[1]) * t,
    a[2] + (b[2] - a[2]) * t,
  ];
}

function dot3(a: Vec3Tuple, b: Vec3Tuple): number {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}

function normalize3(v: Vec3Tuple, fallback: Vec3Tuple): Vec3Tuple {
  const lenSq = dot3(v, v);
  if (lenSq > 1e-12) {
    const inv = 1 / Math.sqrt(lenSq);
    return [v[0] * inv, v[1] * inv, v[2] * inv];
  }
  return fallback;
}

function paramNum(
  params: Record<string, number>,
  key: string,
  fallback: number,
  min: number
): number {
  const val = params[key];
  if (typeof val === "number" && Number.isFinite(val)) {
    return Math.max(min, val);
  }
  return fallback;
}

function paramInt(
  params: Record<string, number>,
  key: string,
  fallback: number,
  min: number
): number {
  const val = params[key];
  if (typeof val === "number" && Number.isFinite(val)) {
    return Math.max(min, Math.round(val));
  }
  return fallback;
}

function quantizePos(p: Vec3Tuple): string {
  return `${Math.round(p[0] * 100000)},${Math.round(p[1] * 100000)},${Math.round(p[2] * 100000)}`;
}

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function numArray(raw: unknown): number[] {
  if (!Array.isArray(raw)) return [];
  return raw.filter((v): v is number => typeof v === "number" && Number.isFinite(v));
}

/**
 * 1:1 parity TypeScript mirror of `crates/wasm-mesh-kernel/src/mesh.rs`.
 * Executed off-thread in `wasmMeshWorker.ts`.
 */
export class EditableMeshTs {
  vertices: Vec3Tuple[];
  faces: number[][];

  constructor(vertices: Vec3Tuple[], faces: number[][]) {
    this.vertices = vertices;
    this.faces = faces;
  }

  static fromPrimitive(spec: PrimitiveSpec): EditableMeshTs {
    const p = spec.params ?? {};
    switch (spec.type) {
      case "box":
        return EditableMeshTs.buildBox(
          paramNum(p, "width", 1, 0.01),
          paramNum(p, "height", 1, 0.01),
          paramNum(p, "depth", 1, 0.01),
          paramInt(p, "widthSegments", 1, 1),
          paramInt(p, "heightSegments", 1, 1),
          paramInt(p, "depthSegments", 1, 1)
        );
      case "sphere":
        return EditableMeshTs.buildSphere(
          paramNum(p, "radius", 0.6, 0.01),
          paramInt(p, "widthSegments", 24, 6),
          paramInt(p, "heightSegments", 16, 4)
        );
      case "cylinder":
        return EditableMeshTs.buildCylinder(
          paramNum(p, "radiusTop", 0.5, 0.001),
          paramNum(p, "radiusBottom", 0.5, 0.001),
          paramNum(p, "height", 1.2, 0.01),
          paramInt(p, "radialSegments", 24, 6)
        );
      case "cone":
        return EditableMeshTs.buildCylinder(
          0,
          paramNum(p, "radius", 0.55, 0.01),
          paramNum(p, "height", 1.2, 0.01),
          paramInt(p, "radialSegments", 24, 6)
        );
      case "torus":
        return EditableMeshTs.buildTorus(
          paramNum(p, "radius", 0.55, 0.01),
          paramNum(p, "tube", 0.18, 0.01),
          paramInt(p, "radialSegments", 16, 6),
          paramInt(p, "tubularSegments", 32, 8)
        );
      case "plane":
        return EditableMeshTs.buildPlane(
          paramNum(p, "width", 2, 0.01),
          paramNum(p, "height", 2, 0.01),
          paramInt(p, "widthSegments", 1, 1),
          paramInt(p, "heightSegments", 1, 1)
        );
      case "capsule":
        return EditableMeshTs.buildCapsule(
          paramNum(p, "radius", 0.35, 0.01),
          paramNum(p, "length", 0.8, 0.01),
          paramInt(p, "capSegments", 6, 2),
          paramInt(p, "radialSegments", 20, 6)
        );
    }
  }

  private static buildBox(
    width: number,
    height: number,
    depth: number,
    ws: number,
    hs: number,
    ds: number
  ): EditableMeshTs {
    const hx = width * 0.5;
    const hy = height * 0.5;
    const hz = depth * 0.5;

    if (ws === 1 && hs === 1 && ds === 1) {
      const vertices: Vec3Tuple[] = [
        [-hx, -hy, hz],
        [hx, -hy, hz],
        [hx, -hy, -hz],
        [-hx, -hy, -hz],
        [-hx, hy, hz],
        [hx, hy, hz],
        [hx, hy, -hz],
        [-hx, hy, -hz],
      ];
      const faces: number[][] = [
        [4, 5, 6, 7], // 0: +Y top
        [3, 2, 1, 0], // 1: -Y bottom
        [0, 1, 5, 4], // 2: +Z front
        [2, 3, 7, 6], // 3: -Z back
        [1, 2, 6, 5], // 4: +X right
        [3, 0, 4, 7], // 5: -X left
      ];
      return new EditableMeshTs(vertices, faces);
    }

    const vertices: Vec3Tuple[] = [];
    const faces: number[][] = [];
    const weld = new Map<string, number>();

    const getOrAdd = (p: Vec3Tuple): number => {
      const key = quantizePos(p);
      const found = weld.get(key);
      if (found !== undefined) return found;
      const idx = vertices.length;
      vertices.push(p);
      weld.set(key, idx);
      return idx;
    };

    const addGrid = (
      origin: Vec3Tuple,
      uVec: Vec3Tuple,
      vVec: Vec3Tuple,
      nu: number,
      nv: number
    ) => {
      const grid: number[][] = [];
      for (let iy = 0; iy <= nv; iy += 1) {
        const tv = iy / nv;
        const row: number[] = [];
        for (let ix = 0; ix <= nu; ix += 1) {
          const tu = ix / nu;
          row.push(getOrAdd(add3(origin, add3(scale3(uVec, tu), scale3(vVec, tv)))));
        }
        grid.push(row);
      }
      for (let iy = 0; iy < nv; iy += 1) {
        const row0 = grid[iy];
        const row1 = grid[iy + 1];
        if (!row0 || !row1) continue;
        for (let ix = 0; ix < nu; ix += 1) {
          const a = row0[ix];
          const b = row0[ix + 1];
          const c = row1[ix + 1];
          const d = row1[ix];
          if (a !== undefined && b !== undefined && c !== undefined && d !== undefined) {
            faces.push([a, b, c, d]);
          }
        }
      }
    };

    addGrid([-hx, hy, hz], [width, 0, 0], [0, 0, -depth], ws, ds);
    addGrid([-hx, -hy, -hz], [width, 0, 0], [0, 0, depth], ws, ds);
    addGrid([-hx, -hy, hz], [width, 0, 0], [0, height, 0], ws, hs);
    addGrid([hx, -hy, -hz], [-width, 0, 0], [0, height, 0], ws, hs);
    addGrid([hx, -hy, hz], [0, 0, -depth], [0, height, 0], ds, hs);
    addGrid([-hx, -hy, -hz], [0, 0, depth], [0, height, 0], ds, hs);

    return new EditableMeshTs(vertices, faces);
  }

  private static buildPlane(width: number, height: number, ws: number, hs: number): EditableMeshTs {
    const hx = width * 0.5;
    const hz = height * 0.5;
    const vertices: Vec3Tuple[] = [];
    const faces: number[][] = [];

    for (let iz = 0; iz <= hs; iz += 1) {
      const tz = iz / hs;
      const z = hz - tz * height;
      for (let ix = 0; ix <= ws; ix += 1) {
        const tx = ix / ws;
        const x = -hx + tx * width;
        vertices.push([x, 0, z]);
      }
    }
    const stride = ws + 1;
    for (let iz = 0; iz < hs; iz += 1) {
      for (let ix = 0; ix < ws; ix += 1) {
        const a = iz * stride + ix;
        const b = a + 1;
        const c = (iz + 1) * stride + ix + 1;
        const d = (iz + 1) * stride + ix;
        faces.push([a, b, c, d]);
      }
    }
    return new EditableMeshTs(vertices, faces);
  }

  private static buildCylinder(
    radiusTop: number,
    radiusBottom: number,
    height: number,
    segs: number
  ): EditableMeshTs {
    const hy = height * 0.5;
    const vertices: Vec3Tuple[] = [];
    const faces: number[][] = [];

    for (let i = 0; i < segs; i += 1) {
      const a = (i / segs) * 2 * Math.PI;
      vertices.push([radiusBottom * Math.cos(a), -hy, radiusBottom * Math.sin(a)]);
    }
    const topStart = segs;
    const apexTop = radiusTop <= 0.001;
    if (apexTop) {
      vertices.push([0, hy, 0]);
    } else {
      for (let i = 0; i < segs; i += 1) {
        const a = (i / segs) * 2 * Math.PI;
        vertices.push([radiusTop * Math.cos(a), hy, radiusTop * Math.sin(a)]);
      }
    }

    for (let i = 0; i < segs; i += 1) {
      const next = (i + 1) % segs;
      if (apexTop) {
        faces.push([next, i, topStart]);
      } else {
        faces.push([next, i, topStart + i, topStart + next]);
      }
    }

    if (!apexTop) {
      const topCap: number[] = [];
      for (let i = segs - 1; i >= 0; i -= 1) topCap.push(topStart + i);
      faces.push(topCap);
    }
    const botCap: number[] = [];
    for (let i = 0; i < segs; i += 1) botCap.push(i);
    faces.push(botCap);

    return new EditableMeshTs(vertices, faces);
  }

  private static buildSphere(radius: number, widthSegs: number, heightSegs: number): EditableMeshTs {
    const vertices: Vec3Tuple[] = [[0, radius, 0]];
    const faces: number[][] = [];
    const topPole = 0;
    const rings: number[][] = [];

    for (let iy = 1; iy < heightSegs; iy += 1) {
      const phi = (iy / heightSegs) * Math.PI;
      const y = radius * Math.cos(phi);
      const ringR = radius * Math.sin(phi);
      const ring: number[] = [];
      for (let ix = 0; ix < widthSegs; ix += 1) {
        const theta = (ix / widthSegs) * 2 * Math.PI;
        ring.push(vertices.length);
        vertices.push([ringR * Math.cos(theta), y, ringR * Math.sin(theta)]);
      }
      rings.push(ring);
    }

    const botPole = vertices.length;
    vertices.push([0, -radius, 0]);

    const first = rings[0];
    if (first) {
      for (let ix = 0; ix < widthSegs; ix += 1) {
        const next = (ix + 1) % widthSegs;
        faces.push([topPole, first[next] ?? 0, first[ix] ?? 0]);
      }
    }
    for (let r = 0; r < Math.max(0, rings.length - 1); r += 1) {
      const r0 = rings[r];
      const r1 = rings[r + 1];
      if (!r0 || !r1) continue;
      for (let ix = 0; ix < widthSegs; ix += 1) {
        const next = (ix + 1) % widthSegs;
        faces.push([r0[ix] ?? 0, r0[next] ?? 0, r1[next] ?? 0, r1[ix] ?? 0]);
      }
    }
    const last = rings[rings.length - 1];
    if (last) {
      for (let ix = 0; ix < widthSegs; ix += 1) {
        const next = (ix + 1) % widthSegs;
        faces.push([botPole, last[ix] ?? 0, last[next] ?? 0]);
      }
    }

    return new EditableMeshTs(vertices, faces);
  }

  private static buildTorus(
    radius: number,
    tube: number,
    radialSegs: number,
    tubularSegs: number
  ): EditableMeshTs {
    const vertices: Vec3Tuple[] = [];
    const faces: number[][] = [];

    for (let i = 0; i < tubularSegs; i += 1) {
      const u = (i / tubularSegs) * 2 * Math.PI;
      const cu = Math.cos(u);
      const su = Math.sin(u);
      for (let j = 0; j < radialSegs; j += 1) {
        const v = (j / radialSegs) * 2 * Math.PI;
        const r = radius + tube * Math.cos(v);
        vertices.push([r * cu, tube * Math.sin(v), r * su]);
      }
    }

    for (let i = 0; i < tubularSegs; i += 1) {
      const ni = (i + 1) % tubularSegs;
      for (let j = 0; j < radialSegs; j += 1) {
        const nj = (j + 1) % radialSegs;
        faces.push([
          i * radialSegs + j,
          i * radialSegs + nj,
          ni * radialSegs + nj,
          ni * radialSegs + j,
        ]);
      }
    }

    return new EditableMeshTs(vertices, faces);
  }

  private static buildCapsule(
    radius: number,
    length: number,
    capSegs: number,
    radialSegs: number
  ): EditableMeshTs {
    const halfLen = length * 0.5;
    const vertices: Vec3Tuple[] = [[0, halfLen + radius, 0]];
    const faces: number[][] = [];
    const topPole = 0;
    const rings: number[][] = [];

    for (let i = 1; i <= capSegs; i += 1) {
      const phi = (i / capSegs) * (Math.PI * 0.5);
      const y = halfLen + radius * Math.cos(phi);
      const r = radius * Math.sin(phi);
      const ring: number[] = [];
      for (let j = 0; j < radialSegs; j += 1) {
        const theta = (j / radialSegs) * 2 * Math.PI;
        ring.push(vertices.length);
        vertices.push([r * Math.cos(theta), y, r * Math.sin(theta)]);
      }
      rings.push(ring);
    }

    for (let i = 0; i < capSegs; i += 1) {
      const phi = Math.PI * 0.5 + (i / capSegs) * (Math.PI * 0.5);
      const y = -halfLen + radius * Math.cos(phi);
      const r = radius * Math.sin(phi);
      const ring: number[] = [];
      for (let j = 0; j < radialSegs; j += 1) {
        const theta = (j / radialSegs) * 2 * Math.PI;
        ring.push(vertices.length);
        vertices.push([r * Math.cos(theta), y, r * Math.sin(theta)]);
      }
      rings.push(ring);
    }

    const botPole = vertices.length;
    vertices.push([0, -halfLen - radius, 0]);

    const first = rings[0];
    if (first) {
      for (let j = 0; j < radialSegs; j += 1) {
        const nj = (j + 1) % radialSegs;
        faces.push([topPole, first[nj] ?? 0, first[j] ?? 0]);
      }
    }
    for (let r = 0; r < Math.max(0, rings.length - 1); r += 1) {
      const r0 = rings[r];
      const r1 = rings[r + 1];
      if (!r0 || !r1) continue;
      for (let j = 0; j < radialSegs; j += 1) {
        const nj = (j + 1) % radialSegs;
        faces.push([r0[j] ?? 0, r0[nj] ?? 0, r1[nj] ?? 0, r1[j] ?? 0]);
      }
    }
    const last = rings[rings.length - 1];
    if (last) {
      for (let j = 0; j < radialSegs; j += 1) {
        const nj = (j + 1) % radialSegs;
        faces.push([botPole, last[j] ?? 0, last[nj] ?? 0]);
      }
    }

    return new EditableMeshTs(vertices, faces);
  }

  /** Canonical lexicographically sorted unique undirected edges. */
  extractEdges(): Array<[number, number]> {
    const map = new Map<string, [number, number]>();
    for (const face of this.faces) {
      const k = face.length;
      if (k < 2) continue;
      for (let i = 0; i < k; i += 1) {
        const a = face[i] ?? 0;
        const b = face[(i + 1) % k] ?? 0;
        if (a !== b) {
          const [ca, cb] = canonEdge(a, b);
          map.set(edgeKey(ca, cb), [ca, cb]);
        }
      }
    }
    const list = Array.from(map.values());
    list.sort((e1, e2) => (e1[0] !== e2[0] ? e1[0] - e2[0] : e1[1] - e2[1]));
    return list;
  }

  private vertAt(idx: number): Vec3Tuple {
    return this.vertices[idx] ?? [0, 0, 0];
  }

  private faceNormal(face: number[]): Vec3Tuple {
    if (face.length < 3) return [0, 1, 0];
    let nx = 0;
    let ny = 0;
    let nz = 0;
    const k = face.length;
    for (let i = 0; i < k; i += 1) {
      const curr = this.vertAt(face[i] ?? 0);
      const next = this.vertAt(face[(i + 1) % k] ?? 0);
      nx += (curr[1] - next[1]) * (curr[2] + next[2]);
      ny += (curr[2] - next[2]) * (curr[0] + next[0]);
      nz += (curr[0] - next[0]) * (curr[1] + next[1]);
    }
    return normalize3([nx, ny, nz], [0, 1, 0]);
  }

  private faceCentroid(face: number[]): Vec3Tuple {
    if (face.length === 0) return [0, 0, 0];
    let cx = 0;
    let cy = 0;
    let cz = 0;
    for (const vi of face) {
      const v = this.vertAt(vi);
      cx += v[0];
      cy += v[1];
      cz += v[2];
    }
    const inv = 1 / face.length;
    return [cx * inv, cy * inv, cz * inv];
  }

  private compactVertices(): void {
    const remap = new Array<number>(this.vertices.length).fill(-1);
    const newVerts: Vec3Tuple[] = [];
    for (const face of this.faces) {
      for (let i = 0; i < face.length; i += 1) {
        const oldIdx = face[i] ?? 0;
        let newIdx = remap[oldIdx] ?? -1;
        if (newIdx === -1) {
          newIdx = newVerts.length;
          newVerts.push(this.vertAt(oldIdx));
          remap[oldIdx] = newIdx;
        }
        face[i] = newIdx;
      }
    }
    this.vertices = newVerts;
  }

  extrudeFaces(faceIds: number[], distance: number): void {
    const selected = Array.from(
      new Set(faceIds.filter((i) => i >= 0 && i < this.faces.length))
    ).sort((a, b) => a - b);
    if (selected.length === 0) return;

    let avgN: Vec3Tuple = [0, 0, 0];
    const directed = new Set<string>();
    const uniqueVertsSet = new Set<number>();

    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      avgN = add3(avgN, this.faceNormal(f));
      const k = f.length;
      for (let i = 0; i < k; i += 1) {
        const a = f[i] ?? 0;
        const b = f[(i + 1) % k] ?? 0;
        directed.add(pairKey(a, b));
        uniqueVertsSet.add(a);
      }
    }

    const dir = normalize3(avgN, [0, 1, 0]);
    const offset = scale3(dir, distance);
    const uniqueVerts = Array.from(uniqueVertsSet).sort((a, b) => a - b);

    const vMap = new Map<number, number>();
    for (const v of uniqueVerts) {
      const newIdx = this.vertices.length;
      this.vertices.push(add3(this.vertAt(v), offset));
      vMap.set(v, newIdx);
    }

    const boundaryEdges: Array<[number, number]> = [];
    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      const k = f.length;
      for (let i = 0; i < k; i += 1) {
        const a = f[i] ?? 0;
        const b = f[(i + 1) % k] ?? 0;
        if (!directed.has(pairKey(b, a))) {
          boundaryEdges.push([a, b]);
        }
      }
    }

    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      for (let i = 0; i < f.length; i += 1) {
        const mapped = vMap.get(f[i] ?? 0);
        if (mapped !== undefined) f[i] = mapped;
      }
    }

    for (const [a, b] of boundaryEdges) {
      const ma = vMap.get(a);
      const mb = vMap.get(b);
      if (ma !== undefined && mb !== undefined) {
        this.faces.push([a, b, mb, ma]);
      }
    }
  }

  insetFaces(faceIds: number[], amount: number, depth: number): void {
    const amt = clamp(amount, 0.02, 0.95);
    const selected = Array.from(
      new Set(faceIds.filter((i) => i >= 0 && i < this.faces.length))
    ).sort((a, b) => a - b);
    if (selected.length === 0) return;

    for (const fi of selected) {
      const origFace = this.faces[fi]?.slice();
      if (!origFace || origFace.length < 3) continue;
      const k = origFace.length;
      const center = this.faceCentroid(origFace);
      const normal = this.faceNormal(origFace);
      const depthVec = scale3(normal, depth);

      const innerVerts: number[] = [];
      for (const vi of origFace) {
        const p = add3(lerp3(this.vertAt(vi), center, amt), depthVec);
        innerVerts.push(this.vertices.length);
        this.vertices.push(p);
      }

      for (let i = 0; i < k; i += 1) {
        const next = (i + 1) % k;
        this.faces.push([
          origFace[i] ?? 0,
          origFace[next] ?? 0,
          innerVerts[next] ?? 0,
          innerVerts[i] ?? 0,
        ]);
      }
      this.faces[fi] = innerVerts;
    }
  }

  bevelEdges(edgeIds: number[], offset: number): void {
    const off = clamp(offset, 0.01, 0.45);
    const allEdges = this.extractEdges();
    const selectedMap = new Map<string, [number, number]>();
    for (const eid of edgeIds) {
      const e = allEdges[eid];
      if (e) selectedMap.set(edgeKey(e[0], e[1]), e);
    }
    if (selectedMap.size === 0) return;

    const selectedEdges = Array.from(selectedMap.values()).sort((a, b) =>
      a[0] !== b[0] ? a[0] - b[0] : a[1] - b[1]
    );

    const touchedSet = new Set<number>();
    const selDegree = new Map<number, number>();
    for (const [a, b] of selectedEdges) {
      touchedSet.add(a);
      touchedSet.add(b);
      selDegree.set(a, (selDegree.get(a) ?? 0) + 1);
      selDegree.set(b, (selDegree.get(b) ?? 0) + 1);
    }
    const touchedVerts = Array.from(touchedSet).sort((a, b) => a - b);

    const directedToFace = new Map<string, number>();
    const vertFaces = new Map<number, number[]>();
    for (let fi = 0; fi < this.faces.length; fi += 1) {
      const face = this.faces[fi];
      if (!face) continue;
      const k = face.length;
      for (let i = 0; i < k; i += 1) {
        const a = face[i] ?? 0;
        const b = face[(i + 1) % k] ?? 0;
        directedToFace.set(pairKey(a, b), fi);
        if (touchedSet.has(a)) {
          const list = vertFaces.get(a);
          if (list) list.push(fi);
          else vertFaces.set(a, [fi]);
        }
      }
    }

    const origFaceNormals = this.faces.map((f) => this.faceNormal(f));
    const slideVerts = new Map<string, number>();

    const getOrCreateSlide = (v: number, neighbor: number): number => {
      const k = pairKey(v, neighbor);
      const found = slideVerts.get(k);
      if (found !== undefined) return found;
      const idx = this.vertices.length;
      this.vertices.push(lerp3(this.vertAt(v), this.vertAt(neighbor), off));
      slideVerts.set(k, idx);
      return idx;
    };

    // Pass 1: mark slide vertices for faces with one selected incident edge at v
    for (const face of this.faces) {
      const k = face.length;
      if (k < 3) continue;
      for (let i = 0; i < k; i += 1) {
        const v = face[i] ?? 0;
        if (!touchedSet.has(v)) continue;
        const prev = face[(i + k - 1) % k] ?? 0;
        const next = face[(i + 1) % k] ?? 0;
        const prevSel = selectedMap.has(edgeKey(prev, v));
        const nextSel = selectedMap.has(edgeKey(v, next));
        if (prevSel && !nextSel) getOrCreateSlide(v, next);
        else if (nextSel && !prevSel) getOrCreateSlide(v, prev);
      }
    }

    // Pass 2: rebuild faces and populate cornerMap
    const cornerMap = new Map<string, number>();
    const newFaces: number[][] = [];

    for (let fi = 0; fi < this.faces.length; fi += 1) {
      const face = this.faces[fi];
      if (!face) continue;
      const k = face.length;
      const nextRing: number[] = [];

      for (let i = 0; i < k; i += 1) {
        const v = face[i] ?? 0;
        if (!touchedSet.has(v)) {
          nextRing.push(v);
          continue;
        }
        const prev = face[(i + k - 1) % k] ?? 0;
        const next = face[(i + 1) % k] ?? 0;
        const prevSel = selectedMap.has(edgeKey(prev, v));
        const nextSel = selectedMap.has(edgeKey(v, next));

        if (prevSel && nextSel) {
          const pv = this.vertAt(v);
          const pPrev = this.vertAt(prev);
          const pNext = this.vertAt(next);
          const p = add3(pv, scale3(add3(sub3(pPrev, pv), sub3(pNext, pv)), off));
          const idx = this.vertices.length;
          this.vertices.push(p);
          cornerMap.set(pairKey(fi, v), idx);
          nextRing.push(idx);
        } else if (prevSel) {
          const idx = getOrCreateSlide(v, next);
          cornerMap.set(pairKey(fi, v), idx);
          nextRing.push(idx);
        } else if (nextSel) {
          const idx = getOrCreateSlide(v, prev);
          cornerMap.set(pairKey(fi, v), idx);
          nextRing.push(idx);
        } else {
          const sPrev = slideVerts.get(pairKey(v, prev));
          const sNext = slideVerts.get(pairKey(v, next));
          if (sPrev !== undefined && sNext !== undefined) {
            nextRing.push(sPrev);
            if (sNext !== sPrev) nextRing.push(sNext);
            cornerMap.set(pairKey(fi, v), sPrev);
          } else if (sPrev !== undefined) {
            nextRing.push(sPrev);
            cornerMap.set(pairKey(fi, v), sPrev);
          } else if (sNext !== undefined) {
            nextRing.push(sNext);
            cornerMap.set(pairKey(fi, v), sNext);
          } else {
            nextRing.push(v);
            cornerMap.set(pairKey(fi, v), v);
          }
        }
      }
      newFaces.push(nextRing);
    }

    // Pass 3: bevel quads for selected edges
    for (const [u, v] of selectedEdges) {
      const fUv = directedToFace.get(pairKey(u, v));
      const fVu = directedToFace.get(pairKey(v, u));
      if (fUv === undefined || fVu === undefined) continue;
      const cVuU = cornerMap.get(pairKey(fVu, u));
      const cVuV = cornerMap.get(pairKey(fVu, v));
      const cUvV = cornerMap.get(pairKey(fUv, v));
      const cUvU = cornerMap.get(pairKey(fUv, u));
      if (
        cVuU !== undefined &&
        cVuV !== undefined &&
        cUvV !== undefined &&
        cUvU !== undefined
      ) {
        newFaces.push([cVuU, cVuV, cUvV, cUvU]);
      }
    }

    // Pass 4: corner polygons where >= 3 selected edges meet
    const origFaces = this.faces;
    for (const v of touchedVerts) {
      if ((selDegree.get(v) ?? 0) < 3) continue;
      const incident = vertFaces.get(v);
      if (!incident || incident.length < 3) continue;

      const orderedVerts: number[] = [];
      const visitedFaces = new Set<number>();
      let currFace = incident[0] ?? 0;

      for (let step = 0; step < incident.length; step += 1) {
        if (visitedFaces.has(currFace)) break;
        visitedFaces.add(currFace);
        const cv = cornerMap.get(pairKey(currFace, v));
        if (cv !== undefined && !orderedVerts.includes(cv)) {
          orderedVerts.push(cv);
        }
        const f = origFaces[currFace];
        if (!f) break;
        let nextVert: number | undefined;
        for (let i = 0; i < f.length; i += 1) {
          if (f[i] === v) {
            nextVert = f[(i + 1) % f.length];
            break;
          }
        }
        if (nextVert === undefined) break;
        const neighborFace = directedToFace.get(pairKey(nextVert, v));
        if (neighborFace === undefined) break;
        currFace = neighborFace;
      }

      if (orderedVerts.length >= 3) {
        let avgN: Vec3Tuple = [0, 0, 0];
        for (const fi of incident) {
          const fn = origFaceNormals[fi];
          if (fn) avgN = add3(avgN, fn);
        }
        const expected = normalize3(avgN, [0, 1, 0]);
        const actual = this.faceNormal(orderedVerts);
        if (dot3(actual, expected) < 0) {
          orderedVerts.reverse();
        }
        newFaces.push(orderedVerts);
      }
    }

    this.faces = newFaces;
    this.compactVertices();
  }

  subdivide(levels: number, smooth: boolean): void {
    const clampedLevels = clamp(Math.round(levels), 1, 3);

    for (let lvl = 0; lvl < clampedLevels; lvl += 1) {
      const origVCount = this.vertices.length;
      const facePoints = this.faces.map((f) => this.faceCentroid(f));

      const edgeFaces = new Map<string, { pair: [number, number]; faces: number[] }>();
      const vertFaces: number[][] = Array.from({ length: origVCount }, () => []);
      const vertEdges: Map<string, [number, number]>[] = Array.from(
        { length: origVCount },
        () => new Map()
      );

      for (let fi = 0; fi < this.faces.length; fi += 1) {
        const face = this.faces[fi];
        if (!face) continue;
        const k = face.length;
        for (let i = 0; i < k; i += 1) {
          const a = face[i] ?? 0;
          const b = face[(i + 1) % k] ?? 0;
          const [ca, cb] = canonEdge(a, b);
          const ek = edgeKey(ca, cb);
          let entry = edgeFaces.get(ek);
          if (!entry) {
            entry = { pair: [ca, cb], faces: [] };
            edgeFaces.set(ek, entry);
          }
          entry.faces.push(fi);
          vertFaces[a]?.push(fi);
          vertEdges[a]?.set(ek, [ca, cb]);
          vertEdges[b]?.set(ek, [ca, cb]);
        }
      }

      const newVerts: Vec3Tuple[] = [];
      for (let v = 0; v < origVCount; v += 1) {
        const pos = this.vertAt(v);
        if (!smooth) {
          newVerts.push(pos);
          continue;
        }
        const vEdges = vertEdges[v] ?? new Map();
        const vFaces = vertFaces[v] ?? [];
        const boundaryNeighbors: number[] = [];
        vEdges.forEach(([a, b], ek) => {
          if (edgeFaces.get(ek)?.faces.length === 1) {
            boundaryNeighbors.push(a === v ? b : a);
          }
        });

        if (boundaryNeighbors.length > 0) {
          if (boundaryNeighbors.length >= 2) {
            const p1 = this.vertAt(boundaryNeighbors[0] ?? 0);
            const p2 = this.vertAt(boundaryNeighbors[1] ?? 0);
            newVerts.push([
              (6 * pos[0] + p1[0] + p2[0]) / 8,
              (6 * pos[1] + p1[1] + p2[1]) / 8,
              (6 * pos[2] + p1[2] + p2[2]) / 8,
            ]);
          } else {
            newVerts.push(pos);
          }
          continue;
        }

        const n = vEdges.size;
        const fCount = vFaces.length;
        if (n < 3 || fCount < 1) {
          newVerts.push(pos);
          continue;
        }

        let fAvg: Vec3Tuple = [0, 0, 0];
        for (const fi of vFaces) {
          const fp = facePoints[fi];
          if (fp) fAvg = add3(fAvg, fp);
        }
        fAvg = scale3(fAvg, 1 / fCount);

        let rAvg: Vec3Tuple = [0, 0, 0];
        vEdges.forEach(([a, b]) => {
          rAvg = add3(rAvg, lerp3(this.vertAt(a), this.vertAt(b), 0.5));
        });
        rAvg = scale3(rAvg, 1 / n);

        newVerts.push([
          (fAvg[0] + 2 * rAvg[0] + (n - 3) * pos[0]) / n,
          (fAvg[1] + 2 * rAvg[1] + (n - 3) * pos[1]) / n,
          (fAvg[2] + 2 * rAvg[2] + (n - 3) * pos[2]) / n,
        ]);
      }

      const fpStart = newVerts.length;
      for (const fp of facePoints) {
        newVerts.push(fp);
      }

      const sortedEdgeEntries = Array.from(edgeFaces.entries()).sort((a, b) =>
        a[1].pair[0] !== b[1].pair[0]
          ? a[1].pair[0] - b[1].pair[0]
          : a[1].pair[1] - b[1].pair[1]
      );
      const epMap = new Map<string, number>();
      for (const [ek, entry] of sortedEdgeEntries) {
        const [a, b] = entry.pair;
        const pa = this.vertAt(a);
        const pb = this.vertAt(b);
        let ep: Vec3Tuple;
        if (smooth && entry.faces.length === 2) {
          const f0 = facePoints[entry.faces[0] ?? 0] ?? [0, 0, 0];
          const f1 = facePoints[entry.faces[1] ?? 0] ?? [0, 0, 0];
          ep = [
            (pa[0] + pb[0] + f0[0] + f1[0]) * 0.25,
            (pa[1] + pb[1] + f0[1] + f1[1]) * 0.25,
            (pa[2] + pb[2] + f0[2] + f1[2]) * 0.25,
          ];
        } else {
          ep = lerp3(pa, pb, 0.5);
        }
        epMap.set(ek, newVerts.length);
        newVerts.push(ep);
      }

      const newFaces: number[][] = [];
      for (let fi = 0; fi < this.faces.length; fi += 1) {
        const face = this.faces[fi];
        if (!face) continue;
        const k = face.length;
        const fpIdx = fpStart + fi;
        for (let i = 0; i < k; i += 1) {
          const v = face[i] ?? 0;
          const prev = face[(i + k - 1) % k] ?? 0;
          const next = face[(i + 1) % k] ?? 0;
          const eNext = epMap.get(edgeKey(v, next)) ?? 0;
          const ePrev = epMap.get(edgeKey(prev, v)) ?? 0;
          newFaces.push([v, eNext, fpIdx, ePrev]);
        }
      }

      this.vertices = newVerts;
      this.faces = newFaces;
    }
  }

  moveVertices(vertexIds: number[], delta: Vec3Tuple): void {
    const unique = Array.from(
      new Set(vertexIds.filter((v) => v >= 0 && v < this.vertices.length))
    );
    for (const vi of unique) {
      this.vertices[vi] = add3(this.vertAt(vi), delta);
    }
  }

  applyOps(ops: MeshEditOp[]): void {
    for (const raw of ops) {
      switch (raw.op) {
        case "extrude_faces": {
          const distance = typeof raw.distance === "number" ? raw.distance : 0;
          this.extrudeFaces(numArray(raw.face_ids), distance);
          break;
        }
        case "inset_faces": {
          const amount = typeof raw.amount === "number" ? raw.amount : 0.25;
          const depth = typeof raw.depth === "number" ? raw.depth : 0;
          this.insetFaces(numArray(raw.face_ids), amount, depth);
          break;
        }
        case "bevel_edges": {
          const offset = typeof raw.offset === "number" ? raw.offset : 0.1;
          this.bevelEdges(numArray(raw.edge_ids), offset);
          break;
        }
        case "subdivide": {
          const levels = typeof raw.levels === "number" ? raw.levels : 1;
          const smooth = typeof raw.smooth === "boolean" ? raw.smooth : true;
          this.subdivide(levels, smooth);
          break;
        }
        case "move_vertices": {
          const d = numArray(raw.delta);
          const delta: Vec3Tuple = [d[0] ?? 0, d[1] ?? 0, d[2] ?? 0];
          this.moveVertices(numArray(raw.vertex_ids), delta);
          break;
        }
        default:
          break;
      }
    }
  }

  triangulateToBuffers(): EvaluatedMeshData {
    const edges = this.extractEdges();
    const faceCount = this.faces.length;

    const faceNormalsVec: Vec3Tuple[] = [];
    const faceCentersArr: number[] = [];
    const faceNormalsArr: number[] = [];
    const faceVertOffsetsArr: number[] = [];
    const faceVertIndicesArr: number[] = [];
    const vertToFaces: number[][] = Array.from({ length: this.vertices.length }, () => []);

    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi] ?? [];
      const n = this.faceNormal(face);
      const c = this.faceCentroid(face);
      faceNormalsVec.push(n);
      faceNormalsArr.push(n[0], n[1], n[2]);
      faceCentersArr.push(c[0], c[1], c[2]);
      faceVertOffsetsArr.push(faceVertIndicesArr.length);
      for (const vi of face) {
        faceVertIndicesArr.push(vi);
        vertToFaces[vi]?.push(fi);
      }
    }
    faceVertOffsetsArr.push(faceVertIndicesArr.length);

    const positionsArr: number[] = [];
    const normalsArr: number[] = [];
    const uvsArr: number[] = [];
    const indicesArr: number[] = [];
    const triFaceIdsArr: number[] = [];

    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi];
      if (!face || face.length < 3) continue;
      const fn = faceNormalsVec[fi] ?? [0, 1, 0];
      const ax = Math.abs(fn[0]);
      const ay = Math.abs(fn[1]);
      const az = Math.abs(fn[2]);
      const baseVert = positionsArr.length / 3;

      for (const vi of face) {
        const p = this.vertAt(vi);
        positionsArr.push(p[0], p[1], p[2]);

        let smoothN: Vec3Tuple = [0, 0, 0];
        const inc = vertToFaces[vi] ?? [];
        for (const g of inc) {
          const gn = faceNormalsVec[g] ?? fn;
          if (dot3(fn, gn) >= AUTO_SMOOTH_COS) {
            smoothN = add3(smoothN, gn);
          }
        }
        const finalN = normalize3(smoothN, fn);
        normalsArr.push(finalN[0], finalN[1], finalN[2]);

        if (ay >= ax && ay >= az) {
          uvsArr.push(p[0], p[2]);
        } else if (ax >= ay && ax >= az) {
          uvsArr.push(p[2], p[1]);
        } else {
          uvsArr.push(p[0], p[1]);
        }
      }

      for (let i = 1; i < face.length - 1; i += 1) {
        indicesArr.push(baseVert, baseVert + i, baseVert + i + 1);
        triFaceIdsArr.push(fi);
      }
    }

    const controlVertices = new Float32Array(this.vertices.length * 3);
    for (let i = 0; i < this.vertices.length; i += 1) {
      const v = this.vertAt(i);
      controlVertices[i * 3] = v[0];
      controlVertices[i * 3 + 1] = v[1];
      controlVertices[i * 3 + 2] = v[2];
    }

    const edgeSegments = new Float32Array(edges.length * 6);
    const edgeVertexPairs = new Uint32Array(edges.length * 2);
    for (let i = 0; i < edges.length; i += 1) {
      const pair = edges[i];
      if (!pair) continue;
      const pa = this.vertAt(pair[0]);
      const pb = this.vertAt(pair[1]);
      edgeSegments[i * 6] = pa[0];
      edgeSegments[i * 6 + 1] = pa[1];
      edgeSegments[i * 6 + 2] = pa[2];
      edgeSegments[i * 6 + 3] = pb[0];
      edgeSegments[i * 6 + 4] = pb[1];
      edgeSegments[i * 6 + 5] = pb[2];
      edgeVertexPairs[i * 2] = pair[0];
      edgeVertexPairs[i * 2 + 1] = pair[1];
    }

    return {
      positions: new Float32Array(positionsArr),
      normals: new Float32Array(normalsArr),
      uvs: new Float32Array(uvsArr),
      indices: new Uint32Array(indicesArr),
      triFaceIds: new Uint32Array(triFaceIdsArr),
      controlVertices,
      edgeSegments,
      edgeVertexPairs,
      faceCenters: new Float32Array(faceCentersArr),
      faceNormals: new Float32Array(faceNormalsArr),
      faceVertOffsets: new Uint32Array(faceVertOffsetsArr),
      faceVertIndices: new Uint32Array(faceVertIndicesArr),
      vertexCount: this.vertices.length,
      edgeCount: edges.length,
      faceCount,
      triangleCount: triFaceIdsArr.length,
    };
  }
}

export function evaluateEditableMesh(
  primitive: PrimitiveSpec,
  ops: MeshEditOp[] = []
): EvaluatedMeshData {
  const mesh = EditableMeshTs.fromPrimitive(primitive);
  if (ops.length > 0) {
    mesh.applyOps(ops);
  }
  return mesh.triangulateToBuffers();
}

export function getVertexIdsForSelection(
  data: EvaluatedMeshData,
  subMode: "vertex" | "edge" | "face",
  ids: number[]
): number[] {
  const unique = new Set<number>();
  if (subMode === "vertex") {
    for (const v of ids) {
      if (v >= 0 && v < data.vertexCount) unique.add(v);
    }
  } else if (subMode === "edge") {
    for (const e of ids) {
      if (e < 0 || e >= data.edgeCount) continue;
      const a = data.edgeVertexPairs[e * 2];
      const b = data.edgeVertexPairs[e * 2 + 1];
      if (a !== undefined) unique.add(a);
      if (b !== undefined) unique.add(b);
    }
  } else {
    for (const f of ids) {
      if (f < 0 || f >= data.faceCount) continue;
      const start = data.faceVertOffsets[f] ?? 0;
      const end = data.faceVertOffsets[f + 1] ?? start;
      for (let i = start; i < end; i += 1) {
        const v = data.faceVertIndices[i];
        if (v !== undefined) unique.add(v);
      }
    }
  }
  return Array.from(unique).sort((a, b) => a - b);
}
