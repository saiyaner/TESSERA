import { describe, expect, it } from "vitest";
import { parsePathname, safeDecode, sanitizeNextPath } from "./useAppRouter";

describe("router safety helpers (AUDIT-P2-24 / SA9-19)", () => {
  it("safeDecode tolerates malformed percent sequences without throwing", () => {
    expect(safeDecode("scene-%E0%A4%A")).toBe("scene-%E0%A4%A");
    expect(safeDecode("%")).toBe("%");
    expect(safeDecode("scene-0001")).toBe("scene-0001");
    expect(safeDecode("hello%20world")).toBe("hello world");
  });

  it("parsePathname does not crash on malformed studio scene ids", () => {
    const route = parsePathname("/studio/scene-%E0%A4%A/merge");
    expect(route).toEqual({ kind: "studio", sceneId: "scene-%E0%A4%A", section: "merge" });
  });

  it("parses password reset routes safely", () => {
    expect(parsePathname("/forgot-password")).toEqual({ kind: "forgot-password" });
    expect(parsePathname("/reset-password/tok%2Fen")).toEqual({
      kind: "reset-password",
      token: "tok/en",
    });
    expect(parsePathname("/reset-password/%E0%A4%A")).toEqual({
      kind: "reset-password",
      token: "%E0%A4%A",
    });
  });

  it("sanitizeNextPath rejects protocol-relative and backslash redirects", () => {
    expect(sanitizeNextPath("/studio/scene-1/merge")).toBe("/studio/scene-1/merge");
    expect(sanitizeNextPath("//evil.example/path")).toBe("/dashboard");
    expect(sanitizeNextPath("/\\evil.example")).toBe("/dashboard");
    expect(sanitizeNextPath("/%5cevil.example")).toBe("/dashboard");
    expect(sanitizeNextPath("%2F%2Fevil.example")).toBe("/dashboard");
    expect(sanitizeNextPath("https://evil.example")).toBe("/dashboard");
    expect(sanitizeNextPath("/\r\nSet-Cookie: x")).toBe("/dashboard");
    expect(sanitizeNextPath(null)).toBe("/dashboard");
  });
});
