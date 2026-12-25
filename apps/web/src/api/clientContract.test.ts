import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = resolve(fileURLToPath(new URL("../../../../", import.meta.url)));

const HTTP_METHODS = new Set([
  "GET",
  "POST",
  "PUT",
  "PATCH",
  "DELETE",
  "OPTIONS",
  "HEAD",
]);

const WS_TS_EXPORTED_TYPES = [
  "WsMessageType",
  "WsFrameHeader",
  "NodeLockProof",
  "ReplayFromSequence",
  "AcquireNodeLockRequest",
  "RenewNodeLockRequest",
  "ReleaseNodeLockRequest",
  "FrameAck",
  "WsEvent",
] as const;

function readRepoFile(relativePath: string): string {
  return readFileSync(resolve(REPO_ROOT, relativePath), "utf8");
}

function normalizePath(path: string): string {
  return path.replace(/\{[^{}]+\}/g, "{param}");
}

interface OpenApiOperation {
  method: string;
  path: string;
}

function parseOpenApiOperations(yaml: string): OpenApiOperation[] {
  const operations: OpenApiOperation[] = [];
  let inPaths = false;
  let currentPath: string | null = null;

  for (const raw of yaml.split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const indent = raw.length - raw.trimStart().length;

    if (indent === 0) {
      inPaths = trimmed === "paths:";
      currentPath = null;
      continue;
    }
    if (!inPaths) continue;

    if (indent === 2 && trimmed.endsWith(":")) {
      currentPath = trimmed.slice(0, -1).trim();
      continue;
    }
    if (indent === 4 && currentPath && trimmed.endsWith(":")) {
      const method = trimmed.slice(0, -1).trim().toUpperCase();
      if (HTTP_METHODS.has(method)) {
        operations.push({ method, path: currentPath });
      }
    }
  }
  return operations;
}

