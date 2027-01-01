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

test("folder tree chevrons stay centred and same-depth icons share a column", async ({ page }) => {
  await signIn(page);
  const show = page.getByRole("button", { name: "Show folders" });
  if (await show.count()) await show.click();
  await expect(page.getByRole("tree", { name: "Folders" })).toBeVisible();
  await page.locator(".tree-row", { has: page.getByRole("treeitem", { name: "Project files", exact: true }) })
    .getByRole("button", { name: "Show nested folders" })
    .click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toBeVisible();

  const metrics = await page.locator(".folder-tree").evaluate((tree) => {
    const rows = [...tree.querySelectorAll(".tree-row")].map((row) => {
      const icon = row.querySelector(".folder-glyph");
      const chevron = row.querySelector(".tree-disclosure svg, .tree-disclosure");
      const slot = row.querySelector(".tree-chevron");
      const rowBox = row.getBoundingClientRect();
      const iconBox = icon?.getBoundingClientRect();
      const chevronBox = chevron?.getBoundingClientRect();
      const slotBox = slot?.getBoundingClientRect();
      const depth = Math.round((Number.parseFloat((row as HTMLElement).style.paddingLeft) || 0) / 16);
      return {
        label: (row.textContent ?? "").trim(),
        depth,
        iconX: iconBox?.x ?? -1,
        slotWidth: slotBox?.width ?? 0,
        chevronCenterY: chevronBox ? chevronBox.top + chevronBox.height / 2 : null,
        rowCenterY: rowBox.top + rowBox.height / 2,
      };
    });
    return rows;
  });

  expect(metrics.length).toBeGreaterThanOrEqual(3);
  const byDepth = new Map<number, number>();
  for (const row of metrics) {
    expect(row.slotWidth, `${row.label} chevron slot`).toBeGreaterThanOrEqual(15);
    expect(row.slotWidth, `${row.label} chevron slot`).toBeLessThanOrEqual(17);
    const seen = byDepth.get(row.depth);
    if (seen === undefined) byDepth.set(row.depth, row.iconX);
    else expect(Math.abs(row.iconX - seen), `${row.label} icon x`).toBeLessThanOrEqual(1);
    if (row.chevronCenterY !== null) {
      expect(Math.abs(row.chevronCenterY - row.rowCenterY), `${row.label} chevron centre`).toBeLessThanOrEqual(1);
    }
  }
  const depths = [...byDepth.keys()].sort((a, b) => a - b);
  for (let index = 1; index < depths.length; index += 1) {
    const parent = byDepth.get(depths[index - 1] ?? 0) ?? 0;
    const child = byDepth.get(depths[index] ?? 0) ?? 0;
    expect(child - parent, `depth ${depths[index]} indent`).toBeGreaterThan(12);
  }
});
