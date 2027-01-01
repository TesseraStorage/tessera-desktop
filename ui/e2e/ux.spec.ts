import { execFileSync } from "node:child_process";
import { expect, test, type Page } from "@playwright/test";
import { pick } from "./pick";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/tmp/tessera-ux";

test.use({ timezoneId: "America/New_York" });

async function waitForArcs(page: Page) {
  await expect.poll(async () => page.locator(".arc").first().evaluate((el) => getComputedStyle(el).strokeDashoffset)).toBe("0px");
}

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
  mkdirSync("public", { recursive: true });
  execFileSync("ffmpeg", [
    "-y", "-hide_banner", "-loglevel", "error",
    "-f", "lavfi", "-i", "testsrc=size=160x120:rate=8:duration=1",
    "-c:v", "libx264", "-pix_fmt", "yuv420p",
    "public/harbor.mp4",
  ]);
});

test("deep breadcrumbs stay on one line at the default and a narrow width", async ({ page }) => {
  await signIn(page);
  for (const width of [1120, 880]) {
    await page.setViewportSize({ width, height: 760 });
    await page.locator(".crumbs").getByRole("button", { name: "Files" }).click();
    for (const name of ["Project files", "2024", "client-delivery", "final-masters", "reels"]) {
      await page.getByRole("button", { name }).dblclick();
    }
    await expect(page.getByRole("button", { name: "clip.mp4" })).toBeVisible();
    const bar = page.locator(".toolbar");
    const box = await bar.boundingBox();
    expect(box?.height).toBe(56);
    await expect(page.getByRole("button", { name: "Upload", exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "More folders" })).toBeVisible();
    await page.screenshot({ path: `${shots}/breadcrumbs-${width}.png` });
  }
});

test("selecting a file does not move the toolbar", async ({ page }) => {
  await signIn(page);
  await page.setViewportSize({ width: 1120, height: 760 });
  const before = await page.locator(".browser").boundingBox();
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  const after = await page.locator(".browser").boundingBox();
  expect(after?.y).toBe(before?.y);
  expect(await page.locator(".toolbar").boundingBox().then((box) => box?.height)).toBe(56);
  await expect(page.getByRole("toolbar", { name: "Selection" })).toBeVisible();
  await expect(page.locator(".toolbar").getByRole("button", { name: "Delete" })).toHaveCount(0);
  await page.screenshot({ path: `${shots}/selection.png` });
});

test("the video player has no side panel and closing leaves fullscreen", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "harbor.mp4" }).dblclick();
  const dialog = page.getByRole("dialog", { name: "harbor.mp4" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText("Space plays")).toHaveCount(0);
  await expect(dialog.locator(".player-side")).toHaveCount(0);
  await page.screenshot({ path: `${shots}/player.png` });
  await dialog.getByRole("button", { name: "Full screen" }).click({ force: true });
  await expect.poll(() => page.evaluate(() => document.fullscreenElement?.classList.contains("player") ?? false)).toBe(true);
  const close = dialog.getByRole("button", { name: "Close", exact: true });
  await expect(close).toBeVisible();
  await close.click();
  await expect(dialog).toHaveCount(0);
  expect(await page.evaluate(() => document.fullscreenElement)).toBeNull();
  await page.screenshot({ path: `${shots}/after-close.png` });
});

test("a finished upload says it is securing the file", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowSecure?: () => void }).__tesseraShowSecure?.();
  });
  await expect(page.getByText("Securing on the network…")).toBeVisible();
  await page.screenshot({ path: `${shots}/finishing.png` });
  await expect(page.locator(".queue header").getByRole("button", { name: "Where it's going" })).toHaveCount(0);
  const row = page.locator(".job", { hasText: "notes.txt" });
  await row.getByRole("button", { name: "Where it's going" }).click();
  const dialog = page.getByRole("dialog", { name: "Where it's going" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("img", { name: "World map" })).toBeVisible();
  await expect(dialog.locator(".pin")).toHaveCount(4);
  await expect(dialog.locator(".arc")).toHaveCount(4);
  await waitForArcs(page);
  await page.screenshot({ path: `${shots}/map.png` });
});

