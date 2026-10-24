import { expect, test } from "@playwright/test";

/**
 * Smoke tests that need only the built dashboard (no gateway): the public pages render,
 * carry the security headers, and run without a single Content-Security-Policy violation
 * or uncaught error in the browser console — the failure mode a nonce-based CSP risks.
 */

function watchConsole(page: import("@playwright/test").Page) {
  const problems: string[] = [];
  page.on("console", (msg) => {
    const text = msg.text();
    if (msg.type() === "error" && !/Failed to load resource|ERR_CONNECTION_REFUSED|fetch/.test(text)) {
      problems.push(text);
    }
    if (/Content Security Policy|Refused to (execute|load|apply)/.test(text)) {
      problems.push(text);
    }
  });
  page.on("pageerror", (err) => problems.push(String(err)));
  return problems;
}

for (const path of ["/", "/pricing", "/login", "/signup"]) {
  test(`${path} renders with security headers and no CSP violations`, async ({ page }) => {
    const problems = watchConsole(page);
    const response = await page.goto(path);
    expect(response?.status()).toBe(200);
    const headers = response?.headers() ?? {};
    expect(headers["content-security-policy"]).toContain("script-src 'self' 'nonce-");
    expect(headers["x-content-type-options"]).toBe("nosniff");
    await page.waitForLoadState("networkidle");
    expect(problems, problems.join("\n")).toEqual([]);
  });
}

test("the sign-in form is labelled and keyboard reachable", async ({ page }) => {
  await page.goto("/login");
  await expect(page.getByRole("heading", { name: "Sign in to Aegis" })).toBeVisible();
  const email = page.getByLabel("Work Email");
  const password = page.getByLabel("Password");
  await expect(email).toBeVisible();
  await expect(password).toBeVisible();
  await email.focus();
  await page.keyboard.press("Tab");
  await expect(password).toBeFocused();
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeEnabled();
});

test("sign-up defaults to Free and explains that paid plans go through checkout", async ({ page }) => {
  await page.goto("/signup?plan=team");
  await expect(page.getByText("Your organisation starts on Free")).toBeVisible();
  await expect(
    page.getByRole("button", { name: /continue to Team/ }),
  ).toBeVisible();
  await page.goto("/signup");
  await expect(page.getByRole("button", { name: "Create organisation and sign in" })).toBeVisible();
});

test("an unknown page is a 404 with the policy still applied", async ({ page }) => {
  const response = await page.goto("/this-page-does-not-exist");
  expect(response?.status()).toBe(404);
  expect(response?.headers()["content-security-policy"]).toBeTruthy();
});
