// Unified single-command dev launcher (`npm run dev`, Strict TypeScript).
// Starts local S3 (:9000) + local Redis (:6379) without extra Docker containers,
// then boots `sync-server` (:8080), `asset-worker`, and `apps/web` Vite (:5173).

import { spawn, type ChildProcess } from "node:child_process";
import type { Readable } from "node:stream";
import { startLocalRedis, startLocalS3 } from "./dev-services.ts";

const BASE_HOST_ENV_ALLOWLIST = [
  "PATH",
  "HOME",
  "USER",
  "SHELL",
  "TMPDIR",
  "TERM",
  "LANG",
  "LC_ALL",
  "CARGO_HOME",
  "RUSTUP_HOME",
  "RUSTFLAGS",
  "NODE_ENV",
  "TESSERA_ENV",
] as const;

function pickBaseHostEnv(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of BASE_HOST_ENV_ALLOWLIST) {
    const val = process.env[key];
    if (val !== undefined) {
      out[key] = val;
    }
  }
  return out;
}

function pickOptionalEnv(keys: readonly string[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of keys) {
    const val = process.env[key];
    if (val !== undefined && val.length > 0) {
      out[key] = val;
    }
  }
  return out;
}

function assertNoDevDefaultsInProduction(serviceName: string, env: Record<string, string>): void {
  const isProduction =
    process.env.NODE_ENV === "production" || process.env.TESSERA_ENV === "production";
  if (!isProduction) return;

  for (const [key, value] of Object.entries(env)) {
    if (value.includes("change_me_")) {
      throw new Error(
        `[tessera-dev] Refusing to start ${serviceName} in production with insecure default for ${key}`
      );
    }
  }
}

