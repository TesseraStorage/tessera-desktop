import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

const shots = "/tmp/tessera-v1";

test.use({ timezoneId: "America/New_York" });

async function signIn(page: Page) {
  await page.goto("/");
  await page.getByLabel("Recovery phrase").fill("one two three four five six seven eight nine ten eleven twelve");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: "harbor.mp4" })).toBeVisible();
}

async function blankPrivate(page: Page) {
  await page.evaluate(() => {
    document.querySelectorAll(".stat-grid strong").forEach((node) => {
      node.textContent = "••••";
    });
    document.querySelectorAll(".account dd").forEach((node) => {
      const text = node.textContent ?? "";
      if (text.includes("acct") || text.startsWith("$")) node.textContent = "••••";
    });
  });
}

test.beforeAll(() => {
  mkdirSync(shots, { recursive: true });
});

test("account page shows the version, cost, and dashboard", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-username", "Harbor");
  });
  await signIn(page);
  await expect(page.locator(".nav-summary")).toHaveCount(0);
  await page.screenshot({ path: `${shots}/sidebar.png` });
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.getByText("Username")).toBeVisible();
  await expect(page.getByText("Harbor")).toBeVisible();
  await expect(page.getByText("Daily storage cost")).toBeVisible();
  await expect(page.getByText("Version 1.1.5")).toBeVisible();
  await expect(page.getByRole("button", { name: "Open account page" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Check for updates" })).toBeVisible();
  await expect(page.getByText("Stored is the size you are billed for. On the network")).toHaveCount(0);
  await blankPrivate(page);
  await page.screenshot({ path: `${shots}/account.png` });
  const before = await page.locator(".account dt, .account dd").evaluateAll((nodes) =>
    nodes.map((node) => {
      const rect = node.getBoundingClientRect();
      return { x: Math.round(rect.x), y: Math.round(rect.y), width: Math.round(rect.width), height: Math.round(rect.height) };
    }),
  );
  await page.getByRole("button", { name: "About stored" }).click();
  const tip = page.getByRole("tooltip");
  await expect(tip).toBeVisible();
  await expect(tip).toHaveText(
    "The size you pay for. Files are counted in whole 40 MB blocks, and the daily charge uses this size.",
  );
  const tipBox = await tip.boundingBox();
  const position = await tip.evaluate((node) => getComputedStyle(node).position);
  expect(position).toBe("fixed");
  expect(tipBox).toBeTruthy();
  const after = await page.locator(".account dt, .account dd").evaluateAll((nodes) =>
    nodes.map((node) => {
      const rect = node.getBoundingClientRect();
      return { x: Math.round(rect.x), y: Math.round(rect.y), width: Math.round(rect.width), height: Math.round(rect.height) };
    }),
  );
  expect(after).toEqual(before);
  await page.screenshot({ path: `${shots}/tooltip.png` });
});

test("a failed update check asks you to try later", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-update-error", "1");
  });
  await signIn(page);
  await expect(page.getByRole("dialog", { name: "A newer version is available" })).toHaveCount(0);
  await page.getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Check for updates" }).click();
  await expect(page.getByText("Couldn't check for updates right now. Try again later.")).toBeVisible();
  await expect(page.getByText("You're up to date.")).toHaveCount(0);
});

test("check for updates says the app is current", async ({ page }) => {
  await signIn(page);
  await page.getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Check for updates" }).click();
  await expect(page.getByText("You're up to date.")).toBeVisible();
});

test("a download shows in transfers and an update prompt opens", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-download", "1");
  });
  await signIn(page);
  await expect(page.locator(".queue .job").getByText("Downloading", { exact: true })).toBeVisible();
  await expect(page.locator(".queue").getByText("harbor.mp4")).toBeVisible();
  await expect(page.getByText("Download · Sending")).toHaveCount(0);
  await page.screenshot({ path: `${shots}/download.png` });

  await page.evaluate(() => {
    (window as unknown as { __tesseraFakeRelease?: (latest: string) => void }).__tesseraFakeRelease?.("9.0.0");
  });
  await page.getByRole("button", { name: "Account" }).click();
  await page.getByRole("button", { name: "Check for updates" }).click();
  const prompt = page.getByRole("dialog", { name: "A newer version is available" });
  await expect(prompt).toBeVisible();
  await expect(prompt).toContainText("You have 1.1.5. The latest is 9.0.0.");
  await expect(prompt.getByRole("button", { name: "See what's new" })).toBeVisible();
  await blankPrivate(page);
  await page.screenshot({ path: `${shots}/update.png` });
});

test("a newer release is offered when the app opens", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-latest", "9.0.0");
  });
  await signIn(page);
  await expect(page.getByRole("dialog", { name: "A newer version is available" })).toBeVisible();
});

test("an app store build has no update check", async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem("tessera-e2e-app-store", "1");
    sessionStorage.setItem("tessera-e2e-latest", "9.0.0");
  });
  await signIn(page);
  await expect(page.getByRole("dialog", { name: "A newer version is available" })).toHaveCount(0);
  await page.getByRole("button", { name: "Account" }).click();
  await expect(page.getByText("Version 1.1.5")).toBeVisible();
  await expect(page.getByRole("button", { name: "Check for updates" })).toHaveCount(0);
});
