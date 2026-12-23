import { expect, test } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("a slow first sync keeps the file grid still and shows a header status", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-refresh-delay", "4000");
  });
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();

  const grid = page.locator(".grid");
  const before = await grid.boundingBox();
  const header = page.locator(".toolbar .header-sync");
  await expect(header).toBeVisible();
  await expect(header).toContainText("Syncing");
  await expect(page.locator(".content .banner.progress")).toHaveCount(0);
  const after = await grid.boundingBox();
  expect(before?.y).toBe(after?.y);
  await page.screenshot({ path: `${shots}/v114-header-sync.png` });
});
