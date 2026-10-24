import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { expect, test, type Page } from "@playwright/test";

/**
 * Customer journeys through the real dashboard, the real gateway and an isolated database
 * (`scripts/e2e.sh` starts all of it). Skipped when E2E_GATEWAY_URL is unset, so
 * `npx playwright test` on a laptop without the stack runs only the smoke tests.
 */

const gateway = process.env.E2E_GATEWAY_URL;
const fakeProvider = process.env.E2E_FAKE_PROVIDER_URL;
const seed = process.env.E2E_SEED;

test.skip(!gateway || !fakeProvider || !seed, "needs scripts/e2e.sh (gateway + fake provider)");
// One browser is enough for stateful journeys; the smoke suite covers layouts.
test.skip(({ browserName, isMobile }) => browserName !== "chromium" || isMobile, "desktop only");

const PASSWORD = "an e2e password, long enough";

async function signUp(page: Page) {
  const email = `e2e-${randomUUID().slice(0, 8)}@aegis-e2e.test`;
  await page.goto("/signup");
  await page.getByLabel("Organization / Company Name").fill("E2E Corp");
  await page.getByLabel("Your Full Name").fill("Eve Tester");
  await page.getByLabel("Work Email").fill(email);
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Create organisation and sign in" }).click();
  await page.waitForURL("**/dashboard");
  return email;
}

test("a new customer signs up, creates a key, sends a request and sees it", async ({ page }) => {
  const email = await signUp(page);

  // Attach the fake provider as the org's own OpenAI key (dev-only fixture; see e2e_seed).
  execFileSync(seed!, [email, "openai", fakeProvider!], { env: process.env, stdio: "pipe" });

  await page.goto("/keys");
  await page.getByLabel("Key name").fill("e2e-key");
  await page.getByRole("button", { name: "Create key" }).click();
  const keyText = page.locator("code").filter({ hasText: /^aegis_sk_/ }).first();
  await expect(keyText).toBeVisible();
  const apiKey = (await keyText.textContent())!.trim();
  expect(apiKey).toMatch(/^aegis_sk_/);

  const response = await fetch(`${gateway}/v1/chat/completions`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${apiKey}`,
      "content-type": "application/json",
      "x-aegis-routing-hint": "passthrough",
    },
    body: JSON.stringify({
      model: "openai/gpt-4o-mini",
      messages: [{ role: "user", content: "Say hello." }],
    }),
  });
  expect(response.status).toBe(200);
  const body = await response.json();
  expect(body.choices[0].message.content).toContain("e2e fake provider");
  expect(response.headers.get("x-aegis-model")).toContain("gpt-4o-mini");

  // The request shows up in the dashboard's request log.
  await expect
    .poll(
      async () => {
        await page.goto("/requests");
        return page.getByText("gpt-4o-mini").count();
      },
      { timeout: 20_000, intervals: [1_000] },
    )
    .toBeGreaterThan(0);
});

test("sign out, a wrong password is refused, the right one signs in", async ({ page }) => {
  const email = await signUp(page);
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.waitForURL("**/login");

  await page.getByLabel("Work Email").fill(email);
  await page.getByLabel("Password").fill("not the password at all");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByRole("alert").or(page.getByText(/invalid|incorrect/i)).first()).toBeVisible();

  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.waitForURL("**/dashboard");
});

test("key reveal is off by default and the keys page says so", async ({ page }) => {
  await signUp(page);
  await page.goto("/keys");
  await expect(page.getByText(/Key reveal is off/)).toBeVisible();
});

test("a free organisation is shown the upgrade path for enterprise features", async ({ page }) => {
  await signUp(page);
  await page.goto("/security");
  await expect(page.getByText(/Enterprise/).first()).toBeVisible();
  await page.goto("/billing?upgrade=team");
  await expect(page.getByText(/Team/).first()).toBeVisible();
});
