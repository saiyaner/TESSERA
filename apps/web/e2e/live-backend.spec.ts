import crypto from "node:crypto";
import * as Y from "yjs";
import {
  expect,
  test,
  type APIRequestContext,
  type APIResponse,
  type Page,
} from "@playwright/test";

/**
 * Live full-stack backend E2E suite (AC-01..AC-10).
 *
 * Requires a running TESSERA stack:
 * - PostgreSQL migrated through 0015
 * - Redis (pub/sub, rate limits, tickets, password-reset tokens)
 * - S3 / MinIO raw + artifact + WORM buckets
 * - sync-server on 127.0.0.1:8080 with CORS allowing http://127.0.0.1:4173
 * - asset-worker consuming the processing job queue (AC-04)
 *
 * Enable with `E2E_LIVE_BACKEND=1`; override API/WS origins via
 * `E2E_API_BASE_URL` / `E2E_WS_BASE_URL` when needed.
 */

const LIVE_ENABLED = process.env.E2E_LIVE_BACKEND === "1";
const API_BASE = (
  process.env.E2E_API_BASE_URL ??
  process.env.VITE_API_BASE_URL ??
  "http://127.0.0.1:8080/api/v1"
).replace(/\/+$/, "");
const API_ORIGIN = new URL(API_BASE).origin;
const WS_BASE = (
  process.env.E2E_WS_BASE_URL ??
  process.env.VITE_WS_BASE_URL ??
  "ws://127.0.0.1:8080/ws/v1"
).replace(/\/+$/, "");
const WEB_ORIGIN = (process.env.E2E_WEB_ORIGIN ?? "http://127.0.0.1:4173").replace(
  /\/+$/,
  ""
);
const DEFAULT_PASSWORD = "TesseraStudio!2026";

interface RegisterResponse {
  access_token: string;
  mfa_required: boolean;
  mfa_verified: boolean;
  user: { id: string; email: string; display_name: string };
}

interface LoginResponse extends RegisterResponse {
  user: { id: string; email: string; display_name: string; totp_enabled: boolean };
}

interface OrganizationRow {
  id: string;
  name: string;
  storage_used_bytes: number;
  storage_quota_bytes: number;
}

interface SceneRow {
  id: string;
  workspace_id: string;
  name: string;
}

interface BranchRow {
  id: string;
  scene_id: string;
  name: string;
  is_main: boolean;
  head_snapshot_id: string | null;
  active_asset_version_id: string | null;
  is_release_locked: boolean;
}

interface SnapshotRow {
  branch_id: string;
  head_snapshot_id: string | null;
  branch_sequence: number;
  state_update_b64: string;
  active_locks: Array<{
    node_uuid_path: string;
    holder_user_id: string;
    holder_session_id: string;
    fencing_token: number;
  }>;
}

interface AssetVersionRow {
  id: string;
  branch_id: string;
  version_number: number;
  sha256_hash: string;
  actual_size_bytes: number;
  validation_status: string;
  processing_status: string;
  budget_status: string;
}

interface ReleaseGateRow {
  branch_id: string;
  all_passed: boolean;
  passed_count: number;
  total_gates: number;
  checks: Array<{ gate_number: number; gate_key: string; passed: boolean; detail: string }>;
}

interface GuestLinkCreated {
  raw_token: string;
  link: {
    id: string;
    branch_id: string;
    max_views: number;
    view_count: number;
    revoked_at: string | null;
  };
}

interface RegisteredUser {
  email: string;
  password: string;
  displayName: string;
  orgName: string;
  accessToken: string;
  userId: string;
  orgId: string;
  sceneId: string;
  branchId: string;
}

interface TotpEnrollment {
  secret: Buffer;
}

let emailCounter = 0;

function uniqueEmail(prefix: string): string {
  emailCounter += 1;
  return `e2e+${prefix}-${Date.now()}-${process.pid}-${emailCounter}@tessera.test`;
}

function authHeaders(token: string): { Authorization: string } {
  return { Authorization: `Bearer ${token}` };
}

async function readOk(res: APIResponse, label: string): Promise<string> {
  const text = await res.text();
  expect(res.ok(), `${label} failed (${res.status()}): ${text}`).toBeTruthy();
  return text;
}

async function registerUser(
  request: APIRequestContext,
  prefix: string,
  overrides: Partial<{ email: string; password: string; displayName: string; orgName: string }> = {}
): Promise<RegisteredUser> {
  const email = overrides.email ?? uniqueEmail(prefix);
  const password = overrides.password ?? DEFAULT_PASSWORD;
  const displayName = overrides.displayName ?? `E2E ${prefix}`;
  const orgName = overrides.orgName ?? `E2E Studio ${prefix} ${Date.now()}`;

  const registerText = await readOk(
    await request.post(`${API_BASE}/auth/register`, {
      data: {
        display_name: displayName,
        email,
        password,
        org_name: orgName,
        enable_mfa: false,
      },
    }),
    "register"
  );
  const registerBody = JSON.parse(registerText) as RegisterResponse;
  const headers = authHeaders(registerBody.access_token);

  const [orgsText, scenesText] = await Promise.all([
    readOk(await request.get(`${API_BASE}/organizations`, { headers }), "list organizations"),
    readOk(await request.get(`${API_BASE}/scenes`, { headers }), "list scenes"),
  ]);
  const orgs = JSON.parse(orgsText) as OrganizationRow[];
  const scenes = JSON.parse(scenesText) as SceneRow[];
  expect(orgs.length).toBeGreaterThan(0);
  expect(scenes.length).toBeGreaterThan(0);
  const org = orgs[0];
  const scene = scenes[0];
  if (!org || !scene) throw new Error("registration did not provision org/scene");

  const branchesText = await readOk(
    await request.get(`${API_BASE}/scenes/${scene.id}/branches`, { headers }),
    "list scene branches"
  );
  const branches = JSON.parse(branchesText) as BranchRow[];
  const main = branches.find((b) => b.is_main) ?? branches[0];
  if (!main) throw new Error("registration did not provision main branch");

  return {
    email,
    password,
    displayName,
    orgName,
    accessToken: registerBody.access_token,
    userId: registerBody.user.id,
    orgId: org.id,
    sceneId: scene.id,
    branchId: main.id,
  };
}

