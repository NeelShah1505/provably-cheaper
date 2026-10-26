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

/**
 * The gateway origin the dashboard was built against, when it was built against one:
 * `scripts/e2e.sh` builds with NEXT_PUBLIC_AEGIS_API_URL set to its own gateway and passes
 * the same URL on as E2E_GATEWAY_URL. A plain `npm run build` sets neither.
 */
const CONFIGURED_GATEWAY = process.env.E2E_GATEWAY_URL
  ? new URL(process.env.E2E_GATEWAY_URL).origin
  : undefined;

/** The port `getApiUrl()` (lib/api.ts) falls back to when no gateway URL is configured. */
const FALLBACK_GATEWAY_PORT = "8080";

/**
 * Whether `url` is a call to the gateway the dashboard under test talks to: the configured
 * one, or port 8080 on any host, which is where `getApiUrl()` sends it without one.
 *
 * Matching `:8080` alone missed every call under `scripts/e2e.sh`, whose build talks to its
 * gateway's own port: the real gateway answered 401, each dashboard page redirected to
 * /login, and the page checks passed against the sign-in form instead.
 */
export function isGatewayCall(url: URL): boolean {
  return url.origin === CONFIGURED_GATEWAY || url.port === FALLBACK_GATEWAY_PORT;
}

/** The gateway origin a dashboard page at `pageUrl` calls, as `getApiUrl()` picks it. */
export function gatewayOrigin(pageUrl: string): string {
  if (CONFIGURED_GATEWAY) return CONFIGURED_GATEWAY;
  const { protocol, hostname } = new URL(pageUrl);
  return `${protocol}//${hostname}:${FALLBACK_GATEWAY_PORT}`;
}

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

async function answer(
  route: Route,
  body: unknown,
  reply: Omit<Reply, "body"> = {},
) {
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
  prompt_before:
    "system: You are a helpful assistant. You are a helpful assistant.",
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
    if (route.request().method() === "POST")
      previews.push(route.request().url());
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
      limits: {
        requests_per_minute: 600,
        monthly_request_allowance: null,
        byok: true,
      },
      features: { policies: true },
    },
    "/api/policies": {
      policies: [
        {
          id: "policy-1",
          org_id: "org-1",
          name: "Never downgrade complex work",
          rules: [
            { when: { complexity: "complex" }, then: { passthrough: true } },
          ],
          is_active: true,
          created_at: CREATED,
        },
        {
          id: "policy-2",
          org_id: "org-1",
          name: "Block a retired model",
          rules: [
            {
              when: { model_requested: "gpt-3.5-turbo" },
              then: { deny: true },
            },
          ],
          is_active: false,
          created_at: CREATED,
        },
      ],
    },
  };
  await page.route(
    (url) => url.pathname in responses,
    (route) =>
      answer(route, responses[new URL(route.request().url()).pathname]),
  );
}

/**
 * A stand-in for the gateway's management API, served from Playwright's network layer so
 * the dashboard's page states can be checked against the built app with no gateway, no
 * database and no provider.
 *
 * The browser calls the gateway the build names in NEXT_PUBLIC_AEGIS_API_URL, or
 * `${protocol}//${hostname}:8080` when that is unset (`getApiUrl()` in lib/api.ts), and the
 * CSP already allows that origin (lib/security-headers.ts), so intercepting it
 * ({@link isGatewayCall}) exercises the real fetch path, credentials and CSP included.
 *
 * The data mirrors the live QA account (2026-10-25): an Enterprise organisation with a
 * long referral link, dated model snapshots in the catalogue, sub-cent spend - the inputs
 * behind the overflow, chart and chip findings - so the suite fails if they come back.
 * Shapes follow the types in lib/api.ts.
 */

export type Role = "owner" | "admin" | "member" | "viewer";

export interface MockOptions {
  role?: Role;
  /** No traffic, budgets, projects, providers or audit entries. */
  empty?: boolean;
  /** Path prefixes (e.g. "/api/usage/summary") answered with a 500 envelope. */
  failing?: string[];
}

/** Endpoints only an owner or admin may read (`require_writer` on GET). A member page
 *  that requests one of these logs a 403 in the browser console (live QA finding e). */
export const WRITER_ONLY_GETS = [
  "/api/org/settings/email",
  "/api/audit-log",
  "/api/analytics/projects",
];

const NOW = "2026-10-25T06:00:00Z";
const ORG_ID = "00000000-0000-4000-8000-000000000001";
const OWNER_ID = "00000000-0000-4000-8000-0000000000a1";
const MEMBER_ID = "00000000-0000-4000-8000-0000000000b2";
const TEAM_ID = "00000000-0000-4000-8000-0000000000c3";

