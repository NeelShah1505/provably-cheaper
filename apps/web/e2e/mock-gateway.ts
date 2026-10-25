import type { Page, Route } from "@playwright/test";

/**
 * Stand-ins for the few gateway responses the no-gateway browser tests need, so a page
 * that calls the gateway can be exercised with only the built dashboard running.
 *
 * Routes are matched by path on any origin: the dashboard decides where the gateway is
 * (`getApiUrl()`), and the browser enforces the Content-Security-Policy before a request
 * is made, so a URL the policy refuses never reaches these handlers. The calls are
 * cross-origin (the gateway is another port), so every answer carries CORS headers and
 * preflights are answered too.
 */

function cors(route: Route) {
  return {
    "access-control-allow-origin": route.request().headers().origin ?? "*",
    "access-control-allow-credentials": "true",
  };
}

async function answer(route: Route, body: unknown) {
  if (route.request().method() === "OPTIONS") {
    await route.fulfill({
      status: 204,
      headers: {
        ...cors(route),
        "access-control-allow-methods": "GET, POST, PATCH, DELETE",
        "access-control-allow-headers": "content-type",
      },
    });
    return;
  }
  await route.fulfill({
    status: 200,
    contentType: "application/json",
    headers: cors(route),
    body: JSON.stringify(body),
  });
}

/** A preview the way the gateway's `POST /api/compression/preview` answers it. */
export const PREVIEW = {
  model: "openai/gpt-4o",
  tokens_before: 182,
  tokens_after: 121,
  tokens_saved: 61,
  savings_percent: 33.5,
  cost_saved_mc: 150,
  cost_saved_usd: "0.000150",
  prompt_before: "You are a helpful assistant. You are a helpful assistant.",
  prompt_after: "You are a helpful assistant.",
  techniques: { dedupe: 1, whitespace: 1, stopwords: 0 },
  cache_bust: { detected: true, occurrences: 1 },
};

/** Answer the compression preview; returns the URLs the page actually sent it to. */
export async function mockCompressionPreview(page: Page): Promise<string[]> {
  const previews: string[] = [];
  await page.route("**/api/compression/preview", async (route) => {
    if (route.request().method() === "POST") previews.push(route.request().url());
    await answer(route, PREVIEW);
  });
  return previews;
}

const CREATED = "2026-01-05T09:00:00Z";

/**
 * A signed-in owner of a Team-plan organisation, with two routing policies: what the
 * dashboard shell (`/api/auth/me`, `/api/billing/plan`) and the policies page
 * (`/api/policies`) load. The onboarding tour is already done, so it stays closed.
 */
export async function mockPoliciesSession(page: Page) {
  const responses: Record<string, unknown> = {
    "/api/auth/me": {
      user: {
        id: "user-1",
        email: "owner@example.com",
        name: "Olive Owner",
        is_admin: false,
        email_verified_at: CREATED,
        created_at: CREATED,
        onboarding_completed_at: CREATED,
      },
      organization: {
        id: "org-1",
        name: "Example Co",
        slug: "example-co",
        plan: "team",
        savings_share_bp: 2000,
        billing_email: null,
        zero_retention: false,
        content_capture: false,
        region: "eu-central",
        created_at: CREATED,
        default_routing_mode: null,
      },
      role: "owner",
      is_admin: false,
    },
    "/api/billing/plan": {
      plan: "team",
      effective_plan: "team",
      savings_share_bp: 2000,
      savings_share_percent: 20,
      subscription_mc: 0,
      limits: { requests_per_minute: 600, monthly_request_allowance: null, byok: true },
      features: { policies: true },
    },
    "/api/policies": {
      policies: [
        {
          id: "policy-1",
          org_id: "org-1",
          name: "Never downgrade complex work",
          rules: [{ when: { complexity: "complex" }, then: { passthrough: true } }],
          is_active: true,
          created_at: CREATED,
        },
        {
          id: "policy-2",
          org_id: "org-1",
          name: "Block a retired model",
          rules: [{ when: { model_requested: "gpt-3.5-turbo" }, then: { deny: true } }],
          is_active: false,
          created_at: CREATED,
        },
      ],
    },
  };
  await page.route(
    (url) => url.pathname in responses,
    (route) => answer(route, responses[new URL(route.request().url()).pathname]),
  );
}
