"use client";

import { useEffect, useMemo, useState } from "react";
import {
  Area,
  AreaChart,
  CartesianGrid,
  Legend,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";
import {
  api,
  type Budget,
  type CreditsResponse,
  type DailyUsageRow,
  type MyUsageResponse,
  type Team,
  type UsageSummaryResponse,
} from "@/lib/api";
import {
  Button,
  Card,
  EmptyState,
  LoadFailureState,
  LoadingState,
  ProjectTabs,
  SectionHeader,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { FirstKeyAction } from "@/components/first-key-action";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import { UsageMatrix } from "@/components/usage-matrix";
import {
  formatCount,
  formatTokens,
  formatUsd,
} from "@/lib/format";
import { exportToCsv, exportToJson } from "@/lib/export";
import { formatUsdTooltip, usdTickFormatter } from "@/lib/chart-format";

/**
 * Usage over time - the "savings ribbon".
 *
 * The chart plots what each day *would* have cost against what it actually did. The gap
 * between the two lines is the product, which is why they share an axis rather than being
 * shown as separate charts: the comparison is the point.
 *
 * The series comes from the analytics endpoint (`/api/analytics/daily`) - the same one the
 * Analytics page charts - narrowed to one project when a project is picked, rather than
 * the request log aggregated in the browser, which capped history at the last 1000
 * requests no matter how far back the chart claimed to reach.
 */
export default function UsagePage() {
  const [days, setDays] = useState<DailyUsageRow[]>([]);
  const [teamId, setTeamId] = useState("");
  const [teams, setTeams] = useState<Team[]>([]);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);

  // The whole tenant's daily series, independent of the project filter below - "per
  // tenant" usage and tokens, always visible regardless of which project's breakdown is
  // being read. Fetched once, separately, so switching projects never has to re-fetch
  // (or momentarily blank) this row.
  const [orgDays, setOrgDays] = useState<DailyUsageRow[]>([]);

  // Separate from the org-wide series above: what's attributed to the signed-in person
  // specifically, across every key issued to them. Loaded independently and allowed to
  // fail quietly - a service-account-only session has no "me" to report on, and that must
  // not block the rest of the page.
  const [myUsage, setMyUsage] = useState<MyUsageResponse | null>(null);

  // Comprehensive summary for the current filter scope (all projects or selected project)
  const [usageSummary, setUsageSummary] = useState<UsageSummaryResponse | null>(null);
  const [budgets, setBudgets] = useState<Budget[]>([]);
  const [credits, setCredits] = useState<CreditsResponse | null>(null);

  // Fetched once: the project list doesn't change while a filter is being adjusted, and an
  // org without the team-management feature simply gets an empty list and no filter.
  useEffect(() => {
    api
      .listTeams()
      .then((response) => setTeams(response.teams))
      .catch(() => setTeams([]));

    api
      .listBudgets()
      .then((response) => setBudgets(response.budgets))
      .catch(() => setBudgets([]));

    api
      .credits()
      .then((response) => setCredits(response))
      .catch(() => setCredits(null));
  }, []);

  useEffect(() => {
    api
      .analyticsDaily()
      .then((response) => setOrgDays(response.days))
      .catch(() => setOrgDays([]));
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setFailure(null);

    api
      .analyticsDaily(teamId || undefined)
      .then((response) => {
        if (cancelled) return;
        setDays(response.days);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load usage data."));
        setLoading(false);
      });

    (teamId ? api.projectUsage(teamId) : api.usageSummary())
      .then((response) => {
        if (!cancelled) setUsageSummary(response);
      })
      .catch(() => {
        if (!cancelled) setUsageSummary(null);
      });

    api
      .myUsage()
      .then((response) => {
        if (!cancelled) setMyUsage(response);
      })
      .catch(() => {
        // No "me" to report on for this credential - the org-wide view above still holds.
      });

    return () => {
      cancelled = true;
    };
  }, [teamId, attempt]);

  /** Daily points, oldest first, in the shape the chart and table read. */
  const daily = useMemo(
    () =>
      [...days]
        .sort((a, b) => a.day.localeCompare(b.day))
        .map((row) => ({
          day: row.day,
          label: row.day.slice(5),
          requests: row.requests,
          baseline: row.baseline_cost_mc,
          actual: row.actual_cost_mc,
          grossSavings: row.gross_savings_mc ?? Math.max(0, row.baseline_cost_mc - row.actual_cost_mc),
          baselineUsd: row.baseline_cost_mc / 1_000_000,
          actualUsd: row.actual_cost_mc / 1_000_000,
          inputTokens: row.input_tokens,
          outputTokens: row.output_tokens,
        })),
    [days],
  );

  const totals = useMemo(
    () =>
      daily.reduce(
        (accumulator, entry) => ({
          requests: accumulator.requests + entry.requests,
          baseline: accumulator.baseline + entry.baseline,
          actual: accumulator.actual + entry.actual,
          grossSavings: accumulator.grossSavings + entry.grossSavings,
          inputTokens: accumulator.inputTokens + entry.inputTokens,
          outputTokens: accumulator.outputTokens + entry.outputTokens,
        }),
        { requests: 0, baseline: 0, actual: 0, grossSavings: 0, inputTokens: 0, outputTokens: 0 },
      ),
    [daily],
  );

  // The always-visible "per tenant" row - the whole organisation, independent of
  // whichever project's breakdown is selected below.
  const orgTotals = useMemo(
    () =>
      orgDays.reduce(
        (accumulator, entry) => ({
          requests: accumulator.requests + entry.requests,
          baseline: accumulator.baseline + entry.baseline_cost_mc,
          actual: accumulator.actual + entry.actual_cost_mc,
          inputTokens: accumulator.inputTokens + entry.input_tokens,
          outputTokens: accumulator.outputTokens + entry.output_tokens,
        }),
        { requests: 0, baseline: 0, actual: 0, inputTokens: 0, outputTokens: 0 },
      ),
    [orgDays],
  );

  const activeBudget = useMemo(() => {
    if (teamId) {
      const match = budgets.find((b) => b.team_id === teamId);
      if (match) return match;
      const team = teams.find((t) => t.id === teamId);
      if (team?.monthly_budget_mc) {
        return { limit_mc: team.monthly_budget_mc } as Budget;
      }
      return null;
    }
    return budgets.find((b) => !b.team_id && !b.user_id && !b.api_key_id) ?? null;
  }, [budgets, teamId, teams]);

  const userBudget = useMemo(() => {
    if (!myUsage) return null;
    return budgets.find((b) => b.user_id === myUsage.user_id) ?? null;
  }, [budgets, myUsage]);

  const selectedProjectName =
    teams.find((team) => team.id === teamId)?.name ?? null;

  function handleExportCsv() {
    const headers = [
      "Day",
      "Requests",
      "Input Tokens",
      "Output Tokens",
      "Total Tokens",
      "Baseline Cost ($)",
      "Actual Cost ($)",
      "Gross Savings ($)",
    ];
    // Six decimals: micro-cents divided by a million are exact there, and the gateway's
    // own CSV exports use the same precision. Four rounded a $0.000169 day to 0.0002, so
    // a finance team summing the column could not reconcile it with the dashboard.
    const rows = daily.map((d) => [
      d.day,
      d.requests,
      d.inputTokens,
      d.outputTokens,
      d.inputTokens + d.outputTokens,
      d.baselineUsd.toFixed(6),
      d.actualUsd.toFixed(6),
      (d.grossSavings / 1_000_000).toFixed(6),
    ]);
    const scopeName = selectedProjectName
      ? selectedProjectName.toLowerCase().replace(/\s+/g, "_")
      : "organisation";
    exportToCsv(`${scopeName}_usage_export`, headers, rows);
  }

  function handleExportJson() {
    const scopeName = selectedProjectName
      ? selectedProjectName.toLowerCase().replace(/\s+/g, "_")
      : "organisation";
    exportToJson(`${scopeName}_usage_export`, {
      project: selectedProjectName || "All Projects",
      totals,
      daily,
    });
  }

  if (loading) {
    return (
      <>
        <SectionHeader title="Usage & Tokens" />
        <LoadingState label="Loading usage…" rows={4} />
      </>
    );
  }
  if (failure) {
    return (
      <>
        <SectionHeader title="Usage & Tokens" />
        <LoadFailureState failure={failure} onRetry={() => setAttempt((n) => n + 1)} />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        title="Usage & Tokens"
        description="What the organisation sent and received, and what it cost - the tenant total below, then a daily, per-project breakdown."
        action={
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={handleExportCsv}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
            >
              Export CSV
            </button>
            <button
              type="button"
              onClick={handleExportJson}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
            >
              Export JSON
            </button>
          </div>
        }
      />

      {teams.length > 0 && (
        <div className="mb-6">
          <ProjectTabs teams={teams} value={teamId} onChange={setTeamId} />
        </div>
      )}

      <div className="mb-6">
        <UsageMatrix
          data={{
            title: selectedProjectName
              ? `${selectedProjectName}: usage and budget`
              : "Organisation usage and budget",
            subtitle: selectedProjectName
              ? "How this project's requests were served, the tokens they used, and spend against its budget, last 30 days."
              : "How every project's requests were served, the tokens they used, and spend against the organisation budget, last 30 days.",
            totalRequests: usageSummary?.summary.requests ?? orgTotals.requests,
            cacheHits: usageSummary?.summary.cache_hits ?? 0,
            passthroughRequests: usageSummary?.summary.passthrough_requests ?? 0,
            policyRequests: usageSummary?.summary.policy_requests ?? 0,
            inputTokens: usageSummary?.summary.input_tokens ?? orgTotals.inputTokens,
            outputTokens: usageSummary?.summary.output_tokens ?? orgTotals.outputTokens,
            totalTokens:
              usageSummary?.derived.total_tokens ??
              orgTotals.inputTokens + orgTotals.outputTokens,
            budgetAllocatedMc: activeBudget?.limit_mc ?? null,
            budgetConsumedMc: usageSummary?.summary.actual_cost_mc ?? orgTotals.actual,
            creditsBalanceMc: credits?.balance_mc ?? null,
          }}
        />
      </div>

      {myUsage && myUsage.summary.requests > 0 && (
        <div className="mb-6">
          <UsageMatrix
            data={{
              title: "Your usage",
              subtitle: "Requests made with API keys issued to you, last 30 days.",
              totalRequests: myUsage.summary.requests,
              cacheHits: myUsage.summary.cache_hits,
              passthroughRequests:
                myUsage.summary.passthrough_requests ??
                myUsage.derived.passthrough_requests ??
                0,
              policyRequests:
                myUsage.summary.policy_requests ??
                myUsage.derived.policy_requests ??
                0,
              inputTokens: myUsage.summary.input_tokens,
              outputTokens: myUsage.summary.output_tokens,
              totalTokens:
                myUsage.derived.total_tokens ??
                myUsage.summary.input_tokens + myUsage.summary.output_tokens,
              budgetAllocatedMc: userBudget?.limit_mc ?? null,
              budgetConsumedMc: myUsage.summary.actual_cost_mc,
              creditsBalanceMc: credits?.balance_mc ?? null,
            }}
          />
        </div>
      )}

      {daily.length === 0 ? (
        <EmptyState
          title="No usage yet"
          description={
            selectedProjectName
              ? `No recorded traffic for ${selectedProjectName} in the last 30 days. Switch to All projects to see everything.`
              : "Send a request through the gateway and this chart fills in from the first day."
          }
          action={
            selectedProjectName ? (
              <Button variant="secondary" onClick={() => setTeamId("")}>
                Show all projects
              </Button>
            ) : (
              <FirstKeyAction />
            )
          }
        />
      ) : (
        <>
          <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">
            {selectedProjectName ? `${selectedProjectName}, by day` : "Every project, by day"}
          </h3>
          <Card className="p-6">
            <div className="flex flex-wrap items-baseline justify-between gap-4">
              <h3 className="text-sm font-medium text-[var(--color-ink)]">
                Spend vs baseline
              </h3>
              <div className="text-xs text-[var(--color-muted-light)]">
                <span className="tabular text-[var(--color-muted)]">
                  {formatCount(totals.requests)}
                </span>{" "}
                requests ·{" "}
                {totals.baseline >= totals.actual ? (
                  <>
                    <span className="tabular font-bold text-[var(--color-positive)]">
                      {formatUsd(totals.grossSavings)}
                    </span>{" "}
                    saved
                  </>
                ) : (
                  <>
                    <span className="tabular text-[var(--color-muted)]">
                      {formatUsd(totals.actual - totals.baseline)}
                    </span>{" "}
                    more than the requested models
                  </>
                )}
              </div>
            </div>

            <div className="mt-6 h-80">
              <ResponsiveContainer width="100%" height="100%">
                <AreaChart
                  data={daily}
                  margin={{ top: 4, right: 8, bottom: 4, left: 8 }}
                >
                  <defs>
                    <linearGradient id="baselineFill" x1="0" y1="0" x2="0" y2="1">
                      <stop
                        offset="0%"
                        stopColor="var(--color-muted-light)"
                        stopOpacity={0.25}
                      />
                      <stop
                        offset="100%"
                        stopColor="var(--color-muted-light)"
                        stopOpacity={0.02}
                      />
                    </linearGradient>
                    <linearGradient id="actualFill" x1="0" y1="0" x2="0" y2="1">
                      <stop
                        offset="0%"
                        stopColor="var(--color-accent)"
                        stopOpacity={0.3}
                      />
                      <stop
                        offset="100%"
                        stopColor="var(--color-accent)"
                        stopOpacity={0.02}
                      />
                    </linearGradient>
                  </defs>

                  <CartesianGrid
                    strokeDasharray="3 3"
                    stroke="var(--color-line)"
                    vertical={false}
                  />
                  <XAxis
                    dataKey="label"
                    stroke="var(--color-muted-light)"
                    fontSize={11}
                    tickLine={false}
                    axisLine={{ stroke: "var(--color-line)" }}
                  />
                  <YAxis
                    stroke="var(--color-muted-light)"
                    fontSize={11}
                    tickLine={false}
                    axisLine={false}
                    tickFormatter={usdTickFormatter(
                      Math.max(0, ...daily.map((d) => Math.max(d.baselineUsd, d.actualUsd))),
                    )}
                    width={72}
                  />
                  <Tooltip
                    contentStyle={{
                      backgroundColor: "var(--color-surface2)",
                      border: "1px solid var(--color-line-dark)",
                      borderRadius: "6px",
                      fontSize: "12px",
                    }}
                    labelStyle={{ color: "var(--color-ink)" }}
                    formatter={(value, name) => [formatUsdTooltip(value), name]}
                  />
                  <Legend
                    wrapperStyle={{ fontSize: "12px" }}
                    iconType="line"
                    iconSize={12}
                  />
                  <Area
                    type="monotone"
                    dataKey="baselineUsd"
                    name="Would have cost"
                    stroke="var(--color-muted-light)"
                    strokeDasharray="4 3"
                    fill="url(#baselineFill)"
                    strokeWidth={1.5}
                  />
                  <Area
                    type="monotone"
                    dataKey="actualUsd"
                    name="Actually cost"
                    stroke="var(--color-accent)"
                    fill="url(#actualFill)"
                    strokeWidth={2}
                  />
                </AreaChart>
              </ResponsiveContainer>
            </div>
          </Card>

          <Card className="mt-6 p-6">
            <h3 className="text-sm font-medium text-[var(--color-ink)]">Daily breakdown</h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              {formatTokens(totals.inputTokens)} input and{" "}
              {formatTokens(totals.outputTokens)} output tokens over this period.
            </p>
            {/* TableShell, like every other table: the hand-rolled one hid its scrollbar,
                leaving no sign at phone width that the columns past "Output" existed. */}
            <div className="mt-4">
              <TableShell>
                <thead>
                  <tr>
                    <Th>Day</Th>
                    <Th align="right">Requests</Th>
                    <Th align="right">Input</Th>
                    <Th align="right">Output</Th>
                    <Th align="right">Baseline</Th>
                    <Th align="right">Actual</Th>
                    <Th align="right">Saved</Th>
                  </tr>
                </thead>
                <tbody>
                  {[...daily].reverse().map((entry) => (
                    <tr key={entry.day}>
                      <Td mono className="whitespace-nowrap">
                        {entry.day}
                      </Td>
                      <Td align="right" mono>
                        {formatCount(entry.requests)}
                      </Td>
                      <Td align="right" mono muted>
                        {formatTokens(entry.inputTokens)}
                      </Td>
                      <Td align="right" mono muted>
                        {formatTokens(entry.outputTokens)}
                      </Td>
                      <Td align="right" mono muted>
                        {formatUsd(entry.baseline)}
                      </Td>
                      <Td align="right" mono>
                        {formatUsd(entry.actual)}
                      </Td>
                      <Td align="right" mono>
                        {entry.baseline > 0 && entry.baseline >= entry.actual ? (
                          <span className="font-bold text-[var(--color-positive)]">
                            {formatUsd(entry.grossSavings)}
                          </span>
                        ) : entry.baseline === 0 && entry.actual === 0 ? (
                          <span className="text-[var(--color-muted-light)]">$0.00</span>
                        ) : (
                          // Not "Aegis absorbs this overspend": the serving model's cost
                          // is billed as usual. What is true (metering/savings.rs) is that
                          // the saving floors at zero, so no fee applies to it.
                          <span
                            className="inline-flex items-center gap-1 whitespace-nowrap text-[var(--color-amber)]"
                            title="Routing chose a model that cost more than the one requested. The saving counts as zero, so no Aegis fee applies to it."
                          >
                            $0.00
                            <span className="rounded bg-[var(--color-amber-bg)] px-1 py-0.5 font-sans text-[9px] font-semibold text-[var(--color-amber)]">
                              Cost more
                            </span>
                          </span>
                        )}
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableShell>
            </div>
          </Card>
        </>
      )}
    </>
  );
}