const organization = {
  id: ORG_ID,
  name: "Mahender Nakrani Engineering Organisation",
  slug: "mahender-nakrani-a92066aa",
  plan: "enterprise",
  savings_share_bp: 0,
  billing_email: null,
  zero_retention: false,
  content_capture: false,
  region: "eu-central",
  created_at: "2026-10-21T12:00:00Z",
  default_routing_mode: null,
  allow_key_reveal: true,
};

function user(role: Role) {
  const isOwner = role === "owner" || role === "admin";
  return {
    id: isOwner ? OWNER_ID : MEMBER_ID,
    email: isOwner
      ? "mahender.nakrani@aitglobalinc.example"
      : "neel.shah@aitglobalinc.example",
    name: isOwner ? "Mahender Nakrani" : "Neel Shah",
    is_admin: false,
    email_verified_at: NOW,
    created_at: "2026-10-21T12:00:00Z",
    // Never null: the onboarding tour would cover the page under test.
    onboarding_completed_at: NOW,
  };
}

function summary(empty: boolean) {
  const s = empty
    ? {
        requests: 0,
        cache_hits: 0,
        input_tokens: 0,
        output_tokens: 0,
        baseline_cost_mc: 0,
        actual_cost_mc: 0,
        gross_savings_mc: 0,
        aegis_fee_mc: 0,
        routing_savings_mc: 0,
        compression_savings_mc: 0,
        cache_savings_mc: 0,
        passthrough_requests: 0,
        policy_requests: 0,
      }
    : {
        requests: 14,
        cache_hits: 3,
        input_tokens: 4700,
        output_tokens: 358,
        baseline_cost_mc: 3732,
        actual_cost_mc: 3570,
        gross_savings_mc: 169,
        aegis_fee_mc: 0,
        routing_savings_mc: 119,
        compression_savings_mc: 0,
        cache_savings_mc: 50,
        passthrough_requests: 0,
        policy_requests: 0,
      };
  return {
    period: { start: "2026-09-25T06:00:00Z", end: NOW },
    summary: s,
    derived: {
      savings_percent: empty ? 0 : 4.5,
      cache_hit_rate: empty ? 0 : 21.4,
      customer_net_mc: s.gross_savings_mc - s.aegis_fee_mc,
      total_tokens: s.input_tokens + s.output_tokens,
      savings_breakdown_mc: {
        routing: s.routing_savings_mc,
        compression: 0,
        cache: s.cache_savings_mc,
      },
    },
  };
}

function days(empty: boolean) {
  if (empty) return [];
  return [
    {
      day: "2026-10-24",
      requests: 8,
      cache_hits: 2,
      input_tokens: 78,
      output_tokens: 8,
      baseline_cost_mc: 310,
      actual_cost_mc: 150,
      gross_savings_mc: 167,
    },
    {
      day: "2026-10-25",
      requests: 6,
      cache_hits: 1,
      input_tokens: 4622,
      output_tokens: 350,
      baseline_cost_mc: 3422,
      actual_cost_mc: 3420,
      gross_savings_mc: 2,
    },
  ];
}

function model(
  model_id: string,
  provider: string,
  tier: string,
  blended: number,
  extra: Record<string, unknown> = {},
) {
  return {
    model_id,
    provider,
    tier,
    input_per_mtok_mc: blended * 0.6,
    output_per_mtok_mc: blended * 2.2,
    blended_per_mtok_mc: blended,
    cheapest_in_tier_mc: 100_000,
    potential_saving_pct: 12,
    context_window: 1_048_576,
    supports_vision: true,
    supports_tools: true,
    supports_chat: true,
    is_active: true,
    is_reachable: true,
    within_plan_tier: true,
    source: "provider pricing page, 2026-10-01",
    ...extra,
  };
}

