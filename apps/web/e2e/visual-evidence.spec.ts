import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

/**
 * Bounded visual-evidence capture + fast viewport assertions (Wave 10).
 *
 * Always asserts zero horizontal overflow, zero uncaught page errors / console
 * errors, and visible critical navigation/studio controls at every breakpoint.
 * Writes bounded viewport-only PNGs (no video, no trace) to repo-root
 * `docs/audit-evidence/part2/` only when `CAPTURE_VISUAL_EVIDENCE=1`, so normal
 * CI runs stay fast while the Wave 10 Exit Gate can capture clean evidence.
 */

const CAPTURE_VISUAL_EVIDENCE = process.env.CAPTURE_VISUAL_EVIDENCE === "1";
const EVIDENCE_DIR = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../../../docs/audit-evidence/part2"
);
const MAX_EVIDENCE_TOTAL_BYTES = 25 * 1024 * 1024;
const capturedFiles: string[] = [];

interface RuntimeErrors {
  pageErrors: string[];
  consoleErrors: string[];
}

async function watchRuntime(page: Page): Promise<RuntimeErrors> {
  const errors: RuntimeErrors = { pageErrors: [], consoleErrors: [] };
  page.on("pageerror", (error) => {
    errors.pageErrors.push(error.stack ?? error.message);
  });
  page.on("console", (message) => {
    if (message.type() === "error") {
      errors.consoleErrors.push(message.text());
    }
  });
  // Explicitly offline sandbox: never reach a real backend.
  await page.route(/\/api\/v1\//, (route) => route.abort());
  // Deterministic offline rendering: fulfill external Google Fonts requests so
  // missing network access cannot surface as console errors or slow captures.
  await page.route("https://fonts.googleapis.com/**", (route) =>
    route.fulfill({ status: 200, contentType: "text/css", body: "" })
  );
  await page.route("https://fonts.gstatic.com/**", (route) =>
    route.fulfill({ status: 200, contentType: "font/woff2", body: "" })
  );
  return errors;
}

async function expectCleanRuntime(errors: RuntimeErrors, label: string): Promise<void> {
  expect(
    errors.pageErrors,
    `${label}: uncaught page errors:\n${errors.pageErrors.join("\n")}`
  ).toEqual([]);
  expect(
    errors.consoleErrors,
    `${label}: console errors:\n${errors.consoleErrors.join("\n")}`
  ).toEqual([]);
}

async function expectNoHorizontalOverflow(page: Page, label: string): Promise<void> {
  const metrics = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    bodyScrollWidth: document.body.scrollWidth,
    innerWidth: window.innerWidth,
  }));
  expect(
    metrics.scrollWidth,
    `${label}: document.documentElement.scrollWidth (${metrics.scrollWidth}) must be <= window.innerWidth + 2 (${metrics.innerWidth + 2}); bodyScrollWidth=${metrics.bodyScrollWidth}`
  ).toBeLessThanOrEqual(metrics.innerWidth + 2);
}

async function dismissToast(page: Page): Promise<void> {
  const dismiss = page.getByRole("button", { name: "Dismiss Notification" });
  if ((await dismiss.count()) > 0) {
    await dismiss.first().click({ timeout: 1_500 }).catch(() => undefined);
  }
}

async function enterSandboxDashboard(page: Page): Promise<void> {
  await page.goto("/login");
  await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
  await expect(page).toHaveURL(/\/dashboard$/);
  await expect(page.getByText(/UI Sandbox Mode — Non-Production/i).first()).toBeVisible();
  await dismissToast(page);
  await expect(page.getByText("EV-09 Carbon Monocoque Chassis")).toBeVisible();
}

async function openStudio(page: Page): Promise<void> {
  await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
  await expect(page).toHaveURL(/\/studio\//);
  await expect(page.locator("canvas").first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("LOADING 3D STUDIO MODULE...")).toHaveCount(0, {
    timeout: 15_000,
  });
  await dismissToast(page);
}

function readPngDimensions(filePath: string): { width: number; height: number } {
  const header = fs.readFileSync(filePath).subarray(0, 24);
  expect(header.subarray(0, 8).toString("hex"), `${path.basename(filePath)} PNG signature`).toBe(
    "89504e470d0a1a0a"
  );
  return {
    width: header.readUInt32BE(16),
    height: header.readUInt32BE(20),
  };
}

async function captureBoundedPng(page: Page, filename: string): Promise<void> {
  if (!CAPTURE_VISUAL_EVIDENCE) return;
  const viewport = page.viewportSize();
  expect(viewport, "Viewport must be configured before capture").not.toBeNull();
  if (!viewport) return;
  // Let the WebGL canvas present at least two frames before the bounded capture.
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      })
  );
  await page.waitForTimeout(150);
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  const outputPath = path.join(EVIDENCE_DIR, filename);
  await page.screenshot({
    path: outputPath,
    type: "png",
    fullPage: false,
    animations: "disabled",
    caret: "hide",
    scale: "css",
  });
  const bytes = fs.statSync(outputPath).size;
  expect(bytes, `${filename} must be a non-empty bounded PNG`).toBeGreaterThan(0);
  expect(
    readPngDimensions(outputPath),
    `${filename} must match viewport ${viewport.width}x${viewport.height}`
  ).toEqual({ width: viewport.width, height: viewport.height });
  capturedFiles.push(outputPath);
}

