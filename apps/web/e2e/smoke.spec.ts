import { expect, test } from "@playwright/test";
import {
  gatewayOrigin,
  isGatewayCall,
  mockCompressionPreview,
  mockGateway,
  PREVIEW,
  WRITER_ONLY_GETS,
} from "./mock-gateway";

/**
 * Smoke tests that need only the built dashboard (no gateway): the public pages render,
 * carry the security headers, and run without a single Content-Security-Policy violation
 * or uncaught error in the browser console — the failure mode a nonce-based CSP risks.
 *
 * The dashboard pages run against e2e/mock-gateway.ts: one h1 each, no skipped heading
 * level, no sideways scroll at 390px or 1440px, no admin-only request from a member, and the loading, empty, error and
 * permission states (live QA 2026-10-25, findings a-g).
 */

function watchConsole(page: import("@playwright/test").Page) {
  const problems: string[] = [];
  page.on("console", (msg) => {
    const text = msg.text();
    if (
      msg.type() === "error" &&
      !/Failed to load resource|ERR_CONNECTION_REFUSED|fetch/.test(text)
    ) {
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
  test(`${path} renders with security headers and no CSP violations`, async ({
    page,
  }) => {
    const problems = watchConsole(page);
    const response = await page.goto(path);
    expect(response?.status()).toBe(200);
    const headers = response?.headers() ?? {};
    expect(headers["content-security-policy"]).toContain(
      "script-src 'self' 'nonce-",
    );
    expect(headers["x-content-type-options"]).toBe("nosniff");
    await page.waitForLoadState("networkidle");
    expect(problems, problems.join("\n")).toEqual([]);
  });
}

test("the sign-in form is labelled and keyboard reachable", async ({
  page,
}) => {
  await page.goto("/login");
  await expect(
    page.getByRole("heading", { name: "Sign in to Aegis" }),
  ).toBeVisible();
  const email = page.getByLabel("Work Email");
  const password = page.getByLabel("Password");
  await expect(email).toBeVisible();
  await expect(password).toBeVisible();
  await email.focus();
  await page.keyboard.press("Tab");
  await expect(password).toBeFocused();
  await expect(
    page.getByRole("button", { name: "Sign in", exact: true }),
  ).toBeEnabled();
});

test("sign-up defaults to Free and explains that paid plans go through checkout", async ({
  page,
}) => {
  await page.goto("/signup?plan=team");
  await expect(
    page.getByText("Your organisation starts on Free"),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: /continue to Team/ }),
  ).toBeVisible();
  await page.goto("/signup");
  await expect(
    page.getByRole("button", { name: "Create organisation and sign in" }),
  ).toBeVisible();
});

test("an unknown page is a 404 with the policy still applied", async ({
  page,
}) => {
  const response = await page.goto("/this-page-does-not-exist");
  expect(response?.status()).toBe(404);
  expect(response?.headers()["content-security-policy"]).toBeTruthy();
});

// ---------------------------------------------------------------------------
// Dashboard page states, against a mocked management API (e2e/mock-gateway.ts).
// ---------------------------------------------------------------------------

/** Every page in the dashboard's nav (staff-only /admin aside), plus the project page. */
const DASHBOARD_PAGES = [
  "/dashboard",
  "/savings",
  "/usage",
  "/analytics",
  "/requests",
  "/audit",
  "/providers",
  "/models",
  "/budgets",
  "/security",
  "/team",
  "/team/00000000-0000-4000-8000-0000000000c3",
  "/billing",
  // Owned by other tracks; held to the same three rules.
  "/keys",
  "/policies",
  "/settings",
];

/** Pages other tracks own; their section headings are still h3 until those tracks merge. */
const OTHER_TRACK_PAGES = new Set(["/keys", "/policies", "/settings"]);

/**
 * The page's heading levels that skip one (an h3 straight after the h1): axe
 * heading-order, and screen-reader users moving by level miss the section (PP1 review).
 */
function skippedHeadingLevels(page: import("@playwright/test").Page) {
  return page.evaluate(() => {
    const levels = [...document.querySelectorAll("h1, h2, h3, h4, h5, h6")]
      .filter((heading) => heading.checkVisibility())
      .map((heading) => ({
        level: Number(heading.tagName[1]),
        text: heading.textContent?.trim() ?? "",
      }));
    return levels.filter(
      (heading, i) => i > 0 && heading.level > (levels[i - 1]?.level ?? 1) + 1,
    );
  });
}

/** Wait until the shell and the page have finished loading (LoadingState is aria-busy). */
async function settle(page: import("@playwright/test").Page) {
  await expect(page.locator("h1").first()).toBeVisible();
  await expect(page.getByText("Loading your dashboard…")).toHaveCount(0);
  await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);
  await page.waitForLoadState("networkidle");
}

