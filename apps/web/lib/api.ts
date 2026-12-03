/**
 * Typed client for the Aegis management API.
 *
 * # Why every call goes through here
 *
 * Session authentication is an HTTP-only cookie, which means `credentials: "include"` on
 * every request and no token ever reaching JavaScript. Centralising that removes the
 * possibility of a component fetching directly, forgetting the flag, and appearing to be
 * logged out for reasons nobody can reproduce.
 *
 * It also means the gateway error envelope is unwrapped in exactly one place, so a
 * component receives a real message ("budget exceeded: $12.40 of $10.00") rather than
 * "Request failed with status 402".
 */

/**
 * `NEXT_PUBLIC_AEGIS_API_URL` without trailing slashes, or `undefined` when it is unset or
 * empty.
 *
 * Every caller appends a path that starts with `/`, so `https://api.example.com/` would
 * send every call to `//api/...`, which the gateway's router does not match, and the
 * dashboard would look logged out (ST11 review). A trailing slash is an easy thing to
 * paste and harmless once dropped, so it is normalised here rather than refused; values
 * that cannot be repaired (whitespace, a query string, an IPv6 host) fail the build in
 * `gatewayUrlProblem()` (lib/security-headers.ts).
 */
function configuredApiUrl(): string | undefined {
  return process.env.NEXT_PUBLIC_AEGIS_API_URL?.replace(/\/+$/, "") || undefined;
}

function configuredSiteUrl(): string | undefined {
  return process.env.NEXT_PUBLIC_SITE_URL?.replace(/\/+$/, "") || undefined;
}

function normalizedOrigin(raw: string | undefined): string | undefined {
  if (!raw) return undefined;
  try {
    return new URL(raw).origin;
  } catch {
    return raw.replace(/\/+$/, "").toLowerCase();
  }
}

function browserOrigin(): string | undefined {
  if (typeof window === "undefined") return undefined;
  const { origin, protocol, hostname, port } = window.location;
  if (origin && origin !== "null") return origin.replace(/\/+$/, "");
  return `${protocol}//${hostname}${port ? `:${port}` : ""}`;
}

/** Base URL of the gateway. */
export function getApiUrl(): string {
  if (typeof window !== "undefined") {
    const configured = configuredApiUrl();
    if (configured) {
      return configured;
    }
    const hostname = window.location.hostname;
    const protocol = window.location.protocol;
    // When in browser, target port 8080 on the same host (localhost, LAN IP, or public VPS IP like 129.121.135.39).
    // This ensures requests remain same-site so SameSite=Lax session cookies are preserved.
    return `${protocol}//${hostname}:8080`;
  }
  return configuredApiUrl() ?? "http://localhost:8080";
}

/**
 * Public SDK base URLs displayed on `/connect` and `/docs`.
 *
 * When the dashboard and gateway share the same public origin (e.g. reverse proxy routes
 * `/api/*` on `https://aegis.aitglobalindia.com` to the gateway), external SDKs use
 * `<origin>/api/v1` (OpenAI) and `<origin>/api` (Anthropic). Separate-origin deployments
 * use `<apiOrigin>/v1` and `<apiOrigin>`. Pass `includeBrowserOrigin = false` during initial
 * state so SSR and initial client render match before `useEffect`.
 */
export function getConnectUrls(includeBrowserOrigin = true): {
  openaiBaseUrl: string;
  rawHost: string;
} {
  const configuredApi = configuredApiUrl();
  const siteOrBrowserOrigin =
    (includeBrowserOrigin ? browserOrigin() : undefined) ?? configuredSiteUrl();

  if (configuredApi) {
    const apiOrigin = normalizedOrigin(configuredApi);
    const pageOrigin = normalizedOrigin(siteOrBrowserOrigin);
    if (apiOrigin && pageOrigin && apiOrigin === pageOrigin) {
      return {
        rawHost: `${configuredApi}/api`,
        openaiBaseUrl: `${configuredApi}/api/v1`,
      };
    }
    return {
      rawHost: configuredApi,
      openaiBaseUrl: `${configuredApi}/v1`,
    };
  }

  const fallback = includeBrowserOrigin
    ? getApiUrl()
    : (configuredApiUrl() ?? "http://localhost:8080");
  return {
    rawHost: fallback,
    openaiBaseUrl: `${fallback}/v1`,
  };
}

export const API_URL = configuredApiUrl() ?? "http://localhost:8080";

/** The gateway error envelope, per MASTER_BUILD.md Part 12. */
export interface ApiErrorBody {
  error: {
    type: string;
    message: string;
    docs_url: string;
    upgrade_url?: string;
  };
}

/** An error from the gateway, carrying its machine-readable type. */
export class ApiError extends Error {
  readonly status: number;
  /** Stable error type, e.g. `budget_exceeded`. Branch on this, not the message. */
  readonly type: string;
  readonly docsUrl?: string;
  readonly upgradeUrl?: string;

  constructor(
    status: number,
    type: string,
    message: string,
    docsUrl?: string,
    upgradeUrl?: string,
  ) {
    super(message);
    Object.setPrototypeOf(this, ApiError.prototype);
    this.name = "ApiError";
    this.status = status;
    this.type = type;
    this.docsUrl = docsUrl;
    this.upgradeUrl = upgradeUrl;
  }

  /** True when the user needs to sign in again. */
  get isUnauthorized(): boolean {
    return this.status === 401;
  }
}

/** Check if an unknown caught error is an ApiError */
export function isApiError(caught: unknown): caught is ApiError {
  return (
    caught instanceof ApiError ||
    (caught instanceof Error && caught.name === "ApiError") ||
    (typeof caught === "object" && caught !== null && "status" in caught && "type" in caught)
  );
}

