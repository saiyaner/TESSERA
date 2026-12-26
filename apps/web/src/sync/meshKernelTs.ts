import type { MeshEditOp, PrimitiveSpec } from "./yjsSceneBinding";

/** Cosine of 42° matching `crates/wasm-mesh-kernel/src/mesh.rs`. */
export const AUTO_SMOOTH_COS = 0.7431448;

/**
 * Tolerance for selecting the dominant box-projection axis in UV output.
 * Rust and JS trig/normal math can differ by a few ULPs on symmetric faces
 * (e.g. a torus face with |nx| == |nz|); treating near-equal dominant axes as
 * ties with a fixed priority (Y, then X, then Z) keeps UV projection identical
 * across engines. Mirrors `UV_AXIS_EPS` in `crates/wasm-mesh-kernel/src/mesh.rs`.
 */
const UV_AXIS_EPS = 1e-9;

/** Shared safety bounds matching `crates/wasm-mesh-kernel/src/mesh.rs`. */
export const MAX_SEGMENTS = 256;
export const MAX_OPS = 64;
export const MAX_VERTS = 100_000;
export const MAX_FACES = 100_000;
export const MAX_DIMENSION = 1_000_000;
export const MAX_ID_COUNT = MAX_VERTS * 4;

export class MeshKernelError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "MeshKernelError";
  }
}

function checkCounts(verts: number, faces: number): void {
  if (verts > MAX_VERTS || faces > MAX_FACES) {
    throw new MeshKernelError(
      `mesh budget exceeded: mesh requires ${verts} vertices and ${faces} faces (limits: ${MAX_VERTS} vertices, ${MAX_FACES} faces)`
    );
  }
}

function ensureRoom(
  curVerts: number,
  addVerts: number,
  curFaces: number,
  addFaces: number
): void {
  const verts = curVerts + addVerts;
  const faces = curFaces + addFaces;
  if (
    !Number.isSafeInteger(verts) ||
    !Number.isSafeInteger(faces) ||
    verts > MAX_VERTS ||
    faces > MAX_FACES
  ) {
    throw new MeshKernelError(
      `mesh budget exceeded: mesh growth exceeds limits (${MAX_VERTS} vertices, ${MAX_FACES} faces)`
    );
  }
}

function validateScalar(value: unknown, name: string): number {
  if (typeof value !== "number" || !Number.isFinite(value) || Math.abs(value) > MAX_DIMENSION) {
    throw new MeshKernelError(
      `invalid mesh op parameter: ${name} must be finite and within ±${MAX_DIMENSION}, got ${String(value)}`
    );
  }
  return value;
}

function validateIdList(raw: unknown, name: string): void {
  if (!Array.isArray(raw)) {
    throw new MeshKernelError(`invalid mesh op parameter: ${name} must be an array`);
  }
  if (raw.length > MAX_ID_COUNT) {
    throw new MeshKernelError(
      `invalid mesh op parameter: ${name} length ${raw.length} exceeds maximum ${MAX_ID_COUNT}`
    );
  }
  for (const v of raw) {
    if (
      typeof v !== "number" ||
      !Number.isFinite(v) ||
      !Number.isInteger(v) ||
      v < 0 ||
      v > 0xffffffff
    ) {
      throw new MeshKernelError(`invalid mesh op parameter: ${name} contains an invalid id`);
    }
  }
}

function validateMeshOp(raw: unknown): void {
  if (!raw || typeof raw !== "object" || typeof (raw as { op?: unknown }).op !== "string") {
    throw new MeshKernelError("invalid mesh op: missing op discriminator");
  }
  const op = raw as MeshEditOp;
  switch (op.op) {
    case "extrude_faces":
      validateIdList(op.face_ids, "face_ids");
      validateScalar(op.distance, "distance");
      break;
    case "inset_faces":
      validateIdList(op.face_ids, "face_ids");
      validateScalar(op.amount, "amount");
      if (op.depth !== undefined) validateScalar(op.depth, "depth");
      break;
    case "bevel_edges":
      validateIdList(op.edge_ids, "edge_ids");
      validateScalar(op.offset, "offset");
      break;
    case "subdivide":
      if (
        op.levels !== undefined &&
        (typeof op.levels !== "number" ||
          !Number.isInteger(op.levels) ||
          op.levels < 0 ||
          op.levels > 0xffffffff)
      ) {
        throw new MeshKernelError(
          "invalid mesh op parameter: levels must be an unsigned integer"
        );
      }
      if (op.smooth !== undefined && typeof op.smooth !== "boolean") {
        throw new MeshKernelError("invalid mesh op parameter: smooth must be a boolean");
      }
      break;
    case "move_vertices":
      validateIdList(op.vertex_ids, "vertex_ids");
      if (!Array.isArray(op.delta) || op.delta.length !== 3) {
        throw new MeshKernelError(
          "invalid mesh op parameter: delta must be a 3-element array"
        );
      }
      for (const component of op.delta) validateScalar(component, "delta");
      break;
    default:
      throw new MeshKernelError(`unsupported mesh op: ${String(op.op)}`);
  }
}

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

/**
 * Packed numeric pair-key stride. `MAX_VERTS` / `MAX_FACES` are 100_000, far
 * below this stride, so every id fits and `a * KEY_STRIDE + b` stays a safe
 * integer while preserving lexicographic `(a, b)` ordering (matching Rust's
 * packed u64 keys).
 */
const KEY_STRIDE = 1 << 20;

function edgeKey(a: number, b: number): number {
  return a <= b ? a * KEY_STRIDE + b : b * KEY_STRIDE + a;
}

