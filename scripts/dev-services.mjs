// Local zero-Docker dev services for TESSERA v3.1:
// 1. Filesystem-backed S3-compatible HTTP server on 127.0.0.1:9000 (.tessera-data/s3)
// 2. In-memory RESP2 Redis-compatible TCP server on 127.0.0.1:6379
// Starts automatically when running `npm run dev`.

import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";

const DATA_ROOT = path.resolve(process.cwd(), ".tessera-data", "s3");
fs.mkdirSync(DATA_ROOT, { recursive: true });

// =============================================================================
// 1. Local S3-Compatible HTTP Server (Port 9000)
// =============================================================================
const multipartUploads = new Map(); // uploadId -> { bucket, key, parts: Map<number, { etag, data }> }

function safePath(bucket, key = "") {
  const bDir = path.join(DATA_ROOT, path.basename(bucket));
  if (!key) return bDir;
  const full = path.resolve(bDir, key);
  if (!full.startsWith(bDir)) throw new Error("path traversal");
  return full;
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => resolve(Buffer.concat(chunks)));
    req.on("error", reject);
  });
}

export function startLocalS3(port = 9000) {
  return new Promise((resolve, reject) => {
    const server = http.createServer(async (req, res) => {
      try {
        const url = new URL(req.url || "/", `http://127.0.0.1:${port}`);
        const parts = url.pathname.replace(/^\/+/, "").split("/");
        const bucket = decodeURIComponent(parts[0] || "");
        const key = decodeURIComponent(parts.slice(1).join("/"));

        if (!bucket) {
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end("<ListAllMyBucketsResult/>");
          return;
        }

        // Bucket creation: PUT /{bucket}
        if (!key && req.method === "PUT") {
          fs.mkdirSync(safePath(bucket), { recursive: true });
          res.writeHead(200);
          res.end();
          return;
        }

        // Multipart Initiate: POST /{bucket}/{key}?uploads
        if (req.method === "POST" && url.searchParams.has("uploads")) {
          const uploadId = crypto.randomUUID();
          multipartUploads.set(uploadId, { bucket, key, parts: new Map() });
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(
            `<InitiateMultipartUploadResult><Bucket>${bucket}</Bucket><Key>${key}</Key><UploadId>${uploadId}</UploadId></InitiateMultipartUploadResult>`
          );
          return;
        }

        // Multipart UploadPart: PUT /{bucket}/{key}?partNumber=N&uploadId=...
        if (req.method === "PUT" && url.searchParams.has("uploadId") && url.searchParams.has("partNumber")) {
          const uploadId = url.searchParams.get("uploadId");
          const partNum = Number(url.searchParams.get("partNumber"));
          const state = multipartUploads.get(uploadId);
          if (!state) {
            res.writeHead(404);
            res.end("<Error><Code>NoSuchUpload</Code></Error>");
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
          const uploadId = url.searchParams.get("uploadId");
          const state = multipartUploads.get(uploadId);
          if (!state) {
            res.writeHead(404);
            res.end("<Error><Code>NoSuchUpload</Code></Error>");
            return;
          }
          await readBody(req);
          const sorted = [...state.parts.entries()].sort((a, b) => a[0] - b[0]);
          const combined = Buffer.concat(sorted.map(([, p]) => p.data));
          const filePath = safePath(bucket, key);
          fs.mkdirSync(path.dirname(filePath), { recursive: true });
          fs.writeFileSync(filePath, combined);
          multipartUploads.delete(uploadId);
          res.writeHead(200, { "Content-Type": "application/xml" });
          res.end(`<CompleteMultipartUploadResult><Bucket>${bucket}</Bucket><Key>${key}</Key></CompleteMultipartUploadResult>`);
          return;
        }

        // Multipart Abort: DELETE /{bucket}/{key}?uploadId=...
        if (req.method === "DELETE" && url.searchParams.has("uploadId")) {
          multipartUploads.delete(url.searchParams.get("uploadId"));
          res.writeHead(204);
          res.end();
          return;
        }

        const filePath = safePath(bucket, key);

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
          if (!fs.existsSync(filePath)) {
            res.writeHead(404);
            res.end("<Error><Code>NoSuchKey</Code></Error>");
            return;
          }
          const stat = fs.statSync(filePath);
          res.writeHead(200, { "Content-Length": stat.size });
          fs.createReadStream(filePath).pipe(res);
          return;
        }

        if (req.method === "HEAD") {
          if (!fs.existsSync(filePath)) {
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
          if (fs.existsSync(filePath)) fs.unlinkSync(filePath);
          res.writeHead(204);
          res.end();
          return;
        }

        res.writeHead(405);
        res.end();
      } catch (err) {
        res.writeHead(500);
        res.end(String(err));
      }
    });

    server.on("error", (err) => {
      if (err.code === "EADDRINUSE") {
        resolve(null); // Reuse existing S3/MinIO on port 9000
      } else {
        reject(err);
      }
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}

// =============================================================================
// 2. Local RESP2 Redis-Compatible TCP Server (Port 6379)
// =============================================================================
const kv = new Map(); // key -> { val: Buffer, expiresAt: number | null }
const buckets = new Map(); // rate-limit token buckets

function parseRespCommands(buffer) {
  const cmds = [];
  let offset = 0;

  while (offset < buffer.length) {
    if (buffer[offset] !== 42) {
      // Inline command fallback
      const nl = buffer.indexOf("\r\n", offset);
      if (nl === -1) break;
      const line = buffer.slice(offset, nl).toString("utf8").trim();
      if (line) cmds.push(line.split(/\s+/).map((s) => Buffer.from(s)));
      offset = nl + 2;
      continue;
    }

    const lineEnd = buffer.indexOf("\r\n", offset);
    if (lineEnd === -1) break;
    const count = Number(buffer.slice(offset + 1, lineEnd).toString("utf8"));
    let pos = lineEnd + 2;
    const args = [];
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
      const byteLen = Number(buffer.slice(pos + 1, lenEnd).toString("utf8"));
      const dataStart = lenEnd + 2;
      const dataEnd = dataStart + byteLen;
      if (dataEnd + 2 > buffer.length) {
        incomplete = true;
        break;
      }
      args.push(buffer.slice(dataStart, dataEnd));
      pos = dataEnd + 2;
    }

    if (incomplete) break;
    cmds.push(args);
    offset = pos;
  }

  return { cmds, rest: buffer.slice(offset) };
}

function getLive(key) {
  const entry = kv.get(key);
  if (!entry) return null;
  if (entry.expiresAt !== null && Date.now() > entry.expiresAt) {
    kv.delete(key);
    return null;
  }
  return entry.val;
}

function respBulk(buf) {
  if (buf === null) return Buffer.from("$-1\r\n");
  return Buffer.concat([Buffer.from(`$${buf.length}\r\n`), buf, Buffer.from("\r\n")]);
}

export function startLocalRedis(port = 6379) {
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket) => {
      let pending = Buffer.alloc(0);

      socket.on("data", (chunk) => {
        pending = Buffer.concat([pending, chunk]);
        const { cmds, rest } = parseRespCommands(pending);
        pending = rest;

        for (const args of cmds) {
          if (args.length === 0) continue;
          const cmd = args[0].toString("utf8").toUpperCase();

          if (cmd === "PING") {
            socket.write("+PONG\r\n");
          } else if (cmd === "SELECT" || cmd === "CLIENT" || cmd === "QUIT") {
            socket.write("+OK\r\n");
          } else if (cmd === "HELLO") {
            socket.write("*6\r\n$6\r\nserver\r\n$5\r\nredis\r\n$5\r\nproto\r\n:2\r\n$2\r\nid\r\n:1\r\n");
          } else if (cmd === "GET") {
            const key = args[1]?.toString("utf8") || "";
            socket.write(respBulk(getLive(key)));
          } else if (cmd === "GETDEL") {
            const key = args[1]?.toString("utf8") || "";
            const val = getLive(key);
            kv.delete(key);
            socket.write(respBulk(val));
          } else if (cmd === "SET") {
            const key = args[1]?.toString("utf8") || "";
            const val = args[2] || Buffer.alloc(0);
            let expiresAt = null;
            for (let i = 3; i < args.length - 1; i++) {
              const opt = args[i].toString("utf8").toUpperCase();
              if (opt === "EX") expiresAt = Date.now() + Number(args[i + 1].toString("utf8")) * 1000;
              if (opt === "PX") expiresAt = Date.now() + Number(args[i + 1].toString("utf8"));
            }
            kv.set(key, { val, expiresAt });
            socket.write("+OK\r\n");
          } else if (cmd === "SETEX") {
            const key = args[1]?.toString("utf8") || "";
            const ttl = Number(args[2]?.toString("utf8") || "0");
            const val = args[3] || Buffer.alloc(0);
            kv.set(key, { val, expiresAt: Date.now() + ttl * 1000 });
            socket.write("+OK\r\n");
          } else if (cmd === "DEL") {
            let removed = 0;
            for (let i = 1; i < args.length; i++) {
              if (kv.delete(args[i].toString("utf8"))) removed++;
            }
            socket.write(`:${removed}\r\n`);
          } else if (cmd === "PUBLISH") {
            socket.write(":1\r\n");
          } else if (cmd === "EVAL" || cmd === "EVALSHA") {
            // Token-bucket rate limiter script support
            const key = args[3]?.toString("utf8") || "default";
            const capacity = Number(args[4]?.toString("utf8") || "10");
            const refill = Number(args[5]?.toString("utf8") || "1");
            const nowMs = Number(args[6]?.toString("utf8") || String(Date.now()));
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
            socket.write("+OK\r\n");
          }
        }
      });

      socket.on("error", () => {});
    });

    server.on("error", (err) => {
      if (err.code === "EADDRINUSE") {
        resolve(null); // Reuse existing Redis on port 6379
      } else {
        reject(err);
      }
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}
