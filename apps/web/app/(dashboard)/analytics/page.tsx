"use client";

import { useEffect, useMemo, useState } from "react";
import {
  Area,
  AreaChart,
  Bar,
  BarChart,
  CartesianGrid,
  Legend,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";
import {
  api,
  type DailyUsageRow,
  type TeamUsageRow,
  type Team,
  type UsageSummaryResponse,
} from "@/lib/api";
import {
  AccessNotice,
  Button,
  Card,
  EmptyState,
  ErrorState,
  LoadFailureState,
  LoadingState,
  ProjectTabs,
  SavingsBreakdownBar,
  SectionHeader,
  Stat,
  TableShell,
  Td,
  Th,
  LinkButton,
} from "@/components/ui";
import { FirstKeyAction } from "@/components/first-key-action";
import {
  formatCount,
  formatPercent,
  formatTokens,
  formatUsd,
} from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { formatUsdTooltip, usdTickFormatter } from "@/lib/chart-format";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";

const MICRO_CENTS_PER_USD = 1_000_000;

/** Ranges the picker offers, in days back from now. */
const RANGES = [
  { label: "7 days", days: 7 },
  { label: "30 days", days: 30 },
  { label: "90 days", days: 90 },
] as const;

/**
 * Analytics - the day-by-day view.
 *
 * The other reporting pages each answer one question about a single period: `/usage` says
 * what this month cost, `/savings` says what the levers saved. Neither shows a *trend*, and
 * neither compares projects against each other. That is this page's whole job.
 *
 * Two calls, deliberately not merged into one endpoint: the daily series is readable by any
 * member (and narrows to a single project when a lead asks for one), while the
 * project comparison is org-wide and writer-gated. A project lead therefore sees this page
 * with the chart populated and the comparison table replaced by a note, rather than an
 * error - which is the honest rendering of what they are allowed to know.
 */
export default function AnalyticsPage() {
  const { canWrite } = useAuth();

  const [days, setDays] = useState<number>(30);
  const [teamId, setTeamId] = useState("");
  const [teams, setTeams] = useState<Team[]>([]);

  const [series, setSeries] = useState<DailyUsageRow[]>([]);
  const [projects, setProjects] = useState<TeamUsageRow[] | null>(null);
  // Cache hit rate and the savings-by-lever split - neither is derivable from the daily
  // series alone (a day's row has no cache or lever breakdown), so this is a second,
  // small call: the org-wide summary when no project is picked, that project's own
  // summary otherwise. Both shapes are `UsageSummaryResponse`, so one piece of state
  // serves either scope.
  const [summary, setSummary] = useState<UsageSummaryResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // An owner/admin whose project comparison failed to load sees that failure in its own
  // section - not the "owner and admin view" note meant for people without the role.
  const [projectsFailed, setProjectsFailed] = useState(false);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);

  // Fetched once: the project list doesn't change while a range is being adjusted, and an
  // org with no team-management feature simply gets an empty list and no filter control.
  useEffect(() => {
    api
      .listTeams()
      .then((response) => setTeams(response.teams))
      .catch(() => setTeams([]));
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setFailure(null);
    setProjectsFailed(false);

    const end = new Date();
    const start = new Date(end.getTime() - days * 24 * 60 * 60 * 1000);
    const startIso = start.toISOString();
    const endIso = end.toISOString();

    Promise.all([
      api.analyticsDaily(teamId || undefined, startIso, endIso),
      // A lead may read the series but not the org-wide comparison. Swallowing the
      // rejection here keeps the page useful for them instead of failing the whole view.
      canWrite
        ? api.analyticsProjects(startIso, endIso).catch(() => {
            if (!cancelled) setProjectsFailed(true);
            return null;
          })
        : Promise.resolve(null),
      (teamId
        ? api.projectUsage(teamId, startIso, endIso)
        : api.usageSummary(startIso, endIso)
      ).catch(() => null),
    ])
      .then(([daily, byProject, summaryResponse]) => {
        if (cancelled) return;
        setSeries(daily.days);
        setProjects(byProject?.projects ?? null);
        setSummary(summaryResponse);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load analytics."));
        setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [days, teamId, canWrite, attempt]);

  // Days with no traffic come back absent, not zero. Filling them here rather than on the
  // gateway keeps the API honest about what it actually recorded, while the chart still
  // shows a flat line through a quiet weekend instead of joining Friday straight to Monday.
  const chartData = useMemo(() => {
    if (series.length === 0) return [];

    const byDay = new Map(series.map((row) => [row.day, row]));
    const firstRow = series.at(0);
    const lastRow = series.at(-1);
    if (!firstRow || !lastRow) return [];
    const first = new Date(`${firstRow.day}T00:00:00Z`);
    const last = new Date(`${lastRow.day}T00:00:00Z`);
    const filled: {
      day: string;
      label: string;
      spentUsd: number;
      savedUsd: number;
      requests: number;
    }[] = [];

    for (let d = new Date(first); d <= last; d.setUTCDate(d.getUTCDate() + 1)) {
      const key = d.toISOString().slice(0, 10);
      const row = byDay.get(key);
      filled.push({
        day: key,
        label: key.slice(5), // MM-DD - the year is already implied by the range picker.
        spentUsd: (row?.actual_cost_mc ?? 0) / MICRO_CENTS_PER_USD,
        savedUsd: (row?.gross_savings_mc ?? 0) / MICRO_CENTS_PER_USD,
        requests: row?.requests ?? 0,
      });
    }
    return filled;
  }, [series]);

  const totals = useMemo(() => {
    const spend = series.reduce((sum, row) => sum + row.actual_cost_mc, 0);
    const saved = series.reduce((sum, row) => sum + row.gross_savings_mc, 0);
    const baseline = series.reduce((sum, row) => sum + row.baseline_cost_mc, 0);
    const requests = series.reduce((sum, row) => sum + row.requests, 0);
    const tokens = series.reduce(
      (sum, row) => sum + row.input_tokens + row.output_tokens,
      0,
    );
    const activeDays = series.length;
    return {
      spend,
      saved,
      requests,
      tokens,
      activeDays,
      savingsPercent: baseline > 0 ? (saved / baseline) * 100 : 0,
      dailyAverage: activeDays > 0 ? Math.round(spend / activeDays) : 0,
    };
  }, [series]);

  const projectRows = useMemo(() => {
    if (!projects) return [];
    const total = projects.reduce((sum, row) => sum + row.actual_cost_mc, 0);
    return projects.map((row) => ({
      ...row,
      share: total > 0 ? (row.actual_cost_mc / total) * 100 : 0,
      savingsPercent:
        row.baseline_cost_mc > 0
          ? (row.gross_savings_mc / row.baseline_cost_mc) * 100
          : 0,
      spentUsd: row.actual_cost_mc / MICRO_CENTS_PER_USD,
      savedUsd: row.gross_savings_mc / MICRO_CENTS_PER_USD,
      name: row.team_name ?? "Unattributed",
    }));
  }, [projects]);

  const selectedProjectName =
    teams.find((team) => team.id === teamId)?.name ?? null;

  return (
    <>
      <SectionHeader
        title="Analytics"
        description={
          selectedProjectName
            ? `Daily spend, savings and traffic for ${selectedProjectName}.`
            : "Daily spend, savings and traffic across the organisation, cache hit rate, and how each project compares."
        }
        action={
          <select
            id="analytics-range"
            value={days}
            onChange={(event) => setDays(Number(event.target.value))}
            className="rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-xs font-bold text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
            aria-label="Time range"
          >
            {RANGES.map((range) => (
              <option key={range.days} value={range.days}>
                Last {range.label}
              </option>
            ))}
          </select>
        }
      />

      {teams.length > 0 && (
        <div className="mb-6">
          <ProjectTabs teams={teams} value={teamId} onChange={setTeamId} />
        </div>
      )}

      {failure ? (
        <LoadFailureState failure={failure} onRetry={() => setAttempt((n) => n + 1)} />
      ) : loading ? (
        <LoadingState label="Loading analytics…" rows={5} />
      ) : series.length === 0 ? (
        <EmptyState
          title="No traffic in this period"
          description={
            teamId
              ? "This project has no recorded requests in the selected range. Try a longer range, or “All projects”."
              : "Once requests flow through the gateway, this page fills in day by day."
          }
          action={
            teamId ? (
              <Button variant="secondary" onClick={() => setTeamId("")}>
                Show all projects
              </Button>
            ) : days < 90 ? (
              <Button variant="secondary" onClick={() => setDays(90)}>
                Show the last 90 days
              </Button>
            ) : (
              <FirstKeyAction />
            )
          }
        />
      ) : (
        <>
          <div className="mb-6 grid gap-4 sm:grid-cols-2 lg:grid-cols-5">
            <Stat label="Spend" value={formatUsd(totals.spend)} />
            <Stat
              label="Saved"
              value={formatUsd(totals.saved)}
              sublabel={`${formatPercent(totals.savingsPercent)} of baseline`}
            />
            <Stat label="Requests" value={formatCount(totals.requests)} />
            <Stat
              label="Cache hit rate"
              value={
                summary
                  ? formatPercent(summary.derived.cache_hit_rate)
                  : "-"
              }
              sublabel="answered from cache, no provider call"
            />
            {/* Averaged over the days that had traffic (the series has no row for a
                quiet day), so the sublabel says which days it divides by. */}
            <Stat
              label="Daily average"
              value={formatUsd(totals.dailyAverage)}
              sublabel={`over ${formatCount(totals.activeDays)} day${totals.activeDays === 1 ? "" : "s"} with traffic · ${formatTokens(totals.tokens)} tokens`}
            />
          </div>

          {summary && summary.summary.gross_savings_mc > 0 && (
            <Card className="mb-6 p-6">
              <h3 className="text-sm font-medium text-[var(--color-ink)]">
                Where the savings came from
              </h3>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                {selectedProjectName ?? "The organisation"}&rsquo;s gross savings split by
                lever, for this period. Compression and caching are each priced directly;
                routing absorbs whatever of the total those two don&rsquo;t explain.
              </p>
              <div className="mt-5">
                <SavingsBreakdownBar
                  breakdown={summary.derived.savings_breakdown_mc}
                  total={summary.summary.gross_savings_mc}
                />
              </div>
            </Card>
          )}

          <Card className="p-6">
            <h3 className="text-sm font-medium text-[var(--color-ink)]">
              Spend and savings by day
            </h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              Days without traffic are plotted as zero rather than skipped.
            </p>
            <div className="mt-6 h-72">
              <ResponsiveContainer width="100%" height="100%">
                <AreaChart
                  data={chartData}
                  margin={{ top: 4, right: 8, bottom: 4, left: 8 }}
                >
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
                    minTickGap={16}
                  />
                  <YAxis
                    stroke="var(--color-muted-light)"
                    fontSize={11}
                    tickLine={false}
                    axisLine={false}
                    tickFormatter={usdTickFormatter(
                      Math.max(0, ...chartData.map((d) => Math.max(d.spentUsd, d.savedUsd))),
                    )}
                    width={72}
                  />
                  <Tooltip
                    cursor={{ fill: "var(--color-surface)" }}
                    contentStyle={{
                      backgroundColor: "var(--color-surface2)",
                      border: "1px solid var(--color-line-dark)",
                      borderRadius: "6px",
                      fontSize: "12px",
                    }}
                    labelStyle={{ color: "var(--color-ink)" }}
                    formatter={(value, name) => [formatUsdTooltip(value), name]}
                  />
                  <Legend wrapperStyle={{ fontSize: "12px" }} iconType="square" iconSize={8} />
                  <Area
                    type="monotone"
                    dataKey="spentUsd"
                    name="Spent"
                    stroke="var(--color-ink)"
                    fill="var(--color-surface2)"
                    strokeWidth={1.5}
                  />
                  <Area
                    type="monotone"
                    dataKey="savedUsd"
                    name="Saved"
                    stroke="var(--color-positive)"
                    fill="var(--color-positive-bg)"
                    strokeWidth={1.5}
                  />
                </AreaChart>
              </ResponsiveContainer>
            </div>
          </Card>

          <Card className="mt-6 p-6">
            <h3 className="text-sm font-medium text-[var(--color-ink)]">
              Requests by day
            </h3>
            <div className="mt-6 h-56">
              <ResponsiveContainer width="100%" height="100%">
                <BarChart
                  data={chartData}
                  margin={{ top: 4, right: 8, bottom: 4, left: 8 }}
                >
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
                    minTickGap={16}
                  />
                  <YAxis
                    stroke="var(--color-muted-light)"
                    fontSize={11}
                    tickLine={false}
                    axisLine={false}
                    allowDecimals={false}
                  />
                  <Tooltip
                    cursor={{ fill: "var(--color-surface)" }}
                    contentStyle={{
                      backgroundColor: "var(--color-surface2)",
                      border: "1px solid var(--color-line-dark)",
                      borderRadius: "6px",
                      fontSize: "12px",
                    }}
                    labelStyle={{ color: "var(--color-ink)" }}
                  />
                  <Bar
                    dataKey="requests"
                    name="Requests"
                    fill="var(--color-muted-light)"
                    radius={[2, 2, 0, 0]}
                  />
                </BarChart>
              </ResponsiveContainer>
            </div>
          </Card>

          <div className="mt-6">
            <h3 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
              Organisation-wide - every project side by side
            </h3>
            <p className="mb-3 text-xs font-medium text-[var(--color-muted-light)]">
              How spend is distributed across every project, for this period - regardless
              of which project is selected above.
            </p>
            {!canWrite ? (
              <AccessNotice
                title="An owner and admin view"
                message="Comparing every project's spend needs the owner or admin role. Your own project's figures are in the chart above - pick it from the tabs."
              />
            ) : projectsFailed || projects === null ? (
              <ErrorState
                message="Could not load the project comparison. The figures above are unaffected."
                onRetry={() => setAttempt((n) => n + 1)}
              />
            ) : projectRows.length === 0 ? (
              <EmptyState
                title="No project activity"
                description="No requests were attributed to any project in this period. Assign API keys to projects to see spend split by project here."
                action={
                  <LinkButton href="/team" variant="secondary">Go to Projects &amp; People</LinkButton>
                }
              />
            ) : (
              <TableShell>
                <thead>
                  <tr>
                    <Th>Project</Th>
                    <Th align="right">Requests</Th>
                    <Th align="right">Tokens</Th>
                    <Th align="right">Spend</Th>
                    <Th align="right">Saved</Th>
                    <Th align="right">Saved %</Th>
                    <Th align="right">Share of spend</Th>
                  </tr>
                </thead>
                <tbody>
                  {projectRows.map((row) => (
                    <tr key={row.team_id ?? "unattributed"}>
                      <Td muted={row.team_id === null}>
                        {row.name}
                        {row.team_id === null && (
                          <span className="ml-1.5 text-[11px] text-[var(--color-muted-light)]">
                            (no project set)
                          </span>
                        )}
                      </Td>
                      <Td align="right" mono>
                        {formatCount(row.requests)}
                      </Td>
                      <Td align="right" mono muted>
                        {formatTokens(row.input_tokens + row.output_tokens)}
                      </Td>
                      <Td align="right" mono>
                        {formatUsd(row.actual_cost_mc)}
                      </Td>
                      <Td align="right" mono>
                        {row.gross_savings_mc > 0 ? (
                          <span className="font-bold text-[var(--color-positive)]">
                            {formatUsd(row.gross_savings_mc)}
                          </span>
                        ) : (
                          <span className="text-[var(--color-muted-light)]">-</span>
                        )}
                      </Td>
                      <Td align="right" mono muted>
                        {formatPercent(row.savingsPercent)}
                      </Td>
                      <Td align="right" mono muted>
                        {formatPercent(row.share)}
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableShell>
            )}
          </div>
        </>
      )}
    </>
  );
}
