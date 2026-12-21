import { expect, test } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";

async function signIn(page: import("@playwright/test").Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("sync screens show folder list, add flow, progress, pause, conflicts, and low balance", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: () => void }).__tesseraFunded?.();
    window.dispatchEvent(new Event("focus"));
  });
  await expect(page.getByText("Uploads paused until you top up. Downloads still work.")).toHaveCount(0);
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByRole("heading", { name: "Sync" })).toBeVisible();
  await expect(page.getByText("Documents", { exact: true })).toBeVisible();
  await page.screenshot({ path: `${shots}/sync-folder-list.png` });

  await page.getByRole("button", { name: "Add a folder" }).click();
  await expect(page.getByRole("heading", { name: "Add a folder to sync" })).toBeVisible();
  await page.getByRole("button", { name: "Choose" }).click();
  await expect(page.getByLabel("Folder on this computer")).toHaveValue("/Users/you/Documents");
  await page.screenshot({ path: `${shots}/sync-add-folder.png` });
  await page.getByRole("button", { name: "Cancel" }).click();

  await page.evaluate(() => {
    (window as unknown as { __tesseraSyncScene?: (scene: string) => void }).__tesseraSyncScene?.("syncing");
  });
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByText("Syncing 3 of 12")).toBeVisible();
  await page.screenshot({ path: `${shots}/sync-syncing.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraSyncScene?: (scene: string) => void }).__tesseraSyncScene?.("paused");
  });
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByText("Paused · Sync is paused for this folder.")).toBeVisible();
  await page.screenshot({ path: `${shots}/sync-paused.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraSyncScene?: (scene: string) => void }).__tesseraSyncScene?.("conflicts");
  });
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByText("Copies that need a look")).toBeVisible();
  await page.screenshot({ path: `${shots}/sync-conflicts.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraSyncScene?: (scene: string) => void }).__tesseraSyncScene?.("low-balance");
    window.dispatchEvent(new Event("focus"));
  });
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Sync" }).click();
  await expect(page.getByText("Uploads paused until you top up. Downloads still work.", { exact: true })).toBeVisible();
  await page.screenshot({ path: `${shots}/sync-low-balance.png` });
});
