// Local zero-Docker dev services for TESSERA v3.1 (Strict TypeScript):
// 1. Filesystem-backed S3-compatible HTTP server on 127.0.0.1:9000 (.tessera-data/s3) with CORS
// 2. In-memory RESP2 Redis-compatible TCP server on 127.0.0.1:6379
// Starts automatically when running `npm run dev`.

import crypto from "node:crypto";
import fs from "node:fs";
import http, {
  type ClientRequest,
  type IncomingMessage,
  type Server as HttpServer,
  type ServerResponse,
} from "node:http";
import net, { type Server as NetServer, type Socket } from "node:net";
import path from "node:path";

const BUCKET_NAME_RE = /^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$/;
const MAX_BODY_BYTES = 100 * 1024 * 1024;
const S3_SERVICE_ID = "s3-mock";

const DEFAULT_DEV_CORS_ORIGINS = [
  "http://127.0.0.1:5173",
  "http://localhost:5173",
  "http://127.0.0.1:4173",
  "http://localhost:4173",
] as const;

const S3_ALLOWED_HEADERS = [
  "Content-Type",
  "Authorization",
  "Range",
  "X-Amz-Acl",
  "X-Amz-Content-Sha256",
  "X-Amz-Copy-Source",
  "X-Amz-Date",
  "X-Amz-Metadata-Directive",
  "X-Amz-Security-Token",
  "X-Amz-Server-Side-Encryption",
  "X-Amz-User-Agent",
  "X-Amz-Version-Id",
].join(", ");

export function isProductionRuntime(env: NodeJS.ProcessEnv = process.env): boolean {
  const values = [env.NODE_ENV, env.TESSERA_ENV, env.APP_ENV, env.RUST_ENV];
  return values.some(
    (value) => typeof value === "string" && value.trim().toLowerCase() === "production"
  );
}

export function isLoopbackHost(hostname: string): boolean {
  const normalized = hostname
    .trim()
    .toLowerCase()
    .replace(/^\[|\]$/g, "");
  if (!normalized) return true;
  if (
    normalized === "localhost" ||
    normalized === "::1" ||
    normalized === "0.0.0.0" ||
    normalized.endsWith(".localhost")
  ) {
    return true;
  }
  const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(normalized);
  return Boolean(ipv4 && ipv4[1] === "127");
}

export function parseMinioEndpoint(endpoint: string | undefined): { host: string; port: number } {
  const raw = endpoint?.trim();
  if (!raw) return { host: "127.0.0.1", port: 9000 };
  const withScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(raw) ? raw : `http://${raw}`;
  try {
    const parsed = new URL(withScheme);
    const host = (parsed.hostname || "127.0.0.1").replace(/^\[|\]$/g, "");
    const parsedPort = parsed.port ? Number(parsed.port) : NaN;
    const port = Number.isFinite(parsedPort) && parsedPort > 0
      ? parsedPort
      : parsed.protocol === "https:"
        ? 443
        : 80;
    return { host, port };
  } catch {
    return { host: "127.0.0.1", port: 9000 };
  }
}

export function parseRedisEndpoint(
  redisUrl: string | undefined,
  passwordFallback?: string
): { host: string; port: number; password: string | null } {
  const raw = redisUrl?.trim() || "redis://127.0.0.1:6379/0";
  let host = "127.0.0.1";
  let port = 6379;
  let urlPassword: string | null = null;
  try {
    const parsed = new URL(raw);
    host = (parsed.hostname || "127.0.0.1").replace(/^\[|\]$/g, "");
    const parsedPort = parsed.port ? Number(parsed.port) : NaN;
    if (Number.isFinite(parsedPort) && parsedPort > 0) port = parsedPort;
    if (parsed.password) {
      try {
        urlPassword = decodeURIComponent(parsed.password);
      } catch {
        urlPassword = parsed.password;
      }
    }
  } catch {
    // Fall back to local Redis defaults on malformed URLs.
  }
  const trimmedFallback = passwordFallback?.trim();
  const password =
    urlPassword && urlPassword.length > 0
      ? urlPassword
      : trimmedFallback && trimmedFallback.length > 0
        ? trimmedFallback
        : null;
  return { host, port, password };
}

class HttpError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "HttpError";
    this.status = status;
    this.code = code;
  }
}

function getDataRoot(): string {
  return path.resolve(process.cwd(), ".tessera-data", "s3");
}

function escapeXml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

function assertValidBucket(bucket: string): void {
  if (
    bucket.length < 3 ||
    bucket.length > 63 ||
    bucket.includes("..") ||
    !BUCKET_NAME_RE.test(bucket)
  ) {
    throw new HttpError(400, "InvalidBucketName", "The specified bucket is not valid.");
  }
}

function safePath(bucket: string, key = ""): string {
  assertValidBucket(bucket);
  const base = getDataRoot();
  const bDir = path.resolve(base, bucket);
  if (!bDir.startsWith(base + path.sep)) {
    throw new HttpError(400, "InvalidBucketName", "path traversal");
  }
  if (!key) return bDir;
  if (key.includes("\0") || key.split(/[\\/]+/).some((segment) => segment === "..")) {
    throw new HttpError(400, "InvalidArgument", "path traversal");
  }
  const full = path.resolve(bDir, key);
  if (!full.startsWith(bDir + path.sep)) {
    throw new HttpError(400, "InvalidArgument", "path traversal");
  }
  return full;
}

function readBody(req: IncomingMessage): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const contentLengthHeader = req.headers["content-length"];
    if (contentLengthHeader !== undefined) {
      const declared = Number(contentLengthHeader);
      if (Number.isFinite(declared) && declared > MAX_BODY_BYTES) {
        req.resume();
        reject(new HttpError(413, "EntityTooLarge", "Request body exceeds 100 MiB limit"));
        return;
      }
    }

    const chunks: Buffer[] = [];
    let total = 0;
    let settled = false;

    const fail = (err: Error): void => {
      if (settled) return;
      settled = true;
      chunks.length = 0;
      reject(err);
    };

    req.on("data", (chunk: Buffer | string) => {
      if (settled) return;
      const buf = typeof chunk === "string" ? Buffer.from(chunk) : chunk;
      total += buf.length;
      if (total > MAX_BODY_BYTES) {
        fail(new HttpError(413, "EntityTooLarge", "Request body exceeds 100 MiB limit"));
        req.resume();
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => {
      if (settled) return;
      settled = true;
      resolve(Buffer.concat(chunks));
    });
    req.on("error", (err) => fail(err));
  });
}

function getAllowedCorsOrigins(): Set<string> {
  const raw = process.env.TESSERA_DEV_CORS_ORIGINS;
  if (raw && raw.trim().length > 0) {
    const configured = raw
      .split(",")
      .map((origin) => origin.trim())
      .filter((origin) => origin.length > 0);
    if (configured.length > 0) return new Set(configured);
  }
  return new Set(DEFAULT_DEV_CORS_ORIGINS);
}

