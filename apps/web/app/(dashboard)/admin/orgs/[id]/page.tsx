"use client";

import { useParams, useRouter } from "next/navigation";
import { useEffect, useState } from "react";
import { api, ApiError, ROUTING_MODES, type AdminOrgDetail, type RoutingMode } from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  ErrorState,
  SectionHeader,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { formatRelative, formatUsd } from "@/lib/format";

const PLANS = ["free", "pro", "team", "enterprise"] as const;

/**
 * One tenant's full detail, as staff — the "everything about this organisation" panel a
 * self-service org's own session builds from four separate pages
 * (`/team`, `/budgets`, `/policies`, `/settings`), assembled here from the same
 * `GET /api/admin/orgs/{id}` response that already joins them.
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

  const { organization, budgets, policies, teams, members } = detail;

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
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm capitalize text-[var(--color-ink)]"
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
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm capitalize text-[var(--color-ink)]"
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
          Savings share: {(organization.savings_share_bp / 100).toFixed(0)}% · Created{" "}
          {formatRelative(organization.created_at)}
        </p>
      </Card>

      <div className="mb-6 grid gap-4 sm:grid-cols-3">
        <Card className="p-4">
          <div className="text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
            Members
          </div>
          <div className="mt-1 text-2xl font-bold text-[var(--color-ink)]">
            {members.length}
          </div>
        </Card>
        <Card className="p-4">
          <div className="text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
            Projects
          </div>
          <div className="mt-1 text-2xl font-bold text-[var(--color-ink)]">
            {teams.length}
          </div>
        </Card>
        <Card className="p-4">
          <div className="text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
            Budgets &amp; policies
          </div>
          <div className="mt-1 text-2xl font-bold text-[var(--color-ink)]">
            {budgets.length + policies.length}
          </div>
        </Card>
      </div>

      <div className="mb-6">
        <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Members</h3>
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
        <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Projects</h3>
        {teams.length === 0 ? (
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            No projects yet.
          </p>
        ) : (
          <TableShell>
            <thead>
              <tr>
                <Th>Project</Th>
                <Th align="right">Monthly budget</Th>
                <Th>Default mode</Th>
              </tr>
            </thead>
            <tbody>
              {teams.map((team) => (
                <tr key={team.id}>
                  <Td>{team.name}</Td>
                  <Td align="right" mono muted={team.monthly_budget_mc === null}>
                    {team.monthly_budget_mc === null
                      ? "uncapped"
                      : formatUsd(team.monthly_budget_mc)}
                  </Td>
                  <Td muted={!team.default_routing_mode}>
                    {team.default_routing_mode ?? "inherited"}
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableShell>
        )}
      </div>

      <div>
        <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">
          Budgets &amp; policies
        </h3>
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