function pairKey(a: number, b: number): number {
  return a * KEY_STRIDE + b;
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

function cross3(a: Vec3Tuple, b: Vec3Tuple): Vec3Tuple {
  return [
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ];
}

function orthonormalBasis(n: Vec3Tuple): [Vec3Tuple, Vec3Tuple] {
  const ax = Math.abs(n[0]);
  const ay = Math.abs(n[1]);
  const az = Math.abs(n[2]);
  let reference: Vec3Tuple;
  if (ax <= ay && ax <= az) reference = [1, 0, 0];
  else if (ay <= az) reference = [0, 1, 0];
  else reference = [0, 0, 1];
  const uAxis = normalize3(cross3(reference, n), [1, 0, 0]);
  const vAxis = normalize3(cross3(n, uAxis), [0, 1, 0]);
  return [uAxis, vAxis];
}

function normalize3(v: Vec3Tuple, fallback: Vec3Tuple): Vec3Tuple {
  const lenSq = dot3(v, v);
  if (lenSq > 1e-12 && Number.isFinite(lenSq)) {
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
    return Math.max(min, Math.min(MAX_DIMENSION, val));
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
    return Math.max(min, Math.min(MAX_SEGMENTS, Math.round(val)));
  }
  return fallback;
}

function quantizePos(p: Vec3Tuple): string {
  return `${Math.round(p[0] * 100000)},${Math.round(p[1] * 100000)},${Math.round(p[2] * 100000)}`;
}

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

/** Deterministic total order matching Rust `f64::total_cmp` for finite values. */
function compareTotal(a: number, b: number): number {
  if (a < b) return -1;
  if (a > b) return 1;
  if (Object.is(a, -0) && Object.is(b, 0)) return -1;
  if (Object.is(a, 0) && Object.is(b, -0)) return 1;
  return 0;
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
    if (!spec || typeof spec.type !== "string") {
      throw new MeshKernelError("unsupported primitive type: missing");
    }
    const p = spec.params ?? {};
    let mesh: EditableMeshTs;
    switch (spec.type) {
      case "box":
        mesh = EditableMeshTs.buildBox(
          paramNum(p, "width", 1, 0.01),
          paramNum(p, "height", 1, 0.01),
          paramNum(p, "depth", 1, 0.01),
          paramInt(p, "widthSegments", 1, 1),
          paramInt(p, "heightSegments", 1, 1),
          paramInt(p, "depthSegments", 1, 1)
        );
        break;
      case "sphere":
        mesh = EditableMeshTs.buildSphere(
          paramNum(p, "radius", 0.6, 0.01),
          paramInt(p, "widthSegments", 32, 6),
          paramInt(p, "heightSegments", 24, 4)
        );
        break;
      case "cylinder":
        mesh = EditableMeshTs.buildCylinder(
          paramNum(p, "radiusTop", 0.5, 0.001),
          paramNum(p, "radiusBottom", 0.5, 0.001),
          paramNum(p, "height", 1.2, 0.01),
          paramInt(p, "radialSegments", 32, 6)
        );
        break;
      case "cone":
        mesh = EditableMeshTs.buildCylinder(
          0,
          paramNum(p, "radius", 0.55, 0.01),
          paramNum(p, "height", 1.2, 0.01),
          paramInt(p, "radialSegments", 32, 6)
        );
        break;
      case "torus":
        mesh = EditableMeshTs.buildTorus(
          paramNum(p, "radius", 0.55, 0.01),
          paramNum(p, "tube", 0.18, 0.01),
          paramInt(p, "radialSegments", 20, 6),
          paramInt(p, "tubularSegments", 48, 8)
        );
        break;
      case "plane":
        mesh = EditableMeshTs.buildPlane(
          paramNum(p, "width", 2, 0.01),
          paramNum(p, "height", 2, 0.01),
          paramInt(p, "widthSegments", 1, 1),
          paramInt(p, "heightSegments", 1, 1)
        );
        break;
      case "capsule":
        mesh = EditableMeshTs.buildCapsule(
          paramNum(p, "radius", 0.35, 0.01),
          paramNum(p, "length", 0.8, 0.01),
          paramInt(p, "capSegments", 8, 2),
          paramInt(p, "radialSegments", 20, 6)
        );
        break;
      default:
        throw new MeshKernelError(`unsupported primitive type: ${String(spec.type)}`);
    }
    return mesh;
  }

  private static buildBox(
    width: number,
    height: number,
    depth: number,
    ws: number,
    hs: number,
    ds: number
  ): EditableMeshTs {
    const w = ws;
    const h = hs;
    const d = ds;
    const faceCount = 2 * (w * h + w * d + d * h);
    const rawSum = 2 * ((w + 1) * (d + 1) + (w + 1) * (h + 1) + (d + 1) * (h + 1));
    const vertCount = rawSum - 4 * (w + h + d) - 4;
    checkCounts(vertCount, faceCount);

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
    checkCounts((ws + 1) * (hs + 1), ws * hs);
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
    const apexTop = radiusTop <= 0.001;
    const vertCount = segs + (apexTop ? 1 : segs);
    const faceCount = segs + (apexTop ? 1 : 2);
    checkCounts(vertCount, faceCount);
    const hy = height * 0.5;
    const vertices: Vec3Tuple[] = [];
    const faces: number[][] = [];

    for (let i = 0; i < segs; i += 1) {
      const a = (i / segs) * 2 * Math.PI;
      vertices.push([radiusBottom * Math.cos(a), -hy, radiusBottom * Math.sin(a)]);
    }
    const topStart = segs;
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
    checkCounts(1 + (heightSegs - 1) * widthSegs + 1, widthSegs * heightSegs);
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
    const count = radialSegs * tubularSegs;
    checkCounts(count, count);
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
    checkCounts(1 + 2 * capSegs * radialSegs + 1, (2 * capSegs + 1) * radialSegs);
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
    const keys = new Set<number>();
    const vertexCount = this.vertices.length;
    for (const face of this.faces) {
      const k = face.length;
      if (k < 2) continue;
      for (let i = 0; i < k; i += 1) {
        const a = face[i] ?? 0;
        const b = face[(i + 1) % k] ?? 0;
        if (a !== b && a < vertexCount && b < vertexCount) {
          keys.add(edgeKey(a, b));
        }
      }
    }
    const sorted = Array.from(keys).sort((x, y) => x - y);
    const list: Array<[number, number]> = new Array(sorted.length);
    for (let i = 0; i < sorted.length; i += 1) {
      const key = sorted[i] ?? 0;
      const a = Math.floor(key / KEY_STRIDE);
      list[i] = [a, key - a * KEY_STRIDE];
    }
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
    validateScalar(distance, "distance");
    const selectedSet = new Set<number>();
    for (const i of faceIds) {
      if (Number.isInteger(i) && i >= 0 && i < this.faces.length) selectedSet.add(i);
    }
    const selected = Array.from(selectedSet).sort((a, b) => a - b);
    if (selected.length === 0) return;

    let avgNx = 0;
    let avgNy = 0;
    let avgNz = 0;
    const directed = new Set<number>();
    const cornerIds = new Map<number, number>();
    const cornerVertex: number[] = [];

    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      const n = this.faceNormal(f);
      avgNx += n[0];
      avgNy += n[1];
      avgNz += n[2];
      const k = f.length;
      for (let i = 0; i < k; i += 1) {
        const a = f[i] ?? 0;
        const b = f[(i + 1) % k] ?? 0;
        directed.add(pairKey(a, b));
        const key = pairKey(fi, a);
        if (!cornerIds.has(key)) {
          cornerIds.set(key, cornerVertex.length);
          cornerVertex.push(a);
        }
      }
    }

    // Group selected-face corners per vertex across shared selected edges.
    // Faces that touch a vertex but not along a selected edge form separate
    // runs (e.g. two non-adjacent extruded faces meeting at one corner) and
    // must receive distinct new vertices so the extruded walls stay manifold.
    const parent = cornerVertex.map((_, index) => index);
    const find = (start: number): number => {
      let x = start;
      while ((parent[x] ?? x) !== x) {
        const p = parent[x] ?? x;
        parent[x] = parent[p] ?? p;
        x = parent[x] ?? x;
      }
      return x;
    };
    const edgeFirstFace = new Map<number, number>();
    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      const k = f.length;
      for (let i = 0; i < k; i += 1) {
        const a = f[i] ?? 0;
        const b = f[(i + 1) % k] ?? 0;
        const key = edgeKey(a, b);
        const firstFi = edgeFirstFace.get(key);
        if (firstFi === undefined) {
          edgeFirstFace.set(key, fi);
          continue;
        }
        if (firstFi === fi) continue;
        for (let t = 0; t < 2; t += 1) {
          const v = t === 0 ? a : b;
          const idA = cornerIds.get(pairKey(firstFi, v));
          const idB = cornerIds.get(pairKey(fi, v));
          if (idA === undefined || idB === undefined) continue;
          const ra = find(idA);
          const rb = find(idB);
          if (ra !== rb) {
            if (ra < rb) parent[rb] = ra;
            else parent[ra] = rb;
          }
        }
      }
    }

    const boundaryEdges: Array<[number, number, number]> = [];
    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      const k = f.length;
      for (let i = 0; i < k; i += 1) {
        const a = f[i] ?? 0;
        const b = f[(i + 1) % k] ?? 0;
        if (!directed.has(pairKey(b, a))) {
          boundaryEdges.push([a, b, fi]);
        }
      }
    }

    const vertexRoots = new Map<number, Set<number>>();
    for (let id = 0; id < cornerVertex.length; id += 1) {
      const v = cornerVertex[id] ?? 0;
      const root = find(id);
      const set = vertexRoots.get(v);
      if (set) set.add(root);
      else vertexRoots.set(v, new Set([root]));
    }
    const sortedVerts = Array.from(vertexRoots.keys()).sort((a, b) => a - b);
    let newVertexCount = 0;
    for (const v of sortedVerts) {
      newVertexCount += vertexRoots.get(v)?.size ?? 0;
    }
    ensureRoom(
      this.vertices.length,
      newVertexCount,
      this.faces.length,
      boundaryEdges.length
    );

    const dir = normalize3([avgNx, avgNy, avgNz], [0, 1, 0]);
    const offsetX = dir[0] * distance;
    const offsetY = dir[1] * distance;
    const offsetZ = dir[2] * distance;
    const rootToNew = new Map<number, number>();
    for (const v of sortedVerts) {
      const roots = Array.from(vertexRoots.get(v) ?? []).sort((a, b) => a - b);
      const base = this.vertAt(v);
      for (const root of roots) {
        const newIdx = this.vertices.length;
        this.vertices.push([base[0] + offsetX, base[1] + offsetY, base[2] + offsetZ]);
        rootToNew.set(root, newIdx);
      }
    }

    const cornerNew = new Array<number>(cornerVertex.length).fill(0);
    for (let id = 0; id < cornerVertex.length; id += 1) {
      const root = find(id);
      cornerNew[id] = rootToNew.get(root) ?? 0;
    }

    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f) continue;
      for (let i = 0; i < f.length; i += 1) {
        const vi = f[i] ?? 0;
        const id = cornerIds.get(pairKey(fi, vi));
        if (id !== undefined) f[i] = cornerNew[id] ?? vi;
      }
    }

    for (const [a, b, fi] of boundaryEdges) {
      const idA = cornerIds.get(pairKey(fi, a));
      const idB = cornerIds.get(pairKey(fi, b));
      if (idA === undefined || idB === undefined) continue;
      const ma = cornerNew[idA];
      const mb = cornerNew[idB];
      if (ma !== undefined && mb !== undefined) {
        this.faces.push([a, b, mb, ma]);
      }
    }
  }

  insetFaces(faceIds: number[], amount: number, depth: number): void {
    validateScalar(amount, "amount");
    validateScalar(depth, "depth");
    const amt = clamp(amount, 0.02, 0.95);
    const selectedSet = new Set<number>();
    for (const i of faceIds) {
      if (Number.isInteger(i) && i >= 0 && i < this.faces.length) selectedSet.add(i);
    }
    const selected = Array.from(selectedSet).sort((a, b) => a - b);
    if (selected.length === 0) return;

    let addVerts = 0;
    let addFaces = 0;
    for (const fi of selected) {
      const f = this.faces[fi];
      if (!f || f.length < 3) continue;
      addVerts += f.length;
      addFaces += f.length;
    }
    ensureRoom(this.vertices.length, addVerts, this.faces.length, addFaces);

    for (const fi of selected) {
      const origFace = this.faces[fi];
      if (!origFace || origFace.length < 3) continue;
      const k = origFace.length;
      const center = this.faceCentroid(origFace);
      const normal = this.faceNormal(origFace);
      const depthX = normal[0] * depth;
      const depthY = normal[1] * depth;
      const depthZ = normal[2] * depth;

      const innerVerts: number[] = new Array(k);
      for (let i = 0; i < k; i += 1) {
        const vi = origFace[i] ?? 0;
        const v = this.vertAt(vi);
        const p: Vec3Tuple = [
          v[0] + (center[0] - v[0]) * amt + depthX,
          v[1] + (center[1] - v[1]) * amt + depthY,
          v[2] + (center[2] - v[2]) * amt + depthZ,
        ];
        innerVerts[i] = this.vertices.length;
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
    validateScalar(offset, "offset");
    const off = clamp(offset, 0.01, 0.45);
    const allEdges = this.extractEdges();
    const selectedKeySet = new Set<number>();
    for (const eid of edgeIds) {
      if (!Number.isInteger(eid)) continue;
      const e = allEdges[eid];
      if (e) selectedKeySet.add(edgeKey(e[0], e[1]));
    }
    if (selectedKeySet.size === 0) return;

    const selectedEdges = Array.from(selectedKeySet).sort((a, b) => a - b);
    const touchedSet = new Set<number>();
    for (const ek of selectedEdges) {
      const a = Math.floor(ek / KEY_STRIDE);
      const b = ek - a * KEY_STRIDE;
      touchedSet.add(a);
      touchedSet.add(b);
    }
    const touchedVerts = Array.from(touchedSet).sort((a, b) => a - b);

    const directedToFace = new Map<number, number>();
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
    const pushVertexChecked = (p: Vec3Tuple): number => {
      if (this.vertices.length >= MAX_VERTS) {
        throw new MeshKernelError(
          `mesh budget exceeded: vertex count exceeds limit of ${MAX_VERTS}`
        );
      }
      const idx = this.vertices.length;
      this.vertices.push(p);
      return idx;
    };
    const pushFaceChecked = (arr: number[][], face: number[]): void => {
      if (arr.length >= MAX_FACES) {
        throw new MeshKernelError(
          `mesh budget exceeded: face count exceeds limit of ${MAX_FACES}`
        );
      }
      arr.push(face);
    };

    const slideVerts = new Map<number, number>();
    const slideOwners: Array<[number, number]> = [];
    const getOrCreateSlide = (v: number, neighbor: number): number => {
      const k = pairKey(v, neighbor);
      const found = slideVerts.get(k);
      if (found !== undefined) return found;
      const p = lerp3(this.vertAt(v), this.vertAt(neighbor), off);
      const idx = pushVertexChecked(p);
      slideVerts.set(k, idx);
      slideOwners.push([idx, v]);
      return idx;
    };

    // Pass 1: create slide vertices along every unselected incident edge
    // of every touched vertex.
    for (const face of this.faces) {
      const k = face.length;
      if (k < 3) continue;
      for (let i = 0; i < k; i += 1) {
        const v = face[i] ?? 0;
        if (!touchedSet.has(v)) continue;
        const prev = face[(i + k - 1) % k] ?? 0;
        const next = face[(i + 1) % k] ?? 0;
        const prevSel = selectedKeySet.has(edgeKey(prev, v));
        const nextSel = selectedKeySet.has(edgeKey(v, next));
        if (!prevSel && prev !== v) getOrCreateSlide(v, prev);
        if (!nextSel && next !== v) getOrCreateSlide(v, next);
      }
    }

    // Pass 2: build updated face corner lists and record cornerMap[(fi, v)].
    const cornerMap = new Map<number, number>();
    const cornerFanSeq = new Map<number, [number, number | null]>();
    const cornerNext = new Map<number, number>();
    const fanCorners = new Map<number, number[]>();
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
        const prevSel = selectedKeySet.has(edgeKey(prev, v));
        const nextSel = selectedKeySet.has(edgeKey(v, next));

        let seqFirst: number;
        let seqSecond: number | null = null;
        const cornerKey = pairKey(fi, v);
        if (prevSel && nextSel) {
          const pv = this.vertAt(v);
          const pPrev = this.vertAt(prev);
          const pNext = this.vertAt(next);
          const p = add3(pv, scale3(add3(sub3(pPrev, pv), sub3(pNext, pv)), off));
          const idx = pushVertexChecked(p);
          cornerMap.set(cornerKey, idx);
          const list = fanCorners.get(v);
          if (list) list.push(idx);
          else fanCorners.set(v, [idx]);
          nextRing.push(idx);
          seqFirst = idx;
        } else if (prevSel) {
          const idx = getOrCreateSlide(v, next);
          cornerMap.set(cornerKey, idx);
          nextRing.push(idx);
          seqFirst = idx;
        } else if (nextSel) {
          const idx = getOrCreateSlide(v, prev);
          cornerMap.set(cornerKey, idx);
          nextRing.push(idx);
          seqFirst = idx;
        } else {
          const sPrev = prev !== v ? getOrCreateSlide(v, prev) : undefined;
          const sNext = next !== v ? getOrCreateSlide(v, next) : undefined;
          if (sPrev !== undefined && sNext !== undefined) {
            nextRing.push(sPrev);
            if (sNext !== sPrev) nextRing.push(sNext);
            cornerMap.set(cornerKey, sPrev);
            seqFirst = sPrev;
            seqSecond = sNext !== sPrev ? sNext : null;
          } else if (sPrev !== undefined) {
            nextRing.push(sPrev);
            cornerMap.set(cornerKey, sPrev);
            seqFirst = sPrev;
          } else if (sNext !== undefined) {
            nextRing.push(sNext);
            cornerMap.set(cornerKey, sNext);
            seqFirst = sNext;
          } else {
            nextRing.push(v);
            cornerMap.set(cornerKey, v);
            seqFirst = v;
          }
        }
        cornerFanSeq.set(cornerKey, [seqFirst, seqSecond]);
        cornerNext.set(cornerKey, next);
      }
      pushFaceChecked(newFaces, nextRing);
    }

    // Pass 3: emit bevel quad for each selected edge having both directed half-edge faces.
    for (const ek of selectedEdges) {
      const u = Math.floor(ek / KEY_STRIDE);
      const v = ek - u * KEY_STRIDE;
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
        pushFaceChecked(newFaces, [cVuU, cVuV, cUvV, cUvU]);
      }
    }

    // Pass 4: emit cyclic corner fan polygon at every touched vertex whose
    // offset vertices form a non-degenerate ring (>= 3 unique vertices).
    const fanVertices = new Map<number, Set<number>>();
    const addFan = (v: number, idx: number): void => {
      const set = fanVertices.get(v);
      if (set) set.add(idx);
      else fanVertices.set(v, new Set([idx]));
    };
    for (const [idx, v] of slideOwners) addFan(v, idx);
    for (const [v, list] of fanCorners) {
      for (const idx of list) addFan(v, idx);
    }

    for (const v of touchedVerts) {
      const fanSet = fanVertices.get(v);
      if (!fanSet) continue;
      const fan = Array.from(fanSet).sort((a, b) => a - b);
      if (fan.length < 3) continue;

      // Prefer the topological cyclic order of incident faces around v so the
      // fan stays watertight even when vertex edits fold local geometry
      // (geometric angle sorting can disagree with face connectivity).
      let topological: number[] | null = null;
      const incident = vertFaces.get(v);
      if (incident) {
        const incidentUnique = Array.from(new Set(incident)).sort((a, b) => a - b);
        const startFi = incidentUnique[0];
        if (startFi !== undefined) {
          const visited = new Set<number>();
          const sequence: number[] = [];
          let fi = startFi;
          let complete = true;
          for (;;) {
            if (visited.has(fi)) {
              complete = false;
              break;
            }
            visited.add(fi);
            const seq = cornerFanSeq.get(pairKey(fi, v));
            if (!seq) {
              complete = false;
              break;
            }
            sequence.push(seq[0]);
            if (seq[1] !== null) sequence.push(seq[1]);
            const nextV = cornerNext.get(pairKey(fi, v));
            if (nextV === undefined) {
              complete = false;
              break;
            }
            const nextFace = directedToFace.get(pairKey(nextV, v));
            if (nextFace === undefined) {
              complete = false;
              break;
            }
            if (nextFace === startFi) break;
            fi = nextFace;
          }
          if (complete && visited.size === incidentUnique.length) {
            const deduped: number[] = [];
            for (const idx of sequence) {
              if (deduped.length === 0 || deduped[deduped.length - 1] !== idx) {
                deduped.push(idx);
              }
            }
            if (deduped.length > 1 && deduped[0] === deduped[deduped.length - 1]) {
              deduped.pop();
            }
            // Walk order follows outgoing half-edges; reverse for consistent
            // winding against the adjacent faces/quads.
            deduped.reverse();
            if (deduped.length === fan.length) {
              const set = new Set(deduped);
              if (set.size === fan.length && fan.every((idx) => set.has(idx))) {
                topological = deduped;
              }
            }
          }
        }
      }
      if (topological) {
        pushFaceChecked(newFaces, topological);
        continue;
      }

      let avgNx = 0;
      let avgNy = 0;
      let avgNz = 0;
      if (incident) {
        for (const fi of incident) {
          const face = this.faces[fi];
          if (!face) continue;
          const fn = this.faceNormal(face);
          avgNx += fn[0];
          avgNy += fn[1];
          avgNz += fn[2];
        }
      }
      const expected = normalize3([avgNx, avgNy, avgNz], [0, 1, 0]);
      const [uAxis, vAxis] = orthonormalBasis(expected);
      const pv = this.vertAt(v);
      const items: Array<{ angle: number; distSq: number; idx: number }> = [];
      for (const idx of fan) {
        const p = this.vertAt(idx);
        const d = sub3(p, pv);
        const angle = Math.atan2(dot3(d, vAxis), dot3(d, uAxis));
        items.push({ angle, distSq: dot3(d, d), idx });
      }
      if (items.length < 3) continue;
      items.sort((a, b) => {
        const angleCmp = compareTotal(a.angle, b.angle);
        if (angleCmp !== 0) return angleCmp;
        const distCmp = compareTotal(a.distSq, b.distSq);
        if (distCmp !== 0) return distCmp;
        return a.idx - b.idx;
      });
      const ordered = items.map((item) => item.idx);
      const actual = this.faceNormal(ordered);
      if (dot3(actual, expected) < 0) ordered.reverse();
      pushFaceChecked(newFaces, ordered);
    }

    this.faces = newFaces;
    this.compactVertices();
  }

  subdivide(levels: number, smooth: boolean): void {
    const rawLevels = Number.isFinite(levels) ? Math.round(levels) : 1;
    const clampedLevels = clamp(rawLevels, 1, 3);

    for (let lvl = 0; lvl < clampedLevels; lvl += 1) {
      const origVCount = this.vertices.length;
      const origFCount = this.faces.length;
      const facePoints = this.faces.map((f) => this.faceCentroid(f));

      const edgeFaces = new Map<number, number[]>();
      const smoothEdges: number[][] | null = smooth
        ? Array.from({ length: origVCount }, () => [])
        : null;
      const vertFaces: number[][] | null = smooth
        ? Array.from({ length: origVCount }, () => [])
        : null;

      for (let fi = 0; fi < this.faces.length; fi += 1) {
        const face = this.faces[fi];
        if (!face) continue;
        const k = face.length;
        for (let i = 0; i < k; i += 1) {
          const a = face[i] ?? 0;
          const b = face[(i + 1) % k] ?? 0;
          const ek = edgeKey(a, b);
          const existing = edgeFaces.get(ek);
          if (existing) existing.push(fi);
          else edgeFaces.set(ek, [fi]);
          if (smooth) {
            vertFaces?.[a]?.push(fi);
            smoothEdges?.[a]?.push(ek);
            smoothEdges?.[b]?.push(ek);
          }
        }
      }

      const newVertCount = origVCount + origFCount + edgeFaces.size;
      let newFaceCount = 0;
      for (const face of this.faces) newFaceCount += face.length;
      if (newVertCount > MAX_VERTS || newFaceCount > MAX_FACES) {
        throw new MeshKernelError(
          `mesh budget exceeded: subdivide requires ${newVertCount} vertices and ${newFaceCount} faces (limits: ${MAX_VERTS} vertices, ${MAX_FACES} faces)`
        );
      }

      const newVerts: Vec3Tuple[] = new Array(newVertCount);
      for (let v = 0; v < origVCount; v += 1) {
        const pos = this.vertAt(v);
        if (!smooth) {
          newVerts[v] = pos;
          continue;
        }
        // Deterministic canonical edge order matching Rust BTreeSet<(u32,u32)>.
        const rawEdges = smoothEdges?.[v] ?? [];
        let sortedEdgeKeys: number[] = [];
        if (rawEdges.length > 0) {
          rawEdges.sort((a, b) => a - b);
          sortedEdgeKeys = [rawEdges[0] ?? 0];
          for (let i = 1; i < rawEdges.length; i += 1) {
            const ek = rawEdges[i] ?? 0;
            if (ek !== sortedEdgeKeys[sortedEdgeKeys.length - 1]) {
              sortedEdgeKeys.push(ek);
            }
          }
        }
        const vFaces = vertFaces?.[v] ?? [];
        const boundaryNeighbors: number[] = [];
        for (const ek of sortedEdgeKeys) {
          if (edgeFaces.get(ek)?.length === 1) {
            const a = Math.floor(ek / KEY_STRIDE);
            const b = ek - a * KEY_STRIDE;
            boundaryNeighbors.push(a === v ? b : a);
          }
        }
        boundaryNeighbors.sort((a, b) => a - b);

        if (boundaryNeighbors.length > 0) {
          if (boundaryNeighbors.length >= 2) {
            const p1 = this.vertAt(boundaryNeighbors[0] ?? 0);
            const p2 = this.vertAt(boundaryNeighbors[1] ?? 0);
            newVerts[v] = [
              (6 * pos[0] + p1[0] + p2[0]) / 8,
              (6 * pos[1] + p1[1] + p2[1]) / 8,
              (6 * pos[2] + p1[2] + p2[2]) / 8,
            ];
          } else {
            newVerts[v] = pos;
          }
          continue;
        }

        const n = sortedEdgeKeys.length;
        const fCount = vFaces.length;
        if (n < 3 || fCount < 1) {
          newVerts[v] = pos;
          continue;
        }

        let fAvgX = 0;
        let fAvgY = 0;
        let fAvgZ = 0;
        for (const fi of vFaces) {
          const fp = facePoints[fi];
          if (fp) {
            fAvgX += fp[0];
            fAvgY += fp[1];
            fAvgZ += fp[2];
          }
        }
        const invF = 1 / fCount;
        fAvgX *= invF;
        fAvgY *= invF;
        fAvgZ *= invF;

        let rAvgX = 0;
        let rAvgY = 0;
        let rAvgZ = 0;
        for (const ek of sortedEdgeKeys) {
          const a = Math.floor(ek / KEY_STRIDE);
          const b = ek - a * KEY_STRIDE;
          const pa = this.vertAt(a);
          const pb = this.vertAt(b);
          rAvgX += pa[0] + (pb[0] - pa[0]) * 0.5;
          rAvgY += pa[1] + (pb[1] - pa[1]) * 0.5;
          rAvgZ += pa[2] + (pb[2] - pa[2]) * 0.5;
        }
        const invN = 1 / n;
        rAvgX *= invN;
        rAvgY *= invN;
        rAvgZ *= invN;

        newVerts[v] = [
          (fAvgX + 2 * rAvgX + (n - 3) * pos[0]) / n,
          (fAvgY + 2 * rAvgY + (n - 3) * pos[1]) / n,
          (fAvgZ + 2 * rAvgZ + (n - 3) * pos[2]) / n,
        ];
      }

      const fpStart = origVCount;
      for (let i = 0; i < facePoints.length; i += 1) {
        const fp = facePoints[i];
        if (fp) newVerts[fpStart + i] = fp;
      }

      const sortedEdgeKeys = Array.from(edgeFaces.keys()).sort((a, b) => a - b);
      const epMap = new Map<number, number>();
      let nextVertIdx = fpStart + facePoints.length;
      for (const ek of sortedEdgeKeys) {
        const a = Math.floor(ek / KEY_STRIDE);
        const b = ek - a * KEY_STRIDE;
        const pa = this.vertAt(a);
        const pb = this.vertAt(b);
        const fs = edgeFaces.get(ek) ?? [];
        let ep: Vec3Tuple;
        if (smooth && fs.length === 2) {
          const f0 = facePoints[fs[0] ?? 0] ?? [0, 0, 0];
          const f1 = facePoints[fs[1] ?? 0] ?? [0, 0, 0];
          ep = [
            (pa[0] + pb[0] + f0[0] + f1[0]) * 0.25,
            (pa[1] + pb[1] + f0[1] + f1[1]) * 0.25,
            (pa[2] + pb[2] + f0[2] + f1[2]) * 0.25,
          ];
        } else {
          ep = lerp3(pa, pb, 0.5);
        }
        epMap.set(ek, nextVertIdx);
        newVerts[nextVertIdx] = ep;
        nextVertIdx += 1;
      }

      const newFaces: number[][] = new Array(newFaceCount);
      let faceOutIdx = 0;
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
          newFaces[faceOutIdx] = [v, eNext, fpIdx, ePrev];
          faceOutIdx += 1;
        }
      }

      this.vertices = newVerts;
      this.faces = newFaces;
    }
  }

  moveVertices(vertexIds: number[], delta: Vec3Tuple): void {
    const d: Vec3Tuple = [
      validateScalar(delta[0], "delta"),
      validateScalar(delta[1], "delta"),
      validateScalar(delta[2], "delta"),
    ];
    if (vertexIds.length > MAX_ID_COUNT) {
      throw new MeshKernelError(
        `invalid mesh op parameter: vertex_ids length ${vertexIds.length} exceeds maximum ${MAX_ID_COUNT}`
      );
    }
    const unique = Array.from(
      new Set(vertexIds.filter((v) => Number.isInteger(v) && v >= 0 && v < this.vertices.length))
    ).sort((a, b) => a - b);
    for (const vi of unique) {
      this.vertices[vi] = add3(this.vertAt(vi), d);
    }
  }

  applyOps(ops: MeshEditOp[]): void {
    if (!Array.isArray(ops)) {
      throw new MeshKernelError("failed to parse mesh ops JSON: expected an array");
    }
    if (ops.length > MAX_OPS) {
      throw new MeshKernelError(
        `too many mesh ops: ${ops.length} exceeds maximum ${MAX_OPS}`
      );
    }
    for (const raw of ops) {
      validateMeshOp(raw);
    }
    for (const raw of ops) {
      switch (raw.op) {
        case "extrude_faces": {
          const faceIds = raw.face_ids as number[];
          const distance = validateScalar(raw.distance, "distance");
          this.extrudeFaces(faceIds, distance);
          break;
        }
        case "inset_faces": {
          const faceIds = raw.face_ids as number[];
          const amount = validateScalar(raw.amount, "amount");
          const depth = raw.depth === undefined ? 0 : validateScalar(raw.depth, "depth");
          this.insetFaces(faceIds, amount, depth);
          break;
        }
        case "bevel_edges": {
          const edgeIds = raw.edge_ids as number[];
          const offset = validateScalar(raw.offset, "offset");
          this.bevelEdges(edgeIds, offset);
          break;
        }
        case "subdivide": {
          const rawLevels = raw.levels === undefined ? 1 : (raw.levels as number);
          const smooth = raw.smooth === undefined ? true : (raw.smooth as boolean);
          this.subdivide(clamp(Math.round(rawLevels), 1, 3), smooth);
          break;
        }
        case "move_vertices": {
          const vertexIds = raw.vertex_ids as number[];
          const rawDelta = raw.delta as [unknown, unknown, unknown];
          this.moveVertices(vertexIds, [
            validateScalar(rawDelta[0], "delta"),
            validateScalar(rawDelta[1], "delta"),
            validateScalar(rawDelta[2], "delta"),
          ]);
          break;
        }
        default:
          throw new MeshKernelError(`unsupported mesh op: ${String(raw.op)}`);
      }
      if (this.vertices.length > MAX_VERTS || this.faces.length > MAX_FACES) {
        throw new MeshKernelError(
          `mesh budget exceeded: mesh exceeds limits (${MAX_VERTS} vertices, ${MAX_FACES} faces)`
        );
      }
    }
  }

  triangulateToBuffers(): EvaluatedMeshData {
    const edges = this.extractEdges();
    const faceCount = this.faces.length;

    let totalFaceVerts = 0;
    let cornerTotal = 0;
    let triCount = 0;
    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi] ?? [];
      const len = face.length;
      totalFaceVerts += len;
      if (len >= 3) {
        cornerTotal += len;
        triCount += len - 2;
      }
    }

    const faceNormalsF64 = new Float64Array(faceCount * 3);
    const faceCenters = new Float32Array(faceCount * 3);
    const faceNormals = new Float32Array(faceCount * 3);
    const faceVertOffsets = new Uint32Array(faceCount + 1);
    const faceVertIndices = new Uint32Array(totalFaceVerts);
    const vertexCount = this.vertices.length;
    const vertFaceCounts = new Uint32Array(vertexCount);

    let faceVertIdx = 0;
    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi] ?? [];
      const k = face.length;
      let nx = 0;
      let ny = 1;
      let nz = 0;
      if (k >= 3) {
        nx = 0;
        ny = 0;
        nz = 0;
        for (let i = 0; i < k; i += 1) {
          const curr = this.vertAt(face[i] ?? 0);
          const next = this.vertAt(face[(i + 1) % k] ?? 0);
          nx += (curr[1] - next[1]) * (curr[2] + next[2]);
          ny += (curr[2] - next[2]) * (curr[0] + next[0]);
          nz += (curr[0] - next[0]) * (curr[1] + next[1]);
        }
        const lenSq = nx * nx + ny * ny + nz * nz;
        if (lenSq > 1e-12 && Number.isFinite(lenSq)) {
          const inv = 1 / Math.sqrt(lenSq);
          nx *= inv;
          ny *= inv;
          nz *= inv;
        } else {
          nx = 0;
          ny = 1;
          nz = 0;
        }
      }
      let cx = 0;
      let cy = 0;
      let cz = 0;
      if (k > 0) {
        for (let i = 0; i < k; i += 1) {
          const v = this.vertAt(face[i] ?? 0);
          cx += v[0];
          cy += v[1];
          cz += v[2];
        }
        const inv = 1 / k;
        cx *= inv;
        cy *= inv;
        cz *= inv;
      }
      const f3 = fi * 3;
      faceNormalsF64[f3] = nx;
      faceNormalsF64[f3 + 1] = ny;
      faceNormalsF64[f3 + 2] = nz;
      faceNormals[f3] = nx;
      faceNormals[f3 + 1] = ny;
      faceNormals[f3 + 2] = nz;
      faceCenters[f3] = cx;
      faceCenters[f3 + 1] = cy;
      faceCenters[f3 + 2] = cz;
      faceVertOffsets[fi] = faceVertIdx;
      for (let i = 0; i < k; i += 1) {
        const vi = face[i] ?? 0;
        faceVertIndices[faceVertIdx] = vi;
        faceVertIdx += 1;
        if (vi >= 0 && vi < vertexCount) {
          vertFaceCounts[vi] = (vertFaceCounts[vi] ?? 0) + 1;
        }
      }
    }
    faceVertOffsets[faceCount] = faceVertIdx;

    // CSR vertex->incident-face adjacency (replaces one JS array per vertex).
    const vertFaceOffsets = new Uint32Array(vertexCount + 1);
    let vertFaceTotal = 0;
    for (let v = 0; v < vertexCount; v += 1) {
      vertFaceOffsets[v] = vertFaceTotal;
      vertFaceTotal += vertFaceCounts[v] ?? 0;
    }
    vertFaceOffsets[vertexCount] = vertFaceTotal;
    const vertFaceData = new Uint32Array(vertFaceTotal);
    const vertFaceCursors = new Uint32Array(vertexCount);
    for (let v = 0; v < vertexCount; v += 1) {
      vertFaceCursors[v] = vertFaceOffsets[v] ?? 0;
    }
    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi] ?? [];
      for (let i = 0; i < face.length; i += 1) {
        const vi = face[i] ?? 0;
        if (vi >= 0 && vi < vertexCount) {
          const pos = vertFaceCursors[vi] ?? 0;
          vertFaceData[pos] = fi;
          vertFaceCursors[vi] = pos + 1;
        }
      }
    }

    const positions = new Float32Array(cornerTotal * 3);
    const normals = new Float32Array(cornerTotal * 3);
    const uvs = new Float32Array(cornerTotal * 2);
    const indices = new Uint32Array(triCount * 3);
    const triFaceIds = new Uint32Array(triCount);

    let cornerIdx = 0;
    let indexIdx = 0;
    let triIdx = 0;
    for (let fi = 0; fi < faceCount; fi += 1) {
      const face = this.faces[fi];
      if (!face || face.length < 3) continue;
      const f3 = fi * 3;
      const fnx = faceNormalsF64[f3] ?? 0;
      const fny = faceNormalsF64[f3 + 1] ?? 1;
      const fnz = faceNormalsF64[f3 + 2] ?? 0;
      const ax = Math.abs(fnx);
      const ay = Math.abs(fny);
      const az = Math.abs(fnz);
      const maxAxis = Math.max(ax, ay, az);
      const baseVert = cornerIdx;

      for (let ci = 0; ci < face.length; ci += 1) {
        const vi = face[ci] ?? 0;
        const p = this.vertAt(vi);
        const p3 = cornerIdx * 3;
        positions[p3] = p[0];
        positions[p3 + 1] = p[1];
        positions[p3 + 2] = p[2];

        let sx = 0;
        let sy = 0;
        let sz = 0;
        if (vi >= 0 && vi < vertexCount) {
          const start = vertFaceOffsets[vi] ?? 0;
          const end = vertFaceOffsets[vi + 1] ?? start;
          for (let gPos = start; gPos < end; gPos += 1) {
            const g = vertFaceData[gPos] ?? 0;
            const g3 = g * 3;
            const gnx = faceNormalsF64[g3] ?? fnx;
            const gny = faceNormalsF64[g3 + 1] ?? fny;
            const gnz = faceNormalsF64[g3 + 2] ?? fnz;
            if (fnx * gnx + fny * gny + fnz * gnz >= AUTO_SMOOTH_COS) {
              sx += gnx;
              sy += gny;
              sz += gnz;
            }
          }
        }
        const lenSq = sx * sx + sy * sy + sz * sz;
        let nx: number;
        let ny: number;
        let nz: number;
        if (lenSq > 1e-12 && Number.isFinite(lenSq)) {
          const inv = 1 / Math.sqrt(lenSq);
          nx = sx * inv;
          ny = sy * inv;
          nz = sz * inv;
        } else {
          nx = fnx;
          ny = fny;
          nz = fnz;
        }
        normals[p3] = nx;
        normals[p3 + 1] = ny;
        normals[p3 + 2] = nz;

        const uv2 = cornerIdx * 2;
        if (ay >= maxAxis - UV_AXIS_EPS) {
          uvs[uv2] = p[0];
          uvs[uv2 + 1] = p[2];
        } else if (ax >= maxAxis - UV_AXIS_EPS) {
          uvs[uv2] = p[2];
          uvs[uv2 + 1] = p[1];
        } else {
          uvs[uv2] = p[0];
          uvs[uv2 + 1] = p[1];
        }
        cornerIdx += 1;
      }

      for (let i = 1; i < face.length - 1; i += 1) {
        indices[indexIdx] = baseVert;
        indices[indexIdx + 1] = baseVert + i;
        indices[indexIdx + 2] = baseVert + i + 1;
        indexIdx += 3;
        triFaceIds[triIdx] = fi;
        triIdx += 1;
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
      positions,
      normals,
      uvs,
      indices,
      triFaceIds,
      controlVertices,
      edgeSegments,
      edgeVertexPairs,
      faceCenters,
      faceNormals,
      faceVertOffsets,
      faceVertIndices,
      vertexCount: this.vertices.length,
      edgeCount: edges.length,
      faceCount,
      triangleCount: triCount,
    };
  }
}

export function evaluateEditableMesh(
  primitive: PrimitiveSpec,
  ops: MeshEditOp[] = []
): EvaluatedMeshData {
  const mesh = EditableMeshTs.fromPrimitive(primitive);
  mesh.applyOps(ops);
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