function applyS3CorsHeaders(res: ServerResponse, origin: string): void {
  res.setHeader("Access-Control-Allow-Origin", origin);
  res.setHeader("Vary", "Origin");
  res.setHeader("Access-Control-Allow-Methods", "GET, PUT, POST, DELETE, HEAD, OPTIONS");
  res.setHeader("Access-Control-Allow-Headers", S3_ALLOWED_HEADERS);
  res.setHeader("Access-Control-Expose-Headers", "ETag, x-amz-version-id");
  res.setHeader("Access-Control-Max-Age", "600");
}

function sendS3XmlError(res: ServerResponse, status: number, code: string, message: string): void {
  if (res.headersSent) {
    res.end();
    return;
  }
  res.writeHead(status, { "Content-Type": "application/xml" });
  res.end(
    `<Error><Code>${escapeXml(code)}</Code><Message>${escapeXml(message)}</Message></Error>`
  );
}

function collectKeys(dir: string, prefix = ""): Array<{ key: string; size: number }> {
  const out: Array<{ key: string; size: number }> = [];
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const entry of entries) {
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectKeys(full, rel));
    } else if (entry.isFile()) {
      try {
        out.push({ key: rel, size: fs.statSync(full).size });
      } catch {
        // ignore races on local disk
      }
    }
  }
  return out;
}

function probeS3ServiceIdentity(port: number, timeoutMs = 750): Promise<boolean> {
  return new Promise((resolve) => {
    let settled = false;
    let timer: NodeJS.Timeout | undefined;
    let req: ClientRequest | undefined;
    const finish = (ok: boolean): void => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      req?.destroy();
      resolve(ok);
    };
    timer = setTimeout(() => finish(false), timeoutMs);
    req = http.request(
      {
        host: "127.0.0.1",
        port,
        path: "/__tessera_dev/health",
        method: "GET",
        headers: { connection: "close" },
        agent: false,
      },
      (res) => {
        const isTesseraS3 = res.headers["x-tessera-dev-service"] === S3_SERVICE_ID;
        res.resume();
        res.on("end", () => finish(isTesseraS3));
        res.on("error", () => finish(false));
      }
    );
    req.on("error", () => finish(false));
    req.end();
  });
}

function probeMinioHealth(port: number, timeoutMs = 750): Promise<boolean> {
  return new Promise((resolve) => {
    let settled = false;
    let timer: NodeJS.Timeout | undefined;
    let req: ClientRequest | undefined;
    const finish = (ok: boolean): void => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      req?.destroy();
      resolve(ok);
    };
    timer = setTimeout(() => finish(false), timeoutMs);
    req = http.request(
      {
        host: "127.0.0.1",
        port,
        path: "/minio/health/live",
        method: "GET",
        headers: { connection: "close" },
        agent: false,
      },
      (res) => {
        const ok = res.statusCode === 200;
        res.on("end", () => finish(ok));
        res.on("error", () => finish(false));
        res.resume();
      }
    );
    req.on("error", () => finish(false));
    req.end();
  });
}

// =============================================================================
// 1. Local S3-Compatible HTTP Server (Port 9000)
// =============================================================================
interface MultipartPart {
  etag: string;
  data: Buffer;
}

interface MultipartUploadState {
  bucket: string;
  key: string;
  parts: Map<number, MultipartPart>;
}

const multipartUploads = new Map<string, MultipartUploadState>();

