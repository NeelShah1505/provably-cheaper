"use client";

import { Fragment, useEffect, useState } from "react";
import {
  api,
  ApiError,
  type MemberUsageRow,
  type ProjectUsageResponse,
  type RequestLogRow,
  type Team,
  type TeamMember,
} from "@/lib/api";
import {
  AttributionChip,
  Badge,
  Card,
  EmptyState,
  ErrorState,
  ProjectTabs,
  SectionHeader,
  Stamp,
  Stat,
  TableShell,
  Td,
  Th,
  type StampTone,
} from "@/components/ui";
import {
  bareModelName,
  formatCount,
  formatLatency,
  formatPercent,
  formatTimestamp,
  formatUsd,
} from "@/lib/format";
import { DecisionTrace } from "@/components/decision-trace";

/**
 * The request log.
 *
 * There is no content column and there never will be. Principle 4: we store operational
 * metadata only, so there is nothing to show even if someone asked. Saying that on the
 * page is better than leaving people to wonder whether we simply have not built it yet.
 */
export default function RequestsPage() {
  const [rows, setRows] = useState<RequestLogRow[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [teamId, setTeamId] = useState("");
  const [userId, setUserId] = useState("");
  // The selected project's roster, for the member filter. Null until it loads and on any
  // failure (a reader without standing in the project gets a 404) - the filter simply
  // doesn't render rather than the page erroring.
  const [roster, setRoster] = useState<TeamMember[] | null>(null);
  // Per-member totals for the selected project. Scoped to the project, so a project lead
  // may read it too - unlike the org-wide form on the Savings page, which is
  // owner/admin only. Null when no project is selected or the call was refused.
  const [memberTotals, setMemberTotals] = useState<MemberUsageRow[] | null>(null);
  // The readable project summary - same call the project's own page makes, reused here
  // so "pick a project" answers "what has it actually been doing" without a page switch.
  const [projectUsage, setProjectUsage] = useState<ProjectUsageResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);

  // The team list is fetched once - it doesn't change while filtering - and best-effort:
  // an org with no team-management feature simply gets an empty list back, and the filter
  // control below renders nothing rather than an error.
  useEffect(() => {
    api
      .listTeams()
      .then((response) => setTeams(response.teams))
      .catch(() => setTeams([]));
  }, []);

  // Switching projects invalidates the member filter: the roster belongs to the project,
  // and a member id from one project means nothing against another.
  useEffect(() => {
    setUserId("");
    setRoster(null);
    setMemberTotals(null);
    setProjectUsage(null);
    if (!teamId) return;
    let cancelled = false;
    api
      .listTeamMembers(teamId)
      .then((response) => {
        if (!cancelled) setRoster(response.members);
      })
      .catch(() => {
        if (!cancelled) setRoster(null);
      });
    // Settled independently of the roster and of each other: any one of these three may
    // be permitted while another is refused, and none failing should cost the others or
    // the request log itself.
    api
      .analyticsMembers(teamId)
      .then((response) => {
        if (!cancelled) setMemberTotals(response.members);
      })
      .catch(() => {
        if (!cancelled) setMemberTotals(null);
      });
    api
      .projectUsage(teamId)
      .then((response) => {
        if (!cancelled) setProjectUsage(response);
      })
      .catch(() => {
        if (!cancelled) setProjectUsage(null);
      });
    return () => {
      cancelled = true;
    };
  }, [teamId]);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);

    api
      .requests(200, teamId || undefined, userId || undefined)
      .then((response) => {
        if (cancelled) return;
        setRows(response.requests);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setError(
          caught instanceof ApiError ? caught.message : "Could not load the request log.",
        );
        setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [teamId, userId]);

  const projectName = (id?: string | null) =>
    id ? (teams.find((t) => t.id === id)?.name ?? "-") : "-";

  const selectedProjectName = teams.find((team) => team.id === teamId)?.name ?? null;

  return (
    <>
      <SectionHeader
        title="Requests"
        description={
          selectedProjectName
            ? `Metadata for every request ${selectedProjectName} sent. Prompt and response content is never stored, so it is not shown here - that is by design, not an omission.`
            : "Metadata for every request, organised by project. Prompt and response content is never stored, so it is not shown here - that is by design, not an omission."
        }
        action={
          teamId && roster && roster.length > 0 ? (
            <div>
              <label htmlFor="requests-member" className="sr-only">
                Filter by member
              </label>
              <select
                id="requests-member"
                value={userId}
                onChange={(event) => setUserId(event.target.value)}
                className="rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-xs font-bold text-[var(--color-ink)]"
              >
                <option value="">All members</option>
                {roster.map((member) => (
                  <option key={member.user_id} value={member.user_id}>
                    {member.name ?? member.email}
                  </option>
                ))}
              </select>
            </div>
          ) : undefined
        }
      />

      {teams.length > 0 && (
        <div className="mb-6">
          <ProjectTabs teams={teams} value={teamId} onChange={setTeamId} />
        </div>
      )}

      {teamId && projectUsage && (
        <Card className="mb-6 p-6">
          <div className="flex flex-col gap-1">
            <h3 className="font-serif text-lg font-semibold text-[var(--color-ink)]">
              {selectedProjectName}, at a glance
            </h3>
            <p className="max-w-2xl text-sm leading-relaxed text-[var(--color-muted)]">
              {selectedProjectName} made{" "}
              <span className="font-bold text-[var(--color-ink)]">
                {formatCount(projectUsage.summary.requests)}
              </span>{" "}
              requests in the last 30 days, spending{" "}
              <span className="font-bold text-[var(--color-ink)]">
                {formatUsd(projectUsage.summary.actual_cost_mc)}
              </span>{" "}
              and saving{" "}
              <span className="font-bold text-[var(--color-positive)]">
                {formatUsd(projectUsage.summary.gross_savings_mc)}
              </span>{" "}
              ({formatPercent(projectUsage.derived.savings_percent)} of what the models
              originally requested would have cost) -{" "}
              {formatPercent(projectUsage.derived.cache_hit_rate)} of requests were
              answered from cache at zero cost.
            </p>
          </div>
          <div className="mt-5 grid gap-3 sm:grid-cols-4">
            <Stat label="Requests" value={formatCount(projectUsage.summary.requests)} />
            <Stat label="Spend" value={formatUsd(projectUsage.summary.actual_cost_mc)} />
            <Stat
              label="Saved"
              value={formatUsd(projectUsage.summary.gross_savings_mc)}
              sublabel={formatPercent(projectUsage.derived.savings_percent)}
              accent
            />
            <Stat
              label="Cache hit rate"
              value={formatPercent(projectUsage.derived.cache_hit_rate)}
            />
          </div>
        </Card>
      )}

      {memberTotals && memberTotals.length > 0 && (
        <Card className="mb-4 p-5">
          <h3 className="text-sm font-bold text-[var(--color-ink)]">
            Who sent what in this project
          </h3>
          <p className="mt-1 text-xs font-medium text-[var(--color-muted-light)]">
            Totals for the period, per person. Click a name to filter the log below to
            just their requests.
          </p>
          <div className="mt-4">
            <TableShell>
              <thead>
                <tr>
                  <Th>Member</Th>
                  <Th align="right">Requests</Th>
                  <Th align="right">Input tokens</Th>
                  <Th align="right">Output tokens</Th>
                  <Th align="right">Cost</Th>
                </tr>
              </thead>
              <tbody>
                {memberTotals.map((member) => {
                  const selected = member.user_id !== null && member.user_id === userId;
                  return (
                    <tr
                      key={member.user_id ?? "unattributed"}
                      onClick={() =>
                        member.user_id &&
                        setUserId(selected ? "" : member.user_id)
                      }
                      className={
                        member.user_id
                          ? `cursor-pointer transition-colors hover:bg-[var(--color-surface2)] ${
                              selected ? "bg-[var(--color-surface2)]" : ""
                            }`
                          : ""
                      }
                    >
                      <Td muted={!member.user_id}>
                        {member.user_id
                          ? (member.user_name ?? member.user_email ?? "Removed user")
                          : "Shared keys - no person assigned"}
                      </Td>
                      <Td align="right">{member.requests.toLocaleString()}</Td>
                      <Td align="right">{member.input_tokens.toLocaleString()}</Td>
                      <Td align="right">{member.output_tokens.toLocaleString()}</Td>
                      <Td align="right">{formatUsd(member.actual_cost_mc)}</Td>
                    </tr>
                  );
                })}
              </tbody>
            </TableShell>
          </div>
        </Card>
      )}

      {error ? (
        <ErrorState message={error} />
      ) : (
        <Card>
          {loading ? (
            <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
              Loading…
            </p>
          ) : rows.length === 0 ? (
            <EmptyState
              title="No requests in this period"
              description={
                userId
                  ? "No requests attributed to this member in this project. Try “All members,” or switch projects above."
                  : teamId
                    ? "No requests attributed to this project yet. Try “All projects,” or check back once traffic flows through it."
                    : "Once traffic flows through the gateway, every request appears here with its routing decision and cost."
              }
            />
          ) : (
            <TableShell>
              <thead>
                <tr>
                  <Th>Time</Th>
                  {teams.length > 0 && <Th>Project</Th>}
                  <Th>Member</Th>
                  <Th>Requested</Th>
                  <Th>Served</Th>
                  <Th>Routing</Th>
                  <Th align="right">Tokens</Th>
                  <Th align="right">Cost</Th>
                  <Th align="right">Saved</Th>
                  <Th align="right"><span title="Time to first token (TTFT) for streaming; total latency for non-streaming">Latency / TTFT</span></Th>
                  <Th align="right">Status</Th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row) => (
                  <Fragment key={row.request_id}>
                  <tr
                    onClick={() =>
                      setExpandedId((current) =>
                        current === row.request_id ? null : row.request_id,
                      )
                    }
                    className="cursor-pointer hover:bg-[var(--color-surface2)]"
                    title="Click to see this request's decision trace"
                  >
                    <Td muted mono>{formatTimestamp(row.created_at)}</Td>
                    {teams.length > 0 && (
                      <Td muted={!row.team_id}>{projectName(row.team_id)}</Td>
                    )}
                    <Td muted={!row.user_name}>{row.user_name ?? "-"}</Td>
                    <Td>
                      <AttributionChip actor="you" label={bareModelName(row.requested_model)} />
                    </Td>
                    <Td>
                      <AttributionChip
                        actor="agent"
                        label={bareModelName(row.served_model)}
                      />
                    </Td>
                    <Td>
                      <div className="flex flex-wrap items-center gap-1">
                        <RoutingBadge row={row} />
                        {row.tokens_saved_by_compression && row.tokens_saved_by_compression > 0 ? (
                          <Stamp tone="agent">
                            compressed
                          </Stamp>
                        ) : null}
                      </div>
                    </Td>
                    <Td align="right" mono>
                      <div className="flex flex-col items-end leading-tight">
                        <span>
                          {row.input_tokens.toLocaleString()} in / {row.output_tokens.toLocaleString()} out
                        </span>
                        {row.cached_input_tokens && row.cached_input_tokens > 0 ? (
                          <span className="text-[11px] text-[var(--color-positive)] font-sans">
                            {row.cached_input_tokens.toLocaleString()} cached
                          </span>
                        ) : null}
                        {row.tokens_saved_by_compression && row.tokens_saved_by_compression > 0 ? (
                          <span className="text-[11px] text-amber-600 dark:text-amber-400 font-sans font-medium">
                            compressed from {(row.input_tokens + row.tokens_saved_by_compression).toLocaleString()} tok ({row.tokens_saved_by_compression.toLocaleString()} saved)
                          </span>
                        ) : null}
                      </div>
                    </Td>
                    <Td align="right" mono>
                      <div className="flex flex-col items-end leading-tight">
                        <span className="font-semibold">{formatUsd(row.actual_cost_mc)}</span>
                        {(row.input_cost_mc !== undefined || row.output_cost_mc !== undefined) && row.actual_cost_mc > 0 ? (
                          <span className="text-[11px] text-[var(--color-muted-light)] font-sans">
                            in: {formatUsd(row.input_cost_mc ?? 0)} · out: {formatUsd(row.output_cost_mc ?? 0)}
                          </span>
                        ) : null}
                      </div>
                    </Td>
                    <Td align="right" mono>
                      {row.gross_savings_mc > 0 ? (
                        <span className="text-[var(--color-positive)] font-bold">
                          {formatUsd(row.gross_savings_mc)}
                        </span>
                      ) : (
                        <span className="text-[var(--color-muted-light)]">-</span>
                      )}
                    </Td>
                    <Td align="right" mono muted>
                      {formatLatency(row.latency_ms)}
                    </Td>
                    <Td align="right" mono>
                      <StatusBadge status={row.status_code} />
                    </Td>
                  </tr>
                  {expandedId === row.request_id && (
                    <tr>
                      {/* Time + optional Project + Member + Requested + Served + Routing +
                          Tokens + Cost + Saved + Latency + Status. Counted from the header
                          above so a column added there can't silently desync this row. */}
                      <td
                        colSpan={teams.length > 0 ? 11 : 10}
                        className="border-b border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-4"
                      >
                        <DecisionTrace steps={row.explanation ?? []} />
                      </td>
                    </tr>
                  )}
                  </Fragment>
                ))}
              </tbody>
            </TableShell>
          )}
        </Card>
      )}
    </>
  );
}

