import { expect, test, type Page } from "@playwright/test";

/**
 * Sandbox smoke suite — runs against a preview bundle built with
 * `VITE_ENABLE_SANDBOX=true` and intercepts all `/api/v1/*` calls so the browser
 * behaves as an explicitly offline UI sandbox (zero backend/Postgres/S3 needed).
 */

async function blockLiveApi(page: Page): Promise<void> {
  await page.route(/\/api\/v1\//, (route) => route.abort());
}

async function expectNoHorizontalOverflow(page: Page, label: string): Promise<void> {
  const metrics = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    innerWidth: window.innerWidth,
  }));
  expect(
    metrics.scrollWidth,
    `${label}: horizontal overflow detected (scrollWidth=${metrics.scrollWidth}, innerWidth=${metrics.innerWidth})`
  ).toBeLessThanOrEqual(metrics.innerWidth + 2);
}

async function enterSandboxFromLogin(page: Page): Promise<void> {
  await page.goto("/login");
  await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
  await expect(page).toHaveURL(/\/dashboard$/);
  await expect(page.getByText(/UI Sandbox Mode — Non-Production/i).first()).toBeVisible();
}

async function openSandboxStudio(page: Page): Promise<void> {
  await enterSandboxFromLogin(page);
  await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
  await expect(page).toHaveURL(/\/studio\//);
  await expect(page.locator("canvas").first()).toBeVisible({ timeout: 15_000 });
}

async function openPipelineItem(page: Page, itemLabel: RegExp): Promise<void> {
  await page.getByRole("button", { name: /^Pipeline$/i }).click();
  await page.getByRole("menuitem", { name: itemLabel }).click();
}

function outliner(page: Page) {
  return page.locator("aside").filter({ hasText: /Outliner/i }).first();
}

test.describe("Sandbox smoke — VITE_ENABLE_SANDBOX=true", () => {
  test.beforeEach(async ({ page }) => {
    await blockLiveApi(page);
  });

  test("Desktop (1440x900): sandbox journey — auth honesty, scene, WASM upload, studio, merge, release lock, audit", async ({
    page,
  }) => {
    test.setTimeout(90_000);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/");

    // 1. Public landing page (`/`)
    await expect(page.getByText(/Collaborative 3D Studio, engineered like/i)).toBeVisible();
    await page.getByRole("button", { name: /Get Started/i }).click();
    await expect(page).toHaveURL(/\/register$/);

    // 2. Real registration fails honestly when sync-server is offline & stores zero client secrets
    await page.getByLabel(/Full Name/i).fill("Budi Santoso");
    await page.getByLabel(/Work Email/i).fill("budi@nusantara3d.studio");
    await page.getByLabel(/Organization \/ Studio Name/i).fill("Nusantara 3D Lab");
    await page.getByLabel(/^Password/i).fill("TesseraStudio!2026");
    await page.getByLabel(/Confirm Password/i).fill("TesseraStudio!2026");
    await page.getByRole("button", { name: /Create Account & Open Dashboard/i }).click();
    await expect(page.getByText(/sync-server tidak terjangkau/i)).toBeVisible();

    const storageAfterRegister = await page.evaluate(() => JSON.stringify(window.localStorage));
    expect(storageAfterRegister).not.toContain("passwordHash");
    expect(storageAfterRegister).not.toContain("TesseraStudio!2026");
    expect(storageAfterRegister).not.toContain("mfaVerified");
    expect(storageAfterRegister).not.toContain("tessera_v3_accounts_v1");
    expect(storageAfterRegister).not.toContain("tessera_v3_auth_session_v1");

    // 3. Explicit UI Sandbox Mode from Login (`/login`) -> Dashboard (`/dashboard`)
    await page.getByRole("button", { name: /^Sign In$/i }).first().click();
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.getByText(/UI Sandbox Mode — Non-Production/i).first()).toBeVisible();
    await expect(page.getByText("EV-09 Carbon Monocoque Chassis")).toBeVisible();
    await expectNoHorizontalOverflow(page, "Dashboard desktop 1440x900");

    const storageInSandbox = await page.evaluate(() => JSON.stringify(window.localStorage));
    expect(storageInSandbox).not.toContain("passwordHash");
    expect(storageInSandbox).not.toContain("mfaVerified");

    // 4. New Scene technical budget wizard (`/dashboard/new-scene`)
    await page.getByRole("button", { name: /New Scene Budget/i }).click();
    await expect(page).toHaveURL(/\/dashboard\/new-scene$/);
    await expect(page.getByText("New 3D Scene & Technical Budget Gate")).toBeVisible();
    await page.getByRole("button", { name: /Configure Technical Budget Gate/i }).click();
    await page.getByRole("button", { name: /Provision Scene & Main Branch/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.getByRole("button", { name: "Aero Front Wing Assembly" })).toBeVisible();

    // 5. Open scene in Studio -> Rust WASM pre-flight audit & sandbox upload fallback
    await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
    await expect(page).toHaveURL(/\/studio\//);

    await openPipelineItem(page, /WASM Upload/i);
    await expect(page.getByText("Asset Upload & Presigned Multipart S3")).toBeVisible();
    await expect(page.getByText(/DEMO \/ SANDBOX/i)).toBeVisible();
    await expect(page.getByText(/no bytes are uploaded to S3/i)).toBeVisible();
    await page.getByRole("button", { name: /Run Real WASM Audit on Synthetic \.GLB/i }).click();
    await expect(page.getByText("Full-Object SHA-256")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("PASSED").first()).toBeVisible();
    await page
      .getByRole("button", { name: /Load Demo Preview \(No Upload\)|Commit Presigned Multipart Upload/i })
      .click();
    await expect(page.getByText(/DEMO PREVIEW ONLY/i)).toBeVisible();
    await expect(
      page.getByRole("button", { name: /Inspect Uploaded Asset in 3D Studio/i })
    ).toBeVisible();

    // 6. Core 3D studio viewport: lock badge, Quick Add, Undo/Redo, Export .glb, Pins
    await page.getByRole("button", { name: /Inspect Uploaded Asset in 3D Studio/i }).click();
    await expect(page).toHaveURL(/\/studio\//);
    await expect(page.getByText(/Raka.*#42/)).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("button", { name: /Export \.glb/i })).toBeVisible();
    await expectNoHorizontalOverflow(page, "Studio desktop 1440x900");

    await page.getByRole("button", { name: /Quick Add/i }).click();
    await page.getByRole("button", { name: /^(Add )?Sphere$/i }).click();
    await expect(outliner(page).getByText("Sphere", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Undo", exact: true }).click();
    await expect(outliner(page).getByText("Sphere", { exact: true })).toHaveCount(0);
    await page.getByRole("button", { name: "Redo", exact: true }).click();
    await expect(outliner(page).getByText("Sphere", { exact: true })).toBeVisible();

    await page.getByRole("button", { name: /^Drop Pin$/i }).click();
    await page.getByRole("tab", { name: /Pins & Budget/i }).click();
    await expect(page.getByText(/Spatial Pins \(\d+\)/)).toBeVisible();
    const resolveButtons = page.getByRole("button", { name: "Mark Resolved" });
    while ((await resolveButtons.count()) > 0) {
      await resolveButtons.first().click();
    }

    // 7. Branch lineage fork & 3-way semantic merge
    await openPipelineItem(page, /Branches/i);
    await page.getByRole("button", { name: /Fork Branch/i }).click();
    await expect(page.getByLabel("Active Branch")).toHaveValue(/branch-/);
    await page.getByRole("button", { name: /Open 3-Way Merge/i }).click();
    await expect(page.getByText(/CONFLICT_DETECTED \(0\/3\)/)).toBeVisible();
    const theirsButtons = page.getByRole("button", { name: "THEIRS", exact: true });
    for (let i = 0; i < 3; i += 1) {
      await theirsButtons.nth(i).click();
    }
    await expect(page.getByText(/READY_TO_MERGE \(3\/3\)/)).toBeVisible();
    await page.getByRole("button", { name: /Commit Optimistic Merge/i }).click();
    await expect(page.getByText("Merged Atomically")).toBeVisible();

    // 8. 6-Gate release sign-off + bounded override + sandbox atomic lock
    await page.getByRole("button", { name: /Proceed to 6-Gate Release/i }).click();
    await page.getByRole("button", { name: /Apply Bounded Override/i }).click();
    await expect(page.getByText(/6\/6 PASSED/i)).toBeVisible();
    await page.getByPlaceholder("000000").fill("482910");
    await page.getByRole("button", { name: /Simulate 10-Step Atomic Lock/i }).click();
    await expect(page.getByRole("button", { name: /Branch Permanently Locked/i })).toBeVisible();
    await expect(page.getByText("RELEASE LOCKED")).toBeVisible();

    // 9. Audit hash chain & WORM verifier -> exit sandbox
    await page.getByRole("button", { name: /Verify in Audit & WORM Ledger/i }).click();
    await expect(page).toHaveURL(/\/dashboard\/audit$/);
    await page.getByRole("button", { name: /Verify Hash Chain & WORM/i }).click();
    await expect(page.getByText("WORM MERKLE VERIFIED")).toBeVisible();
    await expect(page.getByText("SHA-256 15-Attr Canonical Match")).toBeVisible();

    await page.getByRole("button", { name: /Exit Sandbox/i }).click();
    await expect(page).toHaveURL(/\/$/);
  });

  test("Edit Mode mesh kernel operations & LookDev environment controls", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await openSandboxStudio(page);

    // Add a fresh primitive at the origin and make it active.
    await page.getByRole("button", { name: /Quick Add/i }).click();
    await page.getByRole("button", { name: /^(Add )?Box$/i }).click();
    await expect(outliner(page).getByText("Box", { exact: true })).toBeVisible();

    // Move it above the vehicle so canvas raycasts reliably hit its faces.
    const inspector = page.locator("aside").filter({ hasText: "Environment" }).first();
    const positionInputs = inspector.locator('input[type="number"]');
    await positionInputs.nth(1).fill("1.6");
    await positionInputs.nth(1).press("Tab");

    // Center the camera on the new Box so viewport raycasts target its faces.
    await outliner(page).getByText("Box", { exact: true }).click();
    await page.keyboard.press("f");
    await page.waitForTimeout(1200);

    const enterEditBtn = page.getByRole("button", { name: /Enter edit mode/i });
    if ((await enterEditBtn.count()) > 0) {
      await enterEditBtn.first().click();
    } else {
      await page.getByRole("button", { name: /Toggle Edit Mode/i }).click();
    }
    await expect(page.getByText(/Edit · /i)).toBeVisible({ timeout: 15_000 });
    await page.waitForTimeout(400);

    await page.getByRole("button", { name: /^Face \(/i }).click();

    // Click around the viewport center until a face is selected on the active mesh.
    const canvas = page.locator("canvas").first();
    const box = await canvas.boundingBox();
    expect(box).not.toBeNull();
    let faceSelected = false;
    if (box) {
      const cx = box.x + box.width / 2;
      const cy = box.y + box.height / 2;
      const probes: Array<[number, number]> = [
        [0, 0],
        [0, -45],
        [0, 45],
        [55, 0],
        [-55, 0],
        [0, -90],
        [40, -30],
      ];
      for (const [dx, dy] of probes) {
        await page.mouse.click(cx + dx, cy + dy);
        if ((await page.getByRole("button", { name: /^Face \([1-9]/i }).count()) > 0) {
          faceSelected = true;
          break;
        }
      }
    }
    expect(faceSelected).toBe(true);

    // Mesh kernel ops via Web Worker: Extrude + Subdivide update `mesh_ops`.
    await page.getByRole("button", { name: "Extrude", exact: true }).last().click();
    await expect(page.getByText(/Mesh ops \(1\)/)).toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "Subdivide", exact: true }).click();
    await expect(page.getByText(/Mesh ops \([2-9]\)/)).toBeVisible({ timeout: 15_000 });

    // Reset restores the primitive topology & clears mesh ops.
    await page.getByRole("button", { name: /Reset to primitive/i }).click();
    await expect(page.getByText(/Mesh ops \(/)).toHaveCount(0);

    const exitEditBtn = page.getByRole("button", { name: /Exit edit mode/i });
    if ((await exitEditBtn.count()) > 0) {
      await exitEditBtn.first().click();
    }

    // LookDev environment controls (preset lighting, exposure, grid, shading modes).
    for (const preset of ["Softbox", "Auto Rim", "Daylight", "Dark Clay"]) {
      const btn = inspector.getByRole("button", { name: preset });
      await expect(btn).toBeVisible();
      await btn.click();
    }

    const shadingSelect = page.getByLabel("Shading Mode");
    await shadingSelect.selectOption("MatCap");
    await expect(shadingSelect).toHaveValue("MatCap");
    await shadingSelect.selectOption("Wireframe");
    await expect(shadingSelect).toHaveValue("Wireframe");
    await shadingSelect.selectOption("Clay");
    await expect(shadingSelect).toHaveValue("Clay");
    await shadingSelect.selectOption("Lit PBR");
    await expect(shadingSelect).toHaveValue("Lit PBR");

    const gridToggle = inspector.getByRole("checkbox", { name: /Ground grid/i });
    await gridToggle.uncheck();
    await expect(gridToggle).not.toBeChecked();
    await gridToggle.check();
    await expect(gridToggle).toBeChecked();

    const exposure = inspector.locator('input[type="range"]').last();
    await exposure.focus();
    await exposure.press("ArrowRight");
    await expect(inspector.getByText("1.05")).toBeVisible();
  });

  test("Mobile (390x844): guest preview 410 terminal state, sandbox dashboard, mobile companion viewport", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/guest-preview");
    await expect(page.getByText(/HTTP 410 Gone/i)).toBeVisible();
    await expect(page.getByRole("button", { name: /Restore Active Preview/i })).toHaveCount(0);

    await page.goto("/");
    await page.getByRole("button", { name: /^Sign In$/i }).first().click();
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.getByText(/UI Sandbox Mode — Non-Production/i).first()).toBeVisible();

    await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
    await expect(page).toHaveURL(/\/studio\//);

    // Switch to the mobile companion layout, then emulate a 390x844 phone viewport.
    await page.getByRole("button", { name: /mobile/i }).first().click();
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByText("Screen 04 Mobile")).toBeVisible();
    await expectNoHorizontalOverflow(page, "Studio mobile 390x844");

    await page.getByRole("button", { name: "Drop Spatial Pin" }).click();
    await expect(page.getByText(/Field mobile pin/i)).toBeVisible();

    await page.getByRole("tab", { name: "Budget", exact: true }).click();
    await expect(page.getByText(/\/ 150,000/)).toBeVisible();
    await page.getByRole("tab", { name: "Release", exact: true }).click();
    await expect(page.getByText(/Release Gate Readiness/i)).toBeVisible();
  });

  test("Wave 10 — responsive studio breakpoints (1440/1024/390) & keyboard focus/ARIA controls", async ({
    page,
  }) => {
    test.setTimeout(75_000);
    await page.setViewportSize({ width: 1440, height: 900 });
    await openSandboxStudio(page);
    await expectNoHorizontalOverflow(page, "Studio desktop 1440x900");

    // Command palette: Ctrl+K opens modal, focuses search, traps Tab, Escape closes.
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Command Palette" });
    await expect(palette).toBeVisible();
    await expect(palette).toHaveAttribute("aria-modal", "true");
    const paletteSearch = page.getByRole("combobox", { name: "Search commands" });
    await expect(paletteSearch).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(paletteSearch).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(palette).toHaveCount(0);

    // Quick Add dialog (Shift+A): focuses first action, traps Tab, restores trigger focus on Escape.
    await page.keyboard.press("Shift+A");
    const quickAdd = page.getByRole("dialog", { name: "Quick Add Menu" });
    await expect(quickAdd).toBeVisible();
    const quickAddFirst = quickAdd.getByRole("button").first();
    await expect(quickAddFirst).toBeFocused();
    await page.keyboard.press("Tab");
    await expect
      .poll(() =>
        page.evaluate(() =>
          Boolean(
            document.activeElement?.closest('[role="dialog"][aria-label="Quick Add Menu"]')
          )
        )
      )
      .toBe(true);
    await expect(quickAddFirst).not.toBeFocused();
    await page.keyboard.press("Escape");
    await expect(quickAdd).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Quick Add", exact: true })).toBeFocused();

    // Panel hotkeys: [ toggles outliner, ] toggles inspector.
    const outliner = page.getByRole("complementary", { name: "Scene outliner" });
    const inspector = page.getByRole("complementary", { name: "Contextual inspector" });
    await expect(outliner).toBeVisible();
    await expect(inspector).toBeVisible();
    await page.keyboard.press("[");
    await expect(outliner).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Open outliner" })).toBeVisible();
    await page.keyboard.press("[");
    await expect(outliner).toBeVisible();
    await page.keyboard.press("]");
    await expect(inspector).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Open inspector" })).toBeVisible();
    await page.keyboard.press("]");
    await expect(inspector).toBeVisible();

    // Outliner tree keyboard navigation + roving tabindex ARIA.
    const tree = page.getByRole("tree", { name: "Scene hierarchy" });
    const rows = tree.getByRole("treeitem");
    await rows.first().focus();
    await expect(rows.first()).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(rows.nth(1)).toBeFocused();
    await expect(rows.first()).toHaveAttribute("tabindex", "-1");
    await expect(rows.nth(1)).toHaveAttribute("tabindex", "0");

    // Tablet 1024x768 auto-layout: toolbar + drawers reachable, zero overflow.
    await page.setViewportSize({ width: 1024, height: 768 });
    const tabletToolbar = page.getByRole("toolbar", { name: "Tablet review controls" });
    await expect(tabletToolbar).toBeVisible({ timeout: 15_000 });
    await expectNoHorizontalOverflow(page, "Studio tablet 1024x768");
    await tabletToolbar.getByRole("button", { name: /Outliner/i }).click();
    await expect(outliner).toBeVisible();
    await tabletToolbar.getByRole("button", { name: /Outliner/i }).click();
    await expect(outliner).toHaveCount(0);
    const tabletInspector = page.getByRole("complementary", { name: "Contextual inspector" });
    const tabletInspectorToggle = tabletToolbar.getByRole("button", { name: /Inspector/i });
    if ((await tabletInspector.count()) === 0) {
      await tabletInspectorToggle.click();
    }
    await expect(tabletInspector).toBeVisible();
    await tabletInspectorToggle.click();
    await expect(tabletInspector).toHaveCount(0);
    await tabletInspectorToggle.click();
    await expect(tabletInspector).toBeVisible();

    // Mobile 390x844 auto-layout: mobile companion sheet + FAB, zero overflow.
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByText("Screen 04 Mobile")).toBeVisible({ timeout: 15_000 });
    await expectNoHorizontalOverflow(page, "Studio mobile 390x844");
    await expect(page.getByRole("tablist", { name: "Mobile review panels" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Drop Spatial Pin" })).toBeVisible();

    // Back to desktop 1440x900: desktop panels restore with zero overflow.
    await page.setViewportSize({ width: 1440, height: 900 });
    await expect(page.getByRole("toolbar", { name: "Studio tool dock" })).toBeVisible({
      timeout: 15_000,
    });
    await expect(outliner).toBeVisible();
    await expect(page.getByRole("complementary", { name: "Contextual inspector" })).toBeVisible();
    await expectNoHorizontalOverflow(page, "Studio desktop 1440x900 (restored)");
  });
});
