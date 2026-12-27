import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";
import { pick } from "./pick";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("Files polish: shortcut hint, details, preview, selection, and menus", async ({ page }) => {
  await signIn(page);
  await expect(page.locator(".search-field kbd")).toHaveText("Ctrl K");
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  const details = page.getByRole("complementary", { name: "Details" });
  await expect(details).toBeVisible();
  await expect(details.getByText("File fingerprint")).toHaveCount(0);
  await expect(details.locator(".sha")).toHaveCount(0);
  await details.getByRole("button", { name: "Rename" }).click();
  await expect(page.getByRole("dialog", { name: "Rename" })).toBeVisible();
  await page.getByRole("dialog", { name: "Rename" }).getByRole("button", { name: "Cancel" }).click();

  await page.getByRole("button", { name: "field.jpg" }).click();
  await page.keyboard.press("Space");
  await expect(page.getByRole("dialog", { name: "field.jpg" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "field.jpg" })).toHaveCount(0);

  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await page.keyboard.press("Backspace");
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();

  await page.getByRole("button", { name: "Notes" }).focus();
  await page.keyboard.press("Shift+ArrowRight");
  await expect(page.getByRole("toolbar", { name: "Selection" })).toContainText("selected");

  await page.getByRole("button", { name: "harbor.mp4" }).click({ button: "right" });
  const menu = page.getByRole("menu");
  await expect(menu).toBeVisible();
  await page.keyboard.press("ArrowDown");
  const menuBox = await menu.boundingBox();
  const viewport = page.viewportSize();
  expect(menuBox && viewport).toBeTruthy();
  expect((menuBox?.x ?? 0) + (menuBox?.width ?? 0)).toBeLessThanOrEqual((viewport?.width ?? 0) + 1);
  expect((menuBox?.y ?? 0) + (menuBox?.height ?? 0)).toBeLessThanOrEqual((viewport?.height ?? 0) + 1);
  await page.keyboard.press("Escape");

  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
  await expectBannerClearOfFirstTile(page);
  await expectQueueClearOfDetails(page);
  await page.screenshot({ path: `${shots}/files-polish-details.png` });
});

test("search hint uses Command K on macOS", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-os", "macos");
  });
  await signIn(page);
  await expect(page.locator(".search-field kbd")).toHaveText("⌘ K");
});

test("view and sort persist after leaving Files", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "List" }).click();
  await expect(page.locator(".list-row").first()).toBeVisible();
  await pick(page, "Sort", "Size");
  await page.getByRole("button", { name: "Settings" }).click();
  await page.getByRole("button", { name: "Files" }).click();
  await expect(page.locator(".list-row").first()).toBeVisible();
  await expect(page.getByRole("button", { name: "Sort" })).toContainText("Size");
});

test("sign out asks for confirmation and defaults to Cancel", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Sign out" }).click();
  const dialog = page.getByRole("dialog", { name: "Sign out" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  const card = dialog.locator(".prompt");
  await expect(card).toHaveCSS("opacity", "1");
  const opaque = await card.evaluate((node) => {
    const color = getComputedStyle(node).backgroundColor;
    const match = color.match(/rgba?\(([^)]+)\)/);
    if (!match) return false;
    const parts = match[1].split(",").map((part) => Number(part.trim()));
    return parts.length < 4 || parts[3] === 1;
  });
  expect(opaque).toBe(true);
  await page.screenshot({ path: `${shots}/sign-out-confirm.png` });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
});

test("marquee drag on empty space selects files", async ({ page }) => {
  await signIn(page);
  const content = page.locator(".content");
  const box = await content.boundingBox();
  expect(box).toBeTruthy();
  if (!box) return;
  await page.mouse.move(box.x + 8, box.y + box.height - 12);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 24, box.y + 24, { steps: 8 });
  await page.mouse.up();
  await expect(page.getByRole("toolbar", { name: "Selection" })).toBeVisible();
});

test("folder back and forward buttons walk history", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Notes" }).dblclick();
  await expect(page.locator(".crumbs")).toContainText("Notes");
  await page.getByRole("button", { name: "Back" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
  await page.getByRole("button", { name: "Forward" }).click();
  await expect(page.locator(".crumbs")).toContainText("Notes");
});

test("a transfer overlay does not shrink the file grid", async ({ page }) => {
  await signIn(page);
  const before = await page.locator(".browser").boundingBox();
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowFolder?: () => void }).__tesseraShowFolder?.();
  });
  await expect(page.locator(".queue")).toBeVisible();
  await expect(page.locator(".queue").getByText("clip2.webm", { exact: true })).toBeVisible();
  await expectExpandedTransferRow(page);
  const after = await page.locator(".browser").boundingBox();
  expect(after?.height).toBe(before?.height);
  await expectBannerClearOfFirstTile(page);
  await expectQueueClearOfDetails(page);
  await page.screenshot({ path: `${shots}/files-transfers-overlay.png` });
});

test("low-balance banner does not cover the first row of files", async ({ page }) => {
  await signIn(page);
  await expect(page.getByText("Your technical validation upload is used. You can still download once. Top up to upload more.")).toBeVisible();
  await expectBannerClearOfFirstTile(page);
});