function base32Decode(input: string): Buffer {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const clean = input.replace(/=+$/g, "").replace(/\s+/g, "").toUpperCase();
  let bits = 0;
  let value = 0;
  const out: number[] = [];
  for (const ch of clean) {
    const idx = alphabet.indexOf(ch);
    if (idx < 0) continue;
    value = (value << 5) | idx;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      out.push((value >>> bits) & 0xff);
    }
  }
  return Buffer.from(out);
}

function parseTotpSecret(otpauthUri: string): Buffer {
  const url = new URL(otpauthUri);
  const secret = url.searchParams.get("secret");
  if (!secret) throw new Error(`otpauth URI missing secret: ${otpauthUri}`);
  return base32Decode(secret);
}

function totpCode(secret: Buffer, unixSeconds: number): string {
  const counter = Math.floor(unixSeconds / 30);
  const counterBuf = Buffer.alloc(8);
  counterBuf.writeBigUInt64BE(BigInt(counter));
  const digest = crypto.createHmac("sha1", secret).update(counterBuf).digest();
  const offset = (digest[digest.length - 1] ?? 0) & 0x0f;
  const binCode =
    (((digest[offset] ?? 0) & 0x7f) << 24) |
    ((digest[offset + 1] ?? 0) << 16) |
    ((digest[offset + 2] ?? 0) << 8) |
    (digest[offset + 3] ?? 0);
  return String(binCode % 1_000_000).padStart(6, "0");
}

function currentTotpCode(secret: Buffer, offsetSeconds = 0): string {
  return totpCode(secret, Math.floor(Date.now() / 1000) + offsetSeconds);
}

async function enrollAndVerifyMfa(
  request: APIRequestContext,
  accessToken: string
): Promise<TotpEnrollment> {
  const enroll = await request.post(`${API_BASE}/auth/mfa/enroll`, {
    headers: authHeaders(accessToken),
  });
  const enrollBody = JSON.parse(await readOk(enroll, "mfa enroll")) as { otpauth_uri: string };
  const secret = parseTotpSecret(enrollBody.otpauth_uri);
  const verify = await request.post(`${API_BASE}/auth/mfa/verify`, {
    headers: authHeaders(accessToken),
    data: { totp_code: currentTotpCode(secret) },
  });
  await readOk(verify, "mfa verify");
  return { secret };
}

async function waitForNextTotpStep(): Promise<void> {
  const now = Date.now();
  const stepMs = 30_000;
  const nextBoundary = (Math.floor(now / stepMs) + 1) * stepMs + 750;
  await new Promise((resolve) => setTimeout(resolve, Math.max(0, nextBoundary - now)));
}

function buildTinyGlb(): Uint8Array {
  const verts = new Float32Array([0, 0, 0, 1.4, 0, 0, 0.7, 1.1, 0]);
  const indices = new Uint16Array([0, 1, 2, 0]);
  const binLen = verts.byteLength + indices.byteLength;
  const bin = new Uint8Array(binLen);
  bin.set(new Uint8Array(verts.buffer), 0);
  bin.set(new Uint8Array(indices.buffer), verts.byteLength);

  const jsonObj = {
    asset: { version: "2.0", generator: "tessera-e2e-live" },
    scene: 0,
    scenes: [{ nodes: [0] }],
    nodes: [{ name: "e2e_panel", mesh: 0 }],
    buffers: [{ byteLength: bin.byteLength }],
    bufferViews: [
      { buffer: 0, byteOffset: 0, byteLength: verts.byteLength, target: 34962 },
      { buffer: 0, byteOffset: verts.byteLength, byteLength: indices.byteLength, target: 34963 },
    ],
    accessors: [
      { bufferView: 0, componentType: 5126, count: 3, type: "VEC3", min: [0, 0, 0], max: [1.4, 1.1, 0] },
      { bufferView: 1, componentType: 5123, count: 3, type: "SCALAR" },
    ],
    meshes: [{ primitives: [{ attributes: { POSITION: 0 }, indices: 1 }] }],
  };

  const rawJson = Buffer.from(JSON.stringify(jsonObj), "utf8");
  const jsonPad = (4 - (rawJson.byteLength % 4)) % 4;
  const jsonChunk = Buffer.alloc(rawJson.byteLength + jsonPad, 0x20);
  rawJson.copy(jsonChunk);

  const binPad = (4 - (binLen % 4)) % 4;
  const binChunk = Buffer.alloc(binLen + binPad);
  binChunk.set(bin);

  const totalLen = 12 + 8 + jsonChunk.byteLength + 8 + binChunk.byteLength;
  const glb = Buffer.alloc(totalLen);
  glb.writeUInt32LE(0x46546c67, 0);
  glb.writeUInt32LE(2, 4);
  glb.writeUInt32LE(totalLen, 8);
  glb.writeUInt32LE(jsonChunk.byteLength, 12);
  glb.writeUInt32LE(0x4e4f534a, 16);
  jsonChunk.copy(glb, 20);
  const binOffset = 20 + jsonChunk.byteLength;
  glb.writeUInt32LE(binChunk.byteLength, binOffset);
  glb.writeUInt32LE(0x004e4942, binOffset + 4);
  binChunk.copy(glb, binOffset + 8);
  return new Uint8Array(glb.buffer, glb.byteOffset, glb.byteLength);
}

