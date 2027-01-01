import { expect, test, type Locator, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";
import { pick } from "./pick";

const shots = process.env.SCREENSHOT_DIR ?? "/tmp/tessera-review";

const widths = [
  { name: "800", width: 800, height: 720 },
  { name: "1000", width: 1000, height: 720 },
  { name: "1280", width: 1280, height: 800 },
  { name: "fullscreen", width: 1920, height: 1080 },
] as const;

test.use({ timezoneId: "America/New_York" });

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

async function showCount(page: Page, count: number) {
  await page.evaluate((n) => {
    (window as unknown as { __tesseraMany?: (count: number) => void }).__tesseraMany?.(n);
  }, count);
  await pick(page, "Sort", "size");
  await pick(page, "Sort", "name");
  if (count > 0) await expect(page.locator(".tile")).toHaveCount(count);
  else await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

async function setTheme(page: Page, theme: "light" | "dark") {
  await page.getByRole("button", { name: "Settings" }).click();
  await pick(page, "Appearance", theme);
  await page.getByRole("button", { name: "Files" }).click();
}

function shot(theme: string, width: string, name: string) {
  return `${shots}/${theme}-${width}-${name}.png`;
}

async function inside(page: Page, locator: Locator, label: string) {
  await expect(locator, label).toBeVisible();
  const box = await locator.boundingBox();
  const view = page.viewportSize();
  expect(box, label).toBeTruthy();
  expect(box!.x, `${label} left`).toBeGreaterThanOrEqual(-1);
  expect(box!.y, `${label} top`).toBeGreaterThanOrEqual(-1);
  expect(box!.x + box!.width, `${label} right`).toBeLessThanOrEqual((view?.width ?? 0) + 1);
  expect(box!.y + box!.height, `${label} bottom`).toBeLessThanOrEqual((view?.height ?? 0) + 1);
  return box!;
}

async function barShape(bar: Locator): Promise<boolean> {
  return bar.evaluate((node) => {
    const buttons = [...node.querySelectorAll(":scope > .btn")];
    if (buttons.length === 0) return false;
    const heights = buttons.map((button) => button.getBoundingClientRect().height);
    if (Math.max(...heights) > 34 || Math.min(...heights) < 30) return false;
    if (Math.max(...heights) - Math.min(...heights) > 1) return false;
    return buttons.every((button) => {
      const icon = button.querySelector("svg")?.getBoundingClientRect();
      const label = button.querySelector(".bar-label");
      if (!icon || !label || getComputedStyle(label).display === "none") return true;
      const text = label.getBoundingClientRect();
      const iconMid = (icon.top + icon.bottom) / 2;
      const textMid = (text.top + text.bottom) / 2;
      return text.left >= icon.right - 1 && Math.abs(iconMid - textMid) < 8;
    });
  });
}

async function barHolds(bar: Locator): Promise<boolean> {
  return bar.evaluate((node) => {
    const box = node.getBoundingClientRect();
    return [...node.children].every((child) => {
      const rect = child.getBoundingClientRect();
      return rect.width > 0 && rect.left >= box.left - 1 && rect.right <= box.right + 1;
    });
  });
}

async function joinedUpload(page: Page) {
  const shape = await page.locator(".split").evaluate((node) => {
    const buttons = [...node.querySelectorAll(":scope > button")];
    return {
      count: buttons.length,
      radii: buttons.map((button) => {
        const style = getComputedStyle(button);
        return [style.borderTopLeftRadius, style.borderTopRightRadius, style.borderBottomRightRadius, style.borderBottomLeftRadius].join(" ");
      }),
      gap: buttons.length === 2 ? buttons[1].getBoundingClientRect().left - buttons[0].getBoundingClientRect().right : 99,
    };
  });
  expect(shape.count, "upload split buttons").toBe(2);
  expect(shape.radii, "upload split corners").toEqual(["8px 0px 0px 8px", "0px 8px 8px 0px"]);
  expect(Math.abs(shape.gap), "upload split gap").toBeLessThan(1);
}

function overlaps(a: { x: number; y: number; width: number; height: number }, b: { x: number; y: number; width: number; height: number }) {
  return a.x < b.x + b.width - 1 && a.x + a.width > b.x + 1 && a.y < b.y + b.height - 1 && a.y + a.height > b.y + 1;
}

async function noDeveloperText(page: Page) {
  const text = await page.locator("body").innerText();
  for (const word of ["undefined", "NaN", "[object Object]", "TODO", "FIXME", ".tsx", "panic"]) {
    expect(text, word).not.toContain(word);
  }
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("details stay closed until asked, and the action bar stays clear of the panel", async ({ page }) => {
  test.setTimeout(90_000);
  await signIn(page);
  await page.setViewportSize({ width: 1000, height: 720 });
  await showCount(page, 12);
  const before = await page.locator(".tile").evaluateAll((nodes) =>
    nodes.map((node) => {
      const rect = node.getBoundingClientRect();
      return { x: Math.round(rect.x), y: Math.round(rect.y), w: Math.round(rect.width) };
    }),
  );
  await page.locator(".tile").nth(1).click();
  await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Close details" })).toBeVisible();
  const selected = page.getByRole("toolbar", { name: "Selection" });
  await expect(selected).toContainText("1 selected");
  expect(await page.locator(".tile").evaluateAll((nodes) =>
    nodes.map((node) => {
      const rect = node.getBoundingClientRect();
      return { x: Math.round(rect.x), y: Math.round(rect.y), w: Math.round(rect.width) };
    }),
  )).toEqual(before);

  await page.getByRole("button", { name: "Close details" }).click();
  await expect(page.locator("#inspector")).toHaveCount(0);
  await expect(selected).toBeVisible();
  await expect(page.getByRole("button", { name: "Details", exact: true })).toHaveAttribute("aria-pressed", "false");
  await page.locator(".tile").nth(2).click();
  await expect(page.locator("#inspector")).toHaveCount(0);
  await expect(selected).toContainText("1 selected");

  await page.keyboard.press("Escape");
  await expect(page.locator("#inspector")).toHaveCount(0);
  await page.getByRole("button", { name: "Details", exact: true }).click();
  await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.locator("#inspector")).toHaveCount(0);
  await expect(selected).toBeVisible();

  await page.reload();
  await signIn(page);
  await showCount(page, 12);
  await page.locator(".tile").nth(1).click();
  await expect(page.locator("#inspector")).toHaveCount(0);
  await page.getByRole("button", { name: "Details", exact: true }).click();
  await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
  await page.reload();
  await signIn(page);
  await showCount(page, 12);
  await page.locator(".tile").nth(1).click();
  await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
});

test("trash rows fit from 800 to 1920", async ({ page }) => {
  test.setTimeout(90_000);
  await signIn(page);
  await page.getByRole("navigation").getByRole("button", { name: "Trash" }).click();
  await expect(page.getByText("old-notes.txt")).toBeVisible();
  for (let width = 800; width <= 1920; width += 40) {
    await page.setViewportSize({ width, height: 800 });
    const button = page.getByRole("button", { name: "Delete forever" });
    const box = await button.boundingBox();
    const view = page.viewportSize();
    expect(box, `delete ${width}`).toBeTruthy();
    expect(box!.x, `delete left ${width}`).toBeGreaterThanOrEqual(-1);
    expect(box!.x + box!.width, `delete right ${width}`).toBeLessThanOrEqual((view?.width ?? 0) + 1);
    const sizeOk = await page.locator(".trash-meta .size").evaluate((node) => {
      const text = node.textContent ?? "";
      return !text.includes("\n") && node.getClientRects().length === 1 && node.scrollWidth <= node.clientWidth + 1;
    });
    expect(sizeOk, `size ${width}`).toBe(true);
    await expect(page.locator(".trash-meta .when:visible")).toBeVisible();
  }
});

test("the action bar fits from 800 to 1920", async ({ page }) => {
  test.setTimeout(120_000);
  await signIn(page);
  await showCount(page, 12);
  await page.locator(".tile").nth(1).click();
  for (let width = 800; width <= 1920; width += 40) {
    await page.setViewportSize({ width, height: 800 });
    const details = page.getByRole("button", { name: "Details", exact: true });
    if ((await details.getAttribute("aria-pressed")) !== "true") await details.click();
    const openBar = page.getByRole("toolbar", { name: "Selection" });
    await expect(openBar).toBeVisible();
    expect(await barHolds(openBar), `open ${width}`).toBe(true);
    expect(await barShape(openBar), `open shape ${width}`).toBe(true);
    if (width === 1000) await expect(openBar.locator(".bar-label").first()).toBeHidden();
    if (width >= 1600) await expect(openBar.locator(".bar-label").first()).toBeVisible();
    await page.getByRole("button", { name: "Close details" }).click();
    const closedBar = page.getByRole("toolbar", { name: "Selection" });
    await expect(closedBar).toBeVisible();
    expect(await barHolds(closedBar), `closed ${width}`).toBe(true);
    expect(await barShape(closedBar), `closed shape ${width}`).toBe(true);
    if (width < 1920) await details.click();
  }
});

test("review every screen in light and dark", async ({ page }) => {
  test.setTimeout(360_000);
  await signIn(page);
  await showCount(page, 12);

  for (const theme of ["light", "dark"] as const) {
    await setTheme(page, theme);
    await showCount(page, 12);
    for (const size of widths) {
      await page.setViewportSize({ width: size.width, height: size.height });
      await page.locator(".content").click({ position: { x: 8, y: 8 } });
      if ((await page.getByRole("button", { name: "Details", exact: true }).getAttribute("aria-pressed")) === "true") {
        await page.getByRole("button", { name: "Details", exact: true }).click();
      }
      await expect(page.locator("#inspector")).toHaveCount(0);
      await inside(page, page.getByRole("button", { name: "Upload", exact: true }), "upload");
      await joinedUpload(page);
      await inside(page, page.getByRole("button", { name: "Details", exact: true }), "details toggle");
      await page.screenshot({ path: shot(theme, size.name, "files-grid") });

      const details = page.getByRole("button", { name: "Details", exact: true });
      const narrow = size.width < 900;
      if (narrow) {
        await expect(details).toHaveAttribute("aria-pressed", "false");
        await details.hover();
        await expect(page.getByRole("tooltip")).toHaveText("Select one item to see details.");
        await page.mouse.move(8, 80);
        await details.click();
        await expect(details).toHaveAttribute("aria-pressed", "false");
        await expect(page.locator("#inspector")).toHaveCount(0);
      } else {
        if ((await details.getAttribute("aria-pressed")) !== "true") await details.click();
        await expect(details).toHaveAttribute("aria-pressed", "true");
      }
      const tiles = await page.locator(".tile").evaluateAll((nodes) =>
        nodes.map((node) => {
          const rect = node.getBoundingClientRect();
          return { x: Math.round(rect.x), y: Math.round(rect.y), w: Math.round(rect.width) };
        }),
      );
      await page.locator(".tile").nth(1).click();
      await expect(page.getByRole("complementary", { name: "Details" })).toBeVisible();
      expect(await page.locator(".tile").evaluateAll((nodes) =>
        nodes.map((node) => {
          const rect = node.getBoundingClientRect();
          return { x: Math.round(rect.x), y: Math.round(rect.y), w: Math.round(rect.width) };
        }),
      )).toEqual(tiles);
      const selection = page.getByRole("toolbar", { name: "Selection" });
      const bar = await inside(page, selection, "selection bar");
      await expect(page.locator(".scrim")).toHaveCount(0);
      await expect(page.locator("#inspector").getByText("Modified")).toBeVisible();
      expect(await barHolds(selection)).toBe(true);
      await inside(page, page.getByRole("button", { name: "Move to Trash" }), "move to Trash");
      const tile = await page.locator(".tile.selected").boundingBox();
      const panelBox = await page.locator("#inspector").boundingBox();
      if (tile && panelBox) {
        const covers = tile.x < panelBox.x + panelBox.width - 1 && tile.x + tile.width > panelBox.x + 1 && tile.y < panelBox.y + panelBox.height - 1 && tile.y + tile.height > panelBox.y + 1;
        expect(covers, "details cover the selected card").toBe(false);
      }
      const panel = await page.locator("#inspector").boundingBox();
      expect(panel && overlaps(bar, panel), "action bar overlaps the details panel").toBeFalsy();
      await inside(page, page.getByRole("button", { name: "Close details" }), "close details");
      await page.screenshot({ path: shot(theme, size.name, "details-open") });

      await page.getByRole("button", { name: "Close details" }).click();
      await expect(page.locator("#inspector")).toHaveCount(0);
      await inside(page, page.getByRole("toolbar", { name: "Selection" }), "selection bar closed");
      await page.screenshot({ path: shot(theme, size.name, "details-closed") });
      await page.getByRole("button", { name: "Details", exact: true }).click();
      await expect(page.locator("#inspector")).toBeVisible();
      await page.getByRole("button", { name: "Details", exact: true }).hover();
      await page.screenshot({ path: shot(theme, size.name, "details-toggle") });
      await page.mouse.move(8, 80);
      await page.getByRole("button", { name: "Close details" }).click();

      await page.locator(".content").click({ position: { x: 8, y: 8 } });
      await page.keyboard.press("Control+a");
      await expect(page.getByRole("toolbar", { name: "Selection" })).toContainText("12 selected");
      const detailsMany = page.getByRole("button", { name: "Details", exact: true });
      if ((await detailsMany.getAttribute("aria-pressed")) !== "true") await detailsMany.click();
      if (size.width < 900) {
        await expect(page.locator("#inspector")).toHaveCount(0);
        await expect(page.locator(".scrim")).toHaveCount(0);
      } else {
        const panelMany = page.getByRole("complementary", { name: "Details" });
        await expect(panelMany).toContainText("12 items selected");
        await expect(panelMany).toContainText("12 folders");
        await expect(panelMany).toContainText("MB");
      }
      const manyBar = page.getByRole("toolbar", { name: "Selection" });
      await inside(page, manyBar, "many selection");
      expect(await barHolds(manyBar)).toBe(true);
      await page.screenshot({ path: shot(theme, size.name, "selection-many") });
      if (size.width >= 900) {
        await page.getByRole("button", { name: "Close details" }).click();
        await expect(page.locator("#inspector")).toHaveCount(0);
      }

      const uploadOptions = page.getByRole("button", { name: "Upload options" });
      await uploadOptions.hover();
      const uploadTip = page.getByRole("tooltip");
      await expect(uploadTip).toBeVisible();
      const tipBox = await uploadTip.boundingBox();
      const tipView = page.viewportSize();
      expect(tipBox, "upload tooltip").toBeTruthy();
      expect(tipBox!.x, "upload tooltip left").toBeGreaterThanOrEqual(-1);
      expect(tipBox!.x + tipBox!.width, "upload tooltip right").toBeLessThanOrEqual((tipView?.width ?? 0) + 1);
      await page.mouse.move(8, 80);
      await uploadOptions.click();
      await inside(page, page.getByRole("menu"), "upload menu");
      await page.screenshot({ path: shot(theme, size.name, "menu-upload") });
      await page.keyboard.press("Escape");

      await page.locator(".tile").nth(0).click({ button: "right" });
      await inside(page, page.getByRole("menu"), "context menu");
      await page.screenshot({ path: shot(theme, size.name, "menu-context") });
      await page.keyboard.press("Escape");

      await page.locator(".content").click({ position: { x: 8, y: 8 } });
      await showCount(page, 0);
      await page.getByRole("button", { name: "harbor.mp4" }).dblclick();
      const viewer = page.getByRole("dialog", { name: "harbor.mp4" });
      await inside(page, viewer, "viewer");
      await inside(page, viewer.getByRole("button", { name: "Close" }), "viewer close");
      await page.screenshot({ path: shot(theme, size.name, "viewer") });
      await viewer.getByRole("button", { name: "Close" }).click();

      for (const name of ["Project files", "2024", "client-delivery", "final-masters"]) {
        await page.getByRole("button", { name }).dblclick();
      }
      await page.getByRole("button", { name: "More folders" }).click();
      await inside(page, page.getByRole("menu"), "folder menu");
      await page.screenshot({ path: shot(theme, size.name, "menu-folders") });
      await page.keyboard.press("Escape");
      await expect(page.getByRole("menu")).toHaveCount(0);
      await page.locator(".crumbs").getByRole("button", { name: "Files" }).click();
      await showCount(page, 12);

      await page.getByRole("button", { name: "Trash" }).click();
      await expect(page.getByText("old-notes.txt")).toBeVisible();
      await expect(page.getByText("Files stay in Trash until you delete them permanently")).toBeVisible();
      await page.screenshot({ path: shot(theme, size.name, "trash") });
      await page.getByRole("button", { name: "Account" }).click();
      await expect(page.getByRole("heading", { name: "Account" })).toBeVisible();
      await inside(page, page.getByRole("button", { name: "Top up" }).first(), "top up");
      await page.screenshot({ path: shot(theme, size.name, "account") });
      await page.getByRole("button", { name: "Settings" }).click();
      await expect(page.getByRole("heading", { name: "Settings" })).toBeVisible();
      await page.screenshot({ path: shot(theme, size.name, "settings") });
      await page.getByRole("button", { name: "Files" }).click();
      await showCount(page, 12);
      await noDeveloperText(page);
    }
  }

  await page.evaluate(() => {
    const hook = window as unknown as { __tesseraShowUploads?: () => void; __tesseraFunded?: () => void };
    hook.__tesseraFunded?.();
    hook.__tesseraShowUploads?.();
  });
  await page.getByRole("navigation").getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect(page.getByText("Allowed", { exact: true }).first()).toBeVisible();
  for (const theme of ["light", "dark"] as const) {
    await setTheme(page, theme);
    for (const size of widths) {
      await page.setViewportSize({ width: size.width, height: size.height });
      await page.getByRole("navigation").getByRole("button", { name: "Files" }).click();
      await expect(page.getByText("notes.txt")).toBeVisible();
      await expect(page.locator(".nav-summary")).toHaveCount(0);
      await page.screenshot({ path: shot(theme, size.name, "queue") });
      await page.getByRole("button", { name: "Where it's going" }).first().click();
      const map = page.getByRole("dialog", { name: "Where it's going" });
      await inside(page, map, "map");
      await expect(map.getByText("Stored in 2 places. A larger blue dot means more of the file is stored there.")).toBeVisible();
      await expect(map.locator(".you")).toBeVisible();
      await expect(map.locator(".home")).toBeVisible();
      await expect(map.locator(".pin")).toHaveCount(2);
      await expect(map.locator(".arc")).toHaveCount(2);
      await page.screenshot({ path: shot(theme, size.name, "queue-map") });
      await page.getByRole("button", { name: "Close", exact: true }).click();
    }
  }
});

test("upload control is one piece, and a finished transfer stays off the selection bar", async ({ page }) => {
  test.setTimeout(90_000);
  await signIn(page);
  await showCount(page, 12);
  for (const theme of ["light", "dark"] as const) {
    await page.evaluate(() => {
      (window as unknown as { __tesseraResetFinish?: () => void }).__tesseraResetFinish?.();
    });
    await setTheme(page, theme);
    for (const size of [
      { name: "1280", width: 1280, height: 800 },
      { name: "880", width: 880, height: 720 },
    ]) {
      await page.setViewportSize({ width: size.width, height: size.height });
      await joinedUpload(page);
      const split = await page.locator(".split").boundingBox();
      expect(split).toBeTruthy();
      await page.screenshot({
        path: shot(theme, size.name, "upload-close"),
        clip: {
          x: Math.max(0, split!.x - 12),
          y: Math.max(0, split!.y - 12),
          width: split!.width + 24,
          height: split!.height + 24,
        },
      });
    }

    await page.setViewportSize({ width: 880, height: 720 });
    await page.locator(".content").click({ position: { x: 8, y: 8 } });
    await page.keyboard.press("Control+a");
    const bar = page.getByRole("toolbar", { name: "Selection" });
    await expect(bar).toContainText("12 selected");
    await page.evaluate(() => {
      (window as unknown as { __tesseraArmFinish?: () => void }).__tesseraArmFinish?.();
    });
    await expect(page.locator(".queue .job").getByText("Uploading", { exact: true })).toBeVisible();
    await page.evaluate(() => {
      (window as unknown as { __tesseraMarkFinished?: () => void }).__tesseraMarkFinished?.();
    });
    const notice = page.locator(".toast");
    await expect(notice).toContainText("Transfer finished");
    await expect(page.locator(".queue")).toContainText("2.0 MB of 2.0 MB");
    const filled = await page.locator(".queue .bar i").evaluate((node) => {
      const bar = node.parentElement?.getBoundingClientRect().width ?? 0;
      return bar > 0 && node.getBoundingClientRect().width >= bar - 1;
    });
    expect(filled, "done row fills the bar").toBe(true);
    const noticeBox = await notice.boundingBox();
    const barBox = await bar.boundingBox();
    expect(noticeBox, "notice").toBeTruthy();
    expect(barBox, "selection bar").toBeTruthy();
    expect(overlaps(noticeBox!, barBox!), "notice overlaps the selection bar").toBe(false);
    const rowDismiss = page.locator(".queue").getByRole("button", { name: "Dismiss" });
    const dismissBox = await rowDismiss.boundingBox();
    expect(dismissBox, "row dismiss").toBeTruthy();
    expect(overlaps(noticeBox!, dismissBox!), "notice overlaps Dismiss").toBe(false);
    await page.screenshot({ path: shot(theme, "880", "transfer-finished") });
    await notice.getByRole("button", { name: "Dismiss" }).click();
  }
});
