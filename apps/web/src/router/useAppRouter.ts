import { useEffect, useState } from "react";

export type DashboardSection =
  | "recents"
  | "scenes"
  | "new-scene"
  | "upload"
  | "team"
  | "releases"
  | "workers"
  | "audit"
  | "account"
  | "tenants"
  | "design-system";

export type StudioSection = "viewport" | "upload" | "branches" | "merge" | "release" | "share";

export type ParsedRoute =
  | { kind: "landing" }
  | { kind: "login" }
  | { kind: "register" }
  | { kind: "guest-preview" }
  | { kind: "dashboard"; section: DashboardSection }
  | { kind: "studio"; sceneId: string; section: StudioSection };

const DASHBOARD_SECTIONS: Record<string, DashboardSection> = {
  "": "recents",
  recents: "recents",
  scenes: "scenes",
  "new-scene": "new-scene",
  upload: "upload",
  team: "team",
  releases: "releases",
  workers: "workers",
  audit: "audit",
  account: "account",
  tenants: "tenants",
  "design-system": "design-system",
};

const STUDIO_SECTIONS: Record<string, StudioSection> = {
  "": "viewport",
  viewport: "viewport",
  upload: "upload",
  branches: "branches",
  merge: "merge",
  release: "release",
  share: "share",
};

export function parsePathname(pathname: string): ParsedRoute {
  const clean = pathname.replace(/\/+$/, "") || "/";
  if (clean === "/" || clean === "/welcome") return { kind: "landing" };
  if (clean === "/login") return { kind: "login" };
  if (clean === "/register") return { kind: "register" };
  if (clean === "/guest-preview") return { kind: "guest-preview" };

  if (clean === "/dashboard" || clean.startsWith("/dashboard/")) {
    const sub = clean.slice("/dashboard".length).replace(/^\//, "");
    const section = DASHBOARD_SECTIONS[sub] ?? "recents";
    return { kind: "dashboard", section };
  }

  if (clean.startsWith("/studio/")) {
    const parts = clean.slice("/studio/".length).split("/");
    const sceneId = decodeURIComponent(parts[0] || "scene-0001-chassis-v8");
    const sub = parts[1] ?? "";
    const section = STUDIO_SECTIONS[sub] ?? "viewport";
    return { kind: "studio", sceneId, section };
  }

  return { kind: "landing" };
}

const listeners = new Set<() => void>();

export function navigateTo(path: string, replace = false): void {
  if (typeof window === "undefined") return;
  const current = window.location.pathname + window.location.search;
  if (current === path) return;
  if (replace) {
    window.history.replaceState({}, "", path);
  } else {
    window.history.pushState({}, "", path);
  }
  window.scrollTo({ top: 0, behavior: "auto" });
  for (const fn of listeners) fn();
}

export function getQueryParam(key: string): string | null {
  if (typeof window === "undefined") return null;
  return new URLSearchParams(window.location.search).get(key);
}

export function useAppRouter(): {
  pathname: string;
  route: ParsedRoute;
  navigate: (path: string, replace?: boolean) => void;
} {
  const [pathname, setPathname] = useState<string>(() =>
    typeof window !== "undefined" ? window.location.pathname : "/"
  );

  useEffect(() => {
    const sync = () => setPathname(window.location.pathname);
    listeners.add(sync);
    window.addEventListener("popstate", sync);
    return () => {
      listeners.delete(sync);
      window.removeEventListener("popstate", sync);
    };
  }, []);

  return {
    pathname,
    route: parsePathname(pathname),
    navigate: navigateTo,
  };
}
