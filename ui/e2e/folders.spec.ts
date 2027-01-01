import { expect, test, type Page } from "@playwright/test";

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

function treeRow(page: Page, name: string) {
  return page.locator(".tree-row", { has: page.getByRole("treeitem", { name, exact: true }) });
}

test("the sidebar folder tree opens, nests, and stays in step with moves", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Show folders" }).click();
  await expect(page.getByRole("tree", { name: "Folders" })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: "Project files", exact: true })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: "Notes", exact: true })).toBeVisible();
  await expect(treeRow(page, "Notes").getByRole("button")).toHaveCount(0);
  await expect(page.locator(".folder-tree")).not.toContainText(/\(\d+\)/);
  await expect(page.locator(".grid .thumb.folder-mark").first()).toBeVisible();

  await treeRow(page, "Project files").getByRole("button", { name: "Show nested folders" }).click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toBeVisible();
  await expect(treeRow(page, "Project files").getByRole("button", { name: "Hide nested folders" })).toHaveAttribute("aria-expanded", "true");
  const glyphX = async (name: string) => {
    const row = name === "Files"
      ? page.locator(".nav-files")
      : treeRow(page, name);
    const box = await row.locator(".folder-glyph").boundingBox();
    return box?.x ?? 0;
  };
  const filesX = await glyphX("Files");
  const notesX = await glyphX("Notes");
  const projectX = await glyphX("Project files");
  const nestedX = await glyphX("2024");
  expect(Math.abs(notesX - projectX)).toBeLessThan(1);
  expect(projectX - filesX).toBeGreaterThan(12);
  expect(Math.abs((nestedX - projectX) - 16)).toBeLessThan(2);
  const turned = await treeRow(page, "Project files").locator(".tree-disclosure svg").evaluate((node) => getComputedStyle(node).transform);
  expect(turned).not.toBe("none");
  await page.getByRole("treeitem", { name: "2024", exact: true }).click();
  await expect(page.locator(".crumbs")).toContainText("2024");
  await expect(page.getByRole("button", { name: "client-delivery" })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toHaveAttribute("aria-current", "page");

  await page.getByRole("button", { name: "Hide folders" }).click();
  await expect(page.getByRole("tree", { name: "Folders" })).toHaveCount(0);
  await page.getByRole("button", { name: "Show folders" }).click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toBeVisible();

  await page.locator(".crumbs").getByRole("button", { name: "Files", exact: true }).click();
  await page.getByRole("button", { name: "harbor.mp4" }).dragTo(page.getByRole("treeitem", { name: "Notes", exact: true }));
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toHaveCount(0);
  await page.getByRole("treeitem", { name: "Notes", exact: true }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
  await expect(page.locator(".crumbs")).toContainText("Notes");

  await page.locator(".crumbs").getByRole("button", { name: "Files", exact: true }).click();
  await page.locator(".grid").getByRole("button", { name: "Notes" }).dragTo(page.getByRole("treeitem", { name: "Project files", exact: true }));
  await expect(page.locator(".tree-row[data-drop-folder='Notes']")).toHaveCount(0);
  await expect(page.locator(".tree-row[data-drop-folder='Project files/Notes']")).toBeVisible();

  await page.locator(".crumbs").getByRole("button", { name: "Files", exact: true }).click();
  await page.getByRole("button", { name: "New folder" }).click();
  await page.getByLabel("Name").fill("Vacation");
  await page.getByRole("button", { name: "Create" }).click();
  await expect(page.getByRole("treeitem", { name: "Vacation", exact: true })).toBeVisible();
  await expect(page.locator(".grid").getByRole("button", { name: "Vacation" })).toBeVisible();

  await page.getByRole("checkbox", { name: "Select Vacation" }).click();
  await page.getByRole("button", { name: "Move to Trash" }).click();
  await expect(page.getByRole("treeitem", { name: "Vacation", exact: true })).toHaveCount(0);
  await page.getByRole("navigation").getByRole("button", { name: "Trash" }).click();
  const trashed = page.locator(".trash-list .list-row", { hasText: "Vacation" });
  await trashed.getByRole("button", { name: "Restore" }).click();
  await expect(trashed).toHaveCount(0);
  await page.getByRole("navigation").getByRole("button", { name: "Files" }).click();
  await expect(page.getByRole("treeitem", { name: "Vacation", exact: true })).toBeVisible();

  await page.getByRole("treeitem", { name: "2024", exact: true }).click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toHaveAttribute("aria-current", "page");
  await page.getByRole("navigation").getByRole("button", { name: "Account" }).click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).not.toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("navigation").getByRole("button", { name: "Account" })).toHaveAttribute("aria-current", "page");
});

test("moving a file onto a folder that already has that name asks first", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-collision", "1");
  });
  await signIn(page);
  await page.getByRole("button", { name: "Show folders" }).click();
  const rootMovie = page.locator(".grid button.tile").filter({ has: page.getByText("harbor.mp4", { exact: true }) });
  await expect(rootMovie).toBeVisible();
  await rootMovie.dragTo(page.getByRole("treeitem", { name: "Movies", exact: true }));
  const dialog = page.getByRole("dialog", { name: 'A file named "harbor.mp4" already exists' });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('"harbor.mp4" is already in "Movies".');
  await expect(page.getByText("os error")).toHaveCount(0);
  await expect(page.getByText("Didn't finish")).toHaveCount(0);
  await expect(page.getByText("Movies/Z")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(rootMovie).toBeVisible();
  await rootMovie.dragTo(page.getByRole("treeitem", { name: "Movies", exact: true }));
  await page.getByRole("dialog").getByRole("button", { name: "Keep both" }).click();
  await expect(rootMovie).toHaveCount(0);
  await page.getByRole("treeitem", { name: "Movies", exact: true }).click();
  await expect(page.locator(".grid button.tile").filter({ has: page.getByText("harbor.mp4", { exact: true }) })).toBeVisible();
  await expect(page.locator(".grid button.tile").filter({ has: page.getByText("harbor (2).mp4", { exact: true }) })).toBeVisible();
});

test("right-click Details opens the panel in grid and list", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "harbor.mp4" }).click();
  await expect(page.locator("#inspector")).toBeVisible();
  await page.getByRole("button", { name: "Close details" }).click();
  await expect(page.locator("#inspector")).toHaveCount(0);

  await page.getByRole("button", { name: "harbor.mp4" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "Details" }).click();
  await expect(page.locator("#inspector")).toBeVisible();
  await expect(page.locator("#inspector h2")).toHaveText("harbor.mp4");

  await page.getByRole("button", { name: "field.jpg" }).click();
  await expect(page.locator("#inspector h2")).toHaveText("field.jpg");
  await page.getByRole("button", { name: "harbor.mp4" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "Details" }).click();
  await expect(page.locator("#inspector")).toBeVisible();
  await expect(page.locator("#inspector h2")).toHaveText("harbor.mp4");

  await page.getByRole("button", { name: "Close details" }).click();
  await page.getByRole("button", { name: "List", exact: true }).click();
  await page.locator(".list-row").filter({ has: page.getByText("harbor.mp4", { exact: true }) }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "Details" }).click();
  await expect(page.locator("#inspector")).toBeVisible();
  await expect(page.locator("#inspector h2")).toHaveText("harbor.mp4");
});