async function uploadTinyGlb(
  request: APIRequestContext,
  accessToken: string,
  branchId: string,
  options: { corruptChecksum?: boolean } = {}
): Promise<AssetVersionRow | null> {
  const bytes = buildTinyGlb();
  const realSha = crypto.createHash("sha256").update(bytes).digest("hex");
  const declaredSha = options.corruptChecksum ? "0".repeat(64) : realSha;

  const initText = await readOk(
    await request.post(`${API_BASE}/branches/${branchId}/uploads/initiate`, {
      headers: authHeaders(accessToken),
      data: {
        original_filename: "e2e-demo.glb",
        expected_size_bytes: bytes.byteLength,
        expected_sha256: declaredSha,
        part_size_bytes: 5 * 1024 * 1024,
      },
    }),
    "initiate upload"
  );
  const init = JSON.parse(initText) as {
    session_id: string;
    parts: Array<{ part_number: number; put_url: string }>;
  };
  const firstPart = init.parts[0];
  if (!firstPart) throw new Error("initiate upload returned no parts");
  const putUrl = /^https?:\/\//i.test(firstPart.put_url)
    ? firstPart.put_url
    : `${API_ORIGIN}${firstPart.put_url.startsWith("/") ? "" : "/"}${firstPart.put_url}`;

  const putRes = await request.put(putUrl, {
    headers: { "Content-Type": "application/octet-stream" },
    data: Buffer.from(bytes),
  });
  await readOk(putRes, "presigned part PUT");
  const etagRaw = putRes.headers()["etag"];
  if (!etagRaw) throw new Error("presigned PUT response missing ETag header");
  const etag = etagRaw.replace(/^"+|"+$/g, "").trim();

  const completeRes = await request.post(`${API_BASE}/uploads/${init.session_id}/complete`, {
    headers: authHeaders(accessToken),
    data: { parts: [{ part_number: firstPart.part_number, etag }] },
  });
  if (options.corruptChecksum) {
    expect(completeRes.ok()).toBeFalsy();
    expect(completeRes.status()).toBe(422);
    const errBody = (await completeRes.json()) as { code?: string };
    expect(errBody.code).toBe("ERR_UPLOAD_CHECKSUM_MISMATCH");
    return null;
  }
  const completeText = await readOk(completeRes, "complete upload");
  const asset = JSON.parse(completeText) as AssetVersionRow;
  expect(asset.sha256_hash).toBe(realSha);
  expect(asset.actual_size_bytes).toBe(bytes.byteLength);
  return asset;
}

async function setActiveAsset(
  request: APIRequestContext,
  accessToken: string,
  branchId: string,
  assetVersionId: string
): Promise<void> {
  await readOk(
    await request.patch(`${API_BASE}/branches/${branchId}/active-asset`, {
      headers: authHeaders(accessToken),
      data: { asset_version_id: assetVersionId },
    }),
    "set active asset"
  );
}

async function createGuestLink(
  request: APIRequestContext,
  accessToken: string,
  branchId: string,
  options: { maxViews: number; label: string; allowCommenting?: boolean }
): Promise<GuestLinkCreated> {
  const text = await readOk(
    await request.post(`${API_BASE}/branches/${branchId}/guest-links`, {
      headers: authHeaders(accessToken),
      data: {
        label: options.label,
        watermark_text: "CONFIDENTIAL E2E",
        allow_commenting: options.allowCommenting ?? true,
        max_views: options.maxViews,
        ttl_hours: 24,
      },
    }),
    "create guest link"
  );
  return JSON.parse(text) as GuestLinkCreated;
}

async function getReleaseGate(
  request: APIRequestContext,
  accessToken: string,
  branchId: string
): Promise<ReleaseGateRow> {
  const text = await readOk(
    await request.get(`${API_BASE}/branches/${branchId}/release-gate`, {
      headers: authHeaders(accessToken),
    }),
    "get release gate"
  );
  return JSON.parse(text) as ReleaseGateRow;
}

async function issueWsTicket(
  request: APIRequestContext,
  accessToken: string,
  branchId: string
): Promise<string> {
  const text = await readOk(
    await request.post(`${API_BASE}/ws-tickets`, {
      headers: authHeaders(accessToken),
      data: { branch_id: branchId },
    }),
    "issue ws ticket"
  );
  return (JSON.parse(text) as { ticket: string }).ticket;
}

async function wsControlFrame(
  page: Page,
  branchId: string,
  ticket: string,
  messageType: 101 | 102 | 103,
  payload: Record<string, unknown>
): Promise<{ accepted: boolean; fencing_token?: number; error_code?: string | null }> {
  return page.evaluate(
    async ({ baseUrl, ticketValue, type, body }) => {
      const msgId = 7n;
      const encoded = new TextEncoder().encode(JSON.stringify(body));
      const buffer = new ArrayBuffer(34 + encoded.length);
      const view = new DataView(buffer);
      view.setUint16(0, 0x5453, false);
      view.setUint8(2, 1);
      view.setUint8(3, 1 | 4);
      view.setUint16(4, type, false);
      view.setUint32(6, encoded.length, false);
      view.setBigUint64(10, msgId, false);
      view.setBigUint64(18, 0n, false);
      view.setBigUint64(26, 0n, false);
      new Uint8Array(buffer).set(encoded, 34);

      const ws = new WebSocket(`${baseUrl}?ticket=${encodeURIComponent(ticketValue)}`);
      ws.binaryType = "arraybuffer";
      return await new Promise<{
        accepted: boolean;
        fencing_token?: number;
        error_code?: string | null;
      }>((resolve, reject) => {
        const timer = window.setTimeout(() => {
          ws.close();
          reject(new Error("Timed out waiting for FrameAck"));
        }, 10_000);
        ws.onopen = () => ws.send(buffer);
        ws.onerror = () => {
          window.clearTimeout(timer);
          reject(new Error("WebSocket error while sending control frame"));
        };
        ws.onmessage = (event: MessageEvent) => {
          if (!(event.data instanceof ArrayBuffer)) return;
          const dv = new DataView(event.data);
          if (dv.byteLength < 34) return;
          if (dv.getUint16(4, false) !== 104) return;
          const len = dv.getUint32(6, false);
          const ack = JSON.parse(
            new TextDecoder().decode(new Uint8Array(event.data, 34, len))
          ) as {
            acked_message_id: number | string;
            accepted: boolean;
            fencing_token?: number;
            error_code?: string | null;
          };
          if (String(ack.acked_message_id) !== String(msgId)) return;
          window.clearTimeout(timer);
          ws.close();
          resolve({
            accepted: ack.accepted,
            fencing_token: ack.fencing_token,
            error_code: ack.error_code,
          });
        };
      });
    },
    { baseUrl: `${WS_BASE}/branches/${branchId}`, ticketValue: ticket, type: messageType, body: payload }
  );
}

function outliner(page: Page) {
  return page.locator("aside").filter({ hasText: /Outliner/i }).first();
}

function inspector(page: Page) {
  return page.locator("aside").filter({ hasText: /Environment/i }).first();
}

async function openGuestReview(
  page: Page,
  token: string
): Promise<{ status: number } | null> {
  const path = `/api/v1/guest-reviews/${token}`;
  const waitForRedeem = () =>
    page
      .waitForResponse(
        (r) => r.url().endsWith(path) && r.request().method() === "GET",
        { timeout: 10_000 }
      )
      .catch(() => null);

  let pending = waitForRedeem();
  await page.goto(`/guest/${encodeURIComponent(token)}`);
  let res = await pending;
  if (!res) {
    // Fallback for builds whose router only exposes the query-token guest route.
    pending = waitForRedeem();
    await page.goto(`/guest-preview?token=${encodeURIComponent(token)}`);
    res = await pending;
  }
  return res ? { status: res.status() } : null;
}

