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
        .then((isTesseraS3) => {
          if (isTesseraS3) {
            resolve(null);
          } else {
            reject(
              new Error(
                `[tessera-dev] Port ${port} is in use by an unrelated service; refusing to reuse it as the local S3 mock`
              )
            );
          }
        })
        .catch(() => reject(err));
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}

// =============================================================================
// 2. Local RESP2 Redis-Compatible TCP Server (Port 6379)
// =============================================================================
interface KvEntry {
  val: Buffer;
  expiresAt: number | null;
}

interface TokenBucketState {
  tokens: number;
  ts: number;
}

const kv = new Map<string, KvEntry>();
const buckets = new Map<string, TokenBucketState>();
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

function getLive(key: string): Buffer | null {
  const entry = kv.get(key);
  if (!entry) return null;
  if (entry.expiresAt !== null && Date.now() > entry.expiresAt) {
    kv.delete(key);
    return null;
  }
  return entry.val;
}

function respBulk(buf: Buffer | null): Buffer {
  if (buf === null) return Buffer.from("$-1\r\n");
  return Buffer.concat([Buffer.from(`$${buf.length}\r\n`), buf, Buffer.from("\r\n")]);
}

function probeRedisService(port: number, timeoutMs = 750): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;
    let data = "";
    const finish = (ok: boolean): void => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(ok);
    };
    socket.setTimeout(timeoutMs);
    socket.once("connect", () => {
      socket.write("*1\r\n$4\r\nPING\r\n");
    });
    socket.on("data", (chunk: Buffer | string) => {
      data += chunk.toString("utf8");
      const newline = data.indexOf("\r\n");
      if (newline !== -1) {
        finish(data.slice(0, newline) === "+PONG");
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
          const first = args[0];
          if (!first) continue;
          const cmd = first.toString("utf8").toUpperCase();

          if (cmd === "PING") {
            socket.write("+PONG\r\n");
          } else if (cmd === "SELECT" || cmd === "CLIENT" || cmd === "QUIT") {
            socket.write("+OK\r\n");
          } else if (cmd === "HELLO") {
            socket.write("*6\r\n$6\r\nserver\r\n$5\r\nredis\r\n$5\r\nproto\r\n:2\r\n$2\r\nid\r\n:1\r\n");
          } else if (cmd === "GET") {
            const key = args[1]?.toString("utf8") ?? "";
            socket.write(respBulk(getLive(key)));
          } else if (cmd === "GETDEL") {
            const key = args[1]?.toString("utf8") ?? "";
            const val = getLive(key);
            kv.delete(key);
            socket.write(respBulk(val));
          } else if (cmd === "SET") {
            const key = args[1]?.toString("utf8") ?? "";
            const val = args[2] ?? Buffer.alloc(0);
            let expiresAt: number | null = null;
            for (let i = 3; i < args.length - 1; i++) {
              const opt = args[i]?.toString("utf8").toUpperCase() ?? "";
              const optVal = Number(args[i + 1]?.toString("utf8") ?? "0");
              if (opt === "EX") expiresAt = Date.now() + optVal * 1000;
              if (opt === "PX") expiresAt = Date.now() + optVal;
            }
            kv.set(key, { val, expiresAt });
            socket.write("+OK\r\n");
          } else if (cmd === "SETEX") {
            const key = args[1]?.toString("utf8") ?? "";
            const ttl = Number(args[2]?.toString("utf8") ?? "0");
            const val = args[3] ?? Buffer.alloc(0);
            kv.set(key, { val, expiresAt: Date.now() + ttl * 1000 });
            socket.write("+OK\r\n");
          } else if (cmd === "DEL") {
            let removed = 0;
            for (let i = 1; i < args.length; i++) {
              const k = args[i]?.toString("utf8");
              if (k && kv.delete(k)) removed++;
            }
            socket.write(`:${removed}\r\n`);
          } else if (cmd === "SUBSCRIBE") {
            for (let i = 1; i < args.length; i++) {
              const ch = args[i]?.toString("utf8") ?? "";
              if (!ch) continue;
              const count = addSubscriber(channelSubscribers, ch, socket);
              writePubSubPush(socket, "subscribe", ch, count);
            }
          } else if (cmd === "UNSUBSCRIBE") {
            const targets = args.length > 1
              ? args.slice(1).map((a) => a.toString("utf8"))
              : [...channelSubscribers.entries()].filter(([, s]) => s.has(socket)).map(([k]) => k);
            for (const ch of targets) {
              const count = removeSubscriber(channelSubscribers, ch, socket);
              writePubSubPush(socket, "unsubscribe", ch, count);
            }
          } else if (cmd === "PSUBSCRIBE") {
            for (let i = 1; i < args.length; i++) {
              const pat = args[i]?.toString("utf8") ?? "";
              if (!pat) continue;
              const count = addSubscriber(patternSubscribers, pat, socket);
              writePubSubPush(socket, "psubscribe", pat, count);
            }
          } else if (cmd === "PUNSUBSCRIBE") {
            const targets = args.length > 1
              ? args.slice(1).map((a) => a.toString("utf8"))
              : [...patternSubscribers.entries()].filter(([, s]) => s.has(socket)).map(([k]) => k);
            for (const pat of targets) {
              const count = removeSubscriber(patternSubscribers, pat, socket);
              writePubSubPush(socket, "punsubscribe", pat, count);
            }
          } else if (cmd === "PUBLISH") {
            const ch = args[1]?.toString("utf8") ?? "";
            const msg = args[2] ?? Buffer.alloc(0);
            const delivered = deliverPublish(ch, msg);
            socket.write(`:${delivered}\r\n`);
          } else if (cmd === "EVAL" || cmd === "EVALSHA") {
            const key = args[3]?.toString("utf8") ?? "default";
            const capacity = Number(args[4]?.toString("utf8") ?? "10");
            const refill = Number(args[5]?.toString("utf8") ?? "1");
            const nowMs = Number(args[6]?.toString("utf8") ?? String(Date.now()));
            let state = buckets.get(key);
            if (!state) {
              state = { tokens: capacity, ts: nowMs };
            } else {
              const elapsed = Math.max(0, (nowMs - state.ts) / 1000);
              state.tokens = Math.min(capacity, state.tokens + elapsed * refill);
              state.ts = nowMs;
            }
            if (state.tokens < 1) {
              buckets.set(key, state);
              socket.write(":0\r\n");
            } else {
              state.tokens -= 1;
              buckets.set(key, state);
              socket.write(":1\r\n");
            }
          } else {
            const safeCmd = cmd.replace(/[\r\n]/g, "");
            socket.write(`-ERR unknown command '${safeCmd}'\r\n`);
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
      void probeRedisService(port)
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
