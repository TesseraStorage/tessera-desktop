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

async function darkSidebar(page: Page, fresh: boolean) {
  await page.setViewportSize({ width: 1000, height: 720 });
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-settings", JSON.stringify({
      theme: "dark",
      thumbnails: "remote",
      parallel: 3,
      details: true,
      keep_running: false,
      start_at_login: false,
    }));
  });
  await signIn(page, fresh);
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("a fresh account shows Files with no chevron and no empty tree", async ({ page }) => {
  await signIn(page, true);
  const files = page.locator(".nav-files");
  await expect(files.getByRole("button", { name: "Files" })).toBeVisible();
  await expect(files.getByRole("button", { name: /folders/i })).toHaveCount(0);
  await expect(files.locator(".tree-chevron[aria-hidden='true']")).toHaveCount(1);
  await expect(page.getByRole("tree", { name: "Folders" })).toHaveCount(0);
  await expect(page.locator(".folder-tree")).toHaveCount(0);
});

test("dark sidebar screenshots at 1000x720", async ({ browser }) => {
  const fresh = await browser.newPage();
  await darkSidebar(fresh, true);
  await expect(fresh.locator(".nav-files .folder-glyph")).toBeVisible();
  await fresh.screenshot({ path: `${shots}/sidebar_fresh_dark_1000x720.png` });
  await fresh.close();

  const folders = await browser.newPage();
  await darkSidebar(folders, false);
  await expect(folders.getByRole("tree", { name: "Folders" })).toBeVisible();
  await folders.screenshot({ path: `${shots}/sidebar_folders_dark_1000x720.png` });
  await folders.close();
});

test("Files icon x stays the same with and without folders", async ({ browser }) => {
  async function filesIconX(fresh: boolean) {
    const page = await browser.newPage();
    await signIn(page, fresh);
    if (fresh) {
      await expect(page.locator(".nav-files").getByRole("button", { name: /folders/i })).toHaveCount(0);
    } else {
      await expect(page.getByRole("tree", { name: "Folders" })).toBeVisible();
    }
    const box = await page.locator(".nav-files .folder-glyph").boundingBox();
    await page.close();
    return box?.x ?? -1;
  }

  const freshX = await filesIconX(true);
  const foldersX = await filesIconX(false);
  expect(freshX).toBeGreaterThan(0);
  expect(Math.abs(freshX - foldersX), "Files icon x").toBeLessThanOrEqual(1);
});

test("folder tree chevrons stay centred and same-depth icons share a column", async ({ page }) => {
  await signIn(page);
  await expect(page.getByRole("tree", { name: "Folders" })).toBeVisible();
  await page.locator(".tree-row", { has: page.getByRole("treeitem", { name: "Project files", exact: true }) })
    .getByRole("button", { name: "Show nested folders" })
    .click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toBeVisible();

  const metrics = await page.locator(".folder-tree").evaluate((tree) => {
    return [...tree.querySelectorAll(".tree-row")].map((row) => {
      const icon = row.querySelector(".folder-glyph");
      const chevron = row.querySelector(".tree-disclosure svg");
      const rowBox = row.getBoundingClientRect();
      const iconBox = icon?.getBoundingClientRect();
      const chevronBox = chevron?.getBoundingClientRect();
      return {
        label: (row.textContent ?? "").trim(),
        depth: Math.round((Number.parseFloat((row as HTMLElement).style.paddingLeft) || 0) / 16),
        iconX: iconBox?.x ?? -1,
        chevronCenterY: chevronBox ? chevronBox.top + chevronBox.height / 2 : null,
        rowCenterY: rowBox.top + rowBox.height / 2,
      };
    });
  });

  expect(metrics.length).toBeGreaterThanOrEqual(3);
  const byDepth = new Map<number, number>();
  for (const row of metrics) {
    const seen = byDepth.get(row.depth);
    if (seen === undefined) byDepth.set(row.depth, row.iconX);
    else expect(Math.abs(row.iconX - seen), `${row.label} icon x`).toBeLessThanOrEqual(1);
    if (row.chevronCenterY !== null) {
      expect(Math.abs(row.chevronCenterY - row.rowCenterY), `${row.label} chevron centre`).toBeLessThanOrEqual(1);
    }
  }
});
