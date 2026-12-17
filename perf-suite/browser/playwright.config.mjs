import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "@playwright/test";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const storageStatePath = path.resolve(__dirname, "../results/browser/live-storage-state.json");

export default defineConfig({
  testDir: "./tests",
  globalSetup: "./global-setup.mjs",
  timeout: 90_000,
  expect: { timeout: 8_000 },
  fullyParallel: false,
  workers: 1,
  reporter: [["list"], ["json", { outputFile: "../results/browser/playwright-results.json" }]],
  use: {
    storageState: storageStatePath,
    headless: true,
    viewport: { width: 1360, height: 850 },
    launchOptions: {
      executablePath: process.env.CHROME_PATH || "/home/ubuntu/.local/bin/google-chrome",
      args: ["--disable-dev-shm-usage", "--js-flags=--expose-gc"],
    },
  },
});