export function startLocalS3(port = 9000): Promise<HttpServer | null> {
  if (isProductionRuntime()) {
    return Promise.reject(
      new Error("[tessera-dev] Refusing to start local S3 mock in production environment")
    );
  }

  const allowedOrigins = getAllowedCorsOrigins();

  return new Promise((resolve, reject) => {
    const server = http.createServer(async (req, res) => {
      res.setHeader("x-tessera-dev-service", S3_SERVICE_ID);
      try {
        const url = new URL(req.url ?? "/", `http://127.0.0.1:${port}`);

        if (req.method === "GET" && url.pathname === "/__tessera_dev/health") {
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ service: "tessera-dev-s3-mock", ok: true }));
          return;
        }

        const origin = req.headers.origin;
        if (origin !== undefined && allowedOrigins.has(origin)) {
          applyS3CorsHeaders(res, origin);
        } else if (origin !== undefined) {
          req.resume();
          sendS3XmlError(res, 403, "AccessDenied", "Origin not allowed");
          return;
        }

        if (req.method === "OPTIONS") {
          res.writeHead(204);
          res.end();
          return;
        }

        const contentLengthHeader = req.headers["content-length"];
        if (contentLengthHeader !== undefined) {
          const declaredLength = Number(contentLengthHeader);
          if (Number.isFinite(declaredLength) && declaredLength > MAX_BODY_BYTES) {
            req.resume();
            sendS3XmlError(res, 413, "EntityTooLarge", "Request body exceeds 100 MiB limit");
            return;
          }
        }

        const rawPathname = (req.url ?? "/").split("?")[0] ?? "/";
        const parts = rawPathname.replace(/^\/+/, "").split("/");
        let bucket: string;
        let key: string;
        try {
          bucket = decodeURIComponent(parts[0] ?? "");
          key = decodeURIComponent(parts.slice(1).join("/"));
        } catch {
          sendS3XmlError(res, 400, "InvalidURI", "Could not parse the specified URI.");
          return;
        }

        if (!bucket) {
          if (req.method !== "GET") {
            req.resume();
            sendS3XmlError(res, 405, "MethodNotAllowed", "The specified method is not allowed.");
            return;
          }
          const root = getDataRoot();
          const buckets = fs.existsSync(root)
            ? fs
                .readdirSync(root, { withFileTypes: true })
                .filter(
                  (entry) =>
                    entry.isDirectory() &&
                    BUCKET_NAME_RE.test(entry.name) &&
                    !entry.name.includes("..")
                )
                .map((entry) => entry.name)
            : [];
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(
            `<ListAllMyBucketsResult><Buckets>${buckets
              .map((name) => `<Bucket><Name>${escapeXml(name)}</Name></Bucket>`)
              .join("")}</Buckets></ListAllMyBucketsResult>`
          );
          return;
        }

        const filePath = safePath(bucket, key);

        // Bucket creation: PUT /{bucket}
        if (!key && req.method === "PUT") {
          fs.mkdirSync(filePath, { recursive: true });
          res.writeHead(200);
          res.end();
          return;
        }

        // Bucket listing: GET /{bucket}
        if (!key && req.method === "GET") {
          if (!fs.existsSync(filePath) || !fs.statSync(filePath).isDirectory()) {
            sendS3XmlError(res, 404, "NoSuchBucket", "The specified bucket does not exist.");
            return;
          }
          const entries = collectKeys(filePath);
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(
            `<ListBucketResult><Name>${escapeXml(bucket)}</Name><Prefix></Prefix><KeyCount>${entries.length}</KeyCount><IsTruncated>false</IsTruncated>${entries
              .map(
                (entry) =>
                  `<Contents><Key>${escapeXml(entry.key)}</Key><Size>${entry.size}</Size></Contents>`
              )
              .join("")}</ListBucketResult>`
          );
          return;
        }

        if (!key && req.method === "HEAD") {
          const exists = fs.existsSync(filePath) && fs.statSync(filePath).isDirectory();
          res.writeHead(exists ? 200 : 404);
          res.end();
          return;
        }

        // Multipart Initiate: POST /{bucket}/{key}?uploads
        if (req.method === "POST" && url.searchParams.has("uploads")) {
          if (!key) {
            req.resume();
            sendS3XmlError(res, 400, "InvalidArgument", "Object key is required.");
            return;
          }
          const uploadId = crypto.randomUUID();
          multipartUploads.set(uploadId, { bucket, key, parts: new Map() });
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(
            `<InitiateMultipartUploadResult><Bucket>${escapeXml(bucket)}</Bucket><Key>${escapeXml(key)}</Key><UploadId>${escapeXml(uploadId)}</UploadId></InitiateMultipartUploadResult>`
          );
          return;
        }

        // Multipart UploadPart: PUT /{bucket}/{key}?partNumber=N&uploadId=...
        if (req.method === "PUT" && url.searchParams.has("uploadId") && url.searchParams.has("partNumber")) {
          const uploadId = url.searchParams.get("uploadId") ?? "";
          const partNum = Number(url.searchParams.get("partNumber"));
          const state = multipartUploads.get(uploadId);
          if (!state || state.bucket !== bucket || state.key !== key) {
            req.resume();
            sendS3XmlError(res, 404, "NoSuchUpload", "The specified multipart upload does not exist.");
            return;
          }
          if (!Number.isInteger(partNum) || partNum < 1 || partNum > 10000) {
            req.resume();
            sendS3XmlError(res, 400, "InvalidArgument", "Invalid part number.");
            return;
          }
          const body = await readBody(req);
          const etag = crypto.createHash("md5").update(body).digest("hex");
          state.parts.set(partNum, { etag, data: body });
          res.writeHead(200, { ETag: `"${etag}"` });
          res.end();
          return;
        }

        // Multipart Complete: POST /{bucket}/{key}?uploadId=...
        if (req.method === "POST" && url.searchParams.has("uploadId")) {
          const uploadId = url.searchParams.get("uploadId") ?? "";
          const state = multipartUploads.get(uploadId);
          if (!state || state.bucket !== bucket || state.key !== key) {
            req.resume();
            sendS3XmlError(res, 404, "NoSuchUpload", "The specified multipart upload does not exist.");
            return;
          }
          await readBody(req);
          const sorted = [...state.parts.entries()].sort((a, b) => a[0] - b[0]);
          const totalBytes = sorted.reduce((sum, [, part]) => sum + part.data.length, 0);
          if (totalBytes > MAX_BODY_BYTES) {
            sendS3XmlError(res, 413, "EntityTooLarge", "Completed object exceeds 100 MiB limit");
            return;
          }
          const combined = Buffer.concat(sorted.map(([, part]) => part.data));
          const etag = crypto.createHash("md5").update(combined).digest("hex");
          fs.mkdirSync(path.dirname(filePath), { recursive: true });
          fs.writeFileSync(filePath, combined);
          multipartUploads.delete(uploadId);
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(
            `<CompleteMultipartUploadResult><Bucket>${escapeXml(bucket)}</Bucket><Key>${escapeXml(key)}</Key><ETag>&quot;${escapeXml(etag)}&quot;</ETag></CompleteMultipartUploadResult>`
          );
          return;
        }

        // Multipart Abort: DELETE /{bucket}/{key}?uploadId=...
        if (req.method === "DELETE" && url.searchParams.has("uploadId")) {
          const uploadId = url.searchParams.get("uploadId") ?? "";
          const state = multipartUploads.get(uploadId);
          if (!state || state.bucket !== bucket || state.key !== key) {
            req.resume();
            sendS3XmlError(res, 404, "NoSuchUpload", "The specified multipart upload does not exist.");
            return;
          }
          multipartUploads.delete(uploadId);
          res.writeHead(204);
          res.end();
          return;
        }

        if (req.method === "PUT") {
          const body = await readBody(req);
          fs.mkdirSync(path.dirname(filePath), { recursive: true });
          fs.writeFileSync(filePath, body);
          const versionId = crypto.randomUUID();
          res.writeHead(200, { "x-amz-version-id": versionId });
          res.end();
          return;
        }

        if (req.method === "GET") {
          if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
            sendS3XmlError(res, 404, "NoSuchKey", "The specified key does not exist.");
            return;
          }
          const stat = fs.statSync(filePath);
          res.writeHead(200, { "Content-Length": stat.size });
          fs.createReadStream(filePath).pipe(res);
          return;
        }

        if (req.method === "HEAD") {
          if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
            res.writeHead(404);
            res.end();
            return;
          }
          const stat = fs.statSync(filePath);
          res.writeHead(200, { "Content-Length": stat.size });
          res.end();
          return;
        }

        if (req.method === "DELETE") {
          if (fs.existsSync(filePath)) {
            const stat = fs.statSync(filePath);
            if (stat.isFile()) fs.unlinkSync(filePath);
          }
          res.writeHead(204);
          res.end();
          return;
        }

        res.writeHead(405);
        res.end();
      } catch (err) {
        if (err instanceof HttpError) {
          sendS3XmlError(res, err.status, err.code, err.message);
        } else {
          sendS3XmlError(
            res,
            500,
            "InternalError",
            err instanceof Error ? err.message : String(err)
          );
        }
      }
    });

    server.on("error", (err: NodeJS.ErrnoException) => {
      if (err.code !== "EADDRINUSE") {
        reject(err);
        return;
      }
      void probeS3ServiceIdentity(port)
        .then(async (isTesseraS3) => {
          if (isTesseraS3) {
            resolve(null);
            return;
          }
          // Docker Compose MinIO exposes /minio/health/live with HTTP 200.
          if (await probeMinioHealth(port)) {
            resolve(null);
            return;
          }
          reject(
            new Error(
              `[tessera-dev] Port ${port} is in use by an unrelated service; refusing to reuse it as the local S3 mock`
            )
          );
        })
        .catch(() => reject(err));
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}

// =============================================================================
// 2. Local RESP2 Redis-Compatible TCP Server (Port 6379)
// =============================================================================
type RedisEntry =
  | { kind: "string"; value: Buffer; expiresAt: number | null }
  | { kind: "set"; members: Map<string, Buffer>; expiresAt: number | null }
  | { kind: "hash"; fields: Map<string, Buffer>; expiresAt: number | null };

const redisStore = new Map<string, RedisEntry>();
const redisScripts = new Map<string, string>();
const channelSubscribers = new Map<string, Set<Socket>>();
const patternSubscribers = new Map<string, Set<Socket>>();

function addSubscriber(map: Map<string, Set<Socket>>, key: string, socket: Socket): number {
  let set = map.get(key);
  if (!set) {
    set = new Set();
    map.set(key, set);
  }
  set.add(socket);
  let total = 0;
  for (const s of channelSubscribers.values()) if (s.has(socket)) total++;
  for (const s of patternSubscribers.values()) if (s.has(socket)) total++;
  return total;
}

function removeSubscriber(map: Map<string, Set<Socket>>, key: string, socket: Socket): number {
  const set = map.get(key);
  if (set) {
    set.delete(socket);
    if (set.size === 0) map.delete(key);
  }
  let total = 0;
  for (const s of channelSubscribers.values()) if (s.has(socket)) total++;
  for (const s of patternSubscribers.values()) if (s.has(socket)) total++;
  return total;
}

function cleanupSocketSubscriptions(socket: Socket): void {
  for (const [k, s] of channelSubscribers.entries()) {
    s.delete(socket);
    if (s.size === 0) channelSubscribers.delete(k);
  }
  for (const [k, s] of patternSubscribers.entries()) {
    s.delete(socket);
    if (s.size === 0) patternSubscribers.delete(k);
  }
}

function matchGlobPattern(pattern: string, channel: string): boolean {
  const escaped = pattern.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".");
  return new RegExp(`^${escaped}$`).test(channel);
}