test("each upload has its own map button and the row stays the same height", async ({ page }) => {
  await signIn(page);
  await page.setViewportSize({ width: 1120, height: 900 });
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowUploads?: () => void }).__tesseraShowUploads?.();
  });
  const rows = page.locator(".job");
  await expect(rows).toHaveCount(5);
  await expect(page.locator(".queue header").getByRole("button", { name: "Where it's going" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Where it's going" })).toHaveCount(5);
  const row = rows.filter({ hasText: "reel.mp4" });
  await expect(row.getByRole("button", { name: "Dismiss" })).toHaveCount(0);
  await expect(row.getByRole("button", { name: "Pause" })).toBeVisible();
  const map = row.getByRole("button", { name: "Where it's going" });
  const cancel = row.getByRole("button", { name: "Cancel" });
  const mapBox = await map.boundingBox();
  const cancelBox = await cancel.boundingBox();
  expect(mapBox && cancelBox).toBeTruthy();
  expect(Math.abs((mapBox?.height ?? 0) - (cancelBox?.height ?? 0))).toBeLessThan(1);
  expect(Math.abs((mapBox?.width ?? 0) - (mapBox?.height ?? 0))).toBeLessThan(1);
  expect((mapBox?.x ?? 0) + (mapBox?.width ?? 0)).toBeLessThanOrEqual((cancelBox?.x ?? 0) + 1);
  expect((cancelBox?.x ?? 0) - ((mapBox?.x ?? 0) + (mapBox?.width ?? 0))).toBeLessThan(20);
  const heights = await rows.evaluateAll((nodes) => nodes.map((node) => Math.round(node.getBoundingClientRect().height)));
  expect(Math.max(...heights) - Math.min(...heights)).toBeLessThanOrEqual(2);
  await page.locator(".queue").screenshot({ path: `${shots}/uploads-five.png` });
  await row.screenshot({ path: `${shots}/upload-row.png` });
  await map.click();
  const dialog = page.getByRole("dialog", { name: "Where it's going" });
  await expect(dialog.getByText("reel.mp4")).toBeVisible();
  await expect(dialog.locator(".pin")).toHaveCount(1);
  await expect(dialog.locator(".arc")).toHaveCount(1);
  await expect(dialog.getByText("notes.txt")).toHaveCount(0);
  await waitForArcs(page);
  await page.screenshot({ path: `${shots}/map-lines.png` });
  await dialog.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", "dark");
  await page.getByRole("button", { name: "Files" }).click();
  await page.locator(".job", { hasText: "reel.mp4" }).getByRole("button", { name: "Where it's going" }).click();
  await expect(page.locator(".arc")).toHaveCount(1);
  await waitForArcs(page);
  await page.screenshot({ path: `${shots}/map-lines-dark.png` });
});

test("a finished upload keeps its map until the row is dismissed", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowDone?: () => void }).__tesseraShowDone?.();
  });
  const row = page.locator(".job", { hasText: "report.pdf" });
  await expect(row).toBeVisible();
  await expect(row.getByText("Done")).toBeVisible();
  await row.getByRole("button", { name: "Where it's going" }).click();
  await expect(page.getByRole("dialog", { name: "Where it's going" }).locator(".pin")).toHaveCount(1);
});

test("a video folder upload does not list thumbnail saves", async ({ page }) => {
  await signIn(page);
  await page.setViewportSize({ width: 1120, height: 760 });
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowFolder?: () => void }).__tesseraShowFolder?.();
  });
  await expect(page.locator(".queue").getByText("clip1.mp4", { exact: true })).toBeVisible();
  await expect(page.locator(".queue").getByText("clip2.webm", { exact: true })).toBeVisible();
  await expect(page.locator(".queue").getByText("holiday").first()).toBeVisible();
  await expect(page.getByText("holiday/clip1.mp4")).toHaveCount(0);
  await expect(page.getByText("holiday/clip2.webm")).toHaveCount(0);
  await expect(page.getByText(".tessera-thumbs")).toHaveCount(0);
  await expect(page.getByText("0093e1ceb050c584a3e1")).toHaveCount(0);
  await expect(page.locator(".queue header span").first()).toHaveText("2");
  await expect(page.getByText("Transfer finished")).toHaveCount(0);
  await page.locator(".queue").screenshot({ path: `${shots}/folder-upload.png` });
});

