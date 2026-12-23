// Unified single-command dev launcher (`npm run dev`, Strict TypeScript).
// Starts or reuses S3 (:9000) + Redis (:6379), checks PostgreSQL (:5432),
// runs one throttled sequential `cargo build` (avoiding parallel lock contention),
// then boots `sync-server` (:8080), `asset-worker`, and `apps/web` Vite (:5173).

import { spawn, type ChildProcess } from "node:child_process";
import net from "node:net";
import os from "node:os";
import path from "node:path";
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

function checkTcpPortOpen(host: string, port: number, timeoutMs = 400): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;

    const finish = (open: boolean): void => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(open);
    };

    socket.setTimeout(timeoutMs);
    socket.once("connect", () => finish(true));
    socket.once("timeout", () => finish(false));
    socket.once("error", () => finish(false));
    socket.connect(port, host);
  });
}

function parseDatabaseHostPort(databaseUrl: string | undefined): { host: string; port: number } {
  if (!databaseUrl) return { host: "127.0.0.1", port: 5432 };
  try {
    const parsed = new URL(databaseUrl);
    return {
      host: parsed.hostname || "127.0.0.1",
      port: parsed.port ? Number(parsed.port) : 5432,
    };
  } catch {
    return { host: "127.0.0.1", port: 5432 };
  }
}

function parseBindHostPort(bindAddr: string | undefined): { host: string; port: number } {
  if (!bindAddr) return { host: "127.0.0.1", port: 8080 };
  const lastColon = bindAddr.lastIndexOf(":");
  if (lastColon === -1) return { host: "127.0.0.1", port: 8080 };
  const rawHost = bindAddr.slice(0, lastColon).trim();
  const port = Number(bindAddr.slice(lastColon + 1).trim());
  const host = rawHost === "0.0.0.0" || rawHost.length === 0 ? "127.0.0.1" : rawHost;
  return {
    host,
    port: Number.isFinite(port) && port > 0 ? port : 8080,
  };
}

function resolveDebugBinary(name: string): string {
  const ext = process.platform === "win32" ? ".exe" : "";
  return path.resolve(process.cwd(), "target", "debug", `${name}${ext}`);
}

function runSequentialCargoBuild(env: NodeJS.ProcessEnv): Promise<number> {
  return new Promise((resolve) => {
    const child = spawn("cargo", ["build", "-p", "sync-server", "-p", "asset-worker"], {
      cwd: process.cwd(),
      env,
      stdio: ["ignore", "pipe", "pipe"],
      detached: true,
    });
    prefixStream(child.stdout, "cargo-build", "34");
    prefixStream(child.stderr, "cargo-build", "34");
    children.push(child);
    child.on("exit", (code) => {
      const idx = children.indexOf(child);
      if (idx !== -1) children.splice(idx, 1);
      resolve(code ?? 1);
    });
    child.on("error", (err) => {
      console.error(`\x1b[31m[cargo-build] failed to spawn cargo: ${err.message}\x1b[0m`);
      const idx = children.indexOf(child);
      if (idx !== -1) children.splice(idx, 1);
      resolve(1);
    });
  });
}

async function main(): Promise<void> {
  const syncServerEnv = buildSyncServerEnv();
  const assetWorkerEnv = buildAssetWorkerEnv();
  const webEnv = buildWebEnv();

  const webPortBusy = await checkTcpPortOpen("127.0.0.1", 5173);
  if (webPortBusy) {
    console.error(
      "\x1b[31m[tessera-dev] Port 5173 is already in use. Stop the existing Vite dev server before running 'npm run dev'.\x1b[0m"
    );
    process.exit(1);
  }

  const s3Server = await startLocalS3(9000);
  const redisServer = await startLocalRedis(6379);

  const shutdown = (exitCode = 0): void => {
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
      process.exit(exitCode);
    }, 500);
  };

  process.on("SIGINT", () => shutdown(0));
  process.on("SIGTERM", () => shutdown(0));

  console.log(
    `\x1b[32m[tessera-dev]\x1b[0m S3          : ${
      s3Server
        ? "http://127.0.0.1:9000 (local disk: .tessera-data/s3)"
        : "reusing existing service on 127.0.0.1:9000"
    }`
  );
  console.log(
    `\x1b[32m[tessera-dev]\x1b[0m Redis       : ${
      redisServer
        ? "redis://127.0.0.1:6379 (local in-memory)"
        : "reusing existing service on 127.0.0.1:6379"
    }`
  );

  const { host: pgHost, port: pgPort } = parseDatabaseHostPort(syncServerEnv.APP_DATABASE_URL);
  const pgReachable = await checkTcpPortOpen(pgHost, pgPort, 600);

  if (!pgReachable) {
    console.log(
      `\x1b[33m[tessera-dev] PostgreSQL on ${pgHost}:${pgPort} is not reachable. Start it with 'docker start postgres-dev' for live backend sync. Starting web dev server (:5173) in UI Sandbox-ready mode...\x1b[0m\n`
    );
    launch("web", "33", "npm", ["--prefix", "apps/web", "run", "dev"], webEnv);
    return;
  }

  console.log(`\x1b[32m[tessera-dev]\x1b[0m PostgreSQL  : ${pgHost}:${pgPort}/tessera_db (reachable)`);

  const defaultJobs = String(Math.max(2, Math.floor(os.cpus().length / 2)));
  const cargoBuildJobs = process.env.CARGO_BUILD_JOBS || defaultJobs;
  console.log(
    `\x1b[32m[tessera-dev]\x1b[0m Building sync-server & asset-worker sequentially (CARGO_BUILD_JOBS=${cargoBuildJobs})...`
  );

  const buildCode = await runSequentialCargoBuild({
    ...pickBaseHostEnv(),
    CARGO_BUILD_JOBS: cargoBuildJobs,
  });

  if (shuttingDown) return;
  if (buildCode !== 0) {
    console.error(
      `\x1b[31m[tessera-dev] Rust backend build failed with exit code ${String(buildCode)}.\x1b[0m`
    );
    shutdown(buildCode);
    return;
  }

  const { host: syncHost, port: syncPort } = parseBindHostPort(syncServerEnv.SYNC_SERVER_BIND_ADDR);
  const syncPortBusy = await checkTcpPortOpen(syncHost, syncPort);

  console.log(
    `\x1b[32m[tessera-dev]\x1b[0m Starting sync-server (${syncServerEnv.SYNC_SERVER_BIND_ADDR}), asset-worker, & apps/web (:5173)...\n`
  );

  if (syncPortBusy) {
    console.log(
      `\x1b[33m[tessera-dev] Port ${syncHost}:${syncPort} is already in use; reusing existing sync-server.\x1b[0m`
    );
  } else {
    launch("sync-server", "36", resolveDebugBinary("sync-server"), [], syncServerEnv);
  }
  launch("asset-worker", "35", resolveDebugBinary("asset-worker"), [], assetWorkerEnv);
  launch("web", "33", "npm", ["--prefix", "apps/web", "run", "dev"], webEnv);
}

main().catch((err: unknown) => {
  console.error("[tessera-dev] fatal:", err);
  process.exit(1);
});
