import { defineConfig, devices } from "@playwright/test";

/**
 * Browser end-to-end tests for the dashboard.
 *
 *   npx playwright test                      # builds nothing: run `npm run build` first
 *   E2E_BASE_URL=https://staging… npx playwright test
 *
 * Without E2E_BASE_URL the suite starts the built app (`next start`) on port 3100. Flows that
 * need the gateway (sign-up, sign-in, keys) read E2E_GATEWAY_URL and skip themselves when it
 * is unset, so the smoke tests run anywhere a build exists.
 */
const port = Number(process.env.E2E_PORT ?? 3100);
const baseURL = process.env.E2E_BASE_URL ?? `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "./e2e",
  timeout: 30_000,
  expect: { timeout: 5_000 },
  fullyParallel: true,
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    baseURL,
    trace: "retain-on-failure",
  },
  webServer: process.env.E2E_BASE_URL
    ? undefined
    : {
        command: `npx next start -p ${port}`,
        url: `${baseURL}/login`,
        reuseExistingServer: !process.env.CI,
        timeout: 120_000,
      },
  projects: [
    { name: "chromium", use: { ...devices["Desktop Chrome"] } },
    { name: "mobile", use: { ...devices["Pixel 7"] } },
  ],
});