test("selecting a file does not move the grid, and menus stay visible", async ({ page }) => {
  test.setTimeout(120_000);
  await signIn(page);
  const sizes = [
    { width: 1000, height: 720 },
    { width: 1920, height: 1080 },
    { width: 1280, height: 800 },
  ];
  const tileRects = () =>
    page.locator(".tile").evaluateAll((nodes) =>
      nodes.map((node) => {
        const rect = node.getBoundingClientRect();
        return {
          name: node.querySelector("strong")?.textContent ?? "",
          x: Math.round(rect.x),
          y: Math.round(rect.y),
          w: Math.round(rect.width),
          h: Math.round(rect.height),
        };
      }),
    );
  const showCount = async (count: number) => {
    await page.evaluate((n) => {
      (window as unknown as { __tesseraMany?: (count: number) => void }).__tesseraMany?.(n);
    }, count);
    await pick(page, "Sort", "size");
    await pick(page, "Sort", "name");
    await expect(page.locator(".tile")).toHaveCount(count);
  };

  for (const theme of ["light", "dark"] as const) {
    if (theme === "dark") {
      await page.getByRole("button", { name: "Settings" }).click();
      await pick(page, "Appearance", "dark");
      await page.getByRole("button", { name: "Files" }).click();
    }
    for (const count of [3, 4, 7, 20]) {
      await showCount(count);
      for (const size of sizes) {
        await page.setViewportSize(size);
        await page.locator(".content").click({ position: { x: 4, y: 4 } });
        const before = await tileRects();
        expect(new Set(before.map((tile) => tile.w)).size).toBe(1);
        const target = before[Math.min(3, before.length - 1)];
        if (count === 7) {
          await page.screenshot({ path: `${shots}/grid-${theme}-${size.width}-before.png` });
        }
        await page.locator(".tile").nth(Math.min(3, before.length - 1)).click();
        await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
        expect(await tileRects()).toEqual(before);
        if (count === 7) {
          await page.screenshot({ path: `${shots}/grid-${theme}-${size.width}-after.png` });
        }
      }
    }
  }

  await page.setViewportSize({ width: 1000, height: 720 });
  await showCount(4);
  const tile = page.locator(".tile").nth(3);
  const box = await tile.boundingBox();
  expect(box).toBeTruthy();
  await page.mouse.dblclick((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + 30);
  await expect(page.getByRole("heading", { name: "This folder is empty" })).toBeVisible();

  await page.locator(".crumbs").getByRole("button", { name: "Files" }).click();
  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: (on?: boolean) => void }).__tesseraFunded?.(true);
  });
  await page.getByRole("navigation").getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Refresh" }).click();
  await page.getByRole("navigation").getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Upload options" }).click();
  const menu = page.getByRole("menu");
  await expect(menu.getByRole("menuitem", { name: "Files" })).toBeVisible();
  await expect(menu.getByRole("menuitem", { name: "Folder" })).toBeVisible();
  const menuBox = await menu.boundingBox();
  const view = page.viewportSize();
  expect(menuBox && view).toBeTruthy();
  expect((menuBox?.y ?? 0) >= 0 && (menuBox?.y ?? 0) + (menuBox?.height ?? 0) <= (view?.height ?? 0)).toBe(true);
  expect(menuBox?.height ?? 0).toBeGreaterThan(48);
  await page.screenshot({ path: `${shots}/upload-menu-dark.png` });
  await page.getByRole("button", { name: "Close menu" }).click();
  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", "light");
  await page.getByRole("button", { name: "Files" }).click();
  await page.getByRole("button", { name: "Upload options" }).click();
  await expect(page.getByRole("menuitem", { name: "Folder" })).toBeVisible();
  await page.screenshot({ path: `${shots}/upload-menu-light.png` });
  await page.getByRole("button", { name: "Close menu" }).click();
  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: (on?: boolean) => void }).__tesseraFunded?.(false);
  });

  await page.getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect(page.locator(".note")).toHaveCount(0);
  await expect(page.getByText("good standing")).toHaveCount(0);
  await expect(page.locator(".banner")).toContainText("Top up to upload more.");
  await expect(page.locator("dd").filter({ hasText: "Paused, top up to continue" })).toBeVisible();
  await page.screenshot({ path: `${shots}/account-blocked-light.png` });
  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", "dark");
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.locator(".note")).toHaveCount(0);
  await page.screenshot({ path: `${shots}/account-blocked-dark.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraFunded?: () => void }).__tesseraFunded?.();
  });
  await page.getByRole("button", { name: "Refresh" }).click();
  const note = page.locator(".note");
    await expect(note).toContainText("good shape");
  await expect(page.locator(".banner")).toHaveCount(0);
  await expect(page.locator("dd").filter({ hasText: /^Allowed$/ }).first()).toBeVisible();
  await page.screenshot({ path: `${shots}/account-good-dark.png` });
  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", "light");
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.locator(".note")).toContainText("good shape");
  await page.screenshot({ path: `${shots}/account-good-light.png` });
});

test("account shows storage, daily cost, and time left", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.getByText("Daily storage cost")).toBeVisible();
  await expect(page.getByText("Time left")).toBeVisible();
  await expect(page.getByText("None", { exact: true })).toBeVisible();
  await expect(page.getByText("Top up to keep your files")).toBeVisible();
  await expect(page.getByText("Stored", { exact: true })).toBeVisible();
  await expect(page.getByText("24 MB").first()).toBeVisible();
  await page.screenshot({ path: `${shots}/account.png` });
});