const MODELS = [
  model(
    "google/gemini-3.1-pro-preview-customtools",
    "google",
    "frontier",
    3_440_000,
  ),
  model("google/gemini-pro-latest", "google", "frontier", 3_440_000),
  model("google/gemini-flash-latest", "google", "cheap", 300_000),
  model("openai/gpt-4o-2024-05-13", "openai", "frontier", 4_380_000),
  model(
    "openai/gpt-4o-search-preview-2025-03-11",
    "openai",
    "frontier",
    4_380_000,
  ),
  model("openai/gpt-4.1-2025-04-14", "openai", "premium", 4_380_000),
  model("openai/gpt-4.1", "openai", "premium", 4_380_000),
  model("openai/gpt-4o", "openai", "frontier", 4_380_000),
  model("openai/gpt-4o-mini-realtime-preview", "openai", "cheap", 900_000),
  model(
    "anthropic/claude-sonnet-4-5-20250929",
    "anthropic",
    "premium",
    6_000_000,
  ),
  model("anthropic/claude-sonnet-4-5", "anthropic", "premium", 6_000_000),
  model("anthropic/claude-haiku-4-5", "anthropic", "mid", 1_600_000),
  model(
    "anthropic/claude-3-opus-20240229",
    "anthropic",
    "frontier",
    30_000_000,
    { is_active: false },
  ),
  model("mistral/mistral-large-2411", "mistral", "premium", 3_000_000, {
    is_reachable: false,
  }),
];

function requestRow(i: number) {
  const cache = i % 4 === 0;
  return {
    request_id: `req_${String(i).padStart(4, "0")}`,
    requested_model:
      i % 2 ? "google/gemini-flash-latest" : "anthropic/claude-sonnet-4-5",
    served_model: "google/gemini-pro-latest",
    provider: "google",
    input_tokens: 1523,
    output_tokens: 125,
    cached_input_tokens: 0,
    tokens_saved_by_compression: 0,
    // Sub-cent, like the live account: the scale at which every axis tick read "$0.00".
    baseline_cost_mc: 351,
    actual_cost_mc: cache ? 0 : 297,
    input_cost_mc: cache ? 0 : 200,
    output_cost_mc: cache ? 0 : 97,
    gross_savings_mc: cache ? 24 : 54,
    latency_ms: cache ? 12 : 2460,
    cache_hit: cache,
    cache_type: cache ? "exact" : null,
    routing_reason: cache ? "passthrough" : i % 3 ? "fallback" : "complexity",
    complexity_score_milli: 840,
    status_code: 200,
    created_at: `2026-10-25T0${i % 10}:48:06Z`,
    team_id: TEAM_ID,
    user_id: MEMBER_ID,
    user_name: "Neel Shah",
    explanation: ["profile: chat, difficulty 0.84", "served gemini-pro-latest"],
  };
}

const team = {
  id: TEAM_ID,
  org_id: ORG_ID,
  name: "Aegis_testing",
  monthly_budget_mc: 20_000_000,
  created_at: "2026-10-21T12:00:00Z",
  default_routing_mode: null,
};

function members() {
  return [
    {
      user_id: OWNER_ID,
      email: "mahender.nakrani@aitglobalinc.example",
      name: "Mahender Nakrani",
      role: "owner",
      joined_at: "2026-10-21T12:00:00Z",
    },
    {
      user_id: MEMBER_ID,
      email: "neel.shah@aitglobalinc.example",
      name: "Neel Shah",
      role: "member",
      joined_at: "2026-10-21T12:00:00Z",
    },
  ];
}

function memberRows(empty: boolean) {
  if (empty) return [];
  return [
    {
      user_id: MEMBER_ID,
      user_name: "Neel Shah",
      user_email: "neel.shah@aitglobalinc.example",
      requests: 14,
      cache_hits: 3,
      input_tokens: 4700,
      output_tokens: 358,
      cached_input_tokens: 0,
      baseline_cost_mc: 3732,
      actual_cost_mc: 3570,
      gross_savings_mc: 169,
      passthrough_requests: 0,
      policy_requests: 0,
    },
  ];
}

const AUDIT = [
  {
    id: 3,
    org_id: ORG_ID,
    user_id: OWNER_ID,
    actor_name: "Mahender Nakrani",
    actor_email: "mahender.nakrani@aitglobalinc.example",
    action: "member.invited",
    resource_type: "user",
    resource_id: MEMBER_ID,
    metadata: { name: "Neel Shah", role: "member" },
    created_at: "2026-10-23T11:32:44Z",
  },
  {
    id: 2,
    org_id: ORG_ID,
    user_id: OWNER_ID,
    actor_name: "Mahender Nakrani",
    actor_email: "mahender.nakrani@aitglobalinc.example",
    action: "team.allocation_set",
    resource_type: "team",
    resource_id: TEAM_ID,
    metadata: { user_id: MEMBER_ID, limit_tokens: null, hard_limit: true },
    created_at: "2026-10-21T13:06:31Z",
  },
  {
    id: 1,
    org_id: ORG_ID,
    user_id: OWNER_ID,
    actor_name: "Mahender Nakrani",
    actor_email: "mahender.nakrani@aitglobalinc.example",
    action: "credential.added",
    resource_type: "provider_credential",
    resource_id: "2785ee30-0000-4000-8000-000000000000",
    metadata: { provider: "anthropic" },
    created_at: "2026-10-21T13:04:02Z",
  },
];

