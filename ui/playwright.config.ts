import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";

const chrome = process.env.CHROME_PATH || "/usr/local/bin/google-chrome";
const port = Number(process.env.E2E_PORT || 1420);

export default defineConfig({
  testDir: "e2e",
  timeout: 30_000,
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    headless: true,
    viewport: { width: 1280, height: 800 },
    ...(existsSync(chrome) ? { channel: "chrome" as const } : {}),
  },
  webServer: {
    command: `npm run dev -- --host 127.0.0.1 --port ${port}`,
    port,
    reuseExistingServer: !process.env.CI,
    env: { VITE_E2E: "1" },
  },
});
