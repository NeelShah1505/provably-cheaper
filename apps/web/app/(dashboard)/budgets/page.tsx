"use client";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  type AnomalyReport,
  type Budget,
  type Member,
  type Team,
  type TeamMember,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  DisclosureMeter,
  EmptyState,
  ErrorState,
  LoadFailureState,
  LoadingState,
  SectionHeader,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
  focusField,
  LinkButton,
} from "@/components/ui";
import { formatTokens, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";

// "weekly" is deliberately absent: the gateway only recognises daily and monthly, so
// offering it here was a form that could only ever fail on submit.
const PERIODS = ["daily", "monthly"] as const;

/** Used/limit as a percentage for a spend meter. A zero limit is "spend anything and
 *  you're at the cap", not a division by zero. */
function meterPct(used: number, limit: number): number {
  if (limit <= 0) return used > 0 ? 100 : 0;
  return (used / limit) * 100;
}

/** A token-only allocation stores the UNCAPPED_MC sentinel (i64::MAX) on the money side -
 *  a number larger than JS's MAX_SAFE_INTEGER, which is how "no money cap" is told from a
 *  real one without a second boolean. */
function moneyLimit(budget: Budget): number | null {
  return budget.limit_mc < Number.MAX_SAFE_INTEGER ? budget.limit_mc : null;
}

/**
 * Budgets and spend anomaly detection.
 *
 * These are two different safety nets and the page keeps them visually distinct because
 * they catch different failures. A budget catches spend above a line you chose. An
 * anomaly catches spend that is *within* the line but nothing like normal - the runaway
 * agent loop that burns a month of budget in an afternoon and is invisible until the
 * invoice arrives.
 *
 * Budgets themselves are grouped the way they are enforced: the organisation ceiling
 * first, then each project with its own cap and the per-person allocations inside it
 * (ADR-013) - the hierarchy a reader needs to answer "who can still spend, and where?"
 */
export default function BudgetsPage() {
  const { canWrite, planFeatures } = useAuth();
  const hasBudgets = planFeatures.budgets === true;
  const [budgets, setBudgets] = useState<Budget[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  // The org's true month-to-date spend (from GET /api/org, not a 30-day window) for the
  // ceiling meter; null until it loads, and the meter simply doesn't render.
  const [monthSpendMc, setMonthSpendMc] = useState<number | null>(null);
  // Rosters per project, for the per-member meters. Null per project when the call was
  // refused (a non-writer gets 404s on projects they have no standing in) - the rows
  // still render, without meters, rather than the page failing.
  const [rosters, setRosters] = useState<Record<string, TeamMember[] | null>>({});
  const [anomaly, setAnomaly] = useState<AnomalyReport | null>(null);
  const [loading, setLoading] = useState(true);
  // A failed *load* (the list could not be fetched) is a different thing from a failed
  // *action* below (`error`): the first replaces the list, the second sits above it.
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // "org", "team:<id>", or "person:<id>" - one control rather than a scope-type selector
  // plus a dependent second dropdown, to keep the form the same shape it already was.
  const [scope, setScope] = useState<string>("org");
  const [period, setPeriod] = useState<string>("monthly");
  const [limitUsd, setLimitUsd] = useState("500");
  const [limitTokens, setLimitTokens] = useState("");
  const [hardLimit, setHardLimit] = useState(true);

  async function load() {
    setFailure(null);
    try {
      // The anomaly report is advisory: if it fails, the budgets still matter and the
      // page should still render. So it is settled separately rather than rejecting the
      // whole load.
      const [budgetResponse, teamResponse, memberResponse, orgResponse] = await Promise.all([
        api.listBudgets(),
        api.listTeams(),
        api.listMembers(),
        api.org(),
      ]);
      setBudgets(budgetResponse.budgets);
      setTeams(teamResponse.teams);
      setMembers(memberResponse.members);
      setMonthSpendMc(orgResponse.usage.month_to_date_spend_mc);
      setError(null);

      // Per-person meters need each project's roster. Fetched only for writers (readers
      // get 404s on most rosters anyway), one failure per project rather than for the
      // page - the analytics page's pattern.
      if (canWrite) {
        const entries = await Promise.all(
          teamResponse.teams.map(async (team) => {
            try {
              const roster = await api.listTeamMembers(team.id);
              return [team.id, roster.members] as const;
            } catch {
              return [team.id, null] as const;
            }
          }),
        );
        setRosters(Object.fromEntries(entries));
      }

      try {
        setAnomaly(await api.anomalies());
      } catch {
        setAnomaly(null);
      }
    } catch (caught) {
      setFailure(describeLoadFailure(caught, "Could not load budgets."));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!hasBudgets) {
      setLoading(false);
      return;
    }
    void load();
    // canWrite is read inside load() to decide whether rosters are worth fetching.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasBudgets]);

  async function handleCreate(event: React.FormEvent) {
    event.preventDefault();

    const dollars = Number.parseFloat(limitUsd);
    if (!Number.isFinite(dollars) || dollars <= 0) {
      setError("Enter a budget limit greater than zero.");
      return;
    }
    const tokens = Number.parseInt(limitTokens, 10);
    if (limitTokens.trim() && (!Number.isFinite(tokens) || tokens <= 0)) {
      setError("The token limit must be a whole number greater than zero, or left blank.");
      return;
    }

    const [kind, id] = scope === "org" ? ["org", null] : scope.split(":");

    setSaving(true);
    try {
      await api.createBudget({
        team_id: kind === "team" ? id : null,
        user_id: kind === "person" ? id : null,
        period,
        // Dollars to micro-cents. Rounded once, here, so the integer that reaches the
        // server is exact - the server never sees a float.
        limit_mc: Math.round(dollars * 1_000_000),
        limit_tokens: limitTokens.trim() ? tokens : null,
        hard_limit: hardLimit,
      });
      setLimitUsd("500");
      setLimitTokens("");
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not create the budget.",
      );
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete(budget: Budget) {
    const confirmed = window.confirm(
      `Remove this ${budget.period} budget of ${formatUsd(budget.limit_mc)}? Spend will no longer be capped.`,
    );
    if (!confirmed) return;

    try {
      await api.deleteBudget(budget.id);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not remove the budget.",
      );
    }
  }

  function scopeLabel(budget: Budget): string {
    // Membership first: a row naming both a project and a person is that person's share
    // of that project, not a person-cap and not a project-cap - checking user_id first
    // would mislabel it as an org-wide person budget.
    if (budget.team_id && budget.user_id) {
      const person = members.find((m) => m.user_id === budget.user_id);
      const project = teams.find((t) => t.id === budget.team_id);
      const who = person ? (person.name ?? person.email) : "someone";
      return `${project?.name ?? "Project"} · ${who}`;
    }
    if (budget.api_key_id) return "Single API key";
    if (budget.user_id) {
      const person = members.find((m) => m.user_id === budget.user_id);
      return person ? `Person (org-wide) - ${person.name ?? person.email}` : "Person";
    }
    if (budget.region) return `Region - ${budget.region}`;
    if (!budget.team_id) return "Whole organisation";
    return "Project budget";
  }

  /** The meter cell for the org ceiling: true month-to-date spend vs the ceiling. */
  function orgMeter(budget: Budget) {
    const limit = moneyLimit(budget);
    if (monthSpendMc === null || limit === null) return null;
    const pct = meterPct(monthSpendMc, limit);
    return (
      <div className="w-44">
        <DisclosureMeter
          label={`${formatUsd(monthSpendMc)} / ${formatUsd(limit)} MTD`}
          committedPct={pct}
          tone={pct >= 90 ? "pending" : "verdict"}
        />
      </div>
    );
  }

  /** The meter cell for one person's allocation inside one project, from that project's
   *  roster. Null when there is no roster for the project or the row caps no tokens and
   *  no money. */
  function memberMeter(teamId: string, budget: Budget) {
    if (budget.user_id === null) return null;
    const memberRow = rosters[teamId]?.find((m) => m.user_id === budget.user_id);
    if (!memberRow) return null;
    const limit = moneyLimit(budget);
    return (
      <div className="w-44 space-y-1.5">
        {budget.limit_tokens !== null && (
          <DisclosureMeter
            label={`${memberRow.used_tokens.toLocaleString()} / ${budget.limit_tokens.toLocaleString()} tokens`}
            committedPct={meterPct(memberRow.used_tokens, budget.limit_tokens)}
            tone={
              meterPct(memberRow.used_tokens, budget.limit_tokens) >= 90
                ? "pending"
                : "verdict"
            }
          />
        )}
        {limit !== null && (
          <DisclosureMeter
            label={`${formatUsd(memberRow.used_mc)} / ${formatUsd(limit)}`}
            committedPct={meterPct(memberRow.used_mc, limit)}
            tone={meterPct(memberRow.used_mc, limit) >= 90 ? "pending" : "verdict"}
          />
        )}
      </div>
    );
  }

  function budgetTable(rows: Budget[], meter: (budget: Budget) => React.ReactNode) {
    return (
      <TableShell>
        <thead>
          <tr>
            <Th>Applies to</Th>
            <Th>Period</Th>
            <Th align="right">Money limit</Th>
            <Th align="right">Token limit</Th>
            <Th>This month</Th>
            <Th>Enforcement</Th>
            <Th align="right">
              <span className="sr-only">Actions</span>
            </Th>
          </tr>
        </thead>
        <tbody>
          {rows.map((budget) => {
            const meterCell = meter(budget);
            return (
              <tr key={budget.id}>
                <Td>{scopeLabel(budget)}</Td>
                <Td muted>
                  <span className="capitalize">{budget.period}</span>
                </Td>
                <Td align="right" mono muted={moneyLimit(budget) === null}>
                  {moneyLimit(budget) === null ? "-" : formatUsd(budget.limit_mc)}
                </Td>
                <Td align="right" mono muted={budget.limit_tokens === null}>
                  {budget.limit_tokens === null
                    ? "uncapped"
                    : formatTokens(budget.limit_tokens)}
                </Td>
                <Td>
                  {meterCell ?? (
                    <span className="text-[11px] text-[var(--color-muted-light)]">-</span>
                  )}
                </Td>
                <Td>
                  <Badge tone={budget.hard_limit ? "danger" : "neutral"} size="sm">
                    {budget.hard_limit ? "hard - rejects" : "soft - records"}
                  </Badge>
                </Td>
                <Td align="right">
                  {canWrite && (
                    <Button variant="danger" onClick={() => handleDelete(budget)}>
                      Remove
                    </Button>
                  )}
                </Td>
              </tr>
            );
          })}
        </tbody>
      </TableShell>
    );
  }

  if (!hasBudgets) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Budgets and spend alerts"
          description="Cap spend per project, per person, or org-wide - hard or soft."
        />
        <UpgradeRequired feature="Budgets" requiredPlan="Team" />
      </>
    );
  }

  // The grouping mirrors enforcement: the org ceiling bounds everything; each project
  // carries its own cap plus one row per member allocation inside it; anything else
  // (a key, a region, an org-wide person cap) is a scope outside that hierarchy.
  const orgBudgets = budgets.filter(
    (b) => !b.team_id && !b.user_id && !b.api_key_id && !b.region,
  );
  const otherBudgets = budgets.filter(
    (b) => !b.team_id && (b.user_id !== null || b.api_key_id !== null || b.region !== null),
  );
  const projectsWithBudgets = teams.filter((team) =>
    budgets.some((b) => b.team_id === team.id),
  );
  // Before the detector has enough history it reports a zero mean and spread. Showing
  // "Usual daily $0.00 · Deviation 0.0σ" and a full meter next to "not enough history"
  // (live QA, 2026-10-25) put three made-up-looking numbers beside the sentence that says
  // there is no baseline yet - so only today's figure and the explanation are shown.
  const anomalyHasBaseline =
    anomaly !== null && (anomaly.baseline_mean_mc > 0 || anomaly.baseline_stddev_mc > 0);

  return (
    <>
      <SectionHeader
        eyebrow="Governance"
        title="Budgets and spend alerts"
        description="The organisation ceiling bounds everything under it. Each project can carry its own cap, and each person inside a project their own token share. Limits are checked before a request reaches a provider."
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {anomaly && (
        <Card
          variant={anomaly.is_anomalous ? "warm" : "subtle"}
          className="mb-6 p-5"
        >
          <div className="flex flex-wrap items-start gap-3">
            {/* "Spend normal" beside "not enough history" (live QA) claimed a verdict
                the detector cannot make yet. */}
            <Badge tone={anomaly.is_anomalous ? "warn" : "neutral"}>
              {anomaly.is_anomalous
                ? "Unusual spend"
                : anomalyHasBaseline
                  ? "Spend normal"
                  : "Not enough history"}
            </Badge>
            <div className="min-w-0 flex-1">
              <p className="text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                {anomaly.explanation}
              </p>
              <dl className="mt-3 flex flex-wrap gap-x-8 gap-y-2">
                <div>
                  <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                    Today
                  </dt>
                  <dd className="font-mono text-sm font-bold text-[var(--color-ink)]">
                    {formatUsd(anomaly.observed_mc)}
                  </dd>
                </div>
                {anomalyHasBaseline && (
                  <>
                    <div>
                      <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                        Usual daily
                      </dt>
                      <dd className="font-mono text-sm font-bold text-[var(--color-muted)]">
                        {formatUsd(anomaly.baseline_mean_mc)}
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                        Deviation
                      </dt>
                      <dd className="font-mono text-sm font-bold text-[var(--color-muted)]">
                        {anomaly.z_score.toFixed(1)}&sigma;
                      </dd>
                    </div>
                  </>
                )}
              </dl>
              {anomalyHasBaseline && (
                <div className="mt-4 max-w-xs">
                  <DisclosureMeter
                    label="Today vs. usual daily spend"
                    tone={anomaly.is_anomalous ? "pending" : "verdict"}
                    committedPct={
                      anomaly.observed_mc > 0
                        ? Math.min(100, (Math.min(anomaly.observed_mc, anomaly.baseline_mean_mc) / anomaly.observed_mc) * 100)
                        : 100
                    }
                    reservedPct={
                      anomaly.observed_mc > anomaly.baseline_mean_mc
                        ? ((anomaly.observed_mc - anomaly.baseline_mean_mc) / anomaly.observed_mc) * 100
                        : 0
                    }
                  />
                  <p className="mt-1 text-[10px] text-[var(--color-muted-light)]">
                    Solid = normal range. Hatched = spend above the usual baseline.
                  </p>
                </div>
              )}
            </div>
          </div>
        </Card>
      )}

      {/* The form waits for the load: its scope list is built from the projects and
          people it fetches, and offering it half-filled invited a budget on the wrong
          scope. */}
      {loading || failure ? null : canWrite ? (
        <Card className="mb-8 p-5">
          <form onSubmit={handleCreate} className="space-y-4">
            <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
              <div>
                <label
                  htmlFor="scope"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Applies to
                </label>
                <select
                  id="scope"
                  value={scope}
                  onChange={(event) => setScope(event.target.value)}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                >
                  <option value="org">Whole organisation</option>
                  <optgroup label="Project">
                    {teams.map((team) => (
                      <option key={team.id} value={`team:${team.id}`}>
                        {team.name}
                      </option>
                    ))}
                  </optgroup>
                  <optgroup label="Person (org-wide)">
                    {members.map((member) => (
                      <option key={member.user_id} value={`person:${member.user_id}`}>
                        {member.name ?? member.email}
                      </option>
                    ))}
                  </optgroup>
                </select>
              </div>

              <div>
                <label
                  htmlFor="period"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Period
                </label>
                <select
                  id="period"
                  value={period}
                  onChange={(event) => setPeriod(event.target.value)}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] capitalize focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                >
                  {PERIODS.map((option) => (
                    <option key={option} value={option}>
                      {option}
                    </option>
                  ))}
                </select>
              </div>

              <div>
                <label
                  htmlFor="limit"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Limit (USD)
                </label>
                <input
                  id="limit"
                  type="number"
                  min="1"
                  step="1"
                  value={limitUsd}
                  onChange={(event) => setLimitUsd(event.target.value)}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-sm text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                />
              </div>

              <div>
                <label
                  htmlFor="limit-tokens"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Token ceiling <span className="font-normal text-[var(--color-muted-light)]">(optional)</span>
                </label>
                <input
                  id="limit-tokens"
                  type="number"
                  min="1"
                  step="1"
                  placeholder="Uncapped"
                  value={limitTokens}
                  onChange={(event) => setLimitTokens(event.target.value)}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-sm text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                />
              </div>
            </div>
            <p className="-mt-1 text-[11px] font-medium text-[var(--color-muted-light)]">
              A token ceiling is enforced independently of the dollar limit, on the same
              scope - a promotional rate or a very cheap model can be well under budget in
              dollars and still unbounded in tokens without one. To cap one person&rsquo;s
              share inside one project specifically, set it from that project&rsquo;s roster
              on Projects &amp; People.
            </p>

            <label className="flex items-start gap-2.5">
              <input
                type="checkbox"
                checked={hardLimit}
                onChange={(event) => setHardLimit(event.target.checked)}
                className="mt-0.5 h-3.5 w-3.5 accent-[var(--color-accent)]"
              />
              <span className="text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                <span className="font-bold text-[var(--color-ink)]">Hard limit.</span> Reject requests
                with HTTP 402 once the limit is reached. Leave this off to keep serving and
                only record the breach - safer for production traffic, more expensive when
                something goes wrong.
              </span>
            </label>

            <div className="flex justify-end">
              <Button type="submit" disabled={saving}>
                {saving ? "Creating…" : "Create budget"}
              </Button>
            </div>
          </form>
        </Card>
      ) : (
        <Card className="mb-8 p-4 bg-[var(--color-surface2)] border-[var(--color-line-dark)]">
          <div className="flex items-center gap-2.5 text-xs text-[var(--color-muted)] font-medium">
            <svg className="w-4 h-4 shrink-0 text-[var(--color-muted-light)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v2h8z" />
            </svg>
            <span>Read-only: only an organisation owner or admin can set or remove budgets.</span>
          </div>
        </Card>
      )}

      {loading ? (
        <LoadingState label="Loading budgets…" rows={4} />
      ) : failure ? (
        <LoadFailureState
          failure={failure}
          onRetry={() => {
            setLoading(true);
            void load();
          }}
          feature="Budgets"
          requiredPlan="Team"
        />
      ) : budgets.length === 0 ? (
        <EmptyState
          title="No budgets set"
          description={
            canWrite
              ? "Spend is currently uncapped. A monthly organisation budget puts an upper bound on the bill."
              : "Spend is currently uncapped. An owner or admin can add a monthly organisation budget to put an upper bound on the bill."
          }
          action={
            canWrite ? (
              <Button onClick={() => focusField("limit")}>Set a monthly budget</Button>
            ) : (
              <LinkButton href="/team" variant="secondary">See who can</LinkButton>
            )
          }
        />
      ) : (
        <div className="space-y-10">
          {orgBudgets.length > 0 && (
            <section>
              <h2 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
                Whole organisation
              </h2>
              <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
                The ceiling everything else is counted under. Projects and their members
                can be capped more tightly below it, never more loosely.
              </p>
              {budgetTable(orgBudgets, orgMeter)}
            </section>
          )}

          {projectsWithBudgets.map((team) => (
            <section key={team.id}>
              <h2 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
                {team.name}
              </h2>
              <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
                The project&rsquo;s own cap, then each member&rsquo;s share inside it.
                Meters are month-to-date from attributed usage.
              </p>
              {budgetTable(
                budgets.filter((b) => b.team_id === team.id),
                (budget) => memberMeter(team.id, budget),
              )}
            </section>
          ))}

          {otherBudgets.length > 0 && (
            <section>
              <h2 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
                Other scopes
              </h2>
              <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
                Caps that sit outside the project hierarchy - a single key, a region, or a
                person across every project.
              </p>
              {budgetTable(otherBudgets, () => null)}
            </section>
          )}
        </div>
      )}
    </>
  );
}
