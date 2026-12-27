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
  const after = await page.locator(".browser").boundingBox();
  expect(after?.height).toBe(before?.height);
  await page.screenshot({ path: `${shots}/files-transfers-overlay.png` });
});

test("low-balance banner does not push the file grid down", async ({ page }) => {
  await signIn(page);
  const before = await page.locator(".tile").first().boundingBox();
  await expect(page.getByText("Your technical validation upload is used. You can still download once. Top up to upload more.")).toBeVisible();
  const after = await page.locator(".tile").first().boundingBox();
  expect(after?.y).toBe(before?.y);
});