const FEATURES = {
  byok: true,
  savings: true,
  budgets: true,
  policies: true,
  team_management: true,
  enterprise: true,
};

/** The JSON body for one GET, or `undefined` for a path the mock does not know. */
function respond(
  path: string,
  search: URLSearchParams,
  role: Role,
  empty: boolean,
): unknown {
  const writer = role === "owner" || role === "admin";
  switch (path) {
    case "/api/auth/me":
      return { user: user(role), organization, role, is_admin: false };
    case "/api/billing/plan":
      return {
        plan: "enterprise",
        effective_plan: "enterprise",
        savings_share_bp: 0,
        savings_share_percent: 0,
        subscription_mc: 2_000_000_000,
        limits: {
          requests_per_minute: 10_000,
          monthly_request_allowance: null,
          byok: true,
        },
        features: FEATURES,
      };
    case "/api/org":
      return {
        organization,
        usage: {
          month_to_date_spend_mc: empty ? 0 : 3570,
          month_to_date_savings_mc: empty ? 0 : 169,
          month_to_date_requests: empty ? 0 : 14,
        },
        stored_key_copies: 1,
      };
    case "/api/usage/summary":
    case "/api/me/usage":
      return { ...summary(empty), user_id: user(role).id };
    case "/api/analytics/daily":
      return {
        period: { start: "2026-09-25T06:00:00Z", end: NOW },
        team_id: search.get("team_id"),
        days: days(empty),
      };
    case "/api/analytics/projects":
      return {
        period: { start: "2026-09-25T06:00:00Z", end: NOW },
        projects: empty
          ? []
          : [
              {
                team_id: TEAM_ID,
                team_name: "Aegis_testing",
                requests: 14,
                cache_hits: 3,
                input_tokens: 4700,
                output_tokens: 358,
                baseline_cost_mc: 3732,
                actual_cost_mc: 3570,
                gross_savings_mc: 169,
              },
            ],
      };
    case "/api/analytics/members":
      return {
        period: { start: "2026-09-25T06:00:00Z", end: NOW },
        team_id: search.get("team_id"),
        members: memberRows(empty),
      };
    case "/api/requests":
      return {
        requests: empty
          ? []
          : Array.from({ length: 12 }, (_, i) => requestRow(i + 1)),
      };
    case "/api/models":
      return {
        models: MODELS,
        count: MODELS.length,
        active_count: MODELS.length - 1,
        configured_providers: empty ? [] : ["anthropic", "google", "openai"],
        plan: "enterprise",
        plan_tier_ceiling: null,
      };
    case "/api/providers":
      return {
        providers: empty
          ? []
          : ["anthropic", "google", "openai"].map((provider, i) => ({
              id: `cred-${i}`,
              provider,
              key_hint: "a1b2",
              base_url: null,
              label: null,
              is_default: true,
              last_tested_at: NOW,
              last_test_ok: true,
              created_at: "2026-10-21T13:04:02Z",
            })),
      };
    case "/api/providers/health":
      return writer && !empty
        ? {
            providers: [
              {
                provider: "google",
                credentials: 1,
                reachable: 1,
                unreachable: 0,
                unchecked: 0,
                last_checked_at: NOW,
              },
            ],
            totals: {
              providers: 1,
              credentials: 1,
              reachable: 1,
              unreachable: 0,
              unchecked: 0,
            },
            checked_at: NOW,
            interval_hours: 6,
          }
        : { providers: [], totals: null, checked_at: null };
    case "/api/org/teams":
      return { teams: empty ? [] : [team] };
    case "/api/org/members":
      return { members: empty ? members().slice(0, 1) : members() };
    case "/api/budgets":
      return {
        budgets: empty
          ? []
          : [
              {
                id: "budget-1",
                org_id: ORG_ID,
                team_id: TEAM_ID,
                api_key_id: null,
                user_id: null,
                region: null,
                period: "monthly",
                limit_mc: 20_000_000,
                limit_tokens: null,
                hard_limit: true,
                created_at: "2026-10-21T13:06:31Z",
              },
            ],
      };
    case "/api/usage/anomalies":
      return {
        org_id: ORG_ID,
        observed_mc: empty ? 0 : 3570,
        baseline_mean_mc: 0,
        baseline_stddev_mc: 0,
        z_score: 0,
        is_anomalous: false,
        explanation:
          "Not enough history: 1 of 7 days needed before a baseline means anything.",
      };
    case "/api/usage/chargeback":
      return {
        org_id: ORG_ID,
        period_start: "2026-10-01T00:00:00Z",
        period_end: NOW,
        lines: empty
          ? []
          : [
              {
                cost_center: "Aegis_testing",
                requests: 14,
                spend_mc: 3570,
                savings_mc: 169,
                fee_mc: 0,
                share_percent: 100,
              },
            ],
        total_spend_mc: empty ? 0 : 3570,
        unattributed_mc: 0,
      };
    case "/api/billing/credits":
      return {
        balance_mc: 0,
        referral_code: "mahender-nakrani-a92066aa",
        referral_url:
          "https://aegis.example.com/signup?ref=mahender-nakrani-a92066aa-engineering-organisation",
        credit_per_referral_mc: 10_000_000,
        terms:
          "Both organisations receive credit once the referred org makes its first paid request.",
      };
    case "/api/audit-log":
      return {
        entries: empty ? [] : AUDIT,
        limit: Number(search.get("limit") ?? 50),
        offset: 0,
      };
    case "/api/auth/sso/connections":
      return {
        connection: null,
        scim_endpoint: "https://aegis.example.com/scim/v2",
      };
    case "/api/scim-tokens":
      return { tokens: [] };
    case "/api/org/settings/email":
      return { configured: false, provider: "none", source: "none" };
    case "/api/policies":
      return { policies: [] };
    case "/api/keys":
      return { keys: [], reveal_enabled: true };
    case "/api/key-requests":
      return { requests: [] };
  }
  if (path === `/api/org/teams/${TEAM_ID}/members`) {
    return {
      members: members().map((m) => ({
        user_id: m.user_id,
        email: m.email,
        name: m.name,
        role: m.role === "owner" ? "lead" : "member",
        allocation_tokens: null,
        allocation_mc: null,
        hard_limit: null,
        used_tokens: 0,
        used_mc: 0,
      })),
    };
  }
  if (path === `/api/org/teams/${TEAM_ID}/usage`) {
    return { ...summary(empty), team_id: TEAM_ID };
  }
  return undefined;
}

