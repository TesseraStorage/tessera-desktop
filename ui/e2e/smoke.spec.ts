import { expect, test } from "@playwright/test";
import { pick } from "./pick";
import { execFileSync } from "node:child_process";
import { mkdirSync } from "node:fs";

test.beforeAll(() => {
  mkdirSync("public", { recursive: true });
  execFileSync("ffmpeg", [
    "-y", "-hide_banner", "-loglevel", "error",
    "-f", "lavfi", "-i", "testsrc=size=160x120:rate=8:duration=1",
    "-c:v", "libx264", "-pix_fmt", "yuv420p",
    "public/harbor.mp4",
  ]);
});

test("signs in and shows files, playback, and the balance block", async ({ page }) => {
  const shots = process.env.SCREENSHOT_DIR ?? "/tmp/tessera-shots";
  mkdirSync(shots, { recursive: true });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  await page.screenshot({ path: `${shots}/01-sign-in.png` });

  await page.getByRole("button", { name: "Create account" }).click();
  await expect(page.getByRole("heading", { name: "Save your recovery phrase" })).toBeVisible();
  await expect(page.getByRole("listitem").first()).toHaveText("1one");
  await expect(page.getByRole("listitem").nth(9)).toHaveText("10ten");
  await expect(page.getByRole("button", { name: "Copy phrase" })).toBeVisible();
  await expect(page.getByLabel("I’ve saved this phrase somewhere I can find it")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();

  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
  await expect(page.getByText("Your technical validation upload is used. You can still download once. Top up to upload more.")).toBeVisible();
  await page.screenshot({ path: `${shots}/02-files.png` });

  await page.getByRole("button", { name: "List" }).click();
  await page.screenshot({ path: `${shots}/03-list.png` });

  await page.getByRole("button", { name: "harbor.mp4" }).dblclick();
  await expect(page.getByRole("dialog", { name: "harbor.mp4" })).toBeVisible();
  await expect(page.locator("video")).toBeVisible();
  await page.screenshot({ path: `${shots}/04-player.png` });
  await page.getByRole("button", { name: "Close", exact: true }).click();

  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.getByText("$0.00", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Top up" }).first()).toBeVisible();
  await page.screenshot({ path: `${shots}/05-account.png` });

  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", "dark");
  await expect(page.getByText("not available yet")).toHaveCount(0);
  await page.screenshot({ path: `${shots}/06-settings-dark.png` });
});