function buildSyncServerEnv(): NodeJS.ProcessEnv {
  const env: Record<string, string> = {
    ...pickBaseHostEnv(),
    ...pickOptionalEnv([
      "JWT_ED25519_PRIVATE_KEY_PEM",
      "TOTP_AES_256_KEY_HEX",
      "COOKIE_SECURE",
      "MINIO_BUCKET_RAW",
      "MINIO_BUCKET_ARTIFACTS",
      "MINIO_BUCKET_WORM",
      "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]),
    APP_DATABASE_URL:
      process.env.APP_DATABASE_URL ||
      "postgres://tessera_app_role:change_me_app_password@127.0.0.1:5432/tessera_db",
    REDIS_URL: process.env.REDIS_URL || "redis://127.0.0.1:6379/0",
    MINIO_ENDPOINT: process.env.MINIO_ENDPOINT || "http://127.0.0.1:9000",
    MINIO_ACCESS_KEY: process.env.MINIO_ACCESS_KEY || "tessera_minio_admin",
    MINIO_SECRET_KEY: process.env.MINIO_SECRET_KEY || "change_me_minio_secret_key",
    SYNC_SERVER_BIND_ADDR: process.env.SYNC_SERVER_BIND_ADDR || "127.0.0.1:8080",
    CORS_ALLOWED_ORIGINS:
      process.env.CORS_ALLOWED_ORIGINS || "http://localhost:5173,http://127.0.0.1:5173",
    RUST_LOG: process.env.RUST_LOG || "info,sync_server=info",
  };
  assertNoDevDefaultsInProduction("sync-server", env);
  return env;
}

function buildAssetWorkerEnv(): NodeJS.ProcessEnv {
  const env: Record<string, string> = {
    ...pickBaseHostEnv(),
    ...pickOptionalEnv([
      "WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM",
      "WORM_CHECKPOINT_KEY_ID",
      "MINIO_BUCKET_RAW",
      "MINIO_BUCKET_ARTIFACTS",
      "MINIO_BUCKET_WORM",
      "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]),
    WORKER_DATABASE_URL:
      process.env.WORKER_DATABASE_URL ||
      "postgres://tessera_worker_role:change_me_worker_password@127.0.0.1:5432/tessera_db",
    REDIS_URL: process.env.REDIS_URL || "redis://127.0.0.1:6379/0",
    MINIO_ENDPOINT: process.env.MINIO_ENDPOINT || "http://127.0.0.1:9000",
    MINIO_ACCESS_KEY: process.env.MINIO_ACCESS_KEY || "tessera_minio_admin",
    MINIO_SECRET_KEY: process.env.MINIO_SECRET_KEY || "change_me_minio_secret_key",
    RUST_LOG: process.env.RUST_LOG || "info,asset_worker=info",
  };
  assertNoDevDefaultsInProduction("asset-worker", env);
  return env;
}

function buildWebEnv(): NodeJS.ProcessEnv {
  return {
    ...pickBaseHostEnv(),
    ...pickOptionalEnv(["VITE_API_BASE_URL", "VITE_WS_BASE_URL"]),
  };
}

const children: ChildProcess[] = [];
let shuttingDown = false;

function prefixStream(stream: Readable | null, label: string, color: string): void {
  if (!stream) return;
  let buf = "";
  stream.on("data", (chunk: Buffer | string) => {
    buf += chunk.toString("utf8");
    const lines = buf.split("\n");
    buf = lines.pop() ?? "";
    for (const line of lines) {
      if (line.trim().length > 0) {
        process.stdout.write(`\x1b[${color}m[${label}]\x1b[0m ${line}\n`);
      }
    }
  });
}

function launch(
  label: string,
  color: string,
  cmd: string,
  args: string[],
  env: NodeJS.ProcessEnv,
  cwd: string = process.cwd()
): ChildProcess {
  const child = spawn(cmd, args, {
    cwd,
    env,
    stdio: ["ignore", "pipe", "pipe"],
    detached: true,
  });
  prefixStream(child.stdout, label, color);
  prefixStream(child.stderr, label, color);
  child.on("exit", (code) => {
    if (!shuttingDown && code !== 0) {
      console.error(`\x1b[31m[${label}] exited with code ${String(code)}\x1b[0m`);
    }
  });
  children.push(child);
  return child;
}

async function main(): Promise<void> {
  const syncServerEnv = buildSyncServerEnv();
  const assetWorkerEnv = buildAssetWorkerEnv();
  const webEnv = buildWebEnv();

  const s3Server = await startLocalS3(9000);
  const redisServer = await startLocalRedis(6379);

  console.log("\x1b[32m[tessera-dev]\x1b[0m Local S3    : http://127.0.0.1:9000 (disk: .tessera-data/s3)");
  console.log("\x1b[32m[tessera-dev]\x1b[0m Local Redis : redis://127.0.0.1:6379");
  console.log("\x1b[32m[tessera-dev]\x1b[0m PostgreSQL  : 127.0.0.1:5432/tessera_db");
  console.log(
    `\x1b[32m[tessera-dev]\x1b[0m Starting sync-server (${syncServerEnv.SYNC_SERVER_BIND_ADDR}), asset-worker, & apps/web (:5173)...\n`
  );

  launch("sync-server", "36", "cargo", ["run", "-p", "sync-server"], syncServerEnv);
  launch("asset-worker", "35", "cargo", ["run", "-p", "asset-worker"], assetWorkerEnv);
  launch("web", "33", "npm", ["--prefix", "apps/web", "run", "dev"], webEnv);

  const shutdown = (): void => {
    if (shuttingDown) return;
    shuttingDown = true;
    console.log("\n\x1b[33m[tessera-dev]\x1b[0m Shutting down all TESSERA processes...");
    for (const child of children) {
      if (!child.pid) continue;
      try {
        process.kill(-child.pid, "SIGTERM");
      } catch {
        try {
          child.kill("SIGTERM");
        } catch {
          // ignore
        }
      }
    }
    s3Server?.close();
    redisServer?.close();
    setTimeout(() => {
      for (const child of children) {
        if (!child.pid) continue;
        try {
          process.kill(-child.pid, "SIGKILL");
        } catch {
          // ignore
        }
      }
      process.exit(0);
    }, 500);
  };

  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}

main().catch((err: unknown) => {
  console.error("[tessera-dev] fatal:", err);
  process.exit(1);
});