function writePubSubPush(socket: Socket, kind: "subscribe" | "unsubscribe" | "psubscribe" | "punsubscribe", name: string, count: number): void {
  const kBuf = Buffer.from(kind, "utf8");
  const nBuf = Buffer.from(name, "utf8");
  socket.write(
    Buffer.concat([
      Buffer.from(`*3\r\n$${kBuf.length}\r\n`),
      kBuf,
      Buffer.from(`\r\n$${nBuf.length}\r\n`),
      nBuf,
      Buffer.from(`\r\n:${count}\r\n`),
    ])
  );
}

function deliverPublish(channel: string, payload: Buffer): number {
  const chBuf = Buffer.from(channel, "utf8");
  let delivered = 0;

  const exact = channelSubscribers.get(channel);
  if (exact) {
    const frame = Buffer.concat([
      Buffer.from(`*3\r\n$7\r\nmessage\r\n$${chBuf.length}\r\n`),
      chBuf,
      Buffer.from(`\r\n$${payload.length}\r\n`),
      payload,
      Buffer.from("\r\n"),
    ]);
    for (const sub of exact) {
      if (!sub.destroyed) {
        sub.write(frame);
        delivered++;
      }
    }
  }

  for (const [pattern, subs] of patternSubscribers.entries()) {
    if (!matchGlobPattern(pattern, channel)) continue;
    const patBuf = Buffer.from(pattern, "utf8");
    const frame = Buffer.concat([
      Buffer.from(`*4\r\n$8\r\npmessage\r\n$${patBuf.length}\r\n`),
      patBuf,
      Buffer.from(`\r\n$${chBuf.length}\r\n`),
      chBuf,
      Buffer.from(`\r\n$${payload.length}\r\n`),
      payload,
      Buffer.from("\r\n"),
    ]);
    for (const sub of subs) {
      if (!sub.destroyed) {
        sub.write(frame);
        delivered++;
      }
    }
  }

  return delivered;
}

function parseRespCommands(buffer: Buffer): { cmds: Buffer[][]; rest: Buffer } {
  const cmds: Buffer[][] = [];
  let offset = 0;

  while (offset < buffer.length) {
    if (buffer[offset] !== 42) {
      const nl = buffer.indexOf("\r\n", offset);
      if (nl === -1) break;
      const line = buffer.subarray(offset, nl).toString("utf8").trim();
      if (line) cmds.push(line.split(/\s+/).map((s) => Buffer.from(s)));
      offset = nl + 2;
      continue;
    }

    const lineEnd = buffer.indexOf("\r\n", offset);
    if (lineEnd === -1) break;
    const count = Number(buffer.subarray(offset + 1, lineEnd).toString("utf8"));
    let pos = lineEnd + 2;
    const args: Buffer[] = [];
    let incomplete = false;

    for (let i = 0; i < count; i++) {
      if (pos >= buffer.length || buffer[pos] !== 36) {
        incomplete = true;
        break;
      }
      const lenEnd = buffer.indexOf("\r\n", pos);
      if (lenEnd === -1) {
        incomplete = true;
        break;
      }
      const byteLen = Number(buffer.subarray(pos + 1, lenEnd).toString("utf8"));
      const dataStart = lenEnd + 2;
      const dataEnd = dataStart + byteLen;
      if (dataEnd + 2 > buffer.length) {
        incomplete = true;
        break;
      }
      args.push(buffer.subarray(dataStart, dataEnd));
      pos = dataEnd + 2;
    }

    if (incomplete) break;
    cmds.push(args);
    offset = pos;
  }

  return { cmds, rest: buffer.subarray(offset) };
}

function getLiveEntry(key: string): RedisEntry | null {
  const entry = redisStore.get(key);
  if (!entry) return null;
  if (entry.expiresAt !== null && Date.now() > entry.expiresAt) {
    redisStore.delete(key);
    return null;
  }
  return entry;
}

function deleteLiveKey(key: string): boolean {
  if (getLiveEntry(key) === null) return false;
  return redisStore.delete(key);
}

const RESP_NULL_BULK = Buffer.from("$-1\r\n");
const RESP_OK = Buffer.from("+OK\r\n");
const RESP_PONG = Buffer.from("+PONG\r\n");
const RESP_EMPTY_ARRAY = Buffer.from("*0\r\n");
const RESP_WRONGTYPE = Buffer.from(
  "-WRONGTYPE Operation against a key holding the wrong kind of value\r\n"
);
const STRICT_INT_RE = /^-?(0|[1-9][0-9]*)$/;
const I64_MIN = -9223372036854775808n;
const I64_MAX = 9223372036854775807n;

function respBulk(buf: Buffer | null): Buffer {
  if (buf === null) return RESP_NULL_BULK;
  return Buffer.concat([Buffer.from(`$${buf.length}\r\n`), buf, Buffer.from("\r\n")]);
}

function respBulkString(value: string): Buffer {
  return respBulk(Buffer.from(value, "utf8"));
}

function respInteger(value: number | bigint): Buffer {
  return Buffer.from(`:${value.toString()}\r\n`);
}

function respArray(values: Buffer[]): Buffer {
  if (values.length === 0) return RESP_EMPTY_ARRAY;
  return Buffer.concat([Buffer.from(`*${values.length}\r\n`), ...values]);
}

function respBulkArray(values: Array<Buffer | null>): Buffer {
  return respArray(values.map((value) => respBulk(value)));
}

function respError(message: string): Buffer {
  return Buffer.from(`-${message}\r\n`);
}

function parseI64Arg(buf: Buffer | undefined): bigint | null {
  if (!buf) return null;
  const text = buf.toString("utf8");
  if (!STRICT_INT_RE.test(text)) return null;
  const parsed = BigInt(text);
  if (parsed < I64_MIN || parsed > I64_MAX) return null;
  return parsed;
}

function parseFiniteIntArg(buf: Buffer | undefined): number | null {
  if (!buf) return null;
  const text = buf.toString("utf8");
  if (!STRICT_INT_RE.test(text)) return null;
  const parsed = Number(text);
  return Number.isSafeInteger(parsed) ? parsed : null;
}