/** The page's own alerts - Next.js's route announcer is also role="alert", always empty. */
function pageAlert(page: import("@playwright/test").Page) {
  return page.locator('[role="alert"]:not(#__next-route-announcer__)');
}

/** Pixels the page scrolls sideways - 0 when nothing is wider than the viewport. */
function horizontalOverflow(page: import("@playwright/test").Page) {
  return page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
}

test.describe("the dashboard with no gateway reachable", () => {
  test("shows an error with a retry, not a blank page or a developer command", async ({
    page,
  }) => {
    const problems = watchConsole(page);
    // Refuse every gateway call outright, so the test never depends on (or reaches) a
    // gateway that happens to be running on this machine.
    await page.route(isGatewayCall, (route) =>
      route.abort("connectionrefused"),
    );
    await page.goto("/dashboard");
    const alert = pageAlert(page);
    await expect(alert).toBeVisible();
    await expect(
      page.getByRole("heading", {
        level: 1,
        name: "Your dashboard didn’t load",
      }),
    ).toBeVisible();
    await expect(alert).toContainText("could not be reached");
    await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
    await expect(page.locator("h1")).toHaveCount(1);
    await expect(page.getByText("cargo run")).toHaveCount(0);
    expect(problems, problems.join("\n")).toEqual([]);
  });
});

for (const viewport of [
  { width: 390, height: 844 },
  { width: 1440, height: 900 },
]) {
  for (const role of ["owner", "member"] as const) {
    test.describe(`${role} at ${viewport.width}px`, () => {
      test.use({ viewport });
      // The viewport is set explicitly, so one browser project is enough.
      test.skip(({ isMobile }) => isMobile, "viewport set explicitly");

      for (const path of DASHBOARD_PAGES) {
        test(`${path}: one h1, no sideways scroll, no CSP violation, no admin-only call`, async ({
          page,
        }) => {
          const problems = watchConsole(page);
          const seen = await mockGateway(page, { role });
          await page.goto(path);
          await settle(page);

          // The page itself, signed in through the stand-in: when the stand-in matched
          // no call, every page redirected to /login and the checks below passed
          // against the sign-in form.
          expect(new URL(page.url()).pathname).toBe(path);
          expect(seen).toContain("GET /api/auth/me");

          await expect(page.locator("h1")).toHaveCount(1);
          if (!OTHER_TRACK_PAGES.has(path)) {
            expect(
              await skippedHeadingLevels(page),
              `${path} skips a heading level`,
            ).toEqual([]);
          }
          expect(
            await horizontalOverflow(page),
            `${path} scrolls sideways`,
          ).toBeLessThanOrEqual(0);
          await expect(
            page.getByText(
              /insufficient permissions|Request failed with status/,
            ),
          ).toHaveCount(0);
          expect(problems, problems.join("\n")).toEqual([]);
          if (role === "member") {
            // The org-wide member rollup is writer-only; the per-project one is not.
            const adminOnly = seen.filter(
              (call) =>
                WRITER_ONLY_GETS.some((p) => call.startsWith(`GET ${p}`)) ||
                (call.startsWith("GET /api/analytics/members") &&
                  !call.includes("team_id=")),
            );
            expect(
              adminOnly,
              `${path} asked for what a member cannot read`,
            ).toEqual([]);
          }
        });
      }
    });
  }
}

