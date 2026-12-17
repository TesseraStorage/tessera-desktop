import { expect, test } from "@playwright/test";
import { mkdirSync } from "node:fs";

test("round 6 viewer, selection, move, trash, and transfers", async ({ page }) => {
  const shots = process.env.SCREENSHOT_DIR ?? "/tmp/tessera-shots";
  mkdirSync(shots, { recursive: true });
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();

  await page.getByRole("checkbox", { name: "Select Notes" }).click();
  await page.getByRole("checkbox", { name: "Select harbor.mp4" }).click();
  await expect(page.getByRole("toolbar", { name: "Selection" })).toContainText("2 selected");
  await expect(page.getByRole("complementary", { name: "Details" })).toContainText("2 items selected");
  await page.screenshot({ path: `${shots}/r6-multi-select.png` });

  await page.getByRole("button", { name: "field.jpg" }).click({ button: "right" });
  await expect(page.getByRole("button", { name: "field.jpg" })).toHaveClass(/selected/);
  await expect(page.getByRole("menu")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("menu")).toHaveCount(0);

  await page.getByRole("button", { name: "Move", exact: true }).last().click();
  const move = page.getByRole("dialog", { name: "Move" });
  await expect(move).toBeVisible();
  await expect(move.getByLabel("Destination folder")).toHaveValue("");
  await expect(move.getByRole("button", { name: "Project files/2024", exact: true })).toBeVisible();
  await page.screenshot({ path: `${shots}/r6-move.png` });
  await page.keyboard.press("Escape");
  await expect(move).toHaveCount(0);

  await page.getByRole("button", { name: "field.jpg" }).dblclick();
  await expect(page.getByRole("dialog", { name: "field.jpg" })).toBeVisible();
  const backdrop = await page.locator(".viewer-backdrop").boundingBox();
  const view = page.viewportSize();
  expect(backdrop?.x ?? 1).toBeLessThanOrEqual(1);
  expect(backdrop?.y ?? 1).toBeLessThanOrEqual(1);
  expect((backdrop?.x ?? 0) + (backdrop?.width ?? 0)).toBeGreaterThanOrEqual((view?.width ?? 1) - 1);
  expect((backdrop?.y ?? 0) + (backdrop?.height ?? 0)).toBeGreaterThanOrEqual((view?.height ?? 1) - 1);
  await expect(page.getByRole("button", { name: "Close", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Previous" })).toBeVisible();
  await page.screenshot({ path: `${shots}/r6-image-viewer.png` });
  await page.getByRole("button", { name: "Previous" }).click();
  await expect(page.getByRole("dialog", { name: "harbor.mp4" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Close", exact: true })).toBeVisible();
  await page.screenshot({ path: `${shots}/r6-player-close.png` });
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "harbor.mp4" })).toHaveCount(0);

  await expect(page.getByRole("region", { name: "Transfers" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Dismiss" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Clear finished" })).toBeVisible();
  await page.screenshot({ path: `${shots}/r6-transfers.png` });

  await page.getByRole("navigation").getByRole("button", { name: "Trash" }).click();
  await expect(page.getByText("Files stay in Trash until you delete them permanently.")).toBeVisible();
  await page.screenshot({ path: `${shots}/r6-trash-dates.png` });
});