function parseLuaNumber(buf: Buffer | undefined): number | null {
  if (!buf) return null;
  const text = buf.toString("utf8").trim();
  if (text.length === 0) return null;
  const parsed = Number(text);
  return Number.isFinite(parsed) ? parsed : null;
}

function formatLuaNumber(value: number): string {
  if (Number.isInteger(value)) return value.toString();
  return String(Number(value.toPrecision(14)));
}

function argToString(args: Buffer[], index: number): string | null {
  const buf = args[index];
  return buf === undefined ? null : buf.toString("utf8");
}

function respLuaStatusPayload(status: number, payload: Buffer): Buffer {
  return Buffer.concat([Buffer.from(`*2\r\n:${status}\r\n`), respBulk(payload)]);
}

function executeRateLimitScript(keys: Buffer[], argv: Buffer[]): Buffer {
  const keyBuf = keys[0];
  if (!keyBuf || argv.length < 3) {
    return respError("ERR invalid arguments to rate-limit script");
  }
  const key = keyBuf.toString("utf8");
  const capacity = parseLuaNumber(argv[0]);
  const refillRate = parseLuaNumber(argv[1]);
  const nowMs = parseLuaNumber(argv[2]);
  if (capacity === null || refillRate === null || nowMs === null) {
    return respError("ERR invalid arguments to rate-limit script");
  }

  let hashEntry: { kind: "hash"; fields: Map<string, Buffer>; expiresAt: number | null } | null =
    null;
  const liveEntry = getLiveEntry(key);
  if (liveEntry !== null) {
    if (liveEntry.kind !== "hash") return RESP_WRONGTYPE;
    hashEntry = liveEntry;
  }
  if (hashEntry === null) {
    hashEntry = { kind: "hash", fields: new Map(), expiresAt: null };
    redisStore.set(key, hashEntry);
  }
  const fields = hashEntry.fields;

  const tokensRaw = parseLuaNumber(fields.get("tokens"));
  const lastTsRaw = parseLuaNumber(fields.get("ts"));
  let tokens: number;
  let timestamp: number;
  if (tokensRaw === null) {
    tokens = capacity;
    timestamp = nowMs;
  } else {
    if (lastTsRaw === null) {
      return respError("ERR rate-limit hash state is corrupt");
    }
    const elapsed = Math.max(0, (nowMs - lastTsRaw) / 1000.0);
    tokens = Math.min(capacity, tokensRaw + elapsed * refillRate);
    timestamp = nowMs;
  }

  if (tokens < 1.0) {
    fields.set("tokens", Buffer.from(formatLuaNumber(tokens), "utf8"));
    fields.set("ts", Buffer.from(formatLuaNumber(timestamp), "utf8"));
    hashEntry.expiresAt = Date.now() + 120_000;
    return respInteger(0);
  }

  const remaining = tokens - 1.0;
  fields.set("tokens", Buffer.from(formatLuaNumber(remaining), "utf8"));
  fields.set("ts", Buffer.from(formatLuaNumber(timestamp), "utf8"));
  hashEntry.expiresAt = Date.now() + 120_000;
  return respInteger(1);
}

function executeRefreshRotateScript(keys: Buffer[], argv: Buffer[]): Buffer {
  const keyBuf = keys[0];
  if (!keyBuf || argv.length < 1) {
    return respError("ERR invalid arguments to refresh-rotate script");
  }
  const key = keyBuf.toString("utf8");
  const entry = getLiveEntry(key);
  if (entry === null) return respLuaStatusPayload(-1, Buffer.alloc(0));
  if (entry.kind !== "string") return RESP_WRONGTYPE;

  const currentBuf = entry.value;
  let parsed: unknown;
  try {
    parsed = JSON.parse(currentBuf.toString("utf8"));
  } catch {
    return respLuaStatusPayload(-1, Buffer.alloc(0));
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return respLuaStatusPayload(-1, Buffer.alloc(0));
  }
  const record = parsed as Record<string, unknown>;
  if (record.consumed) return respLuaStatusPayload(0, currentBuf);
  record.consumed = true;

  let ttlMs = entry.expiresAt === null ? -1 : Math.max(0, entry.expiresAt - Date.now());
  if (ttlMs < 1) ttlMs = 1;
  const retentionMs = parseLuaNumber(argv[0]);
  if (retentionMs === null) {
    return respError("ERR invalid arguments to refresh-rotate script");
  }
  if (ttlMs > retentionMs) ttlMs = retentionMs;
  if (ttlMs <= 0) {
    return respError("ERR invalid expire time in 'set' command");
  }

  let encoded: string;
  try {
    encoded = JSON.stringify(record);
  } catch {
    return respError("ERR failed to encode refresh record");
  }
  redisStore.set(key, {
    kind: "string",
    value: Buffer.from(encoded, "utf8"),
    expiresAt: Date.now() + ttlMs,
  });
  return respLuaStatusPayload(1, currentBuf);
}

function classifyLuaScript(script: string): "rate_limit" | "refresh_rotate" | "unsupported" {
  if (script.includes("refill_rate") && script.includes("HMGET") && script.includes("HMSET")) {
    return "rate_limit";
  }
  if (script.includes("cjson") && script.includes("consumed") && script.includes("PTTL")) {
    return "refresh_rotate";
  }
  return "unsupported";
}

function executeLuaCommand(args: Buffer[], isEvalSha: boolean): Buffer {
  const commandName = isEvalSha ? "evalsha" : "eval";
  const scriptBuf = args[1];
  if (scriptBuf === undefined) {
    return respError(`ERR wrong number of arguments for '${commandName}' command`);
  }

  let script: string;
  if (isEvalSha) {
    const sha = scriptBuf.toString("utf8").toLowerCase();
    const cached = redisScripts.get(sha);
    if (cached === undefined) {
      return respError("NOSCRIPT No matching script. Please use EVAL.");
    }
    script = cached;
  } else {
    script = scriptBuf.toString("utf8");
  }

  const numKeysBuf = args[2];
  if (numKeysBuf === undefined) {
    return respError(`ERR wrong number of arguments for '${commandName}' command`);
  }
  const numKeys = parseFiniteIntArg(numKeysBuf);
  if (numKeys === null || numKeys < 0) {
    return respError("ERR value is not an integer or out of range");
  }
  if (args.length < 3 + numKeys) {
    return respError("ERR Number of keys can't be greater than number of args");
  }

  const kind = classifyLuaScript(script);
  if (kind === "unsupported") {
    return respError("ERR unsupported Lua script in TESSERA dev Redis mock");
  }
  if (!isEvalSha) {
    const sha = crypto.createHash("sha1").update(scriptBuf).digest("hex");
    redisScripts.set(sha, script);
  }

  const keys = args.slice(3, 3 + numKeys);
  const argv = args.slice(3 + numKeys);
  return kind === "rate_limit"
    ? executeRateLimitScript(keys, argv)
    : executeRefreshRotateScript(keys, argv);
}

