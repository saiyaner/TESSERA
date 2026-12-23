import { expect, test } from "@playwright/test";

test.describe("TESSERA v3.1 End-to-End Welcome -> Auth -> Figma Dashboard -> 3D Studio Journey", () => {
  test("Desktop (1440x900): Welcome -> Register -> Dashboard -> Logout -> Login -> New Scene -> WASM Upload -> Studio -> Merge -> 6-Gate Release -> WORM Audit", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/");

    // 1. Public Welcome / Landing Page (`/`)
    await expect(page.getByText(/Collaborative 3D Studio, engineered like/i)).toBeVisible();
    await page.getByRole("button", { name: /Get Started/i }).click();
    await expect(page).toHaveURL(/\/register$/);

    // 2. Real Registration (`/register`) fails honestly when sync-server is offline & stores zero client credentials
    await page.getByLabel(/Full Name/i).fill("Budi Santoso");
    await page.getByLabel(/Work Email/i).fill("budi@nusantara3d.studio");
    await page.getByLabel(/Organization \/ Studio Name/i).fill("Nusantara 3D Lab");
    await page.getByLabel(/^Password/i).fill("secret123");
    await page.getByLabel(/Confirm Password/i).fill("secret123");
    await page.getByRole("button", { name: /Create Account & Open Dashboard/i }).click();

    await expect(page.getByText(/sync-server tidak terjangkau/i)).toBeVisible();
    const storageAfterRegister = await page.evaluate(() => JSON.stringify(window.localStorage));
    expect(storageAfterRegister).not.toContain("passwordHash");
    expect(storageAfterRegister).not.toContain("secret123");
    expect(storageAfterRegister).not.toContain("mfaVerified");
    expect(storageAfterRegister).not.toContain("tessera_v3_accounts_v1");
    expect(storageAfterRegister).not.toContain("tessera_v3_auth_session_v1");

    // 3. Enter Isolated UI Sandbox Mode from Login Page (`/login`) -> Dashboard (`/dashboard`)
    await page.getByRole("button", { name: /^Sign In$/i }).first().click();
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(
      page.getByText(/UI Sandbox Mode — Non-Production \(Offline UI simulation/i)
    ).toBeVisible();
    await expect(page.getByText("EV-09 Carbon Monocoque Chassis")).toBeVisible();

    const storageInSandbox = await page.evaluate(() => JSON.stringify(window.localStorage));
    expect(storageInSandbox).not.toContain("passwordHash");
    expect(storageInSandbox).not.toContain("mfaVerified");

    // 4. Create New Scene + Technical Budget Gate Wizard (`/dashboard/new-scene`)
    await page.getByRole("button", { name: /New Scene Budget/i }).click();
    await expect(page).toHaveURL(/\/dashboard\/new-scene$/);
    await expect(page.getByText("New 3D Scene & Technical Budget Gate")).toBeVisible();
    await page.getByRole("button", { name: /Configure Technical Budget Gate/i }).click();
    await page.getByRole("button", { name: /Provision Scene & Main Branch/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.getByRole("button", { name: "Aero Front Wing Assembly" })).toBeVisible();

    // 5. Open Scene into Figma-Style 3D Studio (`/studio/:sceneId`) -> Real Rust WASM Upload Tab
    await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
    await expect(page).toHaveURL(/\/studio\//);

    await page.getByRole("button", { name: /^Pipeline$/i }).click();
    await page.getByRole("button", { name: /WASM Upload/i }).click();
    await expect(page.getByText("Asset Upload & Presigned Multipart S3")).toBeVisible();
    await page.getByRole("button", { name: /Run Real WASM Audit on Synthetic .GLB/i }).click();
    await expect(page.getByText("Full-Object SHA-256")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("PASSED")).toBeVisible();
    await page.getByRole("button", { name: /Commit Presigned Multipart Upload/i }).click();
    await expect(page.getByText("STREAMING SHA-256 VERIFIED")).toBeVisible();

    // 6. Core 3D Studio Viewport: Verify Lock Badge, Quick Add, Undo/Redo, Export .glb, Drop Pin & Resolve BLOCKER
    await page.getByRole("button", { name: /Inspect Uploaded Asset in 3D Studio/i }).click();
    await expect(page.getByText(/Raka • #42/)).toBeVisible();
    await expect(page.getByRole("button", { name: /Export \.glb/i })).toBeVisible();
    await page.getByRole("button", { name: /^Quick Add$/i }).click();
    await page.getByRole("button", { name: /^Sphere$/i }).click();
    await page.getByRole("button", { name: /^Undo$/i }).click();
    await page.getByRole("button", { name: /^Redo$/i }).click();

    await page.getByRole("button", { name: /^Drop Pin$/i }).click();
    await page.getByRole("button", { name: /Pins & Budget/i }).click();
    await expect(page.getByText("Spatial Pins (3)")).toBeVisible();
    const resolveButtons = page.getByRole("button", { name: "Mark Resolved" });
    while ((await resolveButtons.count()) > 0) {
      await resolveButtons.first().click();
    }

    // 7. Branch Lineage Fork & 3-Way Semantic Branch Merge
    await page.getByRole("button", { name: /^Pipeline$/i }).click();
    await page.getByRole("button", { name: /^Branches$/i }).click();
    await page.getByRole("button", { name: /Fork Branch/i }).click();
    await expect(page.getByLabel("Active Branch")).toHaveValue(/branch-/);

    await page.getByRole("button", { name: "3-Way Merge", exact: true }).click();
    await expect(page.getByText(/CONFLICT_DETECTED \(0\/3\)/)).toBeVisible();
    const theirsButtons = page.getByRole("button", { name: "THEIRS", exact: true });
    for (let i = 0; i < 3; i++) {
      await theirsButtons.nth(i).click();
    }
    await expect(page.getByText(/READY_TO_MERGE \(3\/3\)/)).toBeVisible();
    await page.getByRole("button", { name: /Commit Optimistic Merge/i }).click();
    await expect(page.getByText("Merged Atomically")).toBeVisible();

    // 8. 6-Gate Release Sign-Off + Bounded Override + Explicit TOTP -> Verify Permanently Locked
    await page.getByRole("button", { name: /Proceed to 6-Gate Release/i }).click();
    await page.getByRole("button", { name: /Apply Bounded Override/i }).click();
    await expect(page.getByText("6/6 PASSED")).toBeVisible();
    await page.getByPlaceholder("000000").fill("482910");
    await page.getByRole("button", { name: /Simulate 10-Step Atomic Lock/i }).click();
    await expect(page.getByText(/branch is now permanently locked|Branch locked locally/i)).toBeVisible();
    await expect(page.getByText("RELEASE LOCKED")).toBeVisible();

    // 9. Verify Immutable Audit Hash Chain & WORM Checkpoint -> Exit Sandbox
    await page.getByRole("button", { name: /Verify in Audit & WORM Ledger/i }).click();
    await expect(page).toHaveURL(/\/dashboard\/audit$/);
    await page.getByRole("button", { name: /Verify Hash Chain & WORM/i }).click();
    await expect(page.getByText("WORM MERKLE VERIFIED")).toBeVisible();
    await expect(page.getByText("SHA-256 15-Attr Canonical Match")).toBeVisible();

    await page.getByRole("button", { name: /Exit Sandbox/i }).click();
    await expect(page).toHaveURL(/\/$/);
  });

  test("Mobile (390x844): Welcome -> Guest Preview HTTP 410 Gone -> UI Sandbox -> Mobile Companion Viewport", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/");

    // Open Guest Presentation directly from Welcome Page
    await page.getByRole("button", { name: /Lihat Guest 3D Preview/i }).click();
    await expect(page).toHaveURL(/\/guest-preview$/);
    await expect(page.getByText("TESSERA GUEST PREVIEW")).toBeVisible();
    await page.getByRole("button", { name: /Preview HTTP 410 Gone/i }).click();
    await expect(page.getByText(/HTTP 410 Gone/)).toBeVisible();

    // Return to Welcome -> Login -> Enter UI Sandbox -> Switch to Mobile Companion Mode
    await page.getByRole("button", { name: /Back to TESSERA/i }).click();
    await page.getByRole("button", { name: /^Sign In$/i }).first().click();
    await page.getByRole("button", { name: /Enter UI Sandbox Mode/i }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(
      page.getByText(/UI Sandbox Mode — Non-Production \(Offline UI simulation/i)
    ).toBeVisible();

    await page.getByRole("button", { name: /Open 3D Studio/i }).first().click();
    await page.getByRole("button", { name: /^mobile$/i }).click();
    await expect(page.getByText("Screen 04 Mobile")).toBeVisible();

    await page.getByRole("button", { name: "Drop Spatial Pin" }).click();
    await expect(page.getByText(/Field mobile pin/i)).toBeVisible();

    await page.getByRole("button", { name: "Budget", exact: true }).click();
    await expect(page.getByText(/\/ 150,000/)).toBeVisible();
    await page.getByRole("button", { name: "Release", exact: true }).click();
    await expect(page.getByText(/Release Gate Readiness/i)).toBeVisible();
  });
});