async function addPrimitiveViaQuickAdd(page: Page, label: string): Promise<void> {
  await page.getByRole("button", { name: /Quick Add/i }).click();
  await page.getByRole("button", { name: new RegExp(`^(Add )?${label}$`, "i") }).click();
}

test.describe("Live backend E2E (E2E_LIVE_BACKEND=1)", () => {
  test.skip(
    !LIVE_ENABLED,
    "Set E2E_LIVE_BACKEND=1 and start PostgreSQL + Redis + S3 + sync-server + asset-worker"
  );

  test("AC-01/02/03/06 — real auth + TOTP MFA, password reset API, tenant RLS isolation, WS lock fencing, audit chain & guest API 410", async ({
    request,
    page,
  }) => {
    const a = await registerUser(request, "tenant-a");
    const b = await registerUser(request, "tenant-b");

    // AC-03: PostgreSQL FORCE RLS tenant isolation
    const orgsA = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/organizations`, { headers: authHeaders(a.accessToken) }),
        "list orgs A"
      )
    ) as OrganizationRow[];
    const orgsB = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/organizations`, { headers: authHeaders(b.accessToken) }),
        "list orgs B"
      )
    ) as OrganizationRow[];
    expect(orgsA.map((o) => o.id)).toEqual([a.orgId]);
    expect(orgsB.map((o) => o.id)).toEqual([b.orgId]);
    expect(a.orgId).not.toBe(b.orgId);

    const scenesB = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/scenes`, { headers: authHeaders(b.accessToken) }),
        "list scenes B"
      )
    ) as SceneRow[];
    expect(scenesB.some((s) => s.id === a.sceneId)).toBe(false);

    const crossBranches = await request.get(`${API_BASE}/scenes/${a.sceneId}/branches`, {
      headers: authHeaders(b.accessToken),
    });
    if (crossBranches.ok()) {
      const rows = (await crossBranches.json()) as BranchRow[];
      expect(rows.some((row) => row.id === a.branchId)).toBe(false);
    } else {
      expect(crossBranches.status()).toBeGreaterThanOrEqual(400);
    }
    const crossSnapshot = await request.get(`${API_BASE}/branches/${a.branchId}/snapshot`, {
      headers: authHeaders(b.accessToken),
    });
    expect(crossSnapshot.ok()).toBe(false);

    // AC-06: real auth — wrong password rejected, mandatory MFA enrollment, TOTP single-use login
    const badPassword = await request.post(`${API_BASE}/auth/login`, {
      data: { email: a.email, password: "WrongPassword!2026", totp_code: null },
    });
    expect(badPassword.status()).toBe(401);

    const preMfa = await request.post(`${API_BASE}/auth/login`, {
      data: { email: a.email, password: a.password, totp_code: null },
    });
    expect(preMfa.status()).toBe(403);
    expect(((await preMfa.json()) as { code: string }).code).toBe(
      "ERR_MFA_ENROLLMENT_REQUIRED"
    );

    const mfa = await enrollAndVerifyMfa(request, a.accessToken);

    const badTotp = await request.post(`${API_BASE}/auth/login`, {
      data: { email: a.email, password: a.password, totp_code: "000000" },
    });
    expect(badTotp.status()).toBe(403);

    const loginRes = await request.post(`${API_BASE}/auth/login`, {
      data: {
        email: a.email,
        password: a.password,
        totp_code: currentTotpCode(mfa.secret, 30),
      },
    });
    const loginText = await readOk(loginRes, "login with TOTP");
    const loginBody = JSON.parse(loginText) as LoginResponse;
    expect(loginBody.mfa_verified).toBe(true);

    const sessions = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/auth/sessions`, {
          headers: authHeaders(loginBody.access_token),
        }),
        "list sessions"
      )
    ) as { count: number; sessions: Array<{ session_id: string }> };
    expect(sessions.count).toBeGreaterThanOrEqual(1);

    // AC-06: password reset request is generic anti-enumeration; bad tokens rejected by verify/complete
    const resetKnown = await request.post(`${API_BASE}/auth/password-reset/request`, {
      data: { email: a.email },
    });
    const resetUnknown = await request.post(`${API_BASE}/auth/password-reset/request`, {
      data: { email: uniqueEmail("missing") },
    });
    const resetKnownText = await readOk(resetKnown, "password reset request known");
    const resetUnknownText = await readOk(resetUnknown, "password reset request unknown");
    expect(resetKnownText).toBe(resetUnknownText);

    const resetVerifyBad = await request.post(`${API_BASE}/auth/password-reset/verify`, {
      data: { token: "invalid-reset-token-123456" },
    });
    expect(resetVerifyBad.status()).toBe(401);
    const resetCompleteBad = await request.post(`${API_BASE}/auth/password-reset/complete`, {
      data: { token: "invalid-reset-token-123456", new_password: "NewTesseraPassword!2026" },
    });
    expect(resetCompleteBad.status()).toBe(401);

    // AC-06 + P1-33: guest link active redeem then revoked redeem -> real HTTP 410 Gone
    const link = await createGuestLink(request, a.accessToken, a.branchId, {
      label: "E2E revoked link",
      maxViews: 5,
    });
    const redeemActive = await request.get(
      `${API_BASE}/guest-reviews/${encodeURIComponent(link.raw_token)}`
    );
    expect(redeemActive.status()).toBe(200);
    const redeemBody = (await redeemActive.json()) as {
      allow_commenting: boolean;
      asset_download_url: string;
      remaining_views: number;
    };
    expect(redeemBody.remaining_views).toBe(4);

    const revokeRes = await request.delete(`${API_BASE}/guest-links/${link.link.id}`, {
      headers: authHeaders(loginBody.access_token),
    });
    await readOk(revokeRes, "revoke guest link");
    const redeemRevoked = await request.get(
      `${API_BASE}/guest-reviews/${encodeURIComponent(link.raw_token)}`
    );
    expect(redeemRevoked.status()).toBe(410);
    const goneBody = (await redeemRevoked.json()) as { code?: string };
    expect(goneBody.code).toBe("ERR_GUEST_LINK_INVALID_OR_EXHAUSTED");

    // AC-02: audit hash chain verification over real events (guest link create + revoke)
    const auditText = await readOk(
      await request.get(`${API_BASE}/audit-logs/verify`, {
        headers: authHeaders(loginBody.access_token),
      }),
      "verify audit chain"
    );
    const audit = JSON.parse(auditText) as {
      contiguous: boolean;
      hash_chain_valid: boolean;
      worm_anchor_verified: boolean;
      verified_events: number;
      head_chain_sequence: number;
    };
    expect(audit.contiguous).toBe(true);
    expect(audit.hash_chain_valid).toBe(true);
    expect(audit.worm_anchor_verified).toBe(true);
    expect(audit.verified_events).toBeGreaterThanOrEqual(2);
    expect(audit.head_chain_sequence).toBeGreaterThanOrEqual(2);

    // AC-01: exact-match monotonic fencing token WS lock; forged/stale renew rejected
    await page.goto(`${WEB_ORIGIN}/login`);
    const nodePath = `root/e2e_lock_${Date.now()}`;
    const acquireRequestId = crypto.randomUUID();
    const lock = await wsControlFrame(
      page,
      a.branchId,
      await issueWsTicket(request, loginBody.access_token, a.branchId),
      101,
      {
        branch_id: a.branchId,
        node_uuid_path: nodePath,
        acquire_request_id: acquireRequestId,
      }
    );
    expect(lock.accepted).toBe(true);
    const fencingToken = lock.fencing_token ?? 0;
    expect(fencingToken).toBeGreaterThan(0);

    const snapshot = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/branches/${a.branchId}/snapshot`, {
          headers: authHeaders(loginBody.access_token),
        }),
        "snapshot with lock"
      )
    ) as SnapshotRow;
    expect(
      snapshot.active_locks.some(
        (active) =>
          active.node_uuid_path === nodePath && active.fencing_token === fencingToken
      )
    ).toBe(true);

    const forgedRenew = await wsControlFrame(
      page,
      a.branchId,
      await issueWsTicket(request, loginBody.access_token, a.branchId),
      102,
      {
        branch_id: a.branchId,
        node_uuid_path: nodePath,
        fencing_token: fencingToken + 999,
      }
    );
    expect(forgedRenew.accepted).toBe(false);
    expect(forgedRenew.error_code).toBe("ERR_STALE_FENCING_TOKEN");

    const staleRenew = await wsControlFrame(
      page,
      a.branchId,
      await issueWsTicket(request, loginBody.access_token, a.branchId),
      102,
      {
        branch_id: a.branchId,
        node_uuid_path: nodePath,
        fencing_token: Math.max(0, fencingToken - 1),
      }
    );
    expect(staleRenew.accepted).toBe(false);
    expect(staleRenew.error_code).toBe("ERR_STALE_FENCING_TOKEN");

    const validRenew = await wsControlFrame(
      page,
      a.branchId,
      await issueWsTicket(request, loginBody.access_token, a.branchId),
      102,
      {
        branch_id: a.branchId,
        node_uuid_path: nodePath,
        fencing_token: fencingToken,
      }
    );
    expect(validRenew.accepted).toBe(true);
    expect(validRenew.fencing_token).toBe(fencingToken);

    const release = await wsControlFrame(
      page,
      a.branchId,
      await issueWsTicket(request, loginBody.access_token, a.branchId),
      103,
      {
        branch_id: a.branchId,
        node_uuid_path: nodePath,
        fencing_token: fencingToken,
      }
    );
    expect(release.accepted).toBe(true);
  });

  test("AC-04/05/07/09 — multipart upload + worker pipeline, blocker resolution, 3-way merge, bounded override, 6-gate atomic release lock", async ({
    request,
  }) => {
    test.setTimeout(180_000);
    const a = await registerUser(request, "release-flow");
    const mfa = await enrollAndVerifyMfa(request, a.accessToken);

    // AC-09 negative: declared SHA-256 mismatch rejected and never commits asset
    await uploadTinyGlb(request, a.accessToken, a.branchId, { corruptChecksum: true });

    // AC-09 positive: real presigned multipart upload with streaming SHA-256 verification
    const asset = await uploadTinyGlb(request, a.accessToken, a.branchId);
    if (!asset) throw new Error("valid asset upload unexpectedly failed");
    expect(asset.version_number).toBeGreaterThanOrEqual(1);
    expect(asset.validation_status).toBe("PENDING");

    const orgsAfterUpload = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/organizations`, { headers: authHeaders(a.accessToken) }),
        "list orgs after upload"
      )
    ) as OrganizationRow[];
    expect((orgsAfterUpload[0]?.storage_used_bytes ?? 0)).toBeGreaterThanOrEqual(
      asset.actual_size_bytes
    );

    // AC-04: asset-worker leases and processes all 5 jobs -> gates 1/2/3 pass + auto-promotes active asset
    await expect
      .poll(
        async () => {
          const gate = await getReleaseGate(request, a.accessToken, a.branchId);
          const g1 = gate.checks.find((c) => c.gate_number === 1)?.passed ?? false;
          const g2 = gate.checks.find((c) => c.gate_number === 2)?.passed ?? false;
          const g3 = gate.checks.find((c) => c.gate_number === 3)?.passed ?? false;
          return `${g1}:${g2}:${g3}`;
        },
        { timeout: 90_000, intervals: [1000, 2000, 3000] }
      )
      .toBe("true:true:true");

    const branchesAfterWorker = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/scenes/${a.sceneId}/branches`, {
          headers: authHeaders(a.accessToken),
        }),
        "branches after worker"
      )
    ) as BranchRow[];
    const mainAfterWorker = branchesAfterWorker.find((b) => b.id === a.branchId);
    expect(mainAfterWorker?.active_asset_version_id).toBe(asset.id);

    // Gate 4: open BLOCKER blocks release, resolving clears it
    const annotationText = await readOk(
      await request.post(`${API_BASE}/branches/${a.branchId}/annotations`, {
        headers: authHeaders(a.accessToken),
        data: {
          asset_version_id: asset.id,
          position: { x: 0.4, y: 0.5, z: 0.6 },
          normal: { x: 0, y: 1, z: 0 },
          camera_position: { x: 2.8, y: 1.8, z: 3.0 },
          camera_target: { x: 0.4, y: 0.5, z: 0.6 },
          title: "E2E blocker pin",
          body: "Must be resolved before release",
          severity: "BLOCKER",
        },
      }),
      "create blocker annotation"
    );
    const annotation = JSON.parse(annotationText) as { id: string };
    let gate = await getReleaseGate(request, a.accessToken, a.branchId);
    expect(gate.checks.find((c) => c.gate_number === 4)?.passed).toBe(false);

    await readOk(
      await request.patch(`${API_BASE}/annotations/${annotation.id}`, {
        headers: authHeaders(a.accessToken),
        data: { status: "RESOLVED", title: null, body: null, severity: null },
      }),
      "resolve blocker annotation"
    );
    gate = await getReleaseGate(request, a.accessToken, a.branchId);
    expect(gate.checks.find((c) => c.gate_number === 4)?.passed).toBe(true);

    // AC-07: fork + 3-way semantic merge request, Gate 6 blocked until MR merged
    const forkText = await readOk(
      await request.post(`${API_BASE}/scenes/${a.sceneId}/branches`, {
        headers: authHeaders(a.accessToken),
        data: { name: `e2e-fork-${Date.now()}`, parent_branch_id: a.branchId },
      }),
      "fork branch"
    );
    const fork = JSON.parse(forkText) as BranchRow;
    expect(fork.id).not.toBe(a.branchId);

    const mrText = await readOk(
      await request.post(`${API_BASE}/merge-requests`, {
        headers: authHeaders(a.accessToken),
        data: { source_branch_id: fork.id, target_branch_id: a.branchId },
      }),
      "create merge request"
    );
    const mr = JSON.parse(mrText) as { id: string; conflicts: unknown[]; status: string };
    expect(mr.conflicts).toHaveLength(0);
    expect(["OPEN", "READY_TO_MERGE"]).toContain(mr.status);

    gate = await getReleaseGate(request, a.accessToken, a.branchId);
    expect(gate.checks.find((c) => c.gate_number === 6)?.passed).toBe(false);

    const mergedText = await readOk(
      await request.post(`${API_BASE}/merge-requests/${mr.id}/merge`, {
        headers: authHeaders(a.accessToken),
        data: { resolutions: [] },
      }),
      "merge branch"
    );
    const merged = JSON.parse(mergedText) as { status: string; result_snapshot_id: string | null };
    expect(merged.status).toBe("MERGED");
    expect(merged.result_snapshot_id).toBeTruthy();

    gate = await getReleaseGate(request, a.accessToken, a.branchId);
    expect(gate.checks.find((c) => c.gate_number === 6)?.passed).toBe(true);

    // AC-05: bounded override >25% rejected; valid <=25% accepted & audited
    const overCap = await request.post(`${API_BASE}/asset-versions/${asset.id}/budget-override`, {
      headers: authHeaders(a.accessToken),
      data: { override_pct: 30, reason: "Exceeding bounded override ceiling for E2E test" },
    });
    expect(overCap.status()).toBe(422);
    expect(((await overCap.json()) as { code: string }).code).toBe("ERR_BUDGET_OVERRIDE_EXCEEDED");

    await readOk(
      await request.post(`${API_BASE}/asset-versions/${asset.id}/budget-override`, {
        headers: authHeaders(a.accessToken),
        data: { override_pct: 10, reason: "Approved bounded tolerance for E2E release flow" },
      }),
      "apply bounded override"
    );

    // AC-05: fresh MFA-verified session needed for Gate 5 and TOTP release sign-off
    await waitForNextTotpStep();
    const freshLoginText = await readOk(
      await request.post(`${API_BASE}/auth/login`, {
        data: {
          email: a.email,
          password: a.password,
          totp_code: currentTotpCode(mfa.secret),
        },
      }),
      "fresh MFA login"
    );
    const freshLogin = JSON.parse(freshLoginText) as LoginResponse;
    expect(freshLogin.mfa_verified).toBe(true);

    const readyGate = await getReleaseGate(request, freshLogin.access_token, a.branchId);
    expect(readyGate.all_passed, JSON.stringify(readyGate.checks)).toBe(true);
    expect(readyGate.passed_count).toBe(6);

    const branchesBeforeRelease = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/scenes/${a.sceneId}/branches`, {
          headers: authHeaders(freshLogin.access_token),
        }),
        "branches before release"
      )
    ) as BranchRow[];
    const targetBranch = branchesBeforeRelease.find((b) => b.id === a.branchId);
    expect(targetBranch?.head_snapshot_id).toBeTruthy();

    const approvalText = await readOk(
      await request.post(`${API_BASE}/branches/${a.branchId}/release-approvals`, {
        headers: authHeaders(freshLogin.access_token),
        data: {
          decision: "APPROVED",
          totp_code: currentTotpCode(mfa.secret, 30),
          expected_head_snapshot_id: targetBranch?.head_snapshot_id ?? "",
          notes: "E2E live 6-gate atomic release lock",
        },
      }),
      "approve release"
    );
    const approval = JSON.parse(approvalText) as {
      branch_id: string;
      release_snapshot_id: string;
      decision: string;
    };
    expect(approval.branch_id).toBe(a.branchId);
    expect(approval.decision).toBe("APPROVED");
    expect(approval.release_snapshot_id).toBeTruthy();

    const lockedBranches = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/scenes/${a.sceneId}/branches`, {
          headers: authHeaders(freshLogin.access_token),
        }),
        "branches after release"
      )
    ) as BranchRow[];
    expect(lockedBranches.find((b) => b.id === a.branchId)?.is_release_locked).toBe(true);

    const postLockOverride = await request.post(
      `${API_BASE}/asset-versions/${asset.id}/budget-override`,
      {
        headers: authHeaders(freshLogin.access_token),
        data: { override_pct: 5, reason: "Attempt override after release lock (must fail)" },
      }
    );
    expect(postLockOverride.status()).toBe(409);
    expect(((await postLockOverride.json()) as { code: string }).code).toBe(
      "ERR_BRANCH_RELEASE_LOCKED"
    );

    const finalAudit = JSON.parse(
      await readOk(
        await request.get(`${API_BASE}/audit-logs/verify`, {
          headers: authHeaders(freshLogin.access_token),
        }),
        "final audit chain verify"
      )
    ) as { contiguous: boolean; hash_chain_valid: boolean; verified_events: number };
    expect(finalAudit.contiguous).toBe(true);
    expect(finalAudit.hash_chain_valid).toBe(true);
    expect(finalAudit.verified_events).toBeGreaterThanOrEqual(3);
  });

  test("AC-01/07/08/10 — two browser contexts: live Yjs collab, per-user Undo/Redo, node-lock rejection, LookDev persistence", async ({
    browser,
    request,
  }) => {
    test.setTimeout(180_000);
    const email = uniqueEmail("ui-collab");
    const password = DEFAULT_PASSWORD;
    const displayName = "E2E Collab";
    const orgName = `E2E Collab Studio ${Date.now()}`;

    const ctxA = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const ctxB = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const pageA = await ctxA.newPage();
    const pageB = await ctxB.newPage();

    try {
      // Context A: real UI registration -> live dashboard
      const registerResponsePromise = pageA.waitForResponse(
        (r) => r.url().endsWith("/api/v1/auth/register") && r.request().method() === "POST"
      );
      await pageA.goto("/register");
      await pageA.getByLabel(/Full Name/i).fill(displayName);
      await pageA.getByLabel(/Work Email/i).fill(email);
      await pageA.getByLabel(/Organization \/ Studio Name/i).fill(orgName);
      await pageA.getByLabel(/^Password/i).fill(password);
      await pageA.getByLabel(/Confirm Password/i).fill(password);
      await pageA.getByRole("button", { name: /Create Account & Open Dashboard/i }).click();
      const registerResponse = await registerResponsePromise;
      const registerText = await registerResponse.text();
      expect(registerResponse.ok(), registerText).toBeTruthy();
      const registerBody = JSON.parse(registerText) as RegisterResponse;
      const accessToken = registerBody.access_token;

      await expect(pageA).toHaveURL(/\/dashboard$/);
      const openStudioA = pageA.getByRole("button", { name: /Open 3D Studio/i }).first();
      await expect(openStudioA).toBeVisible({ timeout: 15_000 });

      // Enroll MFA via API so context B can perform a real TOTP login (second session, same user/org).
      const mfa = await enrollAndVerifyMfa(request, accessToken);

      // Fetch workspace ids for snapshot assertions.
      const scenes = JSON.parse(
        await readOk(
          await request.get(`${API_BASE}/scenes`, { headers: authHeaders(accessToken) }),
          "ui scenes"
        )
      ) as SceneRow[];
      const uiScene = scenes[0];
      if (!uiScene) throw new Error("UI user has no scene");
      const branches = JSON.parse(
        await readOk(
          await request.get(`${API_BASE}/scenes/${uiScene.id}/branches`, {
            headers: authHeaders(accessToken),
          }),
          "ui branches"
        )
      ) as BranchRow[];
      const mainBranch = branches.find((b) => b.is_main) ?? branches[0];
      if (!mainBranch) throw new Error("UI user has no main branch");

      // Context B: real login with TOTP (next-step code avoids consuming/replaying verify step)
      await pageB.goto("/login");
      await pageB.getByLabel(/Work Email/i).fill(email);
      await pageB.getByLabel(/^Password/i).fill(password);
      await pageB.getByLabel(/TOTP MFA Code/i).fill(currentTotpCode(mfa.secret, 30));
      await pageB.getByRole("button", { name: /Sign In to Dashboard/i }).click();
      await expect(pageB).toHaveURL(/\/dashboard$/);
      const openStudioB = pageB.getByRole("button", { name: /Open 3D Studio/i }).first();
      await expect(openStudioB).toBeVisible({ timeout: 15_000 });

      await Promise.all([openStudioA.click(), openStudioB.click()]);
      await expect(pageA).toHaveURL(/\/studio\//);
      await expect(pageB).toHaveURL(/\/studio\//);
      await expect(pageA.getByText(/Live.*#\d/)).toBeVisible({ timeout: 20_000 });
      await expect(pageB.getByText(/Live.*#\d/)).toBeVisible({ timeout: 20_000 });

      // Multi-context Yjs collaboration
      await addPrimitiveViaQuickAdd(pageA, "Sphere");
      await expect(outliner(pageA).getByText("Sphere", { exact: true })).toBeVisible({
        timeout: 15_000,
      });
      await expect(outliner(pageB).getByText("Sphere", { exact: true })).toBeVisible({
        timeout: 15_000,
      });

      await addPrimitiveViaQuickAdd(pageB, "Box");
      await expect(outliner(pageB).getByText("Box", { exact: true })).toBeVisible({
        timeout: 15_000,
      });
      await expect(outliner(pageA).getByText("Box", { exact: true })).toBeVisible({
        timeout: 15_000,
      });

      // Per-user Y.UndoManager: A undo removes A's Sphere only, B's Box remains in both contexts
      await pageA.getByRole("button", { name: "Undo", exact: true }).click();
      await expect(outliner(pageA).getByText("Sphere", { exact: true })).toHaveCount(0);
      await expect(outliner(pageB).getByText("Sphere", { exact: true })).toHaveCount(0);
      await expect(outliner(pageA).getByText("Box", { exact: true })).toBeVisible();
      await expect(outliner(pageB).getByText("Box", { exact: true })).toBeVisible();

      await pageA.getByRole("button", { name: "Redo", exact: true }).click();
      await expect(outliner(pageA).getByText("Sphere", { exact: true })).toBeVisible();
      await expect(outliner(pageB).getByText("Sphere", { exact: true })).toBeVisible();

      // Node lock rejection: A acquires lock on Box; B edits through stale session -> server rejects
      await outliner(pageA).getByText("Box", { exact: true }).click();
      await outliner(pageB).getByText("Box", { exact: true }).click();

      const acquireLockBtn = inspector(pageA).getByRole("button", { name: /Acquire lock/i });
      await expect(acquireLockBtn).toBeVisible();
      await acquireLockBtn.click();
      await expect(inspector(pageA).getByRole("button", { name: /Locked \(/i })).toBeVisible({
        timeout: 15_000,
      });

      await expect
        .poll(
          async () => {
            const res = await request.get(`${API_BASE}/branches/${mainBranch.id}/snapshot`, {
              headers: authHeaders(accessToken),
            });
            if (!res.ok()) return 0;
            const snap = (await res.json()) as SnapshotRow;
            return snap.active_locks.length;
          },
          { timeout: 15_000 }
        )
        .toBeGreaterThan(0);

      const positionX = inspector(pageB).locator('input[type="number"]').first();
      await positionX.fill("2.5");
      await positionX.press("Tab");
      // Server must reject the stale session/fencing proof and trigger selective rollback (AC-01/AC-08)
      await expect(pageB.getByText(/ERR_STALE_FENCING_TOKEN/i)).toBeVisible({ timeout: 20_000 });

      // LookDev environment sync + persistence into server Yjs snapshot (AUDIT-P1-12)
      const inspectorA = inspector(pageA);
      const inspectorB = inspector(pageB);
      await inspectorA.getByRole("button", { name: "Daylight" }).click();
      const gridToggle = inspectorA.getByRole("checkbox", { name: /Ground grid/i });
      await gridToggle.uncheck();
      await expect(gridToggle).not.toBeChecked();

      const exposure = inspectorA.locator('input[type="range"]').last();
      await exposure.focus();
      for (let i = 0; i < 7; i += 1) {
        await exposure.press("ArrowRight");
      }
      await expect(inspectorA.getByText("1.35")).toBeVisible();
      await expect(inspectorB.getByText("1.35")).toBeVisible({ timeout: 15_000 });

      await expect
        .poll(
          async () => {
            const res = await request.get(`${API_BASE}/branches/${mainBranch.id}/snapshot`, {
              headers: authHeaders(accessToken),
            });
            if (!res.ok()) return null;
            const snap = (await res.json()) as SnapshotRow;
            if (!snap.state_update_b64) return null;
            const doc = new Y.Doc();
            try {
              Y.applyUpdate(doc, Buffer.from(snap.state_update_b64, "base64"));
              const env = doc.getMap("scene").get("environment") as
                | { preset?: string; exposure?: number; gridVisible?: boolean }
                | undefined;
              if (!env) return null;
              return `${env.preset}:${Number(env.exposure).toFixed(2)}:${String(env.gridVisible)}`;
            } finally {
              doc.destroy();
            }
          },
          { timeout: 15_000 }
        )
        .toBe("daylight:1.35:false");
    } finally {
      await ctxA.close();
      await ctxB.close();
    }
  });

  test("AC-06 + P1-33 — password reset UI routes & real HTTP 410 Gone guest review (active -> revoked -> exhausted)", async ({
    browser,
    request,
  }) => {
    const a = await registerUser(request, "guest-ui");
    const asset = await uploadTinyGlb(request, a.accessToken, a.branchId);
    if (!asset) throw new Error("valid asset upload unexpectedly failed");
    await setActiveAsset(request, a.accessToken, a.branchId, asset.id);

    const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    const page = await ctx.newPage();
    try {
      // Password reset request UI
      await page.goto("/forgot-password");
      await expect(page.getByRole("heading", { name: /Reset Password/i })).toBeVisible();
      await page.getByLabel(/Work Email/i).fill(a.email);
      const resetReqPromise = page.waitForResponse(
        (r) =>
          r.url().endsWith("/api/v1/auth/password-reset/request") &&
          r.request().method() === "POST"
      );
      await page.getByRole("button", { name: /Kirim Tautan Reset Password/i }).click();
      const resetReq = await resetReqPromise;
      expect(resetReq.status()).toBe(200);
      await expect(page.getByRole("status")).toContainText(/If the email exists|reset token/i);

      // Reset completion route rejects invalid token via real backend /verify
      await page.goto("/reset-password/not-a-valid-token-123456");
      await expect(page.getByText(/TOKEN INVALID/i)).toBeVisible({ timeout: 15_000 });
      await expect(page.getByRole("status")).toContainText(/expired, invalid|invalid/i);

      // Guest review: active link hydrates from server DTO, canvas watermark present
      const activeLink = await createGuestLink(request, a.accessToken, a.branchId, {
        label: "E2E active guest link",
        maxViews: 2,
      });
      const activeRedeem = await openGuestReview(page, activeLink.raw_token);
      expect(activeRedeem?.status).toBe(200);
      await expect(page.getByText("TESSERA GUEST PREVIEW")).toBeVisible({ timeout: 15_000 });
      await expect(page.locator('[data-tessera-watermark="true"]')).toBeVisible();
      await expect(page.getByText(/HTTP 410 Gone/i)).toHaveCount(0);

      // Revoke link -> reload gets real HTTP 410 Gone and shows terminal state (no self-restore)
      await readOk(
        await request.delete(`${API_BASE}/guest-links/${activeLink.link.id}`, {
          headers: authHeaders(a.accessToken),
        }),
        "revoke active guest link"
      );
      const revokedPromise = page.waitForResponse(
        (r) =>
          r.url().endsWith(`/api/v1/guest-reviews/${activeLink.raw_token}`) &&
          r.request().method() === "GET"
      );
      await page.reload();
      const revokedRes = await revokedPromise;
      expect(revokedRes.status()).toBe(410);
      await expect(page.getByText(/HTTP 410 Gone/i)).toBeVisible({ timeout: 15_000 });
      await expect(page.getByText(/Review Link Expired or Revoked/i)).toBeVisible();
      await expect(
        page.getByRole("button", { name: /Restore Active Preview|Restore|Demo/i })
      ).toHaveCount(0);

      // Exhausted max_views link also returns real HTTP 410 Gone
      const exhaustedLink = await createGuestLink(request, a.accessToken, a.branchId, {
        label: "E2E exhausted guest link",
        maxViews: 1,
        allowCommenting: false,
      });
      const firstView = await request.get(
        `${API_BASE}/guest-reviews/${encodeURIComponent(exhaustedLink.raw_token)}`
      );
      expect(firstView.status()).toBe(200);
      const secondView = await request.get(
        `${API_BASE}/guest-reviews/${encodeURIComponent(exhaustedLink.raw_token)}`
      );
      expect(secondView.status()).toBe(410);

      const exhaustedRedeem = await openGuestReview(page, exhaustedLink.raw_token);
      expect(exhaustedRedeem?.status).toBe(410);
      await expect(page.getByText(/HTTP 410 Gone/i)).toBeVisible({ timeout: 15_000 });
      await expect(page.getByText(/Review Link Expired or Revoked/i)).toBeVisible();
    } finally {
      await ctx.close();
    }
  });
});