async function expectExpandedTransferRow(page: Page) {
  const queue = page.locator(".queue");
  const row = queue.locator(".job").first();
  await expect(row).toBeVisible();
  const queueBox = await queue.boundingBox();
  const rowBox = await row.boundingBox();
  expect(queueBox && rowBox).toBeTruthy();
  if (!queueBox || !rowBox) return;
  expect(queueBox.height).toBeGreaterThan(40);
  expect(rowBox.height).toBeGreaterThan(20);
  expect(rowBox.y).toBeGreaterThanOrEqual(queueBox.y - 1);
  expect(rowBox.y + rowBox.height).toBeLessThanOrEqual(queueBox.y + queueBox.height + 1);
  const control = row.locator(".bar, .btn").first();
  await expect(control).toBeVisible();
  const controlBox = await control.boundingBox();
  expect(controlBox?.height ?? 0).toBeGreaterThan(0);
  const viewport = page.viewportSize();
  expect(rowBox.y).toBeGreaterThanOrEqual(0);
  expect(rowBox.y + rowBox.height).toBeLessThanOrEqual((viewport?.height ?? 0) + 1);
}

async function boxesOverlap(a: { x: number; y: number; width: number; height: number }, b: { x: number; y: number; width: number; height: number }) {
  return a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y;
}

async function expectBannerClearOfFirstTile(page: Page) {
  const banner = page.locator(".pane-status .banner").first();
  await expect(banner).toBeVisible();
  const tile = page.locator(".tile").first();
  await expect(tile).toBeVisible();
  const bannerBox = await banner.boundingBox();
  const tileBox = await tile.boundingBox();
  expect(bannerBox && tileBox).toBeTruthy();
  if (!bannerBox || !tileBox) return;
  expect(await boxesOverlap(bannerBox, tileBox)).toBe(false);
  expect(bannerBox.y).toBeGreaterThan(tileBox.y + tileBox.height - 1);
}

async function expectQueueClearOfDetails(page: Page) {
  const queue = page.locator(".queue");
  const details = page.getByRole("complementary", { name: "Details" });
  if (await queue.count() === 0 || await details.count() === 0) return;
  const queueBox = await queue.boundingBox();
  const detailsBox = await details.boundingBox();
  expect(queueBox && detailsBox).toBeTruthy();
  if (!queueBox || !detailsBox) return;
  expect(await boxesOverlap(queueBox, detailsBox)).toBe(false);
  const stacked = detailsBox.y >= queueBox.y + queueBox.height - 1;
  if (stacked) {
    expect(queueBox.y + queueBox.height).toBeLessThanOrEqual(detailsBox.y + 1);
  } else {
    expect(queueBox.x + queueBox.width).toBeLessThanOrEqual(detailsBox.x + 1);
  }
}

test("at 880x600 Transfers stays clear of Details, the first file row, the banner, and the selection bar", async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 600 });
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowFolder?: () => void }).__tesseraShowFolder?.();
  });
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  const details = page.getByRole("complementary", { name: "Details" });
  await expect(details).toBeVisible();
  await expect(details.getByRole("button", { name: "Rename" })).toBeVisible();
  await expect(page.locator(".queue")).toBeVisible();
  await expect(page.getByRole("toolbar", { name: "Selection" })).toBeVisible();
  await expect(page.locator(".pane-status .banner")).toBeVisible();

  const queueBox = await page.locator(".queue").boundingBox();
  const detailsBox = await details.boundingBox();
  const tileBox = await page.locator(".tile").first().boundingBox();
  const bannerBox = await page.locator(".pane-status .banner").boundingBox();
  const selectionBox = await page.getByRole("toolbar", { name: "Selection" }).boundingBox();
  expect(queueBox && detailsBox && tileBox && bannerBox && selectionBox).toBeTruthy();
  if (!queueBox || !detailsBox || !tileBox || !bannerBox || !selectionBox) return;

  expect(await boxesOverlap(queueBox, detailsBox)).toBe(false);
  expect(queueBox.y + queueBox.height).toBeLessThanOrEqual(detailsBox.y + 1);
  expect(await boxesOverlap(queueBox, tileBox)).toBe(false);
  expect(queueBox.y).toBeGreaterThan(tileBox.y + tileBox.height - 1);
  expect(await boxesOverlap(queueBox, bannerBox)).toBe(false);
  expect(await boxesOverlap(queueBox, selectionBox)).toBe(false);
  await expect(details.getByRole("button", { name: "Rename" })).toBeVisible();
  await page.screenshot({ path: `${shots}/files-880x600-polish.png` });

  await page.locator(".queue").getByRole("button", { name: "Transfers" }).click();
  await expect(page.locator(".queue").getByRole("button", { name: "Transfers" })).toHaveAttribute("aria-expanded", "true");
  await expectExpandedTransferRow(page);
});

test("at 1280x800 an expanded Transfers card shows a transfer row and its controls", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowFolder?: () => void }).__tesseraShowFolder?.();
  });
  await expect(page.locator(".queue")).toBeVisible();
  await expect(page.locator(".queue").getByRole("button", { name: "Transfers" })).toHaveAttribute("aria-expanded", "true");
  await expectExpandedTransferRow(page);
});

test("releasing a marquee outside the file area does not swallow the next click", async ({ page }) => {
  await signIn(page);
  const content = page.locator(".content");
  const box = await content.boundingBox();
  expect(box).toBeTruthy();
  if (!box) return;
  await page.mouse.move(box.x + 12, box.y + box.height - 16);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 20, box.y + 20, { steps: 6 });
  await page.mouse.move(20, 20);
  await page.mouse.up();
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await expect(page.getByRole("toolbar", { name: "Selection" })).toContainText("1 selected");
  await expect(page.getByRole("complementary", { name: "Details" })).toContainText("harbor.mp4");
});