test.describe("dashboard states", () => {
  test.skip(({ isMobile }) => isMobile, "desktop is enough for state checks");

  test("a failed load is an alert naming the page, with a retry that recovers", async ({
    page,
  }) => {
    let failing = true;
    await mockGateway(page, { role: "owner" });
    // Registered after the mock, so it is consulted first (Playwright runs the newest
    // matching handler first) until the retry.
    await page.route(
      (url) => isGatewayCall(url) && url.pathname === "/api/usage/summary",
      (route) =>
        failing
          ? route.fulfill({
              status: 500,
              contentType: "application/json",
              headers: {
                "access-control-allow-origin":
                  route.request().headers()["origin"] ?? "*",
                "access-control-allow-credentials": "true",
              },
              body: JSON.stringify({
                error: {
                  type: "internal_error",
                  message: "An internal error occurred.",
                  docs_url: "",
                },
              }),
            })
          : route.fallback(),
    );
    await page.goto("/dashboard");
    const alert = pageAlert(page);
    await expect(alert).toContainText(
      "Could not load your overview. The service had a problem",
    );
    await expect(
      page.getByRole("heading", { level: 1, name: "Overview" }),
    ).toBeVisible();
    failing = false;
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByText("Net Saved")).toBeVisible();
    await expect(pageAlert(page)).toHaveCount(0);
  });

  test("empty pages say so and offer the next step", async ({ page }) => {
    await mockGateway(page, { role: "owner", empty: true });

    await page.goto("/dashboard");
    await settle(page);
    await expect(page.getByText("No requests yet")).toBeVisible();
    await expect(
      page.getByRole("link", { name: "Create an API key" }),
    ).toBeVisible();

    await page.goto("/requests");
    await settle(page);
    await expect(page.getByText("No requests in this period")).toBeVisible();

    await page.goto("/budgets");
    await settle(page);
    await expect(page.getByText("No budgets set")).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Set a monthly budget" }),
    ).toBeVisible();
    // No verdict without a baseline (live QA: "Spend normal" beside "not enough history").
    await expect(
      page.getByText("Not enough history", { exact: true }),
    ).toBeVisible();
    await expect(page.getByText("Spend normal")).toHaveCount(0);
  });

  test("a member sees permission notices instead of admin-only data", async ({
    page,
  }) => {
    await mockGateway(page, { role: "member" });
    await page.goto("/security");
    await settle(page);
    await expect(page.getByText("Owners and admins only")).toBeVisible();
    await page.goto("/audit");
    await settle(page);
    await expect(page.getByText("Owners and admins only")).toBeVisible();
  });

  test("a member's empty chargeback names who can act, not a create action", async ({
    page,
  }) => {
    await mockGateway(page, { role: "member", empty: true });
    await page.goto("/billing");
    await settle(page);
    await expect(
      page.getByText(/An owner or admin can create projects/),
    ).toBeVisible();
    await expect(
      page.getByRole("link", { name: "Go to Projects & People" }),
    ).toHaveCount(0);
  });

  test("the overview offers current models, not dated snapshots, and plain copy", async ({
    page,
  }) => {
    await mockGateway(page, { role: "owner" });
    await page.goto("/dashboard");
    await settle(page);
    await expect(
      page.getByRole("button", { name: /^openai\/gpt-4o\b/ }).first(),
    ).toBeVisible();
    await expect(
      page.getByRole("button", {
        name: /gpt-4o-2024-05-13|search-preview-2025-03-11|sonnet-4-5-20250929/,
      }),
    ).toHaveCount(0);
    await expect(
      page.getByText(/0ms|total budget saved|frontier models/),
    ).toHaveCount(0);
    await expect(page.getByText("served from cache")).toBeVisible();
    // The mock is the Enterprise demo org, savings_share_bp 0: no "0% Aegis fee".
    await expect(page.getByText("no savings fee on your plan")).toBeVisible();
    await expect(page.getByText("none on this plan")).toBeVisible();
    await expect(
      page.getByText(/\b0% Aegis fee|0% of gross savings/),
    ).toHaveCount(0);
  });

  test("the request log says what it keeps, without claiming content is never stored", async ({
    page,
  }) => {
    // The cache tiers hold responses until they expire, so "never stored" was false for
    // every organisation without zero retention (PP1 review).
    await mockGateway(page, { role: "owner" });
    await page.goto("/requests");
    await settle(page);
    await expect(
      page.getByText(/never stored|is never kept|never retain/i),
    ).toHaveCount(0);
    await expect(
      page.getByText(/Request logs keep metadata only/),
    ).toBeVisible();
    await expect(
      page.getByText(/zero-retention organisations are never cached/),
    ).toBeVisible();
  });

  test("savings chart ticks stay readable at sub-cent totals", async ({
    page,
  }) => {
    await mockGateway(page, { role: "owner" });
    await page.goto("/savings");
    await settle(page);
    await expect(page.getByText("no Aegis fee in this period")).toBeVisible();
    const ticks = page.locator(
      ".recharts-yAxis-tick-labels .recharts-cartesian-axis-tick-value",
    );
    await expect(ticks.first()).toBeVisible();
    const labels = await ticks.allTextContents();
    expect(labels.length).toBeGreaterThan(2);
    expect(new Set(labels).size, labels.join(", ")).toBe(labels.length);
    expect(labels.filter((label) => label === "$0.00")).toEqual([]);
  });

  test("the routing guide makes no unverifiable promises", async ({ page }) => {
    await mockGateway(page, { role: "owner" });
    await page.goto("/dashboard");
    await settle(page);
    await page.getByRole("button", { name: "How routing works" }).click();
    const dialog = page.getByRole("dialog", { name: "How routing works" });
    await expect(dialog).toBeVisible();
    for (const tab of [
      "Routing modes",
      "How a model is chosen",
      "Models by tier",
      "Connect a client",
    ]) {
      await dialog.getByRole("tab", { name: tab }).click();
      await expect(
        dialog.getByText(/guarantee|0\.2ms|sub-10ms|never halt|100%/i),
      ).toHaveCount(0);
    }
    await expect(
      dialog.getByText(`${gatewayOrigin(page.url())}/api/v1`).first(),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
  });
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
  const gateway = source.includes("://")
    ? source
    : `${new URL(page.url()).protocol}//${source}`;
  expect(previews.map((url) => new URL(url).origin)).toEqual([gateway]);
  expect(problems, problems.join("\n")).toEqual([]);
});

