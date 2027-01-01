import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";

async function signIn(page: Page, fresh = false) {
  if (fresh) {
    await page.addInitScript(() => {
      sessionStorage.setItem("tessera-e2e-fresh", "1");
    });
  }
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("navigation").getByRole("button", { name: "Files" })).toBeVisible();
}

async function topLevelMetrics(page: Page) {
  return page.locator(".nav").evaluate((nav) => {
    const rows = [
      nav.querySelector(".nav-files .nav-item, .nav-files"),
      ...[...nav.querySelectorAll(".nav-rest .nav-item, .nav-foot .nav-item")],
    ].filter((node): node is Element => node !== null);
    return rows.map((row) => {
      const icon = row.querySelector("svg");
      const box = row.getBoundingClientRect();
      const iconBox = icon?.getBoundingClientRect();
      return {
        label: (row.textContent ?? "").trim(),
        height: box.height,
        iconX: iconBox?.x ?? -1,
      };
    });
  });
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("a fresh account shows Files with no chevron and no empty tree", async ({ page }) => {
  await signIn(page, true);
  const files = page.locator(".nav-files");
  await expect(files.getByRole("button", { name: "Files" })).toBeVisible();
  await expect(files.getByRole("button", { name: /folders/i })).toHaveCount(0);
  await expect(page.getByRole("tree", { name: "Folders" })).toHaveCount(0);
  await expect(page.locator(".folder-tree")).toHaveCount(0);
});

test("top-level sidebar rows share icon position and height", async ({ page }) => {
  await signIn(page);
  const metrics = await topLevelMetrics(page);
  expect(metrics.length).toBeGreaterThanOrEqual(7);
  const iconX = metrics[0]?.iconX ?? 0;
  const height = metrics[0]?.height ?? 0;
  for (const row of metrics) {
    expect(Math.abs(row.iconX - iconX), `${row.label} icon x`).toBeLessThanOrEqual(1);
    expect(Math.abs(row.height - height), `${row.label} height`).toBeLessThanOrEqual(1);
  }
});
