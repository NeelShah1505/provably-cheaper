"use client";

import { useEffect, useMemo, useState } from "react";
import {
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
  type MemberUsageRow,
  type RequestLogRow,
  type UsageSummaryResponse,
} from "@/lib/api";
import {
  Card,
  EmptyState,
  LoadFailureState,
  LoadingState,
  SavingsBreakdownBar,
  SectionHeader,
  Stat,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
} from "@/components/ui";
import { FirstKeyAction } from "@/components/first-key-action";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import {
  bareModelName,
  formatPercent,
  formatTokens,
  formatUsd,
  formatUsdCompact,
} from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { formatUsdTooltip, usdTickFormatter } from "@/lib/chart-format";

/** How many recent requests the per-model chart is computed from. */
const REQUEST_SAMPLE = 500;

/**
 * The savings report.
 *
 * This page exists to be checked. A finance team should be able to export the CSV,
 * recompute every figure, and arrive at exactly our numbers - the arithmetic is integer
 * micro-cents specifically so that reconciliation is possible rather than approximate.
 *
 * The per-model breakdown is derived client-side from the most recent `REQUEST_SAMPLE`
 * request-log rows rather than from a separate aggregate endpoint; its caption says so
 * when the sample is smaller than the period.
 */
export default function SavingsPage() {
  const { canWrite, planFeatures } = useAuth();
  const hasSavings = planFeatures.savings === true;
  const [usage, setUsage] = useState<UsageSummaryResponse | null>(null);
  const [rows, setRows] = useState<RequestLogRow[]>([]);
  // Per-person rollup. Owner/admin only - the gateway refuses the org-wide form for
  // anyone else, so this stays null for a lead or member and the section doesn't render
  // rather than showing an error for a permission they were never offered.
  const [members, setMembers] = useState<MemberUsageRow[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!hasSavings) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setFailure(null);

    Promise.all([api.usageSummary(), api.requests(REQUEST_SAMPLE)])
      .then(([usageResponse, requestsResponse]) => {
        if (cancelled) return;
        setUsage(usageResponse);
        setRows(requestsResponse.requests);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load savings data."));
        setLoading(false);
      });

    // Settled separately from the figures above: a non-writer gets a 403 here by design,
    // and that must not take down the whole page.
    if (canWrite) {
      api
        .analyticsMembers()
        .then((response) => {
          if (!cancelled) setMembers(response.members);
        })
        .catch(() => {
          if (!cancelled) setMembers(null);
        });
    }

    return () => {
      cancelled = true;
    };
  }, [hasSavings, canWrite, attempt]);

  /** Savings grouped by the model that actually served each request. */
  const byModel = useMemo(() => {
    const groups = new Map<
      string,
      { model: string; requests: number; spent: number; saved: number }
    >();

    for (const row of rows) {
      const key = row.served_model;
      const existing = groups.get(key) ?? {
        model: bareModelName(key),
        requests: 0,
        spent: 0,
        saved: 0,
      };
      existing.requests += 1;
      existing.spent += row.actual_cost_mc;
      existing.saved += row.gross_savings_mc;
      groups.set(key, existing);
    }

    return Array.from(groups.values())
      .sort((a, b) => b.saved - a.saved)
      .slice(0, 8)
      .map((group) => ({
        ...group,
        // Recharts wants plain numbers; convert micro-cents to dollars for the axis.
        spentUsd: group.spent / 1_000_000,
        savedUsd: group.saved / 1_000_000,
      }));
  }, [rows]);

  if (!hasSavings) {
    return (
      <>
        <SectionHeader
          title="Savings"
          description="A live breakdown of what Aegis is saving you, by lever."
        />
        <UpgradeRequired feature="Savings & ROI" requiredPlan="Pro" />
      </>
    );
  }
  if (loading) {
    return (
      <>
        <SectionHeader title="Savings" />
        <LoadingState label="Loading savings…" rows={4} />
      </>
    );
  }
  if (failure) {
    return (
      <>
        <SectionHeader title="Savings" />
        <LoadFailureState
          failure={failure}
          onRetry={() => setAttempt((n) => n + 1)}
          feature="Savings & ROI"
          requiredPlan="Pro"
        />
      </>
    );
  }

  const summary = usage?.summary;
  const derived = usage?.derived;
  const hasData = (summary?.requests ?? 0) > 0;
  const chartMaxUsd = Math.max(0, ...byModel.map((group) => Math.max(group.spentUsd, group.savedUsd)));

  return (
    <>
      <SectionHeader
        title="Savings"
        description="Every figure here is the sum of per-request records. Export the CSV and the totals will reconcile to the micro-cent."
        action={
          <a
            href={api.savingsCsvUrl()}
            className="inline-block rounded-[var(--radius)] border border-[var(--color-line-dark)] px-3 py-1.5 text-sm text-[var(--color-muted)] transition-colors hover:bg-[var(--color-surface)] hover:text-[var(--color-ink)]"
          >
            Export CSV
          </a>
        }
      />

      {!hasData ? (
        <EmptyState
          title="Nothing to report yet"
          description="Once requests flow through the gateway, this page itemises what each one saved and what the Aegis fee on it was."
          action={<FirstKeyAction />}
        />
      ) : (
        <>
          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
            <Stat
              label="Would have cost"
              value={formatUsdCompact(summary?.baseline_cost_mc ?? 0)}
              sublabel="on the models you requested"
            />
            <Stat
              label="Actually cost"
              value={formatUsdCompact(summary?.actual_cost_mc ?? 0)}
              sublabel="on the models that served them"
            />
            <Stat
              label="Gross savings"
              value={formatUsdCompact(summary?.gross_savings_mc ?? 0)}
              sublabel={`${formatPercent(derived?.savings_percent ?? 0)} of what it would have cost`}
              accent
            />
            <Stat
              label="Your net saving"
              value={formatUsdCompact(derived?.customer_net_mc ?? 0)}
              sublabel={
                (summary?.aegis_fee_mc ?? 0) === 0
                  ? "no Aegis fee in this period"
                  : `after ${formatUsd(summary?.aegis_fee_mc ?? 0)} Aegis fee`
              }
              accent
            />
          </div>

          {derived && summary && summary.gross_savings_mc > 0 && (
            <Card className="mt-6 p-6">
              <h2 className="text-sm font-medium text-[var(--color-ink)]">
                Where the savings came from
              </h2>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                Gross savings split by lever. Compression and caching are each priced
                directly; routing absorbs whatever of the total those two don&rsquo;t
                explain, so the three always add up to the gross figure above exactly.
              </p>

              <div className="mt-5 grid gap-4 sm:grid-cols-3">
                <Stat
                  label="From routing"
                  value={formatUsdCompact(derived.savings_breakdown_mc.routing)}
                  sublabel="serving a cheaper capable model"
                />
                <Stat
                  label="From compression"
                  value={formatUsdCompact(derived.savings_breakdown_mc.compression)}
                  sublabel="tokens removed before the request was sent"
                />
                <Stat
                  label="From caching"
                  value={formatUsdCompact(derived.savings_breakdown_mc.cache)}
                  sublabel="exact/semantic hits, plus provider prompt-cache discounts"
                />
              </div>

              <div className="mt-5">
                <SavingsBreakdownBar
                  breakdown={derived.savings_breakdown_mc}
                  total={summary.gross_savings_mc}
                />
              </div>
            </Card>
          )}

          {members && members.length > 0 && (
            <Card className="mt-6 p-6">
              <h2 className="text-sm font-medium text-[var(--color-ink)]">
                By member
              </h2>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                What each person sent and what it cost, across every project. Rows sum to
                the organisation totals above - including traffic from shared keys with
                nobody assigned, which is listed rather than dropped.
              </p>

              <div className="mt-5">
                <TableShell>
                  <thead>
                    <tr>
                      <Th>Member</Th>
                      <Th align="right">Requests</Th>
                      <Th align="right">Input tokens</Th>
                      <Th align="right">Output tokens</Th>
                      <Th align="right">Cost</Th>
                      <Th align="right">Saved</Th>
                    </tr>
                  </thead>
                  <tbody>
                    {members.map((member) => (
                      <tr key={member.user_id ?? "unattributed"}>
                        <Td muted={!member.user_id}>
                          {member.user_id ? (
                            <>
                              <div className="font-bold text-[var(--color-ink)]">
                                {member.user_name ?? member.user_email ?? "Removed user"}
                              </div>
                              {member.user_name && member.user_email && (
                                <div className="text-[11px] text-[var(--color-muted-light)]">
                                  {member.user_email}
                                </div>
                              )}
                            </>
                          ) : (
                            <>
                              <div>Shared keys</div>
                              <div className="text-[11px] text-[var(--color-muted-light)]">
                                no person assigned
                              </div>
                            </>
                          )}
                        </Td>
                        <Td align="right">{member.requests.toLocaleString()}</Td>
                        <Td align="right">
                          <div>{formatTokens(member.input_tokens)}</div>
                          {member.cached_input_tokens > 0 && (
                            <div className="text-[11px] text-[var(--color-muted-light)]">
                              +{formatTokens(member.cached_input_tokens)} cached
                            </div>
                          )}
                        </Td>
                        <Td align="right">{formatTokens(member.output_tokens)}</Td>
                        <Td align="right">{formatUsd(member.actual_cost_mc)}</Td>
                        <Td align="right">
                          <span className="font-bold text-[var(--color-positive)]">
                            {formatUsd(member.gross_savings_mc)}
                          </span>
                        </Td>
                      </tr>
                    ))}
                  </tbody>
                </TableShell>
              </div>
            </Card>
          )}

          {byModel.length > 0 && (
            <Card className="mt-6 p-6">
              <h2 className="text-sm font-medium text-[var(--color-ink)]">
                Savings by served model
              </h2>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                What each serving model cost, against what it saved versus the model
                requested
                {rows.length >= REQUEST_SAMPLE
                  ? `, over the most recent ${REQUEST_SAMPLE.toLocaleString("en-US")} requests - the totals above cover the whole period.`
                  : "."}
              </p>

              <div className="mt-6 h-72">
                <ResponsiveContainer width="100%" height="100%">
                  <BarChart
                    data={byModel}
                    margin={{ top: 4, right: 8, bottom: 4, left: 8 }}
                  >
                    <CartesianGrid
                      strokeDasharray="3 3"
                      stroke="var(--color-line)"
                      vertical={false}
                    />
                    <XAxis
                      dataKey="model"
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
                      tickFormatter={usdTickFormatter(chartMaxUsd)}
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
                    <Legend
                      wrapperStyle={{ fontSize: "12px" }}
                      iconType="square"
                      iconSize={8}
                    />
                    <Bar
                      dataKey="spentUsd"
                      name="Spent"
                      fill="var(--color-muted-light)"
                      radius={[2, 2, 0, 0]}
                    />
                    {/* Positive, not accent: a realised saving is a settled good outcome
                        (docs/design.md), and the By member table beside it already marks
                        savings that way. */}
                    <Bar
                      dataKey="savedUsd"
                      name="Saved"
                      fill="var(--color-positive)"
                      radius={[2, 2, 0, 0]}
                    />
                  </BarChart>
                </ResponsiveContainer>
              </div>
            </Card>
          )}

          <Card className="mt-6 p-6">
            <h2 className="text-sm font-medium text-[var(--color-ink)]">
              How the fee is calculated
            </h2>
            {/* The old copy ended "that overspend is ours to absorb", which reads as Aegis
                paying it. It does not: the serving model's cost is billed as usual. What
                the code does (metering/savings.rs) is floor each request's saving at zero,
                so a request that cost more carries no fee and is not netted against
                others. */}
            <p className="mt-2 text-sm leading-relaxed text-[var(--color-muted)]">
              Each request&rsquo;s saving is what the model you requested would have cost
              minus what the serving model cost, never below zero. The Aegis fee is a share
              of that saving, so a request that cost more than the model you asked for
              carries no fee.
            </p>
            <pre className="tabular mt-4 overflow-x-auto rounded-[var(--radius)] border border-[var(--color-terminal-line)] bg-[var(--color-terminal)] p-4 text-xs text-[var(--color-muted-on-terminal)]">
              <code>{`baseline_cost  = ${formatUsd(summary?.baseline_cost_mc ?? 0)}
actual_cost    = ${formatUsd(summary?.actual_cost_mc ?? 0)}
gross_savings  = ${formatUsd(summary?.gross_savings_mc ?? 0)}
aegis_fee      = ${formatUsd(summary?.aegis_fee_mc ?? 0)}
customer_net   = ${formatUsd(derived?.customer_net_mc ?? 0)}`}</code>
            </pre>
          </Card>
        </>
      )}
    </>
  );
}