function executeRedisCommand(args: Buffer[], socket: Socket): Buffer | null {
  const first = args[0];
  if (!first) return null;
  const cmd = first.toString("utf8").toUpperCase();

  if (cmd === "PING") {
    const message = args[1];
    return message === undefined ? RESP_PONG : respBulk(Buffer.from(message));
  }
  if (cmd === "SELECT" || cmd === "CLIENT" || cmd === "QUIT") {
    return RESP_OK;
  }
  if (cmd === "HELLO") {
    return Buffer.from(
      "*6\r\n$6\r\nserver\r\n$5\r\nredis\r\n$5\r\nproto\r\n:2\r\n$2\r\nid\r\n:1\r\n"
    );
  }

  if (cmd === "GET") {
    const key = argToString(args, 1);
    if (key === null) return respError("ERR wrong number of arguments for 'get' command");
    const entry = getLiveEntry(key);
    if (entry === null) return RESP_NULL_BULK;
    if (entry.kind !== "string") return RESP_WRONGTYPE;
    return respBulk(entry.value);
  }

  if (cmd === "GETDEL") {
    const key = argToString(args, 1);
    if (key === null) return respError("ERR wrong number of arguments for 'getdel' command");
    const entry = getLiveEntry(key);
    if (entry === null) return RESP_NULL_BULK;
    if (entry.kind !== "string") return RESP_WRONGTYPE;
    redisStore.delete(key);
    return respBulk(entry.value);
  }

  if (cmd === "SET") {
    const key = argToString(args, 1);
    const value = args[2];
    if (key === null || value === undefined) {
      return respError("ERR wrong number of arguments for 'set' command");
    }
    let expiresAt: number | null = null;
    let hasExpiry = false;
    let keepTtl = false;
    let nx = false;
    let xx = false;
    let getOld = false;
    let index = 3;
    while (index < args.length) {
      const option = (args[index]?.toString("utf8") ?? "").toUpperCase();
      if (option === "EX" || option === "PX" || option === "EXAT" || option === "PXAT") {
        const raw = parseI64Arg(args[index + 1]);
        if (raw === null) return respError("ERR value is not an integer or out of range");
        if (raw <= 0n) return respError("ERR invalid expire time in 'set' command");
        const numeric = Number(raw);
        if (!Number.isFinite(numeric)) {
          return respError("ERR invalid expire time in 'set' command");
        }
        if (option === "EX") expiresAt = Date.now() + numeric * 1000;
        else if (option === "PX") expiresAt = Date.now() + numeric;
        else if (option === "EXAT") expiresAt = numeric * 1000;
        else expiresAt = numeric;
        hasExpiry = true;
        index += 2;
      } else if (option === "NX") {
        nx = true;
        index += 1;
      } else if (option === "XX") {
        xx = true;
        index += 1;
      } else if (option === "KEEPTTL") {
        keepTtl = true;
        index += 1;
      } else if (option === "GET") {
        getOld = true;
        index += 1;
      } else {
        return respError("ERR syntax error");
      }
    }
    if ((nx && xx) || (keepTtl && hasExpiry)) return respError("ERR syntax error");

    const existing = getLiveEntry(key);
    if (getOld && existing !== null && existing.kind !== "string") return RESP_WRONGTYPE;
    const oldValue = existing !== null && existing.kind === "string" ? existing.value : null;
    if (nx && existing !== null) return getOld ? respBulk(oldValue) : RESP_NULL_BULK;
    if (xx && existing === null) return RESP_NULL_BULK;

    let newExpiresAt: number | null;
    if (keepTtl && existing !== null) newExpiresAt = existing.expiresAt;
    else newExpiresAt = hasExpiry ? expiresAt : null;
    redisStore.set(key, {
      kind: "string",
      value: Buffer.from(value),
      expiresAt: newExpiresAt,
    });
    return getOld ? respBulk(oldValue) : RESP_OK;
  }

  if (cmd === "SETEX" || cmd === "PSETEX") {
    const lowerCmd = cmd.toLowerCase();
    const key = argToString(args, 1);
    const ttlRaw = parseI64Arg(args[2]);
    const value = args[3];
    if (key === null || value === undefined) {
      return respError(`ERR wrong number of arguments for '${lowerCmd}' command`);
    }
    if (ttlRaw === null) return respError("ERR value is not an integer or out of range");
    if (ttlRaw <= 0n) return respError(`ERR invalid expire time in '${lowerCmd}' command`);
    const ttlMs = cmd === "SETEX" ? Number(ttlRaw) * 1000 : Number(ttlRaw);
    if (!Number.isFinite(ttlMs)) {
      return respError(`ERR invalid expire time in '${lowerCmd}' command`);
    }
    redisStore.set(key, {
      kind: "string",
      value: Buffer.from(value),
      expiresAt: Date.now() + ttlMs,
    });
    return RESP_OK;
  }

  if (cmd === "DEL") {
    if (args.length < 2) return respError("ERR wrong number of arguments for 'del' command");
    let removed = 0;
    for (let i = 1; i < args.length; i++) {
      const key = args[i]?.toString("utf8");
      if (key !== undefined && deleteLiveKey(key)) removed++;
    }
    return respInteger(removed);
  }

  if (cmd === "EXISTS") {
    if (args.length < 2) return respError("ERR wrong number of arguments for 'exists' command");
    let count = 0;
    for (let i = 1; i < args.length; i++) {
      const key = args[i]?.toString("utf8");
      if (key !== undefined && getLiveEntry(key) !== null) count++;
    }
    return respInteger(count);
  }

  if (cmd === "EXPIRE" || cmd === "PEXPIRE") {
    const lowerCmd = cmd.toLowerCase();
    const key = argToString(args, 1);
    if (key === null || args[2] === undefined) {
      return respError(`ERR wrong number of arguments for '${lowerCmd}' command`);
    }
    const raw = parseI64Arg(args[2]);
    if (raw === null) return respError("ERR value is not an integer or out of range");
    let nx = false;
    let xx = false;
    let gt = false;
    let lt = false;
    for (let i = 3; i < args.length; i++) {
      const option = (args[i]?.toString("utf8") ?? "").toUpperCase();
      if (option === "NX") nx = true;
      else if (option === "XX") xx = true;
      else if (option === "GT") gt = true;
      else if (option === "LT") lt = true;
      else return respError("ERR Unsupported option");
    }
    if (nx && (xx || gt || lt)) {
      return respError("ERR NX and XX, GT or LT options at the same time are not compatible");
    }
    if (gt && lt) {
      return respError("ERR GT and LT options at the same time are not compatible");
    }
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(0);
    const unitMs = cmd === "EXPIRE" ? 1000 : 1;
    const timeoutMs = Number(raw) * unitMs;
    if (!Number.isFinite(timeoutMs)) {
      return respError(`ERR invalid expire time in '${lowerCmd}' command`);
    }
    const targetExpiresAt = Date.now() + timeoutMs;
    if (nx && entry.expiresAt !== null) return respInteger(0);
    if (xx && entry.expiresAt === null) return respInteger(0);
    if (gt && (entry.expiresAt === null || targetExpiresAt <= entry.expiresAt)) {
      return respInteger(0);
    }
    if (lt && entry.expiresAt !== null && targetExpiresAt >= entry.expiresAt) {
      return respInteger(0);
    }
    if (raw <= 0n) {
      redisStore.delete(key);
      return respInteger(1);
    }
    entry.expiresAt = targetExpiresAt;
    return respInteger(1);
  }

  if (cmd === "TTL" || cmd === "PTTL") {
    const lowerCmd = cmd.toLowerCase();
    const key = argToString(args, 1);
    if (key === null) {
      return respError(`ERR wrong number of arguments for '${lowerCmd}' command`);
    }
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(-2);
    if (entry.expiresAt === null) return respInteger(-1);
    const remainingMs = Math.max(0, entry.expiresAt - Date.now());
    if (cmd === "PTTL") return respInteger(remainingMs);
    return respInteger(Math.floor((remainingMs + 500) / 1000));
  }

  if (cmd === "INCR" || cmd === "DECR" || cmd === "INCRBY" || cmd === "DECRBY") {
    const lowerCmd = cmd.toLowerCase();
    const key = argToString(args, 1);
    if (key === null) {
      return respError(`ERR wrong number of arguments for '${lowerCmd}' command`);
    }
    let delta: bigint;
    if (cmd === "INCR") {
      delta = 1n;
    } else if (cmd === "DECR") {
      delta = -1n;
    } else {
      const rawDelta = parseI64Arg(args[2]);
      if (rawDelta === null) return respError("ERR value is not an integer or out of range");
      delta = cmd === "INCRBY" ? rawDelta : -rawDelta;
    }
    const entry = getLiveEntry(key);
    if (entry !== null && entry.kind !== "string") return RESP_WRONGTYPE;
    let current = 0n;
    if (entry !== null) {
      const text = entry.value.toString("utf8");
      if (!STRICT_INT_RE.test(text)) {
        return respError("ERR value is not an integer or out of range");
      }
      current = BigInt(text);
    }
    const next = current + delta;
    if (next < I64_MIN || next > I64_MAX) {
      return respError("ERR increment or decrement would overflow");
    }
    const nextBuf = Buffer.from(next.toString(), "utf8");
    if (entry !== null) {
      entry.value = nextBuf;
    } else {
      redisStore.set(key, { kind: "string", value: nextBuf, expiresAt: null });
    }
    return respInteger(next);
  }

  if (cmd === "SADD") {
    const key = argToString(args, 1);
    if (key === null || args.length < 3) {
      return respError("ERR wrong number of arguments for 'sadd' command");
    }
    let entry = getLiveEntry(key);
    if (entry === null) {
      entry = { kind: "set", members: new Map(), expiresAt: null };
      redisStore.set(key, entry);
    }
    if (entry.kind !== "set") return RESP_WRONGTYPE;
    const members = entry.members;
    let added = 0;
    for (let i = 2; i < args.length; i++) {
      const member = args[i];
      if (member === undefined) continue;
      const memberKey = member.toString("latin1");
      if (!members.has(memberKey)) {
        members.set(memberKey, Buffer.from(member));
        added++;
      }
    }
    return respInteger(added);
  }

  if (cmd === "SREM") {
    const key = argToString(args, 1);
    if (key === null || args.length < 3) {
      return respError("ERR wrong number of arguments for 'srem' command");
    }
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(0);
    if (entry.kind !== "set") return RESP_WRONGTYPE;
    let removed = 0;
    for (let i = 2; i < args.length; i++) {
      const member = args[i];
      if (member !== undefined && entry.members.delete(member.toString("latin1"))) removed++;
    }
    if (entry.members.size === 0) redisStore.delete(key);
    return respInteger(removed);
  }

  if (cmd === "SMEMBERS") {
    const key = argToString(args, 1);
    if (key === null) return respError("ERR wrong number of arguments for 'smembers' command");
    const entry = getLiveEntry(key);
    if (entry === null) return RESP_EMPTY_ARRAY;
    if (entry.kind !== "set") return RESP_WRONGTYPE;
    return respBulkArray([...entry.members.values()]);
  }

  if (cmd === "SISMEMBER") {
    const key = argToString(args, 1);
    const member = args[2];
    if (key === null || member === undefined) {
      return respError("ERR wrong number of arguments for 'sismember' command");
    }
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(0);
    if (entry.kind !== "set") return RESP_WRONGTYPE;
    return respInteger(entry.members.has(member.toString("latin1")) ? 1 : 0);
  }

  if (cmd === "SCARD") {
    const key = argToString(args, 1);
    if (key === null) return respError("ERR wrong number of arguments for 'scard' command");
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(0);
    if (entry.kind !== "set") return RESP_WRONGTYPE;
    return respInteger(entry.members.size);
  }

  if (cmd === "HSET" || cmd === "HMSET") {
    const lowerCmd = cmd.toLowerCase();
    const key = argToString(args, 1);
    if (key === null || args.length < 4 || (args.length - 2) % 2 !== 0) {
      return respError(`ERR wrong number of arguments for '${lowerCmd}' command`);
    }
    let entry = getLiveEntry(key);
    if (entry === null) {
      entry = { kind: "hash", fields: new Map(), expiresAt: null };
      redisStore.set(key, entry);
    }
    if (entry.kind !== "hash") return RESP_WRONGTYPE;
    const fields = entry.fields;
    let added = 0;
    for (let i = 2; i < args.length; i += 2) {
      const fieldBuf = args[i];
      const valueBuf = args[i + 1];
      if (fieldBuf === undefined || valueBuf === undefined) break;
      const field = fieldBuf.toString("latin1");
      if (!fields.has(field)) added++;
      fields.set(field, Buffer.from(valueBuf));
    }
    return cmd === "HMSET" ? RESP_OK : respInteger(added);
  }

  if (cmd === "HGET") {
    const key = argToString(args, 1);
    const fieldBuf = args[2];
    if (key === null || fieldBuf === undefined) {
      return respError("ERR wrong number of arguments for 'hget' command");
    }
    const entry = getLiveEntry(key);
    if (entry === null) return RESP_NULL_BULK;
    if (entry.kind !== "hash") return RESP_WRONGTYPE;
    return respBulk(entry.fields.get(fieldBuf.toString("latin1")) ?? null);
  }

  if (cmd === "HMGET") {
    const key = argToString(args, 1);
    if (key === null || args.length < 3) {
      return respError("ERR wrong number of arguments for 'hmget' command");
    }
    const entry = getLiveEntry(key);
    if (entry !== null && entry.kind !== "hash") return RESP_WRONGTYPE;
    const values: Array<Buffer | null> = [];
    for (let i = 2; i < args.length; i++) {
      const fieldBuf = args[i];
      const field = fieldBuf === undefined ? "" : fieldBuf.toString("latin1");
      values.push(entry === null ? null : entry.fields.get(field) ?? null);
    }
    return respBulkArray(values);
  }

  if (cmd === "HGETALL") {
    const key = argToString(args, 1);
    if (key === null) return respError("ERR wrong number of arguments for 'hgetall' command");
    const entry = getLiveEntry(key);
    if (entry === null) return RESP_EMPTY_ARRAY;
    if (entry.kind !== "hash") return RESP_WRONGTYPE;
    const items: Buffer[] = [];
    for (const [field, value] of entry.fields) {
      items.push(Buffer.from(field, "latin1"));
      items.push(value);
    }
    return respBulkArray(items);
  }

  if (cmd === "HDEL") {
    const key = argToString(args, 1);
    if (key === null || args.length < 3) {
      return respError("ERR wrong number of arguments for 'hdel' command");
    }
    const entry = getLiveEntry(key);
    if (entry === null) return respInteger(0);
    if (entry.kind !== "hash") return RESP_WRONGTYPE;
    let removed = 0;
    for (let i = 2; i < args.length; i++) {
      const fieldBuf = args[i];
      if (fieldBuf !== undefined && entry.fields.delete(fieldBuf.toString("latin1"))) {
        removed++;
      }
    }
    if (entry.fields.size === 0) redisStore.delete(key);
    return respInteger(removed);
  }

  if (cmd === "EVAL" || cmd === "EVALSHA") {
    return executeLuaCommand(args, cmd === "EVALSHA");
  }

  if (cmd === "SCRIPT") {
    const sub = (args[1]?.toString("utf8") ?? "").toUpperCase();
    if (sub === "LOAD") {
      const scriptBuf = args[2];
      if (scriptBuf === undefined) {
        return respError("ERR wrong number of arguments for 'script|load' command");
      }
      const sha = crypto.createHash("sha1").update(scriptBuf).digest("hex");
      redisScripts.set(sha, scriptBuf.toString("utf8"));
      return respBulkString(sha);
    }
    if (sub === "EXISTS") {
      const results = args.slice(2).map((shaBuf) =>
        respInteger(redisScripts.has(shaBuf.toString("utf8").toLowerCase()) ? 1 : 0)
      );
      return Buffer.concat([Buffer.from(`*${results.length}\r\n`), ...results]);
    }
    if (sub === "FLUSH") {
      redisScripts.clear();
      return RESP_OK;
    }
    const safeSub = sub.replace(/[\r\n]/g, "");
    return respError(`ERR Unknown SCRIPT subcommand '${safeSub}'`);
  }

  if (cmd === "SUBSCRIBE") {
    for (let i = 1; i < args.length; i++) {
      const ch = args[i]?.toString("utf8") ?? "";
      if (!ch) continue;
      const count = addSubscriber(channelSubscribers, ch, socket);
      writePubSubPush(socket, "subscribe", ch, count);
    }
    return null;
  }

  if (cmd === "UNSUBSCRIBE") {
    const targets =
      args.length > 1
        ? args.slice(1).map((a) => a.toString("utf8"))
        : [...channelSubscribers.entries()]
            .filter(([, s]) => s.has(socket))
            .map(([k]) => k);
    for (const ch of targets) {
      const count = removeSubscriber(channelSubscribers, ch, socket);
      writePubSubPush(socket, "unsubscribe", ch, count);
    }
    return null;
  }

  if (cmd === "PSUBSCRIBE") {
    for (let i = 1; i < args.length; i++) {
      const pat = args[i]?.toString("utf8") ?? "";
      if (!pat) continue;
      const count = addSubscriber(patternSubscribers, pat, socket);
      writePubSubPush(socket, "psubscribe", pat, count);
    }
    return null;
  }

  if (cmd === "PUNSUBSCRIBE") {
    const targets =
      args.length > 1
        ? args.slice(1).map((a) => a.toString("utf8"))
        : [...patternSubscribers.entries()]
            .filter(([, s]) => s.has(socket))
            .map(([k]) => k);
    for (const pat of targets) {
      const count = removeSubscriber(patternSubscribers, pat, socket);
      writePubSubPush(socket, "punsubscribe", pat, count);
    }
    return null;
  }

  if (cmd === "PUBLISH") {
    const ch = args[1]?.toString("utf8") ?? "";
    const msg = args[2] ?? Buffer.alloc(0);
    const delivered = deliverPublish(ch, msg);
    return respInteger(delivered);
  }

  const safeCmd = cmd.replace(/[\r\n]/g, "");
  return respError(`ERR unknown command '${safeCmd}'`);
}

