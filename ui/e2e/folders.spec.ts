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
  await expect(page.getByRole("tree", { name: "Folders" })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: "Project files", exact: true })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: "Notes", exact: true })).toBeVisible();
  await expect(treeRow(page, "Notes").getByRole("button")).toHaveCount(0);
  await expect(page.locator(".folder-tree")).not.toContainText(/\(\d+\)/);
  await expect(page.locator(".grid .thumb.folder-mark").first()).toBeVisible();

  await treeRow(page, "Project files").getByRole("button", { name: "Show nested folders" }).click();
  await expect(page.getByRole("treeitem", { name: "2024", exact: true })).toBeVisible();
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
  await page.getByRole("button", { name: "Move to trash" }).click();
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
