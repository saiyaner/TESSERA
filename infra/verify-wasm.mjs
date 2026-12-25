import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const manifestPath = path.join(root, "infra", "wasm-checksums.sha256");
const lines = readFileSync(manifestPath, "utf8")
  .split(/\r?\n/)
  .map((line) => line.trim())
  .filter((line) => line.length > 0 && !line.startsWith("#"));

if (lines.length === 0) {
  console.error("No checksum entries found in infra/wasm-checksums.sha256");
  process.exit(1);
}

let failures = 0;

for (const line of lines) {
  const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
  if (!match) {
    console.error(`Invalid checksum entry: ${line}`);
    failures += 1;
    continue;
  }

  const expected = match[1].toLowerCase();
  const relativePath = match[2].trim();
  const target = path.resolve(root, relativePath);

  if (!target.startsWith(root + path.sep)) {
    console.error(`Refusing path outside repository: ${relativePath}`);
    failures += 1;
    continue;
  }

  let actual;
  try {
    actual = createHash("sha256").update(readFileSync(target)).digest("hex");
  } catch (error) {
    console.error(`Failed to read ${relativePath}: ${error instanceof Error ? error.message : String(error)}`);
    failures += 1;
    continue;
  }

  if (actual !== expected) {
    console.error(`WASM checksum mismatch for ${relativePath}`);
    console.error(`  expected: ${expected}`);
    console.error(`  actual:   ${actual}`);
    failures += 1;
  } else {
    console.log(`OK ${relativePath} (${actual})`);
  }
}

if (failures > 0) {
  console.error(`WASM integrity check failed: ${failures} problem(s)`);
  process.exit(1);
}

console.log(`Verified ${lines.length} WASM artifact(s) from infra/wasm-checksums.sha256`);