/** Extract a human-readable message from an unknown caught error */
export function getErrorMessage(caught: unknown, fallback: string): string {
  if (isApiError(caught)) {
    return caught.message || fallback;
  }
  if (caught instanceof Error && caught.message) {
    return caught.message;
  }
  if (
    typeof caught === "object" &&
    caught !== null &&
    "message" in caught &&
    typeof (caught as Record<string, unknown>).message === "string"
  ) {
    return (caught as { message: string }).message;
  }
  return fallback;
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  /** Server components must opt out of caching for per-user data. */
  cache?: RequestCache;
}

/**
 * Perform an API request.
 *
 * Throws {@link ApiError} on any non-2xx response so callers can use ordinary
 * try/catch rather than checking a status on every call site.
 */
export async function apiRequest<T>(
  path: string,
  options: RequestOptions = {},
): Promise<T> {
  const baseUrl = getApiUrl();
  const response = await fetch(`${baseUrl}${path}`, {
    method: options.method ?? "GET",
    headers: { "Content-Type": "application/json" },
    body: options.body === undefined ? undefined : JSON.stringify(options.body),
    // The session cookie is HTTP-only, so it only travels when credentials are included.
    credentials: "include",
    cache: options.cache ?? "no-store",
  });

  if (!response.ok) {
    let type = "unknown_error";
    let message = `Request failed with status ${response.status}`;
    let docsUrl: string | undefined;
    let upgradeUrl: string | undefined;

    try {
      const body = (await response.json()) as Partial<ApiErrorBody>;
      if (body.error) {
        type = body.error.type ?? type;
        message = body.error.message ?? message;
        docsUrl = body.error.docs_url;
        upgradeUrl = body.error.upgrade_url;
      }
    } catch {
      // A non-JSON error body (a proxy 502, say) leaves the status-based default,
      // which is still more useful than throwing a parse error over the real failure.
    }

    throw new ApiError(response.status, type, message, docsUrl, upgradeUrl);
  }

  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

// ---------------------------------------------------------------------------
// Response shapes
// ---------------------------------------------------------------------------

/** The five modes the routing ladder recognises, and their display order. */
export const ROUTING_MODES = [
  "auto",
  "quality",
  "balanced",
  "economy",
  "passthrough",
] as const;
export type RoutingMode = (typeof ROUTING_MODES)[number];

export interface Organization {
  id: string;
  name: string;
  slug: string;
  plan: string;
  savings_share_bp: number;
  billing_email: string | null;
  zero_retention: boolean;
  content_capture: boolean;
  region: string;
  created_at: string;
  /** Org-wide default routing mode — the last rung before "auto". `null` if unset. */
  default_routing_mode: RoutingMode | null;
  /** Org-wide default rate limit per minute for newly minted keys. */
  default_rate_limit_per_minute?: number | null;
  /** Org-wide default monthly budget in micro-cents for newly minted keys. */
  default_key_budget_mc?: number | null;
  /**
   * Whether new API keys keep an encrypted copy so they can be revealed later. Off by
   * default; only owners and admins can change it, and turning it off deletes every
   * stored copy (audit A-008). Absent from responses that did not load it.
   */
  allow_key_reveal?: boolean;
}

/** `GET /api/admin/orgs` — every tenant, staff-only, with a lightweight rollup so a
 *  platform operator can eyeball spend without opening each one individually. */
export interface AdminOrgSummary {
  id: string;
  name: string;
  slug: string;
  plan: string;
  savings_share_bp: number;
  created_at: string;
  month_to_date_spend_mc: number;
  month_to_date_requests: number;
}

/** `GET /api/admin/orgs/{id}` — one tenant's full detail: settings, budgets, policies,
 *  projects, and members, assembled from resources that already exist per-org. */
export interface AdminOrgDetail {
  organization: Organization;
  budgets: Budget[];
  policies: Policy[];
  teams: Team[];
  members: Member[];
  /** Every key in the tenant — the org's own `/keys` page narrows this to "yours plus
   *  shared" for anyone who isn't an owner or admin; staff see all of it here. */
  keys: ApiKey[];
}

/** One row of `GET /api/admin/audit` / `GET /api/audit-log.jsonl`. */
export interface AuditEntry {
  id: number;
  org_id: string;
  user_id: string | null;
  actor_name?: string | null;
  actor_email?: string | null;
  action: string;
  resource_type: string;
  resource_id: string | null;
  metadata: Record<string, unknown> | null;
  created_at: string;
}

/** `GET /api/audit-log` — a page of this organisation's own audit trail. */
export interface AuditLogResponse {
  entries: AuditEntry[];
  limit: number;
  offset: number;
}

/**
 * This organisation's configured OIDC connection, from `GET /api/auth/sso/connections`.
 * `null` (the field, not the response) when nothing is configured yet — a real, expected
 * state for an Enterprise org that hasn't set SSO up, not an error.
 */
export interface SsoConnection {
  protocol: "oidc";
  issuer: string;
  email_domain: string | null;
  is_active: boolean;
}

export interface SsoConnectionsResponse {
  connection: SsoConnection | null;
  /** The base SCIM URL a customer's identity provider is pointed at, alongside a token
   *  from {@link Api.createScimToken} — constant regardless of whether SSO is configured,
   *  since SCIM provisioning and SSO login are independent capabilities. */
  scim_endpoint: string;
}

export interface ScimToken {
  id: string;
  created_at: string;
  revoked_at: string | null;
}

export interface User {
  id: string;
  email: string;
  name: string | null;
  is_admin: boolean;
  email_verified_at: string | null;
  created_at: string;
  /** When this person finished (or skipped) the dashboard onboarding tour. `null` means
   *  never — this drives whether it auto-shows, not local storage, so it follows the
   *  person across devices. */
  onboarding_completed_at: string | null;
}

export interface ApiKey {
  id: string;
  org_id: string;
  team_id: string | null;
  /**
   * The person this key was issued to, if any. `null` is a shared project or service
   * key — a real answer, not missing data. Traffic on an assigned key is attributed to
   * that person in usage records.
   */
  assigned_to_user_id: string | null;
  name: string;
  key_prefix: string;
  rate_limit_per_minute: number;
  monthly_budget_mc: number | null;
  allowed_models: string[] | null;
  last_used_at: string | null;
  expires_at: string | null;
  revoked_at: string | null;
  created_at: string;
  /**
   * Mode this key uses when the caller sends no `X-Aegis-Routing-Hint` header. `null`
   * falls through to the team's default, then the org's, then `auto`.
   */
  default_routing_mode: RoutingMode | null;
  /**
   * Whether *you* can reveal this key now: the organisation allows key reveal, a copy is
   * stored, and you are its assignee (or, for a shared key, an owner or admin). The
   * gateway computes it per caller.
   */
  can_reveal?: boolean;
}

export interface KeyRequest {
  id: string;
  org_id: string;
  user_id: string;
  team_id: string | null;
  name: string;
  reason: string | null;
  monthly_budget_mc: number | null;
  status: "pending" | "approved" | "rejected";
  api_key_id: string | null;
  reviewed_by: string | null;
  reviewed_at: string | null;
  rejection_reason: string | null;
  created_at: string;
  requester_email?: string | null;
  team_name?: string | null;
}

export interface CreatedKey {
  /**
   * The full key. Shown once; retrievable later only if the organisation allows key
   * reveal (`metadata.can_reveal` says whether you can).
   */
  key: string;
  metadata: ApiKey;
  warning: string;
}

export interface UsageSummary {
  requests: number;
  cache_hits: number;
  input_tokens: number;
  output_tokens: number;
  baseline_cost_mc: number;
  actual_cost_mc: number;
  gross_savings_mc: number;
  aegis_fee_mc: number;
  /**
   * `gross_savings_mc`, decomposed by which lever explains it. Compression and caching are
   * each priced directly; routing absorbs whatever of the total those two don't explain,
   * so the three always sum to `gross_savings_mc` exactly — a residual, not three
   * independently-measured figures. Zero on every record predating this decomposition.
   */
  routing_savings_mc: number;
  compression_savings_mc: number;
  cache_savings_mc: number;
  passthrough_requests?: number;
  policy_requests?: number;
}

export interface UsageSummaryResponse {
  period: { start: string; end: string };
  summary: UsageSummary;
  derived: {
    savings_percent: number;
    cache_hit_rate: number;
    customer_net_mc: number;
    total_tokens?: number;
    passthrough_requests?: number;
    policy_requests?: number;
    savings_breakdown_mc: { routing: number; compression: number; cache: number };
  };
}

/** `GET /api/org/teams/{id}/usage` — one project's spend, for its lead or an org admin. */
export interface ProjectUsageResponse extends UsageSummaryResponse {
  team_id: string;
}

/** `GET /api/me/usage` — the caller's own attributed spend, across every key issued to them. */
export interface MyUsageResponse extends UsageSummaryResponse {
  user_id: string;
}

/**
 * One day in the analytics series. Days with no traffic are absent rather than zero —
 * the gateway returns only days that actually have records, so anything plotting this
 * fills its own gaps.
 */
export interface DailyUsageRow {
  /** `YYYY-MM-DD`. A date, not a timestamp — the gateway groups by calendar day in UTC. */
  day: string;
  requests: number;
  cache_hits: number;
  input_tokens: number;
  output_tokens: number;
  baseline_cost_mc: number;
  actual_cost_mc: number;
  gross_savings_mc: number;
}

/** `GET /api/analytics/daily` */
export interface DailyUsageResponse {
  period: { start: string; end: string };
  team_id: string | null;
  days: DailyUsageRow[];
}

/** One project's rollup. `team_id`/`team_name` are null for spend attributed to no project. */
export interface TeamUsageRow {
  team_id: string | null;
  team_name: string | null;
  requests: number;
  cache_hits: number;
  input_tokens: number;
  output_tokens: number;
  baseline_cost_mc: number;
  actual_cost_mc: number;
  gross_savings_mc: number;
}

/** `GET /api/analytics/projects` — org-wide, so writer-gated on the gateway. */
export interface ProjectAnalyticsResponse {
  period: { start: string; end: string };
  projects: TeamUsageRow[];
}

/**
 * One person's rollup. `user_id`/`user_name`/`user_email` are null for traffic from a
 * shared key with no assignee — real spend with nobody attached, reported rather than
 * dropped so the rows still sum to the organisation total.
 */
export interface MemberUsageRow {
  user_id: string | null;
  user_name: string | null;
  user_email: string | null;
  requests: number;
  cache_hits: number;
  input_tokens: number;
  output_tokens: number;
  /** Provider-side cache reads: input the model saw, billed at a discount. */
  cached_input_tokens: number;
  baseline_cost_mc: number;
  actual_cost_mc: number;
  gross_savings_mc: number;
  passthrough_requests?: number;
  policy_requests?: number;
}

/** `GET /api/analytics/members` */
export interface MemberAnalyticsResponse {
  period: { start: string; end: string };
  team_id: string | null;
  members: MemberUsageRow[];
}

/** One provider's credential reachability, from the periodic sweep. */
export interface ProviderHealthRow {
  provider: string;
  credentials: number;
  reachable: number;
  unreachable: number;
  /** Never probed. Unknown, not broken — must not render as a failure. */
  unchecked: number;
  last_checked_at: string | null;
}

/** `GET /api/providers/health` */
export interface ProviderHealthResponse {
  providers: ProviderHealthRow[];
  totals: {
    providers: number;
    credentials: number;
    reachable: number;
    unreachable: number;
    unchecked: number;
  } | null;
  /** When the most recent credential in this org was last checked. */
  checked_at: string | null;
  interval_hours?: number;
}

export interface RequestLogRow {
  request_id: string;
  requested_model: string;
  served_model: string;
  provider: string;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens?: number;
  /** Input tokens written into the provider's prompt cache on this request. Billed. */
  cache_write_tokens?: number;
  tokens_saved_by_compression?: number;
  baseline_cost_mc: number;
  actual_cost_mc: number;
  input_cost_mc?: number;
  output_cost_mc?: number;
  gross_savings_mc: number;
  latency_ms: number;
  cache_hit: boolean;
  cache_type: string | null;
  routing_reason: string;
  complexity_score_milli?: number | null;
  status_code: number;
  created_at: string;
  /** The project this request was attributed to, if the key that made it belongs to one. */
  team_id?: string | null;
  /** The person this request is attributed to, if the key was issued to them. */
  user_id?: string | null;
  /** That person's display name, resolved by the gateway via `LEFT JOIN users` — `null`
   *  when the request is unattributed or the user has since been deleted. */
  user_name?: string | null;
  /** The routing decision's own step-by-step explanation of itself, persisted since
   *  migration 0014. `null`/absent on a request that predates it, or on a path that built
   *  no explanation. */
  explanation?: string[] | null;
}

export interface ProviderCredential {
  id: string;
  provider: string;
  key_hint: string | null;
  base_url: string | null;
  label: string | null;
  is_default: boolean;
  last_tested_at: string | null;
  last_test_ok: boolean | null;
  created_at: string;
}

export interface OrgResponse {
  organization: Organization;
  usage: {
    month_to_date_spend_mc: number;
    month_to_date_savings_mc: number;
    month_to_date_requests: number;
  };
  /** Keys that still have a recoverable copy stored: what turning key reveal off deletes. */
  stored_key_copies?: number;
}

/** Keys of `BillingPlan.features` — matches `billing::features::Feature` on the gateway
 *  exactly. Add a nav item or gated page for a new feature by adding it there first;
 *  the frontend never hardcodes this mapping itself. */
export const PLAN_FEATURES = [
  "byok",
  "savings",
  "budgets",
  "policies",
  "team_management",
  "enterprise",
] as const;
export type PlanFeature = (typeof PLAN_FEATURES)[number];

export interface BillingPlan {
  /** The plan this org is billed on. Use it for anything about billing. */
  plan: string;
  /** The plan its features and limits are evaluated at: `plan` raised to the deployment's
   *  `AEGIS_PLAN_FLOOR` (a self-hosted install sets `enterprise`). Use it — or `features` —
   *  for anything that gates a page or control, never `plan`. Absent from an older
   *  gateway, where `plan` played both roles. */
  effective_plan?: string;
  savings_share_bp: number;
  savings_share_percent: number;
  subscription_mc: number;
  limits: {
    requests_per_minute: number;
    monthly_request_allowance: number | null;
    byok: boolean;
  };
  /** Every feature this org's plan includes, keyed by `PlanFeature`. Absent from a response
   *  predating this field on an unmigrated gateway — callers should treat a missing key the
   *  same as `false`, never assume it's included. */
  features?: Partial<Record<PlanFeature, boolean>>;
}

export interface EmailSettings {
  configured: boolean;
  provider: "smtp" | "resend" | "none";
  smtp_host?: string | null;
  smtp_port?: number;
  smtp_username?: string | null;
  smtp_secure?: string | null;
  from_email?: string | null;
  has_password?: boolean;
  has_api_key?: boolean;
  source: "database" | "environment" | "none";
}

export interface UpdateEmailSettingsPayload {
  provider: "smtp" | "resend" | "none";
  smtp_host?: string;
  smtp_port?: number;
  smtp_username?: string;
  smtp_password?: string;
  smtp_secure?: string;
  from_email?: string;
  resend_api_key?: string;
}

export interface TestEmailResponse {
  sent: boolean;
  provider: string;
  error?: string | null;
  recipient: string;
}

/** Why `/api/models` says a model cannot serve this organisation's requests
 *  (gateway `engine::reachability`). */
export type UnreachableReason =
  | "not_configured"
  | "not_listed_by_provider"
  | "retired"
  | "unpriced"
  | "unavailable"
  | "above_plan_tier"
  | "not_chat";

/** A short label for each reason, for badges. */
export const UNREACHABLE_LABELS: Record<UnreachableReason, string> = {
  not_configured: "Key needed",
  not_listed_by_provider: "Not on your key",
  retired: "Retired",
  unpriced: "Unpriced",
  unavailable: "Unavailable (24 h)",
  above_plan_tier: "Above your plan",
  not_chat: "Not a chat model",
};

export interface ModelPrice {
  model_id: string;
  provider: string;
  tier: "cheap" | "mid" | "premium" | "frontier";
  input_per_mtok_mc: number;
  output_per_mtok_mc: number;
  blended_per_mtok_mc: number;
  cheapest_in_tier_mc: number;
  potential_saving_pct: number;
  context_window: number;
  supports_vision: boolean;
  supports_tools: boolean;
  supports_chat?: boolean;
  modality?: string;
  is_active: boolean;
  /** Whether a request from the caller's organisation can actually be served by this model:
   *  current, priced, a chat model, its provider configured, listed by that provider for the
   *  org's own key, not answered "no such model" in the last 24 h, and within the plan's
   *  tier. It used to mean only "some credential reaches the provider". */
  is_reachable?: boolean;
  /** Why not, when {@link is_reachable} is false; `null` when it is reachable. */
  unreachable_reason?: UnreachableReason | null;
  /** Whether the caller's organisation's plan ceiling permits routing here directly. A
   *  real request to a model with this `false` is not refused — it is silently served by
   *  the best model the ceiling allows instead, the same substitution `/api/models`'s own
   *  "potential saving" framing already describes for tier comparisons generally. */
  within_plan_tier?: boolean;
  /** Where this price came from. A number nobody can trace is a number nobody should bill against. */
  source: string;
}

export interface Team {
  id: string;
  org_id: string;
  name: string;
  monthly_budget_mc: number | null;
  created_at: string;
  /** This project's default routing mode, for keys that set none of their own. */
  default_routing_mode: RoutingMode | null;
}

export interface Member {
  user_id: string;
  email: string;
  name: string | null;
  role: string;
  joined_at: string;
}

/** A person's standing within one project — distinct from `Member.role`, which is org-wide. */
export interface TeamMember {
  user_id: string;
  email: string;
  name: string | null;
  /** `"lead"` may manage this project's keys, budget, and routing default. `"member"` has
   *  read access to the project's own usage only. */
  role: "lead" | "member";
  /** This person's token allocation inside this project (ADR-013). `null` = no allocation:
   *  their spend is bounded by the project's own budget and the org ceiling only. */
  allocation_tokens: number | null;
  /** The money side of the same allocation. The gateway stores `i64::MAX` ("UNCAPPED_MC")
   *  for a token-only allocation — a value larger than JS's `MAX_SAFE_INTEGER`, which is
   *  exactly how the UI tells "no money cap" from a real one without a second boolean. */
  allocation_mc: number | null;
  /** Whether exhausting the allocation denies the request (`true`) or only alerts
   *  (`false`). `null` = no allocation. */
  hard_limit: boolean | null;
  /** Month-to-date tokens this person spent inside this project — attribution from
   *  `usage_records`, not the live enforcement counter, so it can lag the meter's
   *  denominator by the same margin as every other figure on the page. */
  used_tokens: number;
  /** Month-to-date spend by this person inside this project, micro-cents. */
  used_mc: number;
}

/**
 * One routing-policy rule. Matches `engine::policy::Rule` on the gateway: `when` accepts
 * `complexity` / `model_requested` / `team` / `requires_tools` / `min_input_tokens`,
 * `then` accepts `model_tier` / `max_model_tier` / `pin_model` / `deny` / `passthrough`.
 * A field the backend doesn't recognise is silently dropped by serde, not rejected — so a
 * typo here produces a rule that parses fine and matches nothing, which is exactly the
 * failure mode `RoutingPolicy::from_json`'s own doc comment warns about.
 */
export interface PolicyRule {
  when: Record<string, unknown>;
  then: Record<string, unknown>;
}

export interface Policy {
  id: string;
  org_id: string;
  name: string;
  rules: PolicyRule[];
  is_active: boolean;
  created_at: string;
}

export interface Budget {
  id: string;
  org_id: string;
  team_id: string | null;
  api_key_id: string | null;
  /** The person this budget caps — spend summed across every key issued to them. */
  user_id: string | null;
  region: string | null;
  period: string;
  limit_mc: number;
  /** An independent ceiling in tokens on this row's own scope. `null` caps money only. */
  limit_tokens: number | null;
  hard_limit: boolean;
  created_at: string;
}

export interface AnomalyReport {
  org_id: string;
  /** The spend being judged. */
  observed_mc: number;
  /** Mean daily spend over the baseline window. */
  baseline_mean_mc: number;
  baseline_stddev_mc: number;
  /** How many standard deviations from the mean. Zero when undefined. */
  z_score: number;
  is_anomalous: boolean;
  /** Why the detector reached its conclusion, in words an operator can act on. */
  explanation: string;
}

export interface ChargebackLine {
  cost_center: string;
  requests: number;
  spend_mc: number;
  savings_mc: number;
  fee_mc: number;
  /** Share of total organisation spend, as a percentage. */
  share_percent: number;
}

export interface ChargebackReport {
  org_id: string;
  period_start: string;
  period_end: string;
  lines: ChargebackLine[];
  total_spend_mc: number;
  /** Spend that could not be attributed to any cost center. */
  unattributed_mc: number;
}

export interface CreditsResponse {
  balance_mc: number;
  referral_code: string;
  referral_url: string;
  credit_per_referral_mc: number;
  terms: string;
}

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

export const api = {
  signup: (
    email: string,
    password: string,
    name?: string,
    plan?: string,
    orgName?: string,
  ) =>
    apiRequest<{
      user: User;
      organization: Organization;
      /** A paid plan the user picked but has not checked out for yet. */
      intended_plan?: string | null;
    }>("/api/auth/signup", {
      method: "POST",
      body: { email, password, name, plan, org_name: orgName },
    }),

  login: (email: string, password: string) =>
    apiRequest<{ user: User; organizations: Organization[] }>("/api/auth/login", {
      method: "POST",
      body: { email, password },
    }),

  acceptInvite: (token: string, password: string, name?: string) =>
    apiRequest<{ user: User; organizations: Organization[]; message: string }>(
      "/api/auth/accept-invite",
      {
        method: "POST",
        body: { token, password, name },
      },
    ),

  logout: () => apiRequest<{ ok: boolean }>("/api/auth/logout", { method: "POST" }),

  me: () =>
    apiRequest<{
      user: User | null;
      organization: Organization | null;
      role: string | null;
      is_admin: boolean;
    }>("/api/auth/me"),

  org: () => apiRequest<OrgResponse>("/api/org"),

  updateOrg: (input: {
    name?: string;
    billing_email?: string;
    zero_retention?: boolean;
    content_capture?: boolean;
    default_routing_mode?: RoutingMode;
    default_rate_limit_per_minute?: number | null;
    default_key_budget_mc?: number | null;
    /** `false` also deletes every stored key copy, irreversibly. Owner/admin only. */
    allow_key_reveal?: boolean;
  }) => apiRequest<Organization>("/api/org", { method: "PATCH", body: input }),

  getEmailSettings: () => apiRequest<EmailSettings>("/api/org/settings/email"),

  updateEmailSettings: (settings: UpdateEmailSettingsPayload) =>
    apiRequest<{ saved: boolean; provider: string; message: string }>(
      "/api/org/settings/email",
      { method: "POST", body: settings },
    ),

  testEmailDelivery: (to?: string) =>
    apiRequest<TestEmailResponse>("/api/org/settings/email/test", {
      method: "POST",
      body: { to },
    }),

  /** `reveal_enabled`: whether the organisation keeps recoverable key copies at all. */
  listKeys: () => apiRequest<{ keys: ApiKey[]; reveal_enabled?: boolean }>("/api/keys"),

  createKey: (input: {
    name: string;
    /**
     * The project this key belongs to. A key's project is set once, at creation, and
     * cannot be moved afterward — the gateway also verifies the project actually
     * belongs to the caller's own organisation, so an id from elsewhere is refused
     * with a 400 rather than silently scoping the key to a project it has no business
     * touching. Omit for a shared, org-wide key.
     */
    team_id?: string;
    rate_limit_per_minute?: number;
    monthly_budget_mc?: number;
    allowed_models?: string[];
    /**
     * Issue the key to a named person so their spend is attributed to them. Only an
     * owner or admin may name someone other than themselves; the gateway rejects it
     * otherwise, and rejects an assignee who is not a member of the organisation.
     */
    assigned_to_user_id?: string;
  }) => apiRequest<CreatedKey>("/api/keys", { method: "POST", body: input }),

  updateKey: (
    id: string,
    input: {
      name?: string;
      rate_limit_per_minute?: number;
      monthly_budget_mc?: number;
      allowed_models?: string[];
      /**
       * Explicitly return this key to "all configured providers." An empty
       * `allowed_models: []` does NOT mean this — the gateway treats an empty-but-present
       * allowlist as a total lockout — so clearing a scope must set this instead.
       */
      clear_allowed_models?: boolean;
      default_routing_mode?: RoutingMode;
    },
  ) => apiRequest<ApiKey>(`/api/keys/${id}`, { method: "PATCH", body: input }),

  revokeKey: (id: string) =>
    apiRequest<{ revoked: boolean }>(`/api/keys/${id}`, { method: "DELETE" }),

  deleteKey: (id: string) =>
    apiRequest<{ deleted: boolean }>(`/api/keys/${id}?permanent=true`, { method: "DELETE" }),

  revealKey: (id: string) =>
    apiRequest<{ id: string; name: string; api_key: string }>(`/api/keys/${id}/reveal`),

  listKeyRequests: () =>
    apiRequest<{ requests: KeyRequest[] }>("/api/key-requests"),

  createKeyRequest: (input: {
    name: string;
    reason?: string;
    team_id?: string;
    monthly_budget_mc?: number;
    api_key_id?: string;
  }) =>
    apiRequest<{ request: KeyRequest }>("/api/key-requests", {
      method: "POST",
      body: input,
    }),

  /**
   * `api_key` is the new key's plaintext only when the organisation kept no recoverable
   * copy of it (key reveal off): this response is then the only place it ever appears, and
   * the approver hands it over. With key reveal on it is null, because the key is the
   * requester's to reveal from their own Keys page (audit A-008); `warning` says so. Null
   * for a budget top-up too, which mints no key.
   */
  approveKeyRequest: (id: string) =>
    apiRequest<{
      request: KeyRequest;
      key: ApiKey;
      api_key: string | null;
      warning?: string | null;
    }>(`/api/key-requests/${id}/approve`, { method: "POST" }),

  rejectKeyRequest: (id: string, reason?: string) =>
    apiRequest<{ request: KeyRequest }>(`/api/key-requests/${id}/reject`, {
      method: "POST",
      body: { reason },
    }),

  usageSummary: (start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<UsageSummaryResponse>(
      `/api/usage/summary${query ? `?${query}` : ""}`,
    );
  },

  requests: (limit = 100, teamId?: string, userId?: string) => {
    const params = new URLSearchParams({ limit: String(limit) });
    if (teamId) params.set("team_id", teamId);
    if (userId) params.set("user_id", userId);
    return apiRequest<{ requests: RequestLogRow[] }>(`/api/requests?${params}`);
  },

  /** One request's full detail, including its decision trace. `/api/requests` itself is
   *  list-only — this is the drill-down a click on a row opens. */
  requestDetail: (requestId: string) =>
    apiRequest<RequestLogRow>(`/api/requests/${requestId}`),

  listProviders: () =>
    apiRequest<{ providers: ProviderCredential[] }>("/api/providers"),

  createProvider: (input: {
    provider: string;
    api_key: string;
    base_url?: string;
    label?: string;
  }) =>
    apiRequest<ProviderCredential>("/api/providers", {
      method: "POST",
      body: input,
    }),

  deleteProvider: (id: string) =>
    apiRequest<{ deleted: boolean }>(`/api/providers/${id}`, { method: "DELETE" }),

  /**
   * A deep test: sends a real completion, so it proves the key can actually *complete* and
   * costs a few tokens at the provider. Explicit user action only — the periodic sweep
   * behind {@link providerHealth} uses a free reachability probe instead.
   */
  testProvider: (id: string) =>
    apiRequest<{
      ok: boolean;
      provider: string;
      discovered_models?: string[];
      model_count?: number;
      error: string | null;
    }>(`/api/providers/${id}/test`, { method: "POST" }),

  /** Reachability of every configured credential, as of the last background sweep. */
  providerHealth: () => apiRequest<ProviderHealthResponse>("/api/providers/health"),

  billingPlan: () => apiRequest<BillingPlan>("/api/billing/plan"),

  /** Start a Stripe Checkout session for a self-serve plan; redirect to the returned URL. */
  checkout: (plan: "pro" | "team") =>
    apiRequest<{ checkout_url: string }>("/api/billing/checkout", {
      method: "POST",
      body: { plan },
    }),

  // ---------------------------------------------------------------------------
  // Enterprise: SSO, SCIM, audit log
  // ---------------------------------------------------------------------------

  /** This org's configured SSO connection, if any — owner/admin/member/viewer on any
   *  plan may read this (it's what a login screen would show), but only the write calls
   *  below are Enterprise-gated. */
  ssoConnection: () =>
    apiRequest<SsoConnectionsResponse>("/api/auth/sso/connections"),

  /** Configure (or reconfigure) this organisation's OIDC connection. `PUT` because the
   *  connection is a singleton per org — resubmitting after fixing a typo replaces it,
   *  never adds a second one. Enterprise plan + owner/admin only; a lower plan gets a
   *  403 `plan_restricted` even from the org's own owner. */
  setSsoConnection: (input: {
    issuer: string;
    client_id: string;
    client_secret: string;
    email_domain: string;
  }) =>
    apiRequest<{ connection: SsoConnection; scim_endpoint: string }>(
      "/api/auth/sso/connection",
      { method: "PUT", body: input },
    ),

  /** Turn SSO off. A soft disable — the configured issuer/client id survive so
   *  reconnecting doesn't mean typing them back in — so members provisioned only via
   *  SSO/SCIM keep their accounts and simply need a password reset to sign in again. */
  disableSso: () =>
    apiRequest<{ disabled: boolean }>("/api/auth/sso/connection", {
      method: "DELETE",
    }),

  listScimTokens: async (): Promise<{ tokens: ScimToken[] }> => {
    const res = await apiRequest<ScimToken[] | { tokens: ScimToken[] }>(
      "/api/scim-tokens",
    );
    if (Array.isArray(res)) {
      return { tokens: res };
    }
    return { tokens: res?.tokens ?? [] };
  },

  /** Issue a new SCIM provisioning token. The plaintext is in this response only, never
   *  retrievable again — hand it to the identity provider's SCIM configuration screen
   *  immediately, the same one-time-display discipline an API key follows. */
  createScimToken: () =>
    apiRequest<{ id: string; token: string; created_at: string }>(
      "/api/scim-tokens",
      { method: "POST" },
    ),

  revokeScimToken: (id: string) =>
    apiRequest<{ revoked: boolean }>(`/api/scim-tokens/${id}`, {
      method: "DELETE",
    }),

  /** A page of this org's own audit trail, for the in-dashboard viewer. Enterprise plan
   *  only — see `list_audit_log`'s own doc comment for why this is gated at all. */
  auditLog: (limit = 50, offset = 0) =>
    apiRequest<AuditLogResponse>(
      `/api/audit-log?limit=${limit}&offset=${offset}`,
    ),

  /** URL for the full JSONL export — a direct link (with credentials), so the browser
   *  handles the download rather than the app buffering the whole file in memory. */
  auditLogExportUrl: () => `${getApiUrl()}/api/audit-log.jsonl`,

  /** URL for the CSV export. A direct link, so the browser handles the download. */

  models: () =>
    apiRequest<{
      models: ModelPrice[];
      count: number;
      active_count: number;
      configured_providers?: string[];
      plan: string;
      /** `null` for a paid plan — no ceiling at all. `"cheap"` for Free. */
      plan_tier_ceiling: "cheap" | "mid" | "premium" | "frontier" | null;
    }>("/api/models"),

  listTeams: () => apiRequest<{ teams: Team[] }>("/api/org/teams"),

  createTeam: (
    name: string,
    monthly_budget_mc?: number | null,
    default_routing_mode?: RoutingMode,
  ) =>
    apiRequest<{ team: Team }>("/api/org/teams", {
      method: "POST",
      body: { name, monthly_budget_mc: monthly_budget_mc ?? null, default_routing_mode },
    }),

  updateTeam: (id: string, name: string) =>
    apiRequest<Team>(`/api/org/teams/${id}`, { method: "PATCH", body: { name } }),

  deleteTeam: (id: string) =>
    apiRequest<void>(`/api/org/teams/${id}`, { method: "DELETE" }),

  listTeamMembers: (teamId: string) =>
    apiRequest<{ members: TeamMember[] }>(`/api/org/teams/${teamId}/members`),

  /** Add a person to a project, or change their role in it if already a member. Org owner/admin only. */
  addTeamMember: (teamId: string, userId: string, role: "lead" | "member") =>
    apiRequest<{ member: TeamMember }>(`/api/org/teams/${teamId}/members`, {
      method: "POST",
      body: { user_id: userId, role },
    }),

  removeTeamMember: (teamId: string, userId: string) =>
    apiRequest<void>(`/api/org/teams/${teamId}/members/${userId}`, {
      method: "DELETE",
    }),

  /** Set or replace one person's allocation inside one project (ADR-013). At least one
   *  of tokens/money must be given; `hard_limit` decides whether exhaustion denies the
   *  next request or only alerts. The gateway invalidates its enforcement cache on the
   *  way out, so the new number is live immediately, not up to a minute later. */
  setMemberAllocation: (
    teamId: string,
    userId: string,
    input: { limit_tokens?: number | null; limit_mc?: number | null; hard_limit: boolean },
  ) =>
    apiRequest<{ allocation: Budget }>(
      `/api/org/teams/${teamId}/members/${userId}/allocation`,
      { method: "PUT", body: input },
    ),

  /** Remove one person's allocation in one project — their spend there falls back to the
   *  project's own budget and the org ceiling. 404s (honestly, as `ApiError`) when
   *  nothing was set. */
  clearMemberAllocation: (teamId: string, userId: string) =>
    apiRequest<{ cleared: boolean }>(
      `/api/org/teams/${teamId}/members/${userId}/allocation`,
      { method: "DELETE" },
    ),

  /** One project's spend — its lead's or an org admin's view. 404s for anyone else, not 403. */
  projectUsage: (teamId: string, start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<ProjectUsageResponse>(
      `/api/org/teams/${teamId}/usage${query ? `?${query}` : ""}`,
    );
  },

  /** Day-by-day usage for charting. `teamId` narrows to one project, access-checked. */
  analyticsDaily: (teamId?: string, start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (teamId) params.set("team_id", teamId);
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<DailyUsageResponse>(
      `/api/analytics/daily${query ? `?${query}` : ""}`,
    );
  },

  /** Every project's usage side by side. Org-wide, so writer-only — a lead gets 403. */
  analyticsProjects: (start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<ProjectAnalyticsResponse>(
      `/api/analytics/projects${query ? `?${query}` : ""}`,
    );
  },

  /**
   * Usage per person: requests, input/output tokens, cost, savings.
   *
   * Two different access rules on the gateway, by argument: with `teamId` this is
   * "who spent what in this project" and a project lead may call it; without it, this is
   * every person in the organisation and only an owner/admin may. A lead calling the
   * unscoped form gets 403, and a caller with no standing in `teamId` gets 404.
   */
  analyticsMembers: (teamId?: string, start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (teamId) params.set("team_id", teamId);
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<MemberAnalyticsResponse>(
      `/api/analytics/members${query ? `?${query}` : ""}`,
    );
  },

  /**
   * The caller's own attributed spend. Throws a 400 `ApiError` when the credential isn't
   * assigned to a person (an org-wide service key) — there is no "me" to report on.
   */
  myUsage: (start?: string, end?: string) => {
    const params = new URLSearchParams();
    if (start) params.set("start", start);
    if (end) params.set("end", end);
    const query = params.toString();
    return apiRequest<MyUsageResponse>(`/api/me/usage${query ? `?${query}` : ""}`);
  },

  /** Marks the onboarding tour seen, so it stops auto-showing. Replaying it from Settings
   *  is a purely client-side re-open of the same component — it does not call this again. */
  completeOnboarding: () =>
    apiRequest<{ onboarding_completed: boolean }>("/api/me/onboarding-complete", {
      method: "POST",
    }),

  listMembers: () => apiRequest<{ members: Member[] }>("/api/org/members"),

  inviteMember: (email: string, role: string, name?: string) =>
    apiRequest<{
      invited: string;
      role: string;
      user_id?: string;
      name?: string;
      invite_url?: string;
      email_sent?: boolean;
      email_provider?: string;
      email_error?: string | null;
    }>("/api/org/members/invite", { method: "POST", body: { email, role, name } }),

  removeMember: (userId: string) =>
    apiRequest<void>(`/api/org/members/${userId}`, { method: "DELETE" }),

  updateMember: (userId: string, data: { role?: string; name?: string }) =>
    apiRequest<{ updated: boolean; role?: string; name?: string }>(`/api/org/members/${userId}`, {
      method: "PATCH",
      body: data,
    }),

  updateMemberRole: (userId: string, role: string) =>
    apiRequest<{ updated: boolean; role: string }>(`/api/org/members/${userId}`, {
      method: "PATCH",
      body: { role },
    }),

  listPolicies: () => apiRequest<{ policies: Policy[] }>("/api/policies"),

  createPolicy: (name: string, rules: PolicyRule[]) =>
    apiRequest<{ policy: Policy }>("/api/policies", {
      method: "POST",
      body: { name, rules },
    }),

  deletePolicy: (id: string) =>
    apiRequest<void>(`/api/policies/${id}`, { method: "DELETE" }),

  listBudgets: () => apiRequest<{ budgets: Budget[] }>("/api/budgets"),

  createBudget: (input: {
    team_id?: string | null;
    api_key_id?: string | null;
    user_id?: string | null;
    region?: string | null;
    period: string;
    limit_mc: number;
    /** Independent ceiling in tokens on the same scope. Omit to cap money only. */
    limit_tokens?: number | null;
    hard_limit: boolean;
  }) => apiRequest<{ budget: Budget }>("/api/budgets", { method: "POST", body: input }),

  deleteBudget: (id: string) =>
    apiRequest<void>(`/api/budgets/${id}`, { method: "DELETE" }),

  anomalies: () => apiRequest<AnomalyReport>("/api/usage/anomalies"),

  chargeback: (start?: string, end?: string) => {
    const query = new URLSearchParams();
    if (start) query.set("start", start);
    if (end) query.set("end", end);
    const suffix = query.toString() ? `?${query}` : "";
    return apiRequest<ChargebackReport>(`/api/usage/chargeback${suffix}`);
  },

  chargebackCsvUrl: () => `${getApiUrl()}/api/usage/chargeback.csv`,

  credits: () => apiRequest<CreditsResponse>("/api/billing/credits"),

  claimReferral: (code: string) =>
    apiRequest<{ credited_mc: number; message: string }>("/api/billing/referral", {
      method: "POST",
      body: { code },
    }),

  savingsCsvUrl: () => `${getApiUrl()}/api/savings/report.csv`,

  /**
   * The internal admin console — `/api/admin/*`. Every call here 404s for a caller whose
   * session isn't `is_admin` (an internal surface deliberately doesn't confirm its own
   * existence to a caller who cannot use it), so a component built on these should only
   * ever render behind `useAuth().isAdmin`.
   */
  admin: {
    listOrgs: () =>
      apiRequest<{ organizations: AdminOrgSummary[] }>("/api/admin/orgs"),

    createOrg: (input: { name: string; plan?: string; owner_email?: string }) =>
      apiRequest<{
        organization: Organization;
        invite_url: string | null;
        email_sent: boolean | null;
      }>("/api/admin/orgs", { method: "POST", body: input }),

    orgDetail: (orgId: string) =>
      apiRequest<AdminOrgDetail>(`/api/admin/orgs/${orgId}`),

    updateOrg: (
      orgId: string,
      input: {
        plan?: string;
        name?: string;
        billing_email?: string;
        zero_retention?: boolean;
        content_capture?: boolean;
        default_routing_mode?: RoutingMode;
        default_rate_limit_per_minute?: number | null;
        default_key_budget_mc?: number | null;
      },
    ) =>
      apiRequest<Organization>(`/api/admin/orgs/${orgId}`, {
        method: "PATCH",
        body: input,
      }),

    /** Omit `orgId` for every organisation's entries at once (the console's "All
     *  tenants" view). */
    auditLog: (orgId?: string, limit?: number, offset?: number) => {
      const params = new URLSearchParams();
      if (orgId) params.set("org_id", orgId);
      if (limit) params.set("limit", String(limit));
      if (offset) params.set("offset", String(offset));
      const suffix = params.toString() ? `?${params}` : "";
      return apiRequest<{ org_id: string | null; entries: AuditEntry[] }>(
        `/api/admin/audit${suffix}`,
      );
    },

    metrics: () => apiRequest<Record<string, unknown>>("/api/admin/metrics"),
    routingIntelligence: () =>
      apiRequest<{ arms: Record<string, unknown>[] }>("/api/admin/routing"),
    pricingTable: () => apiRequest<Record<string, unknown>>("/api/admin/pricing"),
  },
};
