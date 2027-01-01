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

test("search results show the parent folder and opening a folder clears search", async ({ page }) => {
  await signIn(page);
  await page.getByPlaceholder("Search").fill("clip");
  await expect(page.getByRole("button", { name: "clip.mp4" })).toBeVisible();
  await expect(page.locator(".tile .place")).toHaveText("Project files / 2024 / client-delivery / final-masters / reels");
  await expect(page.locator(".tile .place")).toHaveAttribute("title", "Project files / 2024 / client-delivery / final-masters / reels");
  await page.screenshot({ path: `${shots}/search-parent-folder.png` });

  await page.getByRole("button", { name: "List" }).click();
  await expect(page.locator(".list-row .place")).toHaveText("Project files / 2024 / client-delivery / final-masters / reels");

  await page.getByPlaceholder("Search").fill("harbor");
  await expect(page.locator(".list-row .place")).toHaveText("Files");
  await page.getByRole("button", { name: "Grid" }).click();

  await page.getByPlaceholder("Search").fill("note");
  await expect(page.getByRole("button", { name: "Notes" })).toBeVisible();
  await page.getByRole("button", { name: "Notes" }).dblclick();
  await expect(page.getByPlaceholder("Search")).toHaveValue("");
  await expect(page.locator(".crumbs")).toContainText("Notes");

  await page.getByPlaceholder("Search").fill("clip");
  await expect(page.getByRole("button", { name: "clip.mp4" })).toBeVisible();
  await page.locator(".crumbs").getByRole("button", { name: "Files", exact: true }).click();
  await expect(page.getByPlaceholder("Search")).toHaveValue("");
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();

  await page.getByPlaceholder("Search").fill("clip");
  await expect(page.getByRole("button", { name: "clip.mp4" })).toBeVisible();
  const showFolders = page.getByRole("button", { name: "Show folders" });
  if (await showFolders.count()) await showFolders.click();
  await page.getByRole("treeitem", { name: "Notes", exact: true }).click();
  await expect(page.getByPlaceholder("Search")).toHaveValue("");
  await expect(page.locator(".crumbs")).toContainText("Notes");
});

test("rename works from the context menu and F2", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await page.keyboard.press("F2");
  const dialog = page.getByRole("dialog", { name: "Rename" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("Name")).toHaveValue("harbor.mp4");
  await page.screenshot({ path: `${shots}/rename-dialog.png` });
  await dialog.getByLabel("Name").fill("lagoon.mp4");
  await dialog.getByRole("button", { name: "Rename" }).click();
  await expect(page.getByRole("button", { name: "lagoon.mp4" })).toBeVisible();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toHaveCount(0);

  await page.getByRole("button", { name: "Notes" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "Rename" }).click();
  await expect(page.getByRole("dialog", { name: "Rename" }).getByLabel("Name")).toHaveValue("Notes");
  await page.getByRole("dialog", { name: "Rename" }).getByLabel("Name").fill("a/b");
  await page.getByRole("dialog", { name: "Rename" }).getByRole("button", { name: "Rename" }).click();
  await expect(page.getByText("Names can't contain / or \\.")).toBeVisible();
  await page.getByRole("dialog", { name: "Rename" }).getByRole("button", { name: "Cancel" }).click();

  await page.getByRole("button", { name: "lagoon.mp4" }).click();
  await page.getByRole("complementary", { name: "Details" }).getByRole("button", { name: "Rename" }).click();
  await page.getByRole("dialog", { name: "Rename" }).getByLabel("Name").fill("lagoon.mp4");
  await page.getByRole("dialog", { name: "Rename" }).getByRole("button", { name: "Rename" }).click();
  await expect(page.getByText("That is already the name.")).toBeVisible();
});

test("rename shows a plain notice when saving fails", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-rename-fail", "1");
  });
  await signIn(page);
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await page.keyboard.press("F2");
  await page.getByRole("dialog", { name: "Rename" }).getByLabel("Name").fill("lagoon.mp4");
  await page.getByRole("dialog", { name: "Rename" }).getByRole("button", { name: "Rename" }).click();
  await expect(page.locator(".toast")).toContainText("Something went wrong. Try again.");
  await expect(page.locator("body")).not.toContainText("os error");
});