function encodeRespCommand(parts: string[]): string {
  let out = `*${parts.length}\r\n`;
  for (const part of parts) {
    out += `$${Buffer.byteLength(part, "utf8")}\r\n${part}\r\n`;
  }
  return out;
}

function probeRedisService(
  port: number,
  password: string | null = null,
  timeoutMs = 750
): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;
    let data = "";
    let receivedLines = 0;
    const expectedLines = password ? 2 : 1;
    const finish = (ok: boolean): void => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(ok);
    };
    socket.setTimeout(timeoutMs);
    socket.once("connect", () => {
      let payload = "";
      if (password) payload += encodeRespCommand(["AUTH", password]);
      payload += encodeRespCommand(["PING"]);
      socket.write(payload);
    });
    socket.on("data", (chunk: Buffer | string) => {
      data += chunk.toString("utf8");
      let newline = data.indexOf("\r\n");
      while (newline !== -1) {
        const line = data.slice(0, newline);
        data = data.slice(newline + 2);
        receivedLines += 1;
        if (line === "+PONG") {
          finish(true);
          return;
        }
        if (receivedLines >= expectedLines) {
          finish(false);
          return;
        }
        newline = data.indexOf("\r\n");
      }
    });
    socket.once("timeout", () => finish(false));
    socket.once("error", () => finish(false));
    socket.once("close", () => finish(false));
    socket.connect(port, "127.0.0.1");
  });
}