function findMatching(
  source: string,
  openIndex: number,
  openChar: string,
  closeChar: string
): number {
  let depth = 0;
  let quote: string | null = null;
  for (let i = openIndex; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (quote) {
      if (ch === "\\") {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
      continue;
    }
    if (ch === openChar) depth += 1;
    else if (ch === closeChar) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  throw new Error(`Unbalanced ${openChar}${closeChar} starting at offset ${openIndex}`);
}

function findTypeArgumentEnd(source: string, openIndex: number): number {
  let angleDepth = 0;
  for (let i = openIndex; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (ch === "<") {
      angleDepth += 1;
    } else if (ch === ">") {
      if (source.charAt(i - 1) === "=") continue;
      angleDepth -= 1;
      if (angleDepth === 0) return i;
    }
  }
  throw new Error(`Unterminated type arguments starting at offset ${openIndex}`);
}

function splitTopLevel(source: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  let quote: string | null = null;

  for (let i = 0; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (quote) {
      if (ch === "\\") {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") depth += 1;
    else if (ch === ")" || ch === "]" || ch === "}") depth -= 1;
    else if (ch === "," && depth === 0) {
      parts.push(source.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(source.slice(start).trim());
  return parts;
}

interface LiteralSegment {
  kind: "string" | "template";
  value: string;
}

function extractLiteralSegments(expr: string): LiteralSegment[] {
  const segments: LiteralSegment[] = [];
  let i = 0;
  while (i < expr.length) {
    const ch = expr.charAt(i);
    if (ch === '"' || ch === "'" || ch === "`") {
      const quote = ch;
      let j = i + 1;
      let value = "";
      while (j < expr.length && expr.charAt(j) !== quote) {
        if (expr.charAt(j) === "\\") {
          value += expr.charAt(j) + expr.charAt(j + 1);
          j += 2;
          continue;
        }
        value += expr.charAt(j);
        j += 1;
      }
      segments.push({ kind: quote === "`" ? "template" : "string", value });
      i = j + 1;
      continue;
    }
    i += 1;
  }
  return segments;
}

function materializePath(segment: LiteralSegment): string {
  let value = segment.value;
  if (segment.kind === "template") {
    value = value.replace(/\$\{([^}]*)\}/g, (_match: string, expression: string) => {
      const inner = expression.trim();
      if (/(^|[^A-Za-z0-9_$])qs$/.test(inner) || /Query(?:String)?$/.test(inner)) {
        return "";
      }
      return "{param}";
    });
  }
  const [pathname] = value.split("?");
  return pathname ?? "";
}

function resolveClientPaths(pathExpr: string, callIndex: number, source: string): string[] {
  const trimmed = pathExpr.trim();
  if (trimmed.startsWith('"') || trimmed.startsWith("'") || trimmed.startsWith("`")) {
    return extractLiteralSegments(trimmed)
      .map(materializePath)
      .filter((path) => path.startsWith("/"));
  }
  if (!/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(trimmed)) {
    throw new Error(`Unsupported client path expression at offset ${callIndex}: ${trimmed}`);
  }

  const before = source.slice(0, callIndex);
  const methodStart = Math.max(
    before.lastIndexOf("\n  async "),
    before.lastIndexOf("\n  private async ")
  );
  const methodPrefix = methodStart >= 0 ? before.slice(methodStart) : before;
  const declarationPattern = new RegExp(`(?:^|\\n)\\s*const\\s+${trimmed}\\s*=\\s*([\\s\\S]*?);`);
  const match = declarationPattern.exec(methodPrefix);
  if (!match) {
    throw new Error(`Could not resolve client path variable '${trimmed}' at offset ${callIndex}`);
  }
  const initializer = match[1] ?? "";
  const paths = extractLiteralSegments(initializer)
    .map(materializePath)
    .filter((path) => path.startsWith("/"));
  if (paths.length === 0) {
    throw new Error(`Client path variable '${trimmed}' contained no path literal`);
  }
  return paths;
}

function extractClientOperations(source: string): Set<string> {
  const requestStart = source.indexOf("private async request<T>(");
  if (requestStart < 0) {
    throw new Error("Could not locate private async request<T> in client.ts");
  }
  const requestParamsOpen = source.indexOf("(", requestStart);
  const requestParamsClose = findMatching(source, requestParamsOpen, "(", ")");
  const requestBrace = source.indexOf("{", requestParamsClose);
  if (requestBrace < 0) {
    throw new Error("Could not locate private request method body in client.ts");
  }
  const requestEnd = findMatching(source, requestBrace, "{", "}");

  const baseMatch = /const DEFAULT_API_BASE = "([^"]+)"/.exec(source);
  if (!baseMatch) {
    throw new Error("Could not locate DEFAULT_API_BASE in client.ts");
  }
  const baseUrl = new URL(baseMatch[1] ?? "http://localhost:8080/api/v1");
  const basePath = baseUrl.pathname.replace(/\/+$/, "");
  if (basePath !== "/api/v1") {
    throw new Error(`Expected DEFAULT_API_BASE path /api/v1, got ${basePath}`);
  }

  const operations = new Set<string>();
  let searchFrom = 0;
  for (;;) {
    const callStart = source.indexOf("this.request", searchFrom);
    if (callStart < 0) break;
    if (callStart > requestStart && callStart < requestEnd) {
      searchFrom = callStart + "this.request".length;
      continue;
    }

    let cursor = callStart + "this.request".length;
    if (source.charAt(cursor) === "<") {
      cursor = findTypeArgumentEnd(source, cursor) + 1;
    }
    if (source.charAt(cursor) !== "(") {
      throw new Error(`Expected call parentheses after this.request at offset ${callStart}`);
    }
    const close = findMatching(source, cursor, "(", ")");
    const args = splitTopLevel(source.slice(cursor + 1, close));
    const pathExpr = args[0] ?? "";
    const optionsExpr = args.slice(1).join(",");

    const methodMatch = /\bmethod:\s*["'](GET|POST|PUT|PATCH|DELETE)["']/.exec(optionsExpr);
    if (!methodMatch) {
      throw new Error(`Missing HTTP method in this.request call near offset ${callStart}`);
    }
    const method = methodMatch[1] ?? "";
    const paths = resolveClientPaths(pathExpr, callStart, source);
    if (paths.length === 0) {
      throw new Error(`No path resolved for this.request call near offset ${callStart}: ${pathExpr}`);
    }
    for (const path of paths) {
      operations.add(`${method} ${normalizePath(`${basePath}${path}`)}`);
    }
    searchFrom = close + 1;
  }
  return operations;
}

interface TsProtocol {
  interfaces: Map<string, string[]>;
  aliases: Map<string, string>;
  exportedNames: Set<string>;
}

function parseTsProtocol(source: string): TsProtocol {
  const interfaces = new Map<string, string[]>();
  const aliases = new Map<string, string>();
  const exportedNames = new Set<string>();
  const lines = source.split(/\r?\n/);

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i] ?? "";
    if (line.startsWith("export interface ")) {
      const rest = line.slice("export interface ".length);
      const braceIndex = rest.indexOf("{");
      const name = (braceIndex >= 0 ? rest.slice(0, braceIndex) : rest).trim();
      const fields: string[] = [];
      i += 1;
      while (i < lines.length) {
        const inner = (lines[i] ?? "").trim();
        if (inner.startsWith("}")) break;
        if (inner && !inner.startsWith("/") && !inner.startsWith("*")) {
          const colon = inner.indexOf(":");
          if (colon > 0) {
            const fieldName = inner.slice(0, colon).trim().replace(/\?$/, "");
            if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(fieldName)) fields.push(fieldName);
          }
        }
        i += 1;
      }
      exportedNames.add(name);
      interfaces.set(name, fields);
      continue;
    }
    if (line.startsWith("export type ")) {
      const rest = line.slice("export type ".length);
      const equalsIndex = rest.indexOf(" = ");
      const semicolonIndex = rest.lastIndexOf(";");
      if (equalsIndex < 0 || semicolonIndex <= equalsIndex) {
        throw new Error(`Malformed TypeScript type alias line: ${line}`);
      }
      const name = rest.slice(0, equalsIndex).trim();
      const body = rest.slice(equalsIndex + 3, semicolonIndex).trim();
      exportedNames.add(name);
      aliases.set(name, body);
    }
  }
  return { interfaces, aliases, exportedNames };
}

function extractStringLiterals(source: string): string[] {
  const values: string[] = [];
  let i = 0;
  while (i < source.length) {
    if (source.charAt(i) === '"') {
      let j = i + 1;
      let value = "";
      while (j < source.length && source.charAt(j) !== '"') {
        if (source.charAt(j) === "\\") {
          value += source.charAt(j + 1);
          j += 2;
          continue;
        }
        value += source.charAt(j);
        j += 1;
      }
      values.push(value);
      i = j + 1;
      continue;
    }
    i += 1;
  }
  return values;
}

function splitTopLevelPipe(source: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (ch === "{") depth += 1;
    else if (ch === "}" && depth > 0) depth -= 1;
    else if (ch === "|" && depth === 0) {
      parts.push(source.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(source.slice(start).trim());
  return parts;
}

function parseWsEventUnion(aliasBody: string): Map<string, string[]> {
  const variants = new Map<string, string[]>();
  for (const part of splitTopLevelPipe(aliasBody)) {
    const eventMarker = 'event: "';
    const eventStart = part.indexOf(eventMarker);
    if (eventStart < 0) throw new Error(`Malformed WsEvent union arm: ${part.slice(0, 80)}`);
    const nameStart = eventStart + eventMarker.length;
    const nameEnd = part.indexOf('"', nameStart);
    if (nameEnd < 0) throw new Error("Unterminated WsEvent event name");
    const name = part.slice(nameStart, nameEnd);

    const dataMarker = "data: {";
    const dataStart = part.indexOf(dataMarker);
    if (dataStart < 0) throw new Error(`WsEvent arm ${name} is missing data`);
    const openBrace = dataStart + dataMarker.length - 1;
    const closeRel = part.slice(openBrace + 1).indexOf("}");
    if (closeRel < 0) throw new Error(`WsEvent arm ${name} is missing closing brace`);
    const fieldsSource = part.slice(openBrace + 1, openBrace + 1 + closeRel);
    const fields = fieldsSource
      .split(";")
      .map((entry) => entry.trim())
      .filter((entry) => entry.length > 0)
      .map((entry) => (entry.split(":")[0] ?? "").trim().replace(/\?$/, ""));
    variants.set(name, fields);
  }
  return variants;
}

interface RustVariant {
  name: string;
  fields: string[];
}

interface RustType {
  kind: "struct" | "enum";
  fields: string[];
  optionalFields: string[];
  variants: RustVariant[];
  screamingSnake: boolean;
}

function findMatchingRustBrace(source: string, openIndex: number): number {
  let depth = 0;
  let inString = false;
  let inLineComment = false;
  for (let i = openIndex; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (inLineComment) {
      if (ch === "\n") inLineComment = false;
      continue;
    }
    if (inString) {
      if (ch === "\\") {
        i += 1;
        continue;
      }
      if (ch === '"') inString = false;
      continue;
    }
    if (ch === "/" && source.charAt(i + 1) === "/") {
      inLineComment = true;
      i += 1;
      continue;
    }
    if (ch === '"') {
      inString = true;
      continue;
    }
    if (ch === "{") depth += 1;
    else if (ch === "}") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  throw new Error(`Unbalanced Rust braces starting at offset ${openIndex}`);
}

function parseRustItems(source: string): Map<string, RustType> {
  const items = new Map<string, RustType>();
  const declarationPattern = /^pub (struct|enum) ([A-Za-z0-9_]+)\s*\{/gm;
  let match: RegExpExecArray | null;
  while ((match = declarationPattern.exec(source)) !== null) {
    const keyword = match[1] ?? "";
    const name = match[2] ?? "";
    const openBrace = source.indexOf("{", match.index);
    const closeBrace = findMatchingRustBrace(source, openBrace);
    const body = source.slice(openBrace + 1, closeBrace);

    const linesBefore = source.slice(0, match.index).split(/\r?\n/);
    if (linesBefore[linesBefore.length - 1] === "") linesBefore.pop();
    const attrs: string[] = [];
    for (let i = linesBefore.length - 1; i >= 0; i -= 1) {
      const trimmed = (linesBefore[i] ?? "").trim();
      if (!trimmed) break;
      if (trimmed.startsWith("#[") || trimmed.startsWith("///") || trimmed.startsWith("//")) {
        attrs.push(trimmed);
      } else {
        break;
      }
    }
    const attributeText = attrs.join("\n");

    if (keyword === "struct") {
      const fields: string[] = [];
      const optionalFields: string[] = [];
      for (const rawLine of body.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line || line.startsWith("//") || line.startsWith("#[")) continue;
        const fieldMatch = /^pub\s+([A-Za-z0-9_]+)\s*:\s*(.+),?$/.exec(line);
        if (!fieldMatch) continue;
        const fieldName = fieldMatch[1] ?? "";
        const fieldType = fieldMatch[2] ?? "";
        fields.push(fieldName);
        if (fieldType.includes("Option<")) optionalFields.push(fieldName);
      }
      items.set(name, {
        kind: "struct",
        fields,
        optionalFields,
        variants: [],
        screamingSnake: false,
      });
    } else {
      const variants: RustVariant[] = [];
      let braceDepth = 0;
      for (const rawLine of body.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line || line.startsWith("//") || line.startsWith("#[")) continue;
        const opens = (line.match(/\{/g) ?? []).length;
        const closes = (line.match(/\}/g) ?? []).length;
        if (braceDepth === 0) {
          const variantMatch = /^([A-Za-z0-9_]+)/.exec(line);
          if (variantMatch) {
            variants.push({ name: variantMatch[1] ?? "", fields: [] });
          }
        } else if (braceDepth === 1) {
          const fieldMatch = /^([A-Za-z0-9_]+)\s*:\s*.+$/.exec(line);
          const lastVariant = variants[variants.length - 1];
          if (fieldMatch && lastVariant) {
            const fieldName = fieldMatch[1] ?? "";
            if (!lastVariant.fields.includes(fieldName)) lastVariant.fields.push(fieldName);
          }
        }
        braceDepth += opens - closes;
      }
      items.set(name, {
        kind: "enum",
        fields: [],
        optionalFields: [],
        variants,
        screamingSnake: attributeText.includes('rename_all = "SCREAMING_SNAKE_CASE"'),
      });
    }
    declarationPattern.lastIndex = closeBrace + 1;
  }
  return items;
}

function toScreamingSnakeCase(name: string): string {
  let output = "";
  for (let i = 0; i < name.length; i += 1) {
    const ch = name.charAt(i);
    if (ch >= "A" && ch <= "Z" && i > 0) {
      const prev = name.charAt(i - 1);
      const next = name.charAt(i + 1);
      const prevLower = prev >= "a" && prev <= "z";
      const prevDigit = prev >= "0" && prev <= "9";
      const prevUpper = prev >= "A" && prev <= "Z";
      const nextLower = next >= "a" && next <= "z";
      if (prevLower || prevDigit || (prevUpper && nextLower)) output += "_";
    }
    output += ch.toUpperCase();
  }
  return output;
}

function expectSameFieldNames(context: string, expected: string[], actual: string[]): void {
  const expectedSet = new Set(expected);
  const actualSet = new Set(actual);
  const missing = [...expectedSet].filter((name) => !actualSet.has(name)).sort();
  const extra = [...actualSet].filter((name) => !expectedSet.has(name)).sort();
  if (missing.length > 0 || extra.length > 0) {
    throw new Error(
      `${context}: field drift (missing: ${missing.join(", ") || "none"}, extra: ${extra.join(", ") || "none"})`
    );
  }
}

const openApiOperationSet = new Set(
  parseOpenApiOperations(readRepoFile("docs/api/openapi.yaml")).map(
    (operation) => `${operation.method} ${normalizePath(operation.path)}`
  )
);
const clientOperations = extractClientOperations(readRepoFile("apps/web/src/api/client.ts"));
const restRustTypes = parseRustItems(readRepoFile("crates/shared-protocol/src/rest.rs"));
const wsRustTypes = parseRustItems(readRepoFile("crates/shared-protocol/src/ws.rs"));
const tsProtocol = parseTsProtocol(readRepoFile("apps/web/src/types/protocol.ts"));

describe("OpenAPI 3.1 API contract parity", () => {
  it("registers every endpoint path + HTTP method called by client.ts in openapi.yaml", () => {
    expect(clientOperations.size).toBeGreaterThanOrEqual(40);
    expect(openApiOperationSet.size).toBeGreaterThan(0);

    // Sentinel checks covering literal paths, templated paths, conditional paths,
    // and query-string stripping in the static extractor.
    expect(clientOperations.has("POST /api/v1/auth/refresh")).toBe(true);
    expect(clientOperations.has("DELETE /api/v1/auth/sessions/{param}")).toBe(true);
    expect(clientOperations.has("GET /api/v1/scenes")).toBe(true);
    expect(clientOperations.has("GET /api/v1/merge-requests")).toBe(true);
    expect(clientOperations.has("GET /api/v1/branches")).toBe(true);
    expect(clientOperations.has("GET /api/v1/scenes/{param}/branches")).toBe(true);

    const missing = [...clientOperations]
      .filter((operation) => !openApiOperationSet.has(operation))
      .sort();
    expect(missing).toEqual([]);
  });

  it("keeps every exported protocol.ts type, interface, and enum in sync with rest.rs", () => {
    expect(restRustTypes.size).toBeGreaterThanOrEqual(80);

    for (const [name, rustType] of restRustTypes) {
      expect(tsProtocol.exportedNames.has(name)).toBe(true);
      if (rustType.kind === "struct") {
        const tsFields = tsProtocol.interfaces.get(name);
        if (!tsFields) throw new Error(`protocol.ts is missing interface ${name}`);
        expectSameFieldNames(`rest.rs ${name} <-> protocol.ts`, rustType.fields, tsFields);
      } else {
        const alias = tsProtocol.aliases.get(name);
        if (alias === undefined) throw new Error(`protocol.ts is missing enum union ${name}`);
        const expected = rustType.screamingSnake
          ? rustType.variants.map((variant) => toScreamingSnakeCase(variant.name))
          : rustType.variants.map((variant) => variant.name);
        expect(extractStringLiterals(alias)).toEqual(expected);
      }
    }
  });

  it("keeps every exported protocol.ts WebSocket type in sync with ws.rs", () => {
    expect(wsRustTypes.has("ProtocolError")).toBe(true);
    expect(wsRustTypes.has("WsFrame")).toBe(true);

    for (const name of WS_TS_EXPORTED_TYPES) {
      const rustType = wsRustTypes.get(name);
      if (!rustType) throw new Error(`ws.rs is missing TypeScript-exported type ${name}`);

      if (name === "WsMessageType") {
        const alias = tsProtocol.aliases.get(name);
        if (alias === undefined) throw new Error("protocol.ts is missing WsMessageType union");
        expect(extractStringLiterals(alias)).toEqual(
          rustType.variants.map((variant) => variant.name)
        );
      } else if (name === "WsEvent") {
        const alias = tsProtocol.aliases.get(name);
        if (alias === undefined) throw new Error("protocol.ts is missing WsEvent union");
        const tsVariants = parseWsEventUnion(alias);
        const rustVariantNames = rustType.variants.map((variant) => variant.name).sort();
        expect([...tsVariants.keys()].sort()).toEqual(rustVariantNames);
        for (const variant of rustType.variants) {
          const tsFields = tsVariants.get(variant.name);
          if (!tsFields) throw new Error(`protocol.ts WsEvent is missing variant ${variant.name}`);
          expectSameFieldNames(
            `ws.rs WsEvent::${variant.name} <-> protocol.ts`,
            variant.fields,
            tsFields
          );
        }
      } else {
        const tsFields = tsProtocol.interfaces.get(name);
        if (!tsFields) throw new Error(`protocol.ts is missing interface ${name}`);
        expectSameFieldNames(`ws.rs ${name} <-> protocol.ts`, rustType.fields, tsFields);
      }
    }

    const expectedExports = new Set<string>([...restRustTypes.keys(), ...WS_TS_EXPORTED_TYPES]);
    const missingExports = [...expectedExports]
      .filter((name) => !tsProtocol.exportedNames.has(name))
      .sort();
    const extraExports = [...tsProtocol.exportedNames]
      .filter((name) => !expectedExports.has(name))
      .sort();
    expect(missingExports).toEqual([]);
    expect(extraExports).toEqual([]);
  });
});