test("a large folder mounts only visible files and arrow keys move focus", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraMany?: (count: number) => void }).__tesseraMany?.(5000);
  });
  await pick(page, "Sort", "size");
  await pick(page, "Sort", "name");
  await expect(page.getByRole("button", { name: "item-1", exact: true })).toBeVisible();
  const mounted = await page.locator(".tile").count();
  expect(mounted).toBeGreaterThan(0);
  expect(mounted).toBeLessThan(120);
  await expect(page.getByRole("button", { name: "item-5000", exact: true })).toHaveCount(0);

  const tabStops = await page.locator(".tile").evaluateAll((nodes) => nodes.filter((node) => (node as HTMLElement).tabIndex === 0).length);
  expect(tabStops).toBe(1);

  await page.getByRole("button", { name: "item-1", exact: true }).focus();
  await page.keyboard.press("ArrowRight");
  await expect(page.locator(".tile[aria-label='item-2']")).toBeFocused();
  await page.keyboard.press("End");
  await expect(page.getByRole("button", { name: "item-5000", exact: true })).toBeVisible();
  await expect(page.locator(".tile[aria-label='item-5000']")).toBeFocused();
  const afterEnd = await page.locator(".tile").count();
  expect(afterEnd).toBeLessThan(120);

  await page.getByRole("button", { name: "List" }).click();
  await expect(page.locator(".list-row").first()).toBeVisible();
  const listMounted = await page.locator(".list-row").count();
  expect(listMounted).toBeGreaterThan(0);
  expect(listMounted).toBeLessThan(80);
});

test("Tab still reaches a file after the virtualized list is scrolled", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraMany?: (count: number) => void }).__tesseraMany?.(5000);
  });
  await pick(page, "Sort", "size");
  await pick(page, "Sort", "name");
  await expect(page.getByRole("button", { name: "item-1", exact: true })).toBeVisible();

  async function tabFromSearchToFile(selector: string) {
    await page.locator(".content").evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    await expect(page.locator(selector).first()).toBeVisible();
    await expect(page.getByRole("button", { name: "item-1", exact: true })).toHaveCount(0);
    const tabStops = await page.locator(selector).evaluateAll((nodes) => nodes.filter((node) => (node as HTMLElement).tabIndex === 0).length);
    expect(tabStops).toBe(1);
    await page.getByPlaceholder("Search").focus();
    for (let step = 0; step < 12; step += 1) {
      await page.keyboard.press("Tab");
      const landed = await page.evaluate((sel) => {
        const active = document.activeElement;
        return !!active && active.matches(sel);
      }, selector);
      if (landed) return;
    }
    throw new Error(`Tab never reached ${selector}`);
  }

  await tabFromSearchToFile(".tile");
  await page.getByRole("button", { name: "List" }).click();
  await expect(page.locator(".list-row").first()).toBeVisible();
  await tabFromSearchToFile(".list-row");
});

test("arrow keys stay in the sidebar instead of jumping into the files", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Show folders" }).click();
  const notes = page.getByRole("treeitem", { name: "Notes", exact: true });
  await notes.focus();
  await expect(notes).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(page.locator(".tile:focus, .list-row:focus")).toHaveCount(0);
  await expect(notes).toBeFocused();
});

test("scrolled grid rows keep the normal gap", async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => {
    (window as unknown as { __tesseraMany?: (count: number) => void }).__tesseraMany?.(200);
  });
  await pick(page, "Sort", "size");
  await pick(page, "Sort", "name");
  await expect(page.getByRole("button", { name: "item-1", exact: true })).toBeVisible();
  await page.locator(".content").evaluate((node) => {
    node.scrollTop = 1200;
  });
  await expect(page.getByRole("button", { name: "item-1", exact: true })).toHaveCount(0);
  const gap = await page.locator(".tile").evaluateAll((nodes) => {
    const boxes = nodes.map((node) => node.getBoundingClientRect()).sort((a, b) => a.y - b.y || a.x - b.x);
    const first = boxes[0];
    const below = boxes.find((box) => box.y > first.y + 8 && Math.abs(box.x - first.x) < 2);
    return below ? Math.round(below.y - first.bottom) : -1;
  });
  expect(gap).toBeGreaterThanOrEqual(10);
  expect(gap).toBeLessThanOrEqual(14);
});
