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
  TableShell,
  Td,
  Th,
  type StampTone,
} from "@/components/ui";
import {
  bareModelName,
  formatLatency,
  formatTokens,
  formatUsd,
} from "@/lib/format";
import { DecisionTrace } from "@/components/decision-trace";
import { UsageMatrix } from "@/components/usage-matrix";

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
  const [showScoreModal, setShowScoreModal] = useState(false);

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
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={() => setShowScoreModal(true)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all"
            >
              <span className="text-[var(--color-accent)] font-mono">?</span> How Score is Calculated
            </button>
            {teamId && roster && roster.length > 0 && (
              <div>
                <label htmlFor="requests-member" className="sr-only">
                  Filter by member
                </label>
                <select
                  id="requests-member"
                  value={userId}
                  onChange={(event) => setUserId(event.target.value)}
                  className="rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)]"
                >
                  <option value="">All members</option>
                  {roster.map((member) => (
                    <option key={member.user_id} value={member.user_id}>
                      {member.name ?? member.email}
                    </option>
                  ))}
                </select>
              </div>
            )}
          </div>
        }
      />

      {showScoreModal && (
        <ScoreExplainerModal onClose={() => setShowScoreModal(false)} />
      )}

      {teams.length > 0 && (
        <div className="mb-6">
          <ProjectTabs teams={teams} value={teamId} onChange={setTeamId} />
        </div>
      )}

      {teamId && projectUsage && (
        <div className="mb-6">
          <UsageMatrix
            data={{
              title: `${selectedProjectName} — Execution & Allocation Matrix`,
              subtitle: `Last 30 days routing distribution, token volume, and budget for ${selectedProjectName}.`,
              totalRequests: projectUsage.summary.requests,
              cacheHits: projectUsage.summary.cache_hits,
              passthroughRequests: projectUsage.summary.passthrough_requests ?? 0,
              policyRequests: projectUsage.summary.policy_requests ?? 0,
              inputTokens: projectUsage.summary.input_tokens,
              outputTokens: projectUsage.summary.output_tokens,
              totalTokens:
                projectUsage.derived.total_tokens ??
                projectUsage.summary.input_tokens + projectUsage.summary.output_tokens,
              budgetAllocatedMc:
                teams.find((t) => t.id === teamId)?.monthly_budget_mc ?? null,
              budgetConsumedMc: projectUsage.summary.actual_cost_mc,
            }}
          />
        </div>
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
                  <Th align="right">Cached</Th>
                  <Th align="right">Passthrough</Th>
                  <Th align="right">Policy</Th>
                  <Th align="right">In / Out Tokens</Th>
                  <Th align="right">Total Tokens</Th>
                  <Th align="right">Cost</Th>
                </tr>
              </thead>
              <tbody>
                {memberTotals.map((member) => {
                  const selected = member.user_id !== null && member.user_id === userId;
                  const totalTokens = member.input_tokens + member.output_tokens;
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
                      <Td align="right" mono>{member.requests.toLocaleString()}</Td>
                      <Td align="right" mono>
                        <span className={member.cache_hits > 0 ? "text-[var(--color-positive)] font-semibold" : "text-[var(--color-muted-light)]"}>
                          {member.cache_hits.toLocaleString()}
                        </span>
                      </Td>
                      <Td align="right" mono>
                        <span className="text-[var(--color-muted)] font-mono">
                          {(member.passthrough_requests ?? 0).toLocaleString()}
                        </span>
                      </Td>
                      <Td align="right" mono>
                        <span className={(member.policy_requests ?? 0) > 0 ? "text-[var(--color-accent)] font-semibold" : "text-[var(--color-muted-light)]"}>
                          {(member.policy_requests ?? 0).toLocaleString()}
                        </span>
                      </Td>
                      <Td align="right" mono>
                        <div className="text-xs text-[var(--color-muted)] leading-tight">
                          <span>{formatTokens(member.input_tokens)} in</span>
                          <span className="block text-[10px] text-[var(--color-muted-light)]">{formatTokens(member.output_tokens)} out</span>
                        </div>
                      </Td>
                      <Td align="right" mono>
                        <span className="font-semibold text-[var(--color-ink)]">
                          {formatTokens(totalTokens)}
                        </span>
                      </Td>
                      <Td align="right" mono>{formatUsd(member.actual_cost_mc)}</Td>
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
            <TableShell tableClassName="w-full">
              <thead>
                <tr>
                  <Th compact className="w-[72px]">Time</Th>
                  {teams.length > 0 && <Th compact className="w-[60px]">Project</Th>}
                  <Th compact className="w-[75px]">Member</Th>
                  <Th compact className="w-[85px]">Requested</Th>
                  <Th compact className="w-[85px]">Served</Th>
                  <Th compact className="w-[75px]">Routing</Th>
                  <Th compact align="right" className="w-[75px]">Tokens</Th>
                  <Th compact align="right" className="w-[68px]">Cost</Th>
                  <Th compact align="right" className="w-[60px]">Saved</Th>
                  <Th compact align="right" className="w-[50px]"><span title="Time to first token (TTFT) for streaming; total latency for non-streaming">Latency</span></Th>
                  <Th compact align="right" className="w-[45px]">Status</Th>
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
                    <Td compact muted mono className="whitespace-nowrap">
                      <div className="flex flex-col leading-none">
                        <span className="font-mono text-[10px] sm:text-[11px] font-bold text-[var(--color-ink)]">
                          {new Date(row.created_at).toLocaleTimeString("en-US", { hour12: false, hour: "2-digit", minute: "2-digit", second: "2-digit" })}
                        </span>
                        <span className="text-[9px] text-[var(--color-muted-light)] mt-0.5">
                          {new Date(row.created_at).toLocaleDateString("en-US", { month: "short", day: "numeric" })}
                        </span>
                      </div>
                    </Td>
                    {teams.length > 0 && (
                      <Td compact muted={!row.team_id}>
                        <div className="max-w-[60px] truncate text-[11px]" title={projectName(row.team_id)}>
                          {projectName(row.team_id)}
                        </div>
                      </Td>
                    )}
                    <Td compact muted={!row.user_name}>
                      <div className="max-w-[75px] truncate text-[11px] font-semibold text-[var(--color-ink)]" title={row.user_name ?? "-"}>
                        {row.user_name ?? "-"}
                      </div>
                    </Td>
                    <Td compact>
                      <AttributionChip actor="you" label={bareModelName(row.requested_model)} className="max-w-[85px] text-[9px] px-1.5 py-0.5" />
                    </Td>
                    <Td compact>
                      <AttributionChip
                        actor="agent"
                        label={bareModelName(row.served_model)}
                        className="max-w-[85px] text-[9px] px-1.5 py-0.5"
                      />
                    </Td>
                    <Td compact>
                      <div className="flex flex-wrap items-center gap-0.5">
                        <RoutingBadge row={row} />
                        {row.tokens_saved_by_compression && row.tokens_saved_by_compression > 0 ? (
                          <Stamp tone="agent" className="text-[9px] px-1 py-0">
                            compressed
                          </Stamp>
                        ) : null}
                      </div>
                    </Td>
                    <Td compact align="right" mono>
                      <div className="flex flex-col items-end leading-none">
                        <span className="whitespace-nowrap text-[11px]">
                          {row.input_tokens.toLocaleString()} / {row.output_tokens.toLocaleString()}
                        </span>
                        {row.cached_input_tokens && row.cached_input_tokens > 0 ? (
                          <span className="text-[9px] text-[var(--color-positive)] font-sans whitespace-nowrap mt-0.5">
                            {formatTokens(row.cached_input_tokens)} cached
                          </span>
                        ) : null}
                        {row.tokens_saved_by_compression && row.tokens_saved_by_compression > 0 ? (
                          <span className="text-[9px] text-amber-600 dark:text-amber-400 font-sans font-medium whitespace-nowrap mt-0.5" title={`Compressed from ${(row.input_tokens + row.tokens_saved_by_compression).toLocaleString()} tok`}>
                            -{formatTokens(row.tokens_saved_by_compression)} saved
                          </span>
                        ) : null}
                      </div>
                    </Td>
                    <Td compact align="right" mono>
                      <div className="flex flex-col items-end leading-none">
                        <span className="font-semibold text-[11px] whitespace-nowrap">{formatUsd(row.actual_cost_mc)}</span>
                        {(row.input_cost_mc !== undefined || row.output_cost_mc !== undefined) && row.actual_cost_mc > 0 ? (
                          <span className="text-[9px] text-[var(--color-muted-light)] font-sans whitespace-nowrap mt-0.5">
                            in: {formatUsd(row.input_cost_mc ?? 0)}
                          </span>
                        ) : null}
                      </div>
                    </Td>
                    <Td compact align="right" mono>
                      {row.gross_savings_mc > 0 ? (
                        <span className="text-[var(--color-positive)] font-bold text-[11px] whitespace-nowrap">
                          {formatUsd(row.gross_savings_mc)}
                        </span>
                      ) : (
                        <span className="text-[var(--color-muted-light)] text-[11px]">-</span>
                      )}
                    </Td>
                    <Td compact align="right" mono muted className="whitespace-nowrap text-[10px]">
                      {formatLatency(row.latency_ms)}
                    </Td>
                    <Td compact align="right" mono>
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
                        <DecisionTrace
                          steps={row.explanation ?? []}
                          score={row.complexity_score_milli}
                          routingReason={row.routing_reason}
                          servedModel={row.served_model}
                          requestedModel={row.requested_model}
                        />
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
  if (row.routing_reason === "fallback" || row.routing_reason === "provider_unavailable") {
    return `Fallback executed: Primary requested model failed or was unavailable; automatically failover-served by ${row.provider} (${row.served_model}) to prevent downtime.`;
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
  const tier = score ? (Number(score) < 0.3 ? "Simple" : Number(score) < 0.7 ? "Moderate" : "Complex") : null;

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
    provider_unavailable: "pending",
    user_override: "agent",
    passthrough: "muted",
  };
  const REASON_LABEL: Record<string, string> = {
    complexity: "routed",
    policy: "policy",
    fallback: "fallback",
    provider_unavailable: "fallback",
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
        <span
          className="text-[10px] font-mono text-[var(--color-muted-light)] pl-0.5 cursor-help"
          title={`Complexity score: ${score} (${tier} tier)`}
        >
          {score} · <span className="font-semibold text-[var(--color-ink)]">{tier}</span>
        </span>
      )}
    </div>
  );
}

function ScoreExplainerModal({ onClose }: { onClose: () => void }) {
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4 backdrop-blur-xs">
      <div className="w-full max-w-2xl rounded-xl border border-[var(--color-line)] bg-[var(--color-surface)] p-6 shadow-[4px_4px_0_0_var(--color-ink)] max-h-[90vh] overflow-y-auto">
        <div className="flex items-start justify-between border-b border-[var(--color-line)] pb-4">
          <div>
            <div className="flex items-center gap-2">
              <span className="font-serif text-xl font-bold text-[var(--color-ink)]">
                Understanding Complexity Scores
              </span>
              <Stamp tone="agent">0.00 – 1.00</Stamp>
            </div>
            <p className="mt-1 text-xs text-[var(--color-muted)]">
              How Aegis deterministically evaluates tasks to safely route simple work to cheap models and preserve frontier models for hard tasks.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close"
            className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-1.5 text-xs font-bold text-[var(--color-ink)] hover:bg-[var(--color-line)] transition-colors"
          >
            <svg className="w-3.5 h-3.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
              <line x1="18" y1="6" x2="6" y2="18" strokeLinecap="round" strokeLinejoin="round" />
              <line x1="6" y1="6" x2="18" y2="18" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        </div>

        {/* 3 Tiers Spectrum */}
        <div className="mt-5">
          <h4 className="text-xs font-bold uppercase tracking-wider text-[var(--color-muted-light)] font-mono">
            Complexity Capability Tiers
          </h4>
          <div className="mt-2 grid grid-cols-3 gap-2">
            <div className="rounded-lg border border-[#3F6B34]/30 bg-[#DCE6CC]/50 p-3 text-left">
              <div className="font-mono text-xs font-bold text-[#3F6B34]">&lt; 0.30 · Simple</div>
              <p className="mt-1 text-xs font-semibold text-[var(--color-ink)]">Economy Tier</p>
              <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
                GPT-4o-mini, Flash, Haiku. Fast, zero-loss routing for conversational &amp; recall tasks.
              </p>
            </div>
            <div className="rounded-lg border border-[#93630F]/30 bg-[#F1E0B4]/50 p-3 text-left">
              <div className="font-mono text-xs font-bold text-[#93630F]">0.30 – 0.69 · Moderate</div>
              <p className="mt-1 text-xs font-semibold text-[var(--color-ink)]">Balanced Tier</p>
              <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
                DeepSeek-V3, Qwen-Plus, Mistral. Strong coding &amp; synthesis at high savings.
              </p>
            </div>
            <div className="rounded-lg border border-[#A8341E]/30 bg-[#FBD5D5]/50 p-3 text-left">
              <div className="font-mono text-xs font-bold text-[#A8341E]">&ge; 0.70 · Complex</div>
              <p className="mt-1 text-xs font-semibold text-[var(--color-ink)]">Frontier Tier</p>
              <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
                Claude 3.5 Sonnet, GPT-4o, o1. Full reasoning power preserved.
              </p>
            </div>
          </div>
        </div>

        {/* Key Signals Table */}
        <div className="mt-5">
          <h4 className="text-xs font-bold uppercase tracking-wider text-[var(--color-muted-light)] font-mono">
            Score Calculation Formula
          </h4>
          <div className="mt-2 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] overflow-hidden text-xs">
            <div className="grid grid-cols-12 border-b border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 font-mono font-bold text-[var(--color-ink)]">
              <div className="col-span-4">Signal</div>
              <div className="col-span-3">Score Impact</div>
              <div className="col-span-5">Purpose</div>
            </div>
            <div className="divide-y divide-[var(--color-line)] font-mono text-[11px]">
              <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                <div className="col-span-4 font-semibold text-[var(--color-ink)]">Baseline</div>
                <div className="col-span-3 text-[var(--color-ink)] font-bold">+0.10</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Assumes baseline substance until proven trivial.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center">
                <div className="col-span-4 font-semibold text-[var(--color-accent)]">Reasoning Verbs</div>
                <div className="col-span-3 text-[var(--color-accent)] font-bold">up to +0.48</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Words like <em>analyze, prove, debug, architect</em>.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                <div className="col-span-4 font-semibold text-[var(--color-accent)]">Code Writing / Blocks</div>
                <div className="col-span-3 text-[var(--color-accent)] font-bold">+0.22 / +0.20</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]"><em>write, implement, refactor</em> or fenced code.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center">
                <div className="col-span-4 font-semibold text-[var(--color-accent)]">Explanatory Query</div>
                <div className="col-span-3 text-[var(--color-accent)] font-bold">+0.28</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]"><em>explain, compare, summarize, overview</em>.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                <div className="col-span-4 font-semibold text-[var(--color-accent)]">Chained Multi-step</div>
                <div className="col-span-3 text-[var(--color-accent)] font-bold">up to +0.20</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Chained compound instructions with connectives.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center">
                <div className="col-span-4 font-semibold text-[var(--color-accent)]">Context Length &amp; Turns</div>
                <div className="col-span-3 text-[var(--color-accent)] font-bold">up to +0.42</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Tokens &gt; 3,000 (+0.30) and conversation turns (+0.12).</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                <div className="col-span-4 font-semibold text-blue-600">Short Single Question</div>
                <div className="col-span-3 text-blue-600 font-bold">-0.16</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Short concise question — safely routed to economy tier.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center">
                <div className="col-span-4 font-semibold text-blue-600">Mechanical Terms</div>
                <div className="col-span-3 text-blue-600 font-bold">up to -0.18</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]"><em>translate, spell, lowercase, in one word</em>.</div>
              </div>
              <div className="grid grid-cols-12 px-3 py-2 items-center bg-[#F1E0B4]/40">
                <div className="col-span-4 font-semibold text-[var(--color-amber)]">Tool Calling Floor</div>
                <div className="col-span-3 text-[var(--color-amber)] font-bold">Floor 0.75</div>
                <div className="col-span-5 font-sans text-[var(--color-muted)]">Tool-use requests always floor at 0.75 for reliable execution.</div>
              </div>
            </div>
          </div>
        </div>

        <div className="mt-5 flex justify-end">
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-2 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface)]"
          >
            Close Guide
          </button>
        </div>
      </div>
    </div>
  );
}

function StatusBadge({ status }: { status: number }) {
  if (status >= 500) return <Badge tone="danger">{status}</Badge>;
  if (status >= 400) return <Badge tone="warn">{status}</Badge>;
  return <span className="text-[var(--color-muted-light)]">{status}</span>;
}
