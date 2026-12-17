import type { Page } from "@playwright/test";

const labels: Record<string, string> = {
  dark: "Dark",
  light: "Light",
  system: "System",
  name: "Name",
  size: "Size",
  updated: "Date",
};

/** Open one of the app's menus and choose an entry. These are not system dropdowns. */
export async function pick(page: Page, field: string, option: string) {
  await page.getByRole("button", { name: field, exact: true }).click();
  await page.getByRole("menuitem", { name: labels[option] ?? option, exact: true }).click();
}
