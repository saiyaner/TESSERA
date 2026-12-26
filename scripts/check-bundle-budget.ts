// Production web bundle budget & sandbox fixture isolation guard.
//
// Reads `apps/web/dist/assets/*.js` after `npm run build` and enforces:
//   1. Every single JS chunk is <= 750 KiB raw (750 * 1024 bytes).
//   2. Total gzipped JS across all chunks (Node zlib.gzipSync) is <= 650 KiB.
//   3. Zero sandbox fixture markers from `apps/web/src/sandbox/fixtures.ts`
//      leak into any production JS chunk.
//
// Exits 0 when all checks pass and 1 otherwise.

import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";

const MAX_CHUNK_RAW_BYTES = 750 * 1024; // 750 KiB = 768,000 B
// Current production baseline (18 JS chunks): ~581 KiB gzip; 650 KiB keeps
// ~12% headroom while still catching bundle bloat regressions.
const TOTAL_GZIP_BUDGET_BYTES = 650 * 1024; // 650 KiB = 665,600 B

// Fixture-only payload markers sourced from `apps/web/src/sandbox/fixtures.ts`.
// Normal UI strings such as "UI Sandbox Mode" are intentionally NOT listed
// because they legitimately appear in production UI labels/messages.
const SANDBOX_FIXTURE_MARKERS = [
  "SEED_USERS",
  "DEMO_ORG_NAME",
  "sandbox/fixtures",
  "org-0001-tessera-automotive",
  "ws-0001-ev-powertrain",
  "scene-0001-chassis-v8",
  "branch-0001-main",
  "branch-0002-feat-aero",
  "av-0003-chassis-v3",
  "u-sandbox-preview",
  "sandbox@non-production.local",
  "Kinetix Automotive Lab",
  "kinetix.studio",
  "kinetix/ev09",
  "EV-09 Carbon Monocoque Chassis",
  "Titanium Brake Rotor",
  "Tactile Cockpit Console Unit",
  "OEM Executive Review",
  "NDA-2026",
] as const;

interface ChunkStat {
  readonly file: string;
  readonly rawBytes: number;
  readonly gzipBytes: number;
}

interface SandboxLeak {
  readonly file: string;
  readonly marker: string;
}

function formatKb(bytes: number): string {
  return `${(bytes / 1024).toFixed(2)} kB`;
}

function formatBytesWithKb(bytes: number): string {
  return `${formatKb(bytes)} (${bytes.toLocaleString("en-US")} B)`;
}

function renderTable(
  headers: readonly string[],
  rows: readonly (readonly string[])[],
): string {
  const widths = headers.map((header, index) => {
    const cellWidths = rows.map((row) => (row[index] ?? "").length);
    return Math.max(header.length, ...cellWidths);
  });
  const formatRow = (cells: readonly string[]): string =>
    cells
      .map((cell, index) => cell.padEnd(widths[index] ?? 0))
      .join("  ")
      .trimEnd();
  const separator = widths.map((width) => "-".repeat(width)).join("  ");
  return [
    formatRow(headers),
    separator,
    ...rows.map((row) => formatRow(row)),
  ].join("\n");
}

function main(): void {
  const repoRoot = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    "..",
  );
  const assetsDir = path.join(repoRoot, "apps", "web", "dist", "assets");
  const relAssetsDir = path
    .relative(repoRoot, assetsDir)
    .split(path.sep)
    .join("/");

  if (!fs.existsSync(assetsDir)) {
    console.error(
      `FAIL: assets directory not found: ${relAssetsDir} (run "npm run build" first)`,
    );
    process.exitCode = 1;
    return;
  }

  const jsFiles = fs
    .readdirSync(assetsDir)
    .filter((entry) => entry.endsWith(".js"))
    .sort();
  if (jsFiles.length === 0) {
    console.error(`FAIL: no JavaScript chunks found in ${relAssetsDir}`);
    process.exitCode = 1;
    return;
  }

  const stats: ChunkStat[] = [];
  const leaks: SandboxLeak[] = [];
  let totalRawBytes = 0;
  let totalGzipBytes = 0;

  for (const file of jsFiles) {
    const buffer = fs.readFileSync(path.join(assetsDir, file));
    const gzipBytes = zlib.gzipSync(buffer).length;
    stats.push({ file, rawBytes: buffer.length, gzipBytes });
    totalRawBytes += buffer.length;
    totalGzipBytes += gzipBytes;

    const content = buffer.toString("utf8");
    for (const marker of SANDBOX_FIXTURE_MARKERS) {
      if (content.includes(marker)) {
        leaks.push({ file, marker });
      }
    }
  }

  const [first, ...rest] = stats;
  if (!first) {
    console.error(`FAIL: no JavaScript chunk stats computed in ${relAssetsDir}`);
    process.exitCode = 1;
    return;
  }
  const largest = rest.reduce(
    (best, current) => (current.rawBytes > best.rawBytes ? current : best),
    first,
  );
  const oversizedChunks = stats.filter(
    (chunk) => chunk.rawBytes > MAX_CHUNK_RAW_BYTES,
  );
  const chunkOk = oversizedChunks.length === 0;
  const gzipOk = totalGzipBytes <= TOTAL_GZIP_BUDGET_BYTES;
  const leaksOk = leaks.length === 0;
  const passed = chunkOk && gzipOk && leaksOk;
  const leakingFiles = new Set(leaks.map((leak) => leak.file));

  const rows: string[][] = [
    [
      "Largest JS chunk (raw)",
      `${formatBytesWithKb(largest.rawBytes)} - ${largest.file}`,
      formatBytesWithKb(MAX_CHUNK_RAW_BYTES),
      chunkOk ? "PASS" : "FAIL",
    ],
    [
      "Total raw JS",
      `${formatBytesWithKb(totalRawBytes)} (${stats.length} chunks)`,
      "informational",
      "INFO",
    ],
    [
      "Total gzip JS",
      formatBytesWithKb(totalGzipBytes),
      formatBytesWithKb(TOTAL_GZIP_BUDGET_BYTES),
      gzipOk ? "PASS" : "FAIL",
    ],
    [
      "Sandbox fixture leaks",
      leaksOk
        ? `0 markers in ${stats.length} chunks`
        : `${leaks.length} markers in ${leakingFiles.size} chunk(s)`,
      "0 markers",
      leaksOk ? "PASS" : "FAIL",
    ],
    ["Overall", "-", "-", passed ? "PASS" : "FAIL"],
  ];

  console.log(
    `Bundle budget check: ${relAssetsDir} (${stats.length} production JS chunks)`,
  );
  console.log(renderTable(["Metric", "Actual", "Budget", "Status"], rows));

  if (!passed) {
    console.error("\nFailures:");
    for (const chunk of oversizedChunks) {
      console.error(
        `  - ${chunk.file}: ${formatBytesWithKb(chunk.rawBytes)} exceeds raw chunk budget ${formatBytesWithKb(MAX_CHUNK_RAW_BYTES)}`,
      );
    }
    if (!gzipOk) {
      console.error(
        `  - Total gzip JS ${formatBytesWithKb(totalGzipBytes)} exceeds budget ${formatBytesWithKb(TOTAL_GZIP_BUDGET_BYTES)}`,
      );
    }
    for (const leak of leaks) {
      console.error(
        `  - Sandbox fixture marker "${leak.marker}" leaked into ${leak.file}`,
      );
    }
    process.exitCode = 1;
    return;
  }

  console.log(
    "\nPASS: bundle budget and sandbox fixture isolation checks passed.",
  );
}

main();
