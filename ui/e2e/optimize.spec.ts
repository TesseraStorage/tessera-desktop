import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

async function openAccount(page: Page, scene: "ready" | "already" | "low" | "done") {
  await page.evaluate((next) => {
    (window as unknown as { __tesseraOptimizeScene?: (scene: string) => void }).__tesseraOptimizeScene?.(next);
    (window as unknown as { __tesseraUsername?: (name: string) => void }).__tesseraUsername?.("Demo");
  }, scene);
  await page.getByRole("navigation").getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Refresh" }).click();
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("account shows Optimize storage beside Your files and Stored", async ({ page }) => {
  await signIn(page);
  await openAccount(page, "ready");
  await expect(page.getByText("Your files")).toBeVisible();
  await expect(page.getByText("24 MB")).toBeVisible();
  await expect(page.getByText("Stored", { exact: true })).toBeVisible();
  await expect(page.getByText("200 MB")).toBeVisible();
  await expect(page.getByRole("button", { name: "Optimize storage" })).toBeVisible();
  await expect(page.getByText("Demo")).toBeVisible();
  await page.screenshot({ path: `${shots}/account_optimize_storage.png` });
});

test("optimize storage preview shows savings, cost, and payback", async ({ page }) => {
  await signIn(page);
  await openAccount(page, "ready");
  await page.getByRole("button", { name: "Optimize storage" }).click();
  const dialog = page.getByRole("dialog", { name: "Optimize storage" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText("200 MB → 40 MB")).toBeVisible();
  await expect(dialog.getByText("160 MB")).toBeVisible();
  await expect(dialog.getByText("One-off transfer cost")).toBeVisible();
  await expect(dialog.getByText("Monthly storage savings")).toBeVisible();
  await expect(dialog.getByText("Pays for itself in about 2 months.")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Optimize storage" })).toBeEnabled();
  await page.screenshot({ path: `${shots}/optimize_storage_modal.png` });
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("low balance disables confirm and asks to add funds", async ({ page }) => {
  await signIn(page);
  await openAccount(page, "low");
  await page.getByRole("button", { name: "Optimize storage" }).click();
  const dialog = page.getByRole("dialog", { name: "Optimize storage" });
  await expect(dialog.getByText("Add funds before optimizing storage.")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Optimize storage" })).toBeDisabled();
  await expect(dialog.getByText("https://")).toHaveCount(0);
});

test("already optimized and completed states stay in plain language", async ({ page }) => {
  await signIn(page);
  await openAccount(page, "already");
  await page.getByRole("button", { name: "Optimize storage" }).click();
  await expect(page.getByText("Your storage is already optimized.")).toBeVisible();
  await page.getByRole("button", { name: "Close" }).click();

  await openAccount(page, "ready");
  await page.getByRole("button", { name: "Optimize storage" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Optimize storage" }).click();
  await expect(page.getByText("Storage is optimized. Your files now use less space.")).toBeVisible();
  await expect(page.getByText("24 MB")).toBeVisible();
  await expect(page.getByText("40 MB")).toBeVisible();
  await page.screenshot({ path: `${shots}/optimize_storage_done.png` });
});

test("optimize storage can be stopped and keeps progress across screens", async ({ page }) => {
  await signIn(page);
  await openAccount(page, "ready");
  await page.getByRole("button", { name: "Optimize storage" }).click();
  const dialog = page.getByRole("dialog", { name: "Optimize storage" });
  await dialog.getByRole("button", { name: "Optimize storage" }).click();
  await expect(dialog.getByRole("button", { name: "Stop" })).toBeEnabled();
  await page.getByRole("navigation").getByRole("button", { name: "Drive" }).click();
  await page.getByRole("navigation").getByRole("button", { name: "Account" }).click();
  await expect(page.getByText("Storage is optimized. Your files now use less space.")).toBeVisible();
});
