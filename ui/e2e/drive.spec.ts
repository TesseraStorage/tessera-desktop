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

test("drive screen shows setup, connected cache, read-only, and approval states", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: () => void }).__tesseraFunded?.();
    (window as unknown as { __tesseraDriveScene?: (scene: string) => void }).__tesseraDriveScene?.("off");
    window.dispatchEvent(new Event("focus"));
  });
  await page.getByRole("button", { name: "Drive" }).click();
  await expect(page.getByRole("heading", { name: "Drive" })).toBeVisible();
  await expect(page.getByText("Off", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Turn on Tessera Drive" })).toBeVisible();
  await page.screenshot({ path: `${shots}/drive-off-polished.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: () => void }).__tesseraFunded?.();
    (window as unknown as { __tesseraDriveScene?: (scene: string) => void }).__tesseraDriveScene?.("connected");
    window.dispatchEvent(new Event("focus"));
  });
  await page.getByRole("button", { name: "Files", exact: true }).click();
  await page.getByRole("button", { name: "Drive" }).click();
  await expect(page.getByText("Connected", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Open in Files" })).toHaveClass(/primary/);
  await expect(page.getByText("384 MB of 2.0 GB kept for recently opened files.")).toBeVisible();
  await page.screenshot({ path: `${shots}/drive-connected-polished.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraDriveScene?: (scene: string) => void }).__tesseraDriveScene?.("read-only");
    window.dispatchEvent(new Event("focus"));
  });
  await page.getByRole("button", { name: "Files", exact: true }).click();
  await page.getByRole("button", { name: "Drive" }).click();
  await expect(page.getByText("Read-only", { exact: true })).toBeVisible();
  await expect(page.getByText("You can still open files. Saving changes waits until you add funds.")).toBeVisible();
  await page.screenshot({ path: `${shots}/drive-read-only-polished.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: () => void }).__tesseraFunded?.();
    (window as unknown as { __tesseraDriveScene?: (scene: string) => void }).__tesseraDriveScene?.("macos");
    window.dispatchEvent(new Event("focus"));
  });
  await page.getByRole("button", { name: "Files", exact: true }).click();
  await page.getByRole("button", { name: "Drive" }).click();
  await expect(page.getByText("This computer needs to approve Tessera Drive before it can appear in Finder.")).toBeVisible();
  await expect(page.getByText("Approval needed", { exact: true })).toBeVisible();
  await expect(page.getByText("Waiting for this computer to approve Tessera Drive.")).toBeVisible();
  await expect(page.getByText("Connected", { exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Open in Finder" })).toBeDisabled();
  await page.screenshot({ path: `${shots}/drive-macos-approval-polished.png` });
});
