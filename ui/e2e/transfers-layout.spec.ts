import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = process.env.SCREENSHOT_DIR ?? "/opt/cursor/artifacts";
const sizes = [
  { width: 880, height: 600 },
  { width: 1024, height: 720 },
  { width: 1280, height: 800 },
  { width: 1600, height: 1000 },
] as const;

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

async function showLargeUpload(page: Page) {
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowLargeUpload?: () => void }).__tesseraShowLargeUpload?.();
  });
  await expect(page.locator(".queue")).toBeVisible({ timeout: 4000 });
  await expect(page.locator(".queue header")).toContainText("Uploading", { timeout: 4000 });
}

async function setExpanded(page: Page, expanded: boolean) {
  const toggle = page.locator(".queue").getByRole("button", { name: "Transfers" });
  const current = await toggle.getAttribute("aria-expanded");
  if ((current === "true") !== expanded) await toggle.click();
  await expect(toggle).toHaveAttribute("aria-expanded", expanded ? "true" : "false");
}

async function expectCardInsidePane(page: Page) {
  const card = page.locator(".queue");
  const pane = page.locator(".pane");
  const cardBox = await card.boundingBox();
  const paneBox = await pane.boundingBox();
  const viewport = page.viewportSize();
  expect(cardBox && paneBox && viewport).toBeTruthy();
  if (!cardBox || !paneBox || !viewport) return;
  expect(cardBox.x).toBeGreaterThanOrEqual(paneBox.x - 1);
  expect(cardBox.y).toBeGreaterThanOrEqual(paneBox.y - 1);
  expect(cardBox.x + cardBox.width).toBeLessThanOrEqual(paneBox.x + paneBox.width + 1);
  expect(cardBox.y + cardBox.height).toBeLessThanOrEqual(paneBox.y + paneBox.height + 1);
  expect(cardBox.x).toBeGreaterThanOrEqual(0);
  expect(cardBox.y).toBeGreaterThanOrEqual(0);
  expect(cardBox.x + cardBox.width).toBeLessThanOrEqual(viewport.width + 1);
  expect(cardBox.y + cardBox.height).toBeLessThanOrEqual(viewport.height + 1);
  expect(viewport.height - (cardBox.y + cardBox.height)).toBeGreaterThanOrEqual(8);
}

async function expectUnclipped(page: Page) {
  const metrics = await page.locator(".queue").evaluate((card) => {
    const header = card.querySelector("header");
    const buttons = [...(header?.querySelectorAll("button") ?? [])].map((button) => button.getBoundingClientRect());
    const cardBox = card.getBoundingClientRect();
    return {
      cardScroll: card.scrollHeight,
      cardClient: card.clientHeight,
      headerScroll: header?.scrollHeight ?? 0,
      headerClient: header?.clientHeight ?? 0,
      buttonsInside: buttons.every(
        (box) =>
          box.top >= cardBox.top - 1 &&
          box.bottom <= cardBox.bottom + 1 &&
          box.left >= cardBox.left - 1 &&
          box.right <= cardBox.right + 1,
      ),
    };
  });
  expect(metrics.cardScroll).toBeLessThanOrEqual(metrics.cardClient + 1);
  expect(metrics.headerScroll).toBeLessThanOrEqual(metrics.headerClient + 1);
  expect(metrics.buttonsInside).toBe(true);
}

