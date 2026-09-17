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
  ApiError,
  type DailyUsageRow,
  type MyUsageResponse,
  type Team,
} from "@/lib/api";
import { Card, EmptyState, ErrorState, ProjectTabs, SectionHeader, Stat } from "@/components/ui";
import {
  formatCount,
  formatPercent,
  formatTokens,
  formatUsd,
  formatUsdCompact,
} from "@/lib/format";

/**
 * Tooltip value formatter.
 *
 * Recharts types a tooltip value as `ValueType | undefined`, which covers strings, arrays,
 * and missing data. Narrowing here rather than asserting a number keeps the chart from
 * rendering "NaN" when a series has a gap.
 */
function formatChartUsd(value: unknown): string {
  return typeof value === "number" ? `$${value.toFixed(4)}` : "-";
}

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
  const [error, setError] = useState<string | null>(null);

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

  // Fetched once: the project list doesn't change while a filter is being adjusted, and an
  // org without the team-management feature simply gets an empty list and no filter.
  useEffect(() => {
    api
      .listTeams()
      .then((response) => setTeams(response.teams))
      .catch(() => setTeams([]));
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

    api
      .analyticsDaily(teamId || undefined)
      .then((response) => {
        if (cancelled) return;
        setDays(response.days);
        setError(null);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setError(
          caught instanceof ApiError ? caught.message : "Could not load usage data.",
        );
        setLoading(false);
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
  }, [teamId]);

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
          inputTokens: accumulator.inputTokens + entry.inputTokens,
          outputTokens: accumulator.outputTokens + entry.outputTokens,
        }),
        { requests: 0, baseline: 0, actual: 0, inputTokens: 0, outputTokens: 0 },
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

  const selectedProjectName =
    teams.find((team) => team.id === teamId)?.name ?? null;

  if (loading) {
    return <p className="text-sm text-[var(--color-muted-on-desk)]">Loading…</p>;
  }
  if (error) {
    return <ErrorState message={error} />;
  }

  return (
    <>
      <SectionHeader
        title="Usage & Tokens"
        description="What the organisation sent and received, and what it cost - the tenant total below, then a daily, per-project breakdown."
      />

      <Card className="mb-6 p-6">
        <h3 className="text-sm font-medium text-[var(--color-ink)]">
          Organisation totals
        </h3>
        <p className="mt-1 text-xs text-[var(--color-muted-light)]">
          The whole tenant, last 30 days - independent of the project selected below.
        </p>
        <div className="mt-4 grid gap-4 sm:grid-cols-2 lg:grid-cols-5">
          <Stat label="Requests" value={formatCount(orgTotals.requests)} />
          <Stat label="Spend" value={formatUsdCompact(orgTotals.actual)} />
          <Stat
            label="Saved"
            value={formatUsdCompact(orgTotals.baseline - orgTotals.actual)}
            sublabel={
              orgTotals.baseline > 0
                ? formatPercent(
                    ((orgTotals.baseline - orgTotals.actual) / orgTotals.baseline) * 100,
                  )
                : undefined
            }
            accent
          />
          <Stat label="Input tokens" value={formatTokens(orgTotals.inputTokens)} />
          <Stat label="Output tokens" value={formatTokens(orgTotals.outputTokens)} />
        </div>
      </Card>

      {teams.length > 0 && (
        <div className="mb-6">
          <ProjectTabs teams={teams} value={teamId} onChange={setTeamId} />
        </div>
      )}

      {myUsage && myUsage.summary.requests > 0 && (
        <Card className="mb-6 p-6">
          <h3 className="text-sm font-medium text-[var(--color-ink)]">
            Your own usage
          </h3>
          <p className="mt-1 text-xs text-[var(--color-muted-light)]">
            Attributed to keys issued to you specifically, last 30 days - a subset of the
            organisation-wide totals {selectedProjectName ? "on the All projects view" : "below"}.
          </p>
          <div className="mt-4 grid gap-4 sm:grid-cols-3">
            <Stat
              label="You spent"
              value={formatUsdCompact(myUsage.summary.actual_cost_mc)}
              sublabel={`${formatCount(myUsage.summary.requests)} requests`}
            />
            <Stat
              label="You saved"
              value={formatUsdCompact(myUsage.summary.gross_savings_mc)}
              sublabel={formatPercent(myUsage.derived.savings_percent)}
              accent
            />
            <Stat
              label="Cache hit rate"
              value={formatPercent(myUsage.derived.cache_hit_rate)}
            />
          </div>
        </Card>
      )}

      {daily.length === 0 ? (
        <Card>
          <EmptyState
            title="No usage yet"
            description={
              selectedProjectName
                ? `No recorded traffic for ${selectedProjectName} in the last 30 days. Switch to All projects to see everything.`
                : "Send a request through the gateway and this chart fills in from the first day."
            }
          />
        </Card>
      ) : (
        <>
          <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">
            {selectedProjectName
              ? `Daily breakdown - ${selectedProjectName}`
              : "Daily breakdown - every project"}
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
                <span className="tabular text-[var(--color-accent)]">
                  {formatUsd(totals.baseline - totals.actual)}
                </span>{" "}
                saved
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
                    tickFormatter={(value: number) => `$${Number(value).toFixed(2)}`}
                  />
                  <Tooltip
                    contentStyle={{
                      backgroundColor: "var(--color-surface2)",
                      border: "1px solid var(--color-line-dark)",
                      borderRadius: "6px",
                      fontSize: "12px",
                    }}
                    labelStyle={{ color: "var(--color-ink)" }}
                    formatter={(value, name) => [formatChartUsd(value), name]}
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
            <div className="mt-4 overflow-x-auto">
              <table className="w-full min-w-[560px] text-sm">
                <thead>
                  <tr>
                    <th className="hairline px-3 py-2 text-left text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Day
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Requests
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Input tokens
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Output tokens
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Baseline
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Actual
                    </th>
                    <th className="hairline px-3 py-2 text-right text-xs font-medium uppercase tracking-wide text-[var(--color-muted-light)]">
                      Saved
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {[...daily].reverse().map((entry) => (
                    <tr key={entry.day}>
                      <td className="hairline px-3 py-2 text-[var(--color-muted)]">
                        {entry.day}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-muted)]">
                        {formatCount(entry.requests)}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-muted-light)]">
                        {formatTokens(entry.inputTokens)}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-muted-light)]">
                        {formatTokens(entry.outputTokens)}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-muted-light)]">
                        {formatUsd(entry.baseline)}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-muted)]">
                        {formatUsd(entry.actual)}
                      </td>
                      <td className="tabular hairline px-3 py-2 text-right text-[var(--color-accent)]">
                        {formatUsd(entry.baseline - entry.actual)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </Card>
        </>
      )}
    </>
  );
}
