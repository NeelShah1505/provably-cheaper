"use client";

import { useParams, useRouter } from "next/navigation";
import { useEffect, useMemo, useState } from "react";
import {
  api,
  ApiError,
  ROUTING_MODES,
  type AdminOrgDetail,
  type ApiKey,
  type RoutingMode,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  ErrorState,
  SectionHeader,
  Stat,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { formatRelative, formatUsd } from "@/lib/format";

const PLANS = ["free", "pro", "team", "enterprise"] as const;

/** A small inline icon, matching the sidebar's stroke-icon language, so each section of
 *  this page reads at a glance rather than as an undifferentiated stack of cards. */
function SectionIcon({ path }: { path: string }) {
  return (
    <svg
      className="h-4 w-4 shrink-0 text-[var(--color-accent)]"
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
    >
      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d={path} />
    </svg>
  );
}

const ICON = {
  members: "M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z",
  projects: "M4 7v10c0 2 1 3 3 3h10c2 0 3-1 3-3V7c0-2-1-3-3-3H7C5 4 4 5 4 7zM4 10h16M10 4v16",
  keys: "M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z",
  budgets: "M3 6a2 2 0 012-2h14a2 2 0 012 2v2H3V6zm0 4h18v8a2 2 0 01-2 2H5a2 2 0 01-2-2v-8zm12 4h3",
} as const;

/**
 * One tenant's full detail, as staff - the "everything about this organisation" panel a
 * self-service org's own session builds from four separate pages
 * (`/team`, `/budgets`, `/policies`, `/settings`), assembled here from the same
 * `GET /api/admin/orgs/{id}` response that already joins them.
 *
 * Keys are grouped by project deliberately: a key belongs to at most one project, fixed
 * at creation, and this is the one screen that answers "which keys are pointed at which
 * project, at what rate limit and routing default" across the whole tenant - the org's
 * own `/keys` page narrows this to "yours plus shared" for anyone who isn't an owner or
 * admin, so staff need the unfiltered view to actually support a customer.
 */
export default function AdminOrgDetailPage() {
  const router = useRouter();
  const params = useParams<{ id: string }>();
  const orgId = params.id;

  const [detail, setDetail] = useState<AdminOrgDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [plan, setPlan] = useState<string>("free");
  const [defaultRoutingMode, setDefaultRoutingMode] = useState<RoutingMode | "">("");
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  async function load() {
    try {
      const response = await api.admin.orgDetail(orgId);
      setDetail(response);
      setPlan(response.organization.plan);
      setDefaultRoutingMode(response.organization.default_routing_mode ?? "");
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not load this tenant.",
      );
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [orgId]);

  // Keys grouped by the project they're scoped to, plus the shared/org-wide bucket for
  // keys naming no project - computed once per load rather than filtering the same array
  // repeatedly while rendering each project's card.
  const keysByTeam = useMemo(() => {
    const map = new Map<string, ApiKey[]>();
    const shared: ApiKey[] = [];
    for (const key of detail?.keys ?? []) {
      if (key.team_id) {
        const bucket = map.get(key.team_id) ?? [];
        bucket.push(key);
        map.set(key.team_id, bucket);
      } else {
        shared.push(key);
      }
    }
    return { byTeam: map, shared };
  }, [detail?.keys]);

  async function handleSave(event: React.FormEvent) {
    event.preventDefault();
    setSaving(true);
    setNotice(null);
    setError(null);
    try {
      await api.admin.updateOrg(orgId, {
        plan,
        default_routing_mode: defaultRoutingMode || undefined,
      });
      setNotice("Saved.");
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not save changes.",
      );
    } finally {
      setSaving(false);
    }
  }

  if (loading) {
    return <p className="text-sm text-[var(--color-muted-on-desk)]">Loading…</p>;
  }
  if (error && !detail) {
    return <ErrorState message={error} />;
  }
  if (!detail) {
    return null;
  }

  const { organization, budgets, policies, teams, members, keys } = detail;

  return (
    <>
      <SectionHeader
        eyebrow="Admin"
        title={organization.name}
        description={organization.slug}
        action={
          <Button variant="ghost" onClick={() => router.push("/admin/orgs")}>
            ← All tenants
          </Button>
        }
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}
      {notice && (
        <div className="mb-6 rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-3 text-xs font-bold text-[var(--color-ink)]">
          {notice}
        </div>
      )}

      <Card className="mb-6 p-5">
        <div className="mb-4 flex items-center gap-2">
          <Badge tone={plan === "free" ? "neutral" : "accent"}>{organization.plan}</Badge>
          <span className="text-xs font-medium text-[var(--color-muted-light)]">
            Savings share {(organization.savings_share_bp / 100).toFixed(0)}% · Created{" "}
            {formatRelative(organization.created_at)}
          </span>
        </div>
        <h3 className="mb-4 text-sm font-bold text-[var(--color-ink)]">Plan &amp; routing</h3>
        <form
          onSubmit={handleSave}
          className="grid gap-4 sm:grid-cols-[1fr_1fr_auto] sm:items-end"
        >
          <div>
            <label
              htmlFor="detail-plan"
              className="block text-sm font-medium text-[var(--color-muted)]"
            >
              Plan
            </label>
            <select
              id="detail-plan"
              value={plan}
              onChange={(event) => setPlan(event.target.value)}
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-sm capitalize text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
            >
              {PLANS.map((p) => (
                <option key={p} value={p} className="capitalize">
                  {p}
                </option>
              ))}
            </select>
          </div>
          <div>
            <label
              htmlFor="detail-mode"
              className="block text-sm font-medium text-[var(--color-muted)]"
            >
              Default routing mode
            </label>
            <select
              id="detail-mode"
              value={defaultRoutingMode}
              onChange={(event) =>
                setDefaultRoutingMode(event.target.value as RoutingMode | "")
              }
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-sm capitalize text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
            >
              <option value="">Unset</option>
              {ROUTING_MODES.map((mode) => (
                <option key={mode} value={mode} className="capitalize">
                  {mode}
                </option>
              ))}
            </select>
          </div>
          <Button type="submit" disabled={saving}>
            {saving ? "Saving…" : "Save"}
          </Button>
        </form>
        <p className="mt-3 text-xs font-medium leading-relaxed text-[var(--color-muted-light)]">
          The mode every project and key in this tenant falls back to when neither sets
          its own default, and the caller sends no{" "}
          <code className="font-mono">X-Aegis-Routing-Hint</code> header.
        </p>
      </Card>

      <div className="mb-6 grid gap-4 sm:grid-cols-4">
        <Stat label="Members" value={String(members.length)} />
        <Stat label="Projects" value={String(teams.length)} />
        <Stat label="API keys" value={String(keys.length)} />
        <Stat label="Budgets & policies" value={String(budgets.length + policies.length)} />
      </div>

      <div className="mb-6">
        <div className="mb-3 flex items-center gap-2">
          <SectionIcon path={ICON.members} />
          <h3 className="text-sm font-bold text-[var(--color-ink)]">Members</h3>
        </div>
        {members.length === 0 ? (
          <p className="text-xs font-medium text-[var(--color-muted-light)]">No members.</p>
        ) : (
          <TableShell>
            <thead>
              <tr>
                <Th>Member</Th>
                <Th>Role</Th>
                <Th>Joined</Th>
              </tr>
            </thead>
            <tbody>
              {members.map((member) => (
                <tr key={member.user_id}>
                  <Td>
                    <div className="font-bold text-[var(--color-ink)]">
                      {member.name ?? member.email}
                    </div>
                    {member.name && (
                      <div className="text-[11px] text-[var(--color-muted-light)]">
                        {member.email}
                      </div>
                    )}
                  </Td>
                  <Td>
                    <Badge tone={member.role === "owner" ? "accent" : "neutral"} size="sm">
                      {member.role}
                    </Badge>
                  </Td>
                  <Td muted>{formatRelative(member.joined_at)}</Td>
                </tr>
              ))}
            </tbody>
          </TableShell>
        )}
      </div>

      <div className="mb-6">
        <div className="mb-1 flex items-center gap-2">
          <SectionIcon path={ICON.projects} />
          <h3 className="text-sm font-bold text-[var(--color-ink)]">
            Projects &amp; their keys
          </h3>
        </div>
        <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
          Every project&rsquo;s budget and routing default, and every key scoped to it - its own
          rate limit and routing override, when it sets one.
        </p>
        {teams.length === 0 ? (
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            No projects yet.
          </p>
        ) : (
          <div className="space-y-3">
            {teams.map((team) => {
              const teamKeys = keysByTeam.byTeam.get(team.id) ?? [];
              return (
                <Card key={team.id} className="p-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <span className="text-sm font-bold text-[var(--color-ink)]">
                        {team.name}
                      </span>
                      <Badge
                        tone={team.default_routing_mode ? "accent" : "neutral"}
                        size="sm"
                      >
                        {team.default_routing_mode ?? "inherited routing"}
                      </Badge>
                    </div>
                    <span className="tabular font-mono text-xs text-[var(--color-muted-light)]">
                      {team.monthly_budget_mc === null
                        ? "uncapped"
                        : `${formatUsd(team.monthly_budget_mc)}/mo`}
                    </span>
                  </div>
                  {teamKeys.length === 0 ? (
                    <p className="mt-3 text-[11px] font-medium text-[var(--color-muted-light)]">
                      No keys scoped to this project yet.
                    </p>
                  ) : (
                    <ul className="mt-3 divide-y divide-[var(--color-line)] border-t border-[var(--color-line)]">
                      {teamKeys.map((key) => (
                        <li
                          key={key.id}
                          className="flex flex-wrap items-center justify-between gap-2 py-2"
                        >
                          <div className="min-w-0">
                            <span className="truncate text-xs font-bold text-[var(--color-ink)]">
                              {key.name}
                            </span>
                            <span className="ml-1.5 font-mono text-[11px] text-[var(--color-muted-light)]">
                              {key.key_prefix}…
                            </span>
                          </div>
                          <div className="flex shrink-0 items-center gap-1.5">
                            {key.revoked_at && (
                              <Badge tone="danger" size="sm">
                                revoked
                              </Badge>
                            )}
                            <Badge tone="neutral" size="sm">
                              {key.rate_limit_per_minute}/min
                            </Badge>
                            {key.default_routing_mode && (
                              <Badge tone="accent" size="sm">
                                {key.default_routing_mode}
                              </Badge>
                            )}
                          </div>
                        </li>
                      ))}
                    </ul>
                  )}
                </Card>
              );
            })}
          </div>
        )}
      </div>

      {keysByTeam.shared.length > 0 && (
        <div className="mb-6">
          <div className="mb-1 flex items-center gap-2">
            <SectionIcon path={ICON.keys} />
            <h3 className="text-sm font-bold text-[var(--color-ink)]">
              Shared / org-wide keys
            </h3>
          </div>
          <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
            Keys with no project - a real, supported state, not every key&rsquo;s default.
          </p>
          <TableShell>
            <thead>
              <tr>
                <Th>Name</Th>
                <Th>Key</Th>
                <Th>Rate limit</Th>
                <Th>Routing mode</Th>
                <Th>Last used</Th>
              </tr>
            </thead>
            <tbody>
              {keysByTeam.shared.map((key) => (
                <tr key={key.id}>
                  <Td>
                    <span className="font-bold text-[var(--color-ink)]">{key.name}</span>
                    {key.revoked_at && (
                      <span className="ml-2">
                        <Badge tone="danger" size="sm">
                          revoked
                        </Badge>
                      </span>
                    )}
                  </Td>
                  <Td mono muted>
                    {key.key_prefix}…
                  </Td>
                  <Td mono>{key.rate_limit_per_minute}/min</Td>
                  <Td muted={!key.default_routing_mode}>
                    {key.default_routing_mode ?? "inherited"}
                  </Td>
                  <Td muted>{formatRelative(key.last_used_at)}</Td>
                </tr>
              ))}
            </tbody>
          </TableShell>
        </div>
      )}

      <div>
        <div className="mb-3 flex items-center gap-2">
          <SectionIcon path={ICON.budgets} />
          <h3 className="text-sm font-bold text-[var(--color-ink)]">
            Budgets &amp; policies
          </h3>
        </div>
        {budgets.length === 0 && policies.length === 0 ? (
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            No budgets or policies configured.
          </p>
        ) : (
          <div className="grid gap-4 sm:grid-cols-2">
            {budgets.length > 0 && (
              <Card className="p-4">
                <div className="mb-2 text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
                  Budgets
                </div>
                <ul className="space-y-1.5">
                  {budgets.map((budget) => (
                    <li key={budget.id} className="text-xs text-[var(--color-ink)]">
                      {formatUsd(budget.limit_mc)} / {budget.period}
                      {budget.hard_limit ? " · hard" : " · soft"}
                    </li>
                  ))}
                </ul>
              </Card>
            )}
            {policies.length > 0 && (
              <Card className="p-4">
                <div className="mb-2 text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
                  Policies
                </div>
                <ul className="space-y-1.5">
                  {policies.map((policy) => (
                    <li key={policy.id} className="text-xs text-[var(--color-ink)]">
                      {policy.name}
                      {!policy.is_active && (
                        <span className="ml-1.5 text-[var(--color-muted-light)]">
                          (inactive)
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              </Card>
            )}
          </div>
        )}
      </div>
    </>
  );
}