export function startLocalRedis(port = 6379): Promise<NetServer | null> {
  if (isProductionRuntime()) {
    return Promise.reject(
      new Error("[tessera-dev] Refusing to start local Redis mock in production environment")
    );
  }
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket: Socket) => {
      let pending: Buffer = Buffer.alloc(0);

      socket.on("data", (chunk: Buffer | string) => {
        const buf = typeof chunk === "string" ? Buffer.from(chunk) : chunk;
        pending = Buffer.concat([pending, buf]);
        const { cmds, rest } = parseRespCommands(pending);
        pending = rest;

        for (const args of cmds) {
          const response = executeRedisCommand(args, socket);
          if (response !== null && !socket.destroyed) {
            socket.write(response);
          }
        }
      });

      socket.on("close", () => cleanupSocketSubscriptions(socket));
      socket.on("error", () => cleanupSocketSubscriptions(socket));
    });

    server.on("error", (err: NodeJS.ErrnoException) => {
      if (err.code !== "EADDRINUSE") {
        reject(err);
        return;
      }
      const redisPassword = parseRedisEndpoint(
        process.env.REDIS_URL,
        process.env.REDIS_PASSWORD
      ).password;
      void probeRedisService(port, redisPassword)
        .then((isRedis) => {
          if (isRedis) {
            resolve(null);
          } else {
            reject(
              new Error(
                `[tessera-dev] Port ${port} is in use by a non-Redis service; refusing to reuse it as the local Redis mock`
              )
            );
          }
        })
        .catch(() => reject(err));
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}