test.describe("Bounded visual evidence — offline UI sandbox", () => {
  test.afterAll(() => {
    if (!CAPTURE_VISUAL_EVIDENCE || capturedFiles.length === 0) return;
    const totalBytes = capturedFiles.reduce((sum, file) => sum + fs.statSync(file).size, 0);
    expect(
      totalBytes,
      `Total visual evidence (${(totalBytes / (1024 * 1024)).toFixed(2)} MiB) must stay below 25 MiB`
    ).toBeLessThan(MAX_EVIDENCE_TOTAL_BYTES);
  });

  test("Desktop 1440x900 — dashboard", async ({ page }) => {
    test.setTimeout(60_000);
    const errors = await watchRuntime(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await enterSandboxDashboard(page);

    await expect(
      page.getByRole("complementary", { name: "Workspace Navigation" })
    ).toBeVisible();
    const openStudioBtn = page.getByRole("button", { name: /Open 3D Studio/i }).first();
    await expect(openStudioBtn).toBeVisible();
    await expect(openStudioBtn).toBeInViewport();
    const newSceneBtn = page
      .getByRole("button", { name: /New Scene Budget|New 3D Scene/i })
      .first();
    await expect(newSceneBtn).toBeVisible();
    await expect(newSceneBtn).toBeInViewport();
    await expect(page.getByText("EV-09 Carbon Monocoque Chassis")).toBeVisible();

    await expectNoHorizontalOverflow(page, "Dashboard desktop 1440x900");
    await captureBoundedPng(page, "desktop-1440x900-dashboard.png");
    await expectCleanRuntime(errors, "Dashboard desktop 1440x900");
  });

  test("Desktop 1440x900 — studio", async ({ page }) => {
    test.setTimeout(60_000);
    const errors = await watchRuntime(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await enterSandboxDashboard(page);
    await openStudio(page);

    const pipeline = page.getByRole("button", { name: /^Pipeline$/i });
    await expect(pipeline).toBeVisible();
    await expect(pipeline).toBeInViewport();
    const accountMenu = page.getByRole("button", { name: "Account Menu" });
    await expect(accountMenu).toBeVisible();
    await expect(accountMenu).toBeInViewport();
    const exportGlb = page.getByRole("button", { name: /Export \.glb/i });
    await expect(exportGlb).toBeVisible();
    await expect(exportGlb).toBeInViewport();
    const outliner = page.getByRole("complementary", { name: "Scene outliner" });
    const inspector = page.getByRole("complementary", { name: "Contextual inspector" });
    const dock = page.getByRole("toolbar", { name: "Studio tool dock" });
    await expect(outliner).toBeVisible();
    await expect(outliner).toBeInViewport();
    await expect(inspector).toBeVisible();
    await expect(inspector).toBeInViewport();
    await expect(dock).toBeVisible();
    await expect(dock).toBeInViewport();
    const quickAdd = page.getByRole("button", { name: "Quick Add", exact: true });
    await expect(quickAdd).toBeVisible();
    await expect(quickAdd).toBeInViewport();
    await expect(page.getByRole("button", { name: /^Drop Pin$/i })).toBeVisible();
    await expect(page.locator("canvas").first()).toBeVisible();

    await expectNoHorizontalOverflow(page, "Studio desktop 1440x900");
    await captureBoundedPng(page, "desktop-1440x900-studio.png");
    await expectCleanRuntime(errors, "Studio desktop 1440x900");
  });

  test("Ultrawide 3440x1440 — studio", async ({ page }) => {
    test.setTimeout(60_000);
    const errors = await watchRuntime(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await enterSandboxDashboard(page);
    await openStudio(page);
    await page.setViewportSize({ width: 3440, height: 1440 });

    const pipeline = page.getByRole("button", { name: /^Pipeline$/i });
    await expect(pipeline).toBeVisible();
    await expect(pipeline).toBeInViewport();
    await expect(page.getByRole("button", { name: "Account Menu" })).toBeVisible();
    await expect(page.getByRole("complementary", { name: "Scene outliner" })).toBeVisible();
    await expect(page.getByRole("complementary", { name: "Contextual inspector" })).toBeVisible();
    const dock = page.getByRole("toolbar", { name: "Studio tool dock" });
    await expect(dock).toBeVisible();
    await expect(dock).toBeInViewport();
    await expect(page.getByRole("button", { name: "Quick Add", exact: true })).toBeVisible();
    const dropPin = page.getByRole("button", { name: /^Drop Pin$/i });
    await expect(dropPin).toBeVisible();
    await expect(dropPin).toBeInViewport();
    await expect(page.locator("canvas").first()).toBeVisible();

    await expectNoHorizontalOverflow(page, "Studio ultrawide 3440x1440");
    await captureBoundedPng(page, "ultrawide-3440x1440-studio.png");
    await expectCleanRuntime(errors, "Studio ultrawide 3440x1440");
  });

  test("Tablet 1024x768 — studio", async ({ page }) => {
    test.setTimeout(60_000);
    const errors = await watchRuntime(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await enterSandboxDashboard(page);
    await openStudio(page);
    await page.setViewportSize({ width: 1024, height: 768 });

    const tabletToolbar = page.getByRole("toolbar", { name: "Tablet review controls" });
    await expect(tabletToolbar).toBeVisible({ timeout: 15_000 });
    await expect(tabletToolbar).toBeInViewport();
    const outlinerToggle = tabletToolbar.getByRole("button", { name: /Outliner/i });
    await expect(outlinerToggle).toBeVisible();
    await expect(outlinerToggle).toBeInViewport();
    const inspectorToggle = tabletToolbar.getByRole("button", { name: /Inspector/i });
    await expect(inspectorToggle).toBeVisible();
    await expect(inspectorToggle).toBeInViewport();
    const dropPin = tabletToolbar.getByRole("button", { name: /Drop pin/i });
    await expect(dropPin).toBeVisible();
    await expect(dropPin).toBeInViewport();
    const pipeline = page.getByRole("button", { name: /^Pipeline$/i });
    await expect(pipeline).toBeVisible();
    await expect(pipeline).toBeInViewport();
    await expect(page.getByRole("button", { name: "Account Menu" })).toBeVisible();
    await expect(page.locator("canvas").first()).toBeVisible();

    await expectNoHorizontalOverflow(page, "Studio tablet 1024x768");
    await captureBoundedPng(page, "tablet-1024x768-studio.png");
    await expectCleanRuntime(errors, "Studio tablet 1024x768");
  });

  test("Mobile 390x844 — studio", async ({ page }) => {
    test.setTimeout(60_000);
    const errors = await watchRuntime(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await enterSandboxDashboard(page);
    await openStudio(page);
    await page.setViewportSize({ width: 390, height: 844 });

    await expect(page.getByText("Screen 04 Mobile")).toBeVisible({ timeout: 15_000 });
    await expect(page.locator("canvas").first()).toBeVisible();
    const mobileTabs = page.getByRole("tablist", { name: "Mobile review panels" });
    await expect(mobileTabs).toBeVisible();
    await expect(mobileTabs).toBeInViewport();
    await expect(mobileTabs.getByRole("tab", { name: "Pins", exact: true })).toBeVisible();
    await expect(mobileTabs.getByRole("tab", { name: "Budget", exact: true })).toBeVisible();
    await expect(mobileTabs.getByRole("tab", { name: "Release", exact: true })).toBeVisible();
    const dropPin = page.getByRole("button", { name: "Drop Spatial Pin" });
    await expect(dropPin).toBeVisible();
    await expect(dropPin).toBeInViewport();
    await expect(page.getByRole("button", { name: "Expand review sheet" })).toBeVisible();
    const pipeline = page.getByRole("button", { name: /^Pipeline$/i });
    await expect(pipeline).toBeVisible();
    await expect(pipeline).toBeInViewport();
    const accountMenu = page.getByRole("button", { name: "Account Menu" });
    await expect(accountMenu).toBeVisible();
    await expect(accountMenu).toBeInViewport();

    await expectNoHorizontalOverflow(page, "Studio mobile 390x844");
    await captureBoundedPng(page, "mobile-390x844-studio.png");
    await expectCleanRuntime(errors, "Studio mobile 390x844");
  });
});
