import { expect, test } from "@playwright/test";

async function signIn(page: import("@playwright/test").Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

test("account screen shows a retry when the account cannot be loaded", async ({ page }) => {
  await page.goto("/");
  await page.evaluate(() => {
    (window as unknown as { __tesseraAccountFails?: (on: boolean) => void }).__tesseraAccountFails?.(true);
  });
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(page.getByText("Loading your account…")).toHaveCount(0);
  await page.evaluate(() => {
    (window as unknown as { __tesseraAccountFails?: (on: boolean) => void }).__tesseraAccountFails?.(false);
  });
  await page.getByRole("button", { name: "Retry" }).click();
  await expect(page.getByRole("heading", { name: "Account" })).toBeVisible();
});

test("sync now on a paused folder asks to resume", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Sync" }).click();
  await page.evaluate(() => {
    (window as unknown as { __tesseraSyncScene?: (scene: string) => void }).__tesseraSyncScene?.("paused");
  });
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByText("Paused · Sync is paused for this folder.")).toBeVisible();
  await page.locator(".sync-card").filter({ hasText: "Paused" }).getByRole("button", { name: "Sync now" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Resume this folder before syncing." })).toBeVisible();
});

test("folder navigation clears the current selection", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await expect(page.getByText("1 selected")).toBeVisible();
  await page.getByRole("button", { name: "Notes" }).dblclick();
  await expect(page.getByText("1 selected")).toHaveCount(0);
});
