import { expect, test } from "@playwright/test";
import { mockCompressionPreview, PREVIEW } from "./mock-gateway";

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

test("a058 /compress sends its preview to the dashboard's gateway, and the policy allows it", async ({
  page,
}) => {
  const problems = watchConsole(page);
  const previews = await mockCompressionPreview(page);

  const response = await page.goto("/compress");
  await page.getByRole("button", { name: "Preview compression →" }).click();
  await expect(page.getByText("Cache-busting pattern detected")).toBeVisible();
  await expect(page.getByText(`$${PREVIEW.cost_saved_usd}`)).toBeVisible();

  // The page used to call http://localhost:8080 whatever the build was configured with
  // (audit A-058), which the policy refuses everywhere but `next dev`. It now calls
  // getApiUrl(), the one gateway connect-src names besides 'self': the configured origin,
  // or a scheme-less `host:8080` for the same-host fallback, which takes the page's scheme.
  // Read from the response rather than from the test's environment, which need not match
  // the NEXT_PUBLIC_* values the build baked in.
  const connectSrc = /(?:^|;)\s*connect-src ([^;]*)/.exec(
    response?.headers()["content-security-policy"] ?? "",
  )?.[1];
  const [self, source = "", ...extra] = (connectSrc ?? "").trim().split(/\s+/);
  expect(self).toBe("'self'");
  expect(extra).toEqual([]);
  const gateway = source.includes("://") ? source : `${new URL(page.url()).protocol}//${source}`;
  expect(previews.map((url) => new URL(url).origin)).toEqual([gateway]);
  expect(problems, problems.join("\n")).toEqual([]);
});

/** The narrowest phone layout in common use, whichever project runs the test. */
const PHONE = { width: 360, height: 780 };

/** True when nothing on the page is wider than the viewport: no sideways scroll. */
function fitsTheScreen(page: import("@playwright/test").Page) {
  return page.evaluate(
    () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
  );
}

test("a058 /compress results fit a phone's width, however long the compressed output's lines", async ({
  page,
}) => {
  // The compressor minifies JSON into one line itself, and a URL or a long token has no
  // space to wrap at. Below lg the result grid was an auto track sized to that content,
  // so one such run widened the whole tool card past the screen (review of 791956e).
  const unbroken = [
    `user: ${JSON.stringify({ messages: [{ role: "user", content: "hi" }], model: "gpt-4o" })}`,
    "system: see https://docs.example.com/a/very/long/path/to/the/reference/page?with=query&and=more",
    `assistant: ${"x".repeat(300)}`,
  ].join("\n");
  await page.setViewportSize(PHONE);
  await mockCompressionPreview(page, {
    body: {
      ...PREVIEW,
      tokens_before: 1_061_000,
      tokens_after: 1_000_000,
      tokens_saved: 61_000,
      prompt_after: unbroken,
    },
  });
  await page.goto("/compress");
  await page.getByRole("button", { name: "Preview compression →" }).click();
  await expect(page.getByText("1,000,000", { exact: true })).toBeVisible();
  expect(await fitsTheScreen(page)).toBe(true);
  // Every figure, the "After" tile included, sits inside the screen.
  for (const figure of ["61,000", "1,061,000", "1,000,000"]) {
    const box = await page.getByText(figure, { exact: true }).boundingBox();
    expect(box && box.x + box.width <= PHONE.width, figure).toBe(true);
  }
});

test("a058 /compress tells a failed preview in plain words, never as the raw response", async ({
  page,
}) => {
  await page.setViewportSize(PHONE);
  const alert = page.getByRole("alert").filter({ hasText: /\S/ });
  const run = async (reply: Parameters<typeof mockCompressionPreview>[1]) => {
    await page.unrouteAll();
    await mockCompressionPreview(page, reply);
    await page.goto("/compress");
    await page.getByRole("button", { name: "Preview compression →" }).click();
    await expect(alert).toBeVisible();
    expect(await fitsTheScreen(page)).toBe(true);
    return (await alert.innerText()).trim();
  };

  // A reverse proxy's own error page: its markup and server banner never reach the screen.
  const proxyPage = await run({
    status: 413,
    contentType: "text/html",
    body: "<html><head><title>413 Request Entity Too Large</title></head><body><center>nginx/1.24.0</center></body></html>",
  });
  expect(proxyPage).toBe("That conversation is too large for the preview (HTTP 413). Try a shorter one.");

  // The gateway's envelope is written for people, so its message is shown, and only it.
  const envelope = await run({
    status: 429,
    body: {
      error: {
        type: "rate_limit_exceeded",
        message: "Too many requests",
        docs_url: "https://docs.example.com/errors#rate_limit_exceeded",
      },
    },
  });
  expect(envelope).toBe("Too many requests");

  // JSON that is not the envelope, in one long unbroken line.
  const unknown = await run({ status: 502, body: { detail: "y".repeat(400) } });
  expect(unknown).toBe("The preview failed (HTTP 502). Try again in a moment.");

  // No answer at all: not the browser's "Failed to fetch".
  const unreachable = await run("unreachable");
  expect(unreachable).toBe("Could not reach the Aegis gateway. Try again in a moment.");
});

test("a058 /compress says so when the model has no price, instead of a $0 saving", async ({ page }) => {
  await mockCompressionPreview(page, {
    body: { ...PREVIEW, input_rate_per_mtok_mc: 0, cost_saved_mc: 0, cost_saved_usd: "0.000000" },
  });
  await page.goto("/compress");
  await page.getByRole("button", { name: "Preview compression →" }).click();
  await expect(page.getByText("No price on file for this model")).toBeVisible();
  await expect(page.getByText("$0.000000")).toHaveCount(0);
  // The token saving still stands.
  await expect(page.getByText("61", { exact: true })).toBeVisible();
});

test("a058 /compress names the cache-busting values it found, with the verb agreeing", async ({ page }) => {
  const warning = page.getByRole("status").filter({ hasText: "Cache-busting pattern detected" });
  const run = async (cache_bust: { detected: boolean; occurrences: number; kinds?: string[] }) => {
    await page.unrouteAll();
    await mockCompressionPreview(page, { body: { ...PREVIEW, cache_bust } });
    await page.goto("/compress");
    await page.getByRole("button", { name: "Preview compression →" }).click();
    await expect(warning).toBeVisible();
    return (await warning.innerText()).replace(/\s+/g, " ");
  };

  expect(await run({ detected: true, occurrences: 1, kinds: ["timestamp"] })).toContain(
    "Your system prompt contains a timestamp, which changes on every request.",
  );
  expect(
    await run({ detected: true, occurrences: 3, kinds: ["timestamp", "uuid", "timestamp"] }),
  ).toContain("Your system prompt contains 2 timestamps and a UUID, which change on every request.");
  // An older gateway sends no kinds: the page does not claim to know which it found.
  expect(await run({ detected: true, occurrences: 2 })).toContain(
    "contains 2 dynamic values (such as timestamps or UUIDs), which change on every request.",
  );
});
