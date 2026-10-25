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

/** How a stand-in answers: a JSON body by default, or a status and raw text of its own. */
interface Reply {
  status?: number;
  contentType?: string;
  /** Sent as is when a string (an HTML error page, say), as JSON otherwise. */
  body: unknown;
}

async function answer(route: Route, body: unknown, reply: Omit<Reply, "body"> = {}) {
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
  // CORS headers on every answer, errors included: without them the browser hides the
  // response and fetch rejects, which would test the unreachable path instead.
  await route.fulfill({
    status: reply.status ?? 200,
    contentType: reply.contentType ?? "application/json",
    headers: cors(route),
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

/**
 * A preview the way the gateway's `POST /api/compression/preview` answers it
 * (`compression_preview_public` in routes/management.rs): GPT-4o's $2.50 input rate,
 * 61 tokens saved, so 152 micro-dollars.
 */
export const PREVIEW = {
  model: "openai/gpt-4o",
  tokens_before: 182,
  tokens_after: 121,
  tokens_saved: 61,
  savings_percent: 33.52,
  input_rate_per_mtok_mc: 2_500_000,
  cost_saved_mc: 152,
  cost_saved_usd: "0.000152",
  techniques: {
    duplicate_system_messages_removed: 1,
    json_blocks_minified: 0,
    duplicate_blocks_referenced: 0,
    stale_tool_results_trimmed: 0,
    whitespace_chars_removed: 14,
    messages_truncated: 0,
  },
  prompt_before: "system: You are a helpful assistant. You are a helpful assistant.",
  prompt_after: "system: You are a helpful assistant.",
  cache_bust: { detected: true, occurrences: 1, kinds: ["timestamp"] },
};

/**
 * Answer the compression preview with `reply` (the standard preview by default), or fail
 * it at the network level with `"unreachable"`. Returns the URLs the page sent it to.
 */
export async function mockCompressionPreview(
  page: Page,
  reply: Reply | "unreachable" = { body: PREVIEW },
): Promise<string[]> {
  const previews: string[] = [];
  await page.route("**/api/compression/preview", async (route) => {
    if (route.request().method() === "POST") previews.push(route.request().url());
    if (reply === "unreachable") {
      await route.abort("connectionrefused");
      return;
    }
    await answer(route, reply.body, reply);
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