function getRoutingTooltip(row: RequestLogRow): string {
  if (row.cache_hit) {
    return `Cached (${row.cache_type ?? "exact"} match): Instant zero-cost response returned directly from Aegis KV-Cache.`;
  }
  const score = row.complexity_score_milli != null ? (row.complexity_score_milli / 1000).toFixed(2) : null;
  if (row.routing_reason === "fallback") {
    return `Fallback executed: Primary routed model failed or lacked configured API keys; automatically failover-served by ${row.provider} (${row.served_model}).`;
  }
  if (row.routing_reason === "complexity") {
    const tier = score && Number(score) < 0.35 ? "Simple" : score && Number(score) < 0.7 ? "Moderate" : "Complex";
    return `Smart-Routed: Classified as ${tier} (Complexity Score: ${score ?? "n/a"}). Rerouted from ${row.requested_model} to ${row.served_model} on ${row.provider} to minimize cost without quality loss.`;
  }
  if (row.routing_reason === "policy") {
    return `Policy-Enforced: Org or team policy pinned or constrained routing to ${row.served_model}.`;
  }
  if (row.routing_reason === "user_override") {
    return `User Override: X-Aegis-Routing-Hint passed through directly by caller request header.`;
  }
  return `Passthrough: Requested model (${row.requested_model}) is already optimal for this tier. Served directly via ${row.provider}.`;
}