async function expectSingleLineProgress(page: Page) {
  const line = page.locator(".queue .job-progress").first();
  await expect(line).toBeVisible();
  const metrics = await line.evaluate((node) => {
    const style = getComputedStyle(node);
    return {
      height: node.getBoundingClientRect().height,
      lineHeight: Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.45,
      whiteSpace: style.whiteSpace,
    };
  });
  expect(metrics.whiteSpace).toBe("nowrap");
  expect(metrics.height).toBeLessThanOrEqual(metrics.lineHeight + 2);
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

for (const size of sizes) {
  test(`Transfers card stays fully visible at ${size.width}x${size.height}`, async ({ page }) => {
    await page.setViewportSize(size);
    await signIn(page);
    await showLargeUpload(page);
    await expect(page.locator(".queue")).toBeVisible();

    await setExpanded(page, false);
    await expectCardInsidePane(page);
    await expectUnclipped(page);
    await expect(page.locator(".queue header")).toContainText("Uploading");

    await setExpanded(page, true);
    await expectCardInsidePane(page);
    await expectUnclipped(page);
    await expectSingleLineProgress(page);
    const row = page.locator(".queue .job").first();
    await expect(row).toBeVisible();
    await expect(row.getByText("80 MB of 6.8 GB · 1%")).toBeVisible();
    await expect(row.getByRole("button", { name: "Pause" })).toBeVisible();
    await expect(row.getByRole("button", { name: "Cancel" })).toBeVisible();
    const rowBox = await row.boundingBox();
    const cardBox = await page.locator(".queue").boundingBox();
    expect(rowBox && cardBox).toBeTruthy();
    if (!rowBox || !cardBox) return;
    expect(rowBox.y).toBeGreaterThanOrEqual(cardBox.y - 1);
    expect(rowBox.y + rowBox.height).toBeLessThanOrEqual(cardBox.y + cardBox.height + 1);
  });
}

async function showMixedTransfers(page: Page) {
  await page.evaluate(() => {
    (window as unknown as { __tesseraShowMixedTransfers?: () => void }).__tesseraShowMixedTransfers?.();
  });
  await expect(page.locator(".queue")).toBeVisible({ timeout: 4000 });
  await expect(page.locator(".queue header")).toContainText("7", { timeout: 4000 });
}

for (const size of [{ width: 1000, height: 720 }, { width: 880, height: 600 }] as const) {
  test(`expanded Transfers shows whole rows, equal bars, and full sizes at ${size.width}x${size.height}`, async ({ page }) => {
    await page.setViewportSize(size);
    await signIn(page);
    await showMixedTransfers(page);
    await setExpanded(page, true);
    await expect(page.locator(".queue .job")).toHaveCount(7);

    const report = await page.locator(".queue").evaluate((card) => {
      const list = card.querySelector(".queue-list");
      const listBox = list?.getBoundingClientRect();
      const rows = [...card.querySelectorAll(".job")].map((row) => {
        const box = row.getBoundingClientRect();
        const bar = row.querySelector(".bar")?.getBoundingClientRect();
        const size = row.querySelector(".job-size");
        return {
          top: box.top,
          bottom: box.bottom,
          barWidth: bar?.width ?? 0,
          sizeText: size?.textContent ?? "",
          sizeTruncated: size ? size.scrollWidth > size.clientWidth + 1 : true,
        };
      });
      const partial = listBox
        ? rows.some((row) => row.top < listBox.bottom - 1 && row.bottom > listBox.bottom + 1)
        : true;
      const bars = rows.map((row) => row.barWidth).filter((width) => width > 0);
      return {
        partial,
        barDelta: bars.length ? Math.max(...bars) - Math.min(...bars) : 0,
        truncated: rows.filter((row) => row.sizeTruncated).map((row) => row.sizeText),
        sizes: rows.map((row) => row.sizeText),
      };
    });

    expect(report.partial, "partial row at list bottom").toBe(false);
    expect(report.barDelta, "progress bar widths").toBeLessThanOrEqual(1);
    expect(report.truncated, "truncated size text").toEqual([]);
    expect(report.sizes.some((text) => text.includes(" of ") && text.includes("%"))).toBe(true);
    await expect(page.locator(".queue .job-status", { hasText: "Securing on the network…" })).toBeVisible();
    await expect(page.locator(".queue .job-size", { hasText: "293 KB of 1.9 MB" })).toBeVisible();
  });
}

test("header sync status stays clear of Search at narrow widths", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-refresh-delay", "4000");
  });
  await page.setViewportSize({ width: 880, height: 600 });
  await signIn(page);
  const header = page.locator(".toolbar .header-sync");
  const search = page.locator(".search-field");
  await expect(header).toBeVisible();
  await expect(search).toBeVisible();
  const headerBox = await header.boundingBox();
  const searchBox = await search.boundingBox();
  expect(headerBox && searchBox).toBeTruthy();
  if (!headerBox || !searchBox) return;
  expect(headerBox.x + headerBox.width).toBeLessThanOrEqual(searchBox.x + 1);
  const overflow = await header.evaluate((node) => getComputedStyle(node).overflow);
  expect(["hidden", "clip"]).toContain(overflow);
});