/** The narrowest phone layout in common use, whichever project runs the test. */
const PHONE = { width: 360, height: 780 };

/** True when nothing on the page is wider than the viewport: no sideways scroll. */
function fitsTheScreen(page: import("@playwright/test").Page) {
  return page.evaluate(
    () =>
      document.documentElement.scrollWidth <=
      document.documentElement.clientWidth,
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
  expect(proxyPage).toBe(
    "That conversation is too large for the preview (HTTP 413). Try a shorter one.",
  );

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
  expect(unreachable).toBe(
    "Could not reach the Aegis gateway. Try again in a moment.",
  );
});

test("a058 /compress says so when the model has no price, instead of a $0 saving", async ({
  page,
}) => {
  await mockCompressionPreview(page, {
    body: {
      ...PREVIEW,
      input_rate_per_mtok_mc: 0,
      cost_saved_mc: 0,
      cost_saved_usd: "0.000000",
    },
  });
  await page.goto("/compress");
  await page.getByRole("button", { name: "Preview compression →" }).click();
  await expect(page.getByText("No price on file for this model")).toBeVisible();
  await expect(page.getByText("$0.000000")).toHaveCount(0);
  // The token saving still stands.
  await expect(page.getByText("61", { exact: true })).toBeVisible();
});

test("a058 /compress names the cache-busting values it found, with the verb agreeing", async ({
  page,
}) => {
  const warning = page
    .getByRole("status")
    .filter({ hasText: "Cache-busting pattern detected" });
  const run = async (cache_bust: {
    detected: boolean;
    occurrences: number;
    kinds?: string[];
  }) => {
    await page.unrouteAll();
    await mockCompressionPreview(page, { body: { ...PREVIEW, cache_bust } });
    await page.goto("/compress");
    await page.getByRole("button", { name: "Preview compression →" }).click();
    await expect(warning).toBeVisible();
    return (await warning.innerText()).replace(/\s+/g, " ");
  };

  expect(
    await run({ detected: true, occurrences: 1, kinds: ["timestamp"] }),
  ).toContain(
    "Your system prompt contains a timestamp, which changes on every request.",
  );
  expect(
    await run({
      detected: true,
      occurrences: 3,
      kinds: ["timestamp", "uuid", "timestamp"],
    }),
  ).toContain(
    "Your system prompt contains 2 timestamps and a UUID, which change on every request.",
  );
  // An older gateway sends no kinds: the page does not claim to know which it found.
  expect(await run({ detected: true, occurrences: 2 })).toContain(
    "contains 2 dynamic values (such as timestamps or UUIDs), which change on every request.",
  );
});