function RoutingBadge({ row }: { row: RequestLogRow }) {
  const tooltip = getRoutingTooltip(row);
  const score = row.complexity_score_milli != null ? (row.complexity_score_milli / 1000).toFixed(2) : null;

  if (row.cache_hit) {
    return (
      <span title={tooltip} className="cursor-help">
        <Stamp tone="verdict">cache · {row.cache_type ?? "exact"}</Stamp>
      </span>
    );
  }
  const REASON_TONE: Record<string, StampTone> = {
    complexity: "muted",
    policy: "other",
    fallback: "pending",
    user_override: "agent",
    passthrough: "muted",
  };
  const REASON_LABEL: Record<string, string> = {
    complexity: "routed",
    policy: "policy",
    fallback: "fallback",
    user_override: "override",
    passthrough: "passthrough",
  };
  const label = REASON_LABEL[row.routing_reason] ?? "passthrough";
  const tone = REASON_TONE[row.routing_reason] ?? "muted";

  return (
    <div className="flex flex-col items-start gap-0.5" title={tooltip}>
      <span className="cursor-help">
        <Stamp tone={tone}>{label}</Stamp>
      </span>
      {score && (
        <span className="text-[10px] font-mono text-[var(--color-muted-light)] pl-0.5 cursor-help" title={`Complexity score: ${score}`}>
          score {score}
        </span>
      )}
    </div>
  );
}

function StatusBadge({ status }: { status: number }) {
  if (status >= 500) return <Badge tone="danger">{status}</Badge>;
  if (status >= 400) return <Badge tone="warn">{status}</Badge>;
  return <span className="text-[var(--color-muted-light)]">{status}</span>;
}