function json(route: Route, status: number, body: unknown) {
  return route.fulfill({
    status,
    contentType: "application/json",
    // The real gateway answers the dashboard's credentialed CORS requests like this.
    headers: {
      "access-control-allow-origin": route.request().headers()["origin"] ?? "*",
      "access-control-allow-credentials": "true",
    },
    body: JSON.stringify(body),
  });
}

/**
 * Serve the management API for `page`. Returns the list of `METHOD /path?query` strings
 * the page requested, for assertions about what a role asked for.
 */
export async function mockGateway(
  page: Page,
  options: MockOptions = {},
): Promise<string[]> {
  const role = options.role ?? "owner";
  const empty = options.empty ?? false;
  const failing = options.failing ?? [];
  const writer = role === "owner" || role === "admin";
  const seen: string[] = [];

  await page.route(isGatewayCall, async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    seen.push(`${request.method()} ${url.pathname}${url.search}`);

    if (request.method() === "OPTIONS") {
      return route.fulfill({
        status: 204,
        headers: {
          "access-control-allow-origin": request.headers()["origin"] ?? "*",
          "access-control-allow-credentials": "true",
          "access-control-allow-methods": "GET, POST, PATCH, PUT, DELETE",
          "access-control-allow-headers": "content-type",
        },
      });
    }
    if (failing.some((prefix) => url.pathname.startsWith(prefix))) {
      return json(route, 500, {
        error: {
          type: "internal_error",
          message:
            "An internal error occurred. If this persists, contact support with the request id.",
          docs_url: "",
        },
      });
    }
    const writerOnly =
      WRITER_ONLY_GETS.some((p) => url.pathname.startsWith(p)) ||
      (url.pathname === "/api/analytics/members" &&
        !url.searchParams.get("team_id"));
    if (!writer && writerOnly) {
      return json(route, 403, {
        error: {
          type: "forbidden",
          message: "insufficient permissions",
          docs_url: "",
        },
      });
    }
    if (request.method() !== "GET") {
      return json(route, 200, { ok: true });
    }
    const body = respond(url.pathname, url.searchParams, role, empty);
    if (body === undefined) {
      return json(route, 404, {
        error: { type: "not_found", message: "not found", docs_url: "" },
      });
    }
    return json(route, 200, body);
  });

  return seen;
}
