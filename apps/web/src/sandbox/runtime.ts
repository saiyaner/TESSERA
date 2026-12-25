/**
 * Sandbox fixture loader (`AUDIT-P1-34`).
 *
 * Fixture data is only loaded through a lazy dynamic import when sandbox mode is
 * explicitly available (`import.meta.env.DEV` or `VITE_ENABLE_SANDBOX === "true"`).
 * Production builds without the flag keep the fixture module out of the entry
 * bundle, and every store initializes with empty live state.
 */
export type SandboxFixturesModule = typeof import("./fixtures");

export const SANDBOX_ENABLED: boolean =
  import.meta.env.DEV || import.meta.env.VITE_ENABLE_SANDBOX === "true";

let cachedFixtures: SandboxFixturesModule | null = null;
let pendingLoad: Promise<SandboxFixturesModule | null> | null = null;

export function isSandboxEnabled(): boolean {
  return SANDBOX_ENABLED;
}

export function getLoadedSandboxFixtures(): SandboxFixturesModule | null {
  return cachedFixtures;
}

export function loadSandboxFixtures(): Promise<SandboxFixturesModule | null> {
  if (!SANDBOX_ENABLED) return Promise.resolve(null);
  if (cachedFixtures) return Promise.resolve(cachedFixtures);
  if (!pendingLoad) {
    pendingLoad = import("./fixtures")
      .then((mod) => {
        cachedFixtures = mod;
        return mod;
      })
      .catch(() => null)
      .finally(() => {
        pendingLoad = null;
      });
  }
  return pendingLoad;
}

/** Warm the lazy sandbox chunk in dev / explicit sandbox builds only. */
export function preloadSandboxFixtures(): void {
  if (SANDBOX_ENABLED) {
    void loadSandboxFixtures();
  }
}
