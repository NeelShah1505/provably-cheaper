"use client";

import { Fragment, useEffect, useState } from "react";
import {
  api,
  type MemberUsageRow,
  type ModelPrice,
  type ProjectUsageResponse,
  type RequestLogRow,
  type Team,
  type TeamMember,
} from "@/lib/api";
import {
  AttributionChip,
  Badge,
  Button,
  Card,
  EmptyState,
  LoadFailureState,
  LoadingState,
  ProjectTabs,
  SectionHeader,
  Stamp,
  TableShell,
  Td,
  Th,
  type StampTone,
} from "@/components/ui";
import { FirstKeyAction } from "@/components/first-key-action";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import {
  bareModelName,
  complexityBand,
  formatLatency,
  formatTokens,
  formatUsd,
} from "@/lib/format";
import { DecisionTrace } from "@/components/decision-trace";
import { UsageMatrix } from "@/components/usage-matrix";
import { SmartRoutingGuideModal } from "@/components/smart-routing-guide";

/**
 * What the page says about content. The request log has no content column (Principle 4:
 * the log keeps operational metadata only), so there is nothing to show. It must not say
 * content is never stored anywhere: the cache tiers hold responses until they expire
 * (cache/exact.rs `CachedResponse`, cache/semantic.rs, cache/durable.rs encrypted), and
 * only zero-retention organisations are never cached (PP1 review). The smoke suite bans
 * the old claim.
 */
const REQUEST_LOG_CONTENT_NOTE =
  "Request logs keep metadata only, so prompt and response text is not shown here. Cached answers are held for the cache's lifetime, and zero-retention organisations are never cached.";

/**
 * The request log. Saying on the page that there is no content column is better than
 * leaving people to wonder whether we simply have not built it yet.
 */
/**
 * What the tokens compression removed were worth, in micro-cents.
 *
 * Derived from this row's own input cost, so it is priced exactly as the gateway priced the
 * tokens that were sent: rate = input_cost / input_tokens, applied to the tokens removed.
 * Zero when there is no input cost to derive a rate from, such as a cache hit.
 *
 * Used only to say how much of the Saved figure compression explains. Since D-024 the
 * gateway's own `gross_savings_mc` already contains it — the baseline prices the tokens the
 * requested model would have been sent — so this is a breakdown, never an addition. The API
 * returns `tokens_saved_by_compression` but not its value in money, hence deriving it.
 */
function compressionWorth(row: RequestLogRow): number {
  const saved = row.tokens_saved_by_compression ?? 0;
  const inputCost = row.input_cost_mc ?? 0;
  if (saved <= 0 || inputCost <= 0 || row.input_tokens <= 0) return 0;
  return Math.round((inputCost / row.input_tokens) * saved);
}

/** The Saved cell's hover text, naming the compression share of it where there is one. */
function savedTitle(row: RequestLogRow): string {
  const total = `${formatUsd(row.gross_savings_mc)} saved against what ${row.requested_model} would have cost for this answer`;
  const est = compressionWorth(row);
  if (est <= 0) return `${total}.`;
  return (
    `${total}. About ${formatUsd(est)} of that is prompt tokens removed by compression, ` +
    `which the requested model would have been sent and charged for.`
  );
}

/**
 * What the Compressed cell says on hover, including what the removed tokens were worth.
 *
 * The money matters here because the Saved column deliberately reads `-` on a row like
 * this: compression's figure is an estimate (the tokens removed are counted by us, not
 * reported by the provider), so it is kept out of the billable saving and out of the
 * savings-share fee entirely (audit A-020). Without this line the row shows 87,388 tokens
 * removed next to a dash, which reads as a bug rather than as deliberate conservatism.
 *
 * The rate is derived from this row's own input cost, which is what the gateway priced it
 * at — so the two cannot drift. Skipped when there is no input cost to derive it from,
 * such as a cache hit.
 */
function compressionTitle(row: RequestLogRow): string {
  const saved = row.tokens_saved_by_compression ?? 0;
  const before = row.input_tokens + saved;
  const base =
    `Context compression removed ${saved.toLocaleString()} prompt tokens: ` +
    `${before.toLocaleString()} compacted to ${row.input_tokens.toLocaleString()}.`;
  const worth = compressionWorth(row);
  if (worth <= 0) return base;
  return (
    `${base} Worth about ${formatUsd(worth)} at this model's input rate, and included in ` +
    `the Saved column: the model you asked for would have been sent those tokens and ` +
    `charged for them.`
  );
}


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
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [showScoreModal, setShowScoreModal] = useState(false);
  const [models, setModels] = useState<ModelPrice[]>([]);

  // The team list is fetched once - it doesn't change while filtering - and best-effort:
  // an org with no team-management feature simply gets an empty list back, and the filter
  // control below renders nothing rather than an error.
  useEffect(() => {
    api
      .listTeams()
      .then((response) => setTeams(response.teams))
      .catch(() => setTeams([]));
    api
      .models()
      .then((res) => setModels(res.models))
      .catch(() => setModels([]));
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
    setFailure(null);

    api
      .requests(200, teamId || undefined, userId || undefined)
      .then((response) => {
        if (cancelled) return;
        setRows(response.requests);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load the request log."));
        setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [teamId, userId, attempt]);

  const projectName = (id?: string | null) =>
    id ? (teams.find((t) => t.id === id)?.name ?? "-") : "-";

  const selectedProjectName = teams.find((team) => team.id === teamId)?.name ?? null;

  return (
    <>
      <SectionHeader
        title="Requests"
        description={
          selectedProjectName
            ? `Metadata for every request ${selectedProjectName} sent. ${REQUEST_LOG_CONTENT_NOTE}`
            : `Metadata for every request, organised by project. ${REQUEST_LOG_CONTENT_NOTE}`
        }
        action={
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={() => setShowScoreModal(true)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
            >
              <svg className="w-3.5 h-3.5 text-[var(--color-accent)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                <circle cx="12" cy="12" r="10" />
                <path d="M12 16v-4M12 8h.01" />
              </svg>
              How routing works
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
                  className="rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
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
        <SmartRoutingGuideModal
          onClose={() => setShowScoreModal(false)}
          models={models}
        />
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
              title: `${selectedProjectName}: usage and budget`,
              subtitle: `How ${selectedProjectName}'s requests were served over the last 30 days, the tokens they used, and spend against its budget.`,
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
          <h2 className="text-sm font-bold text-[var(--color-ink)]">
            Who sent what in this project
          </h2>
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
                        {member.user_id ? (
                          // A real button for keyboard users; the row's own click handler
                          // keeps the whole row a mouse target. stopPropagation so one
                          // click does not toggle twice.
                          <button
                            type="button"
                            aria-pressed={selected}
                            onClick={(event) => {
                              event.stopPropagation();
                              setUserId(selected ? "" : (member.user_id ?? ""));
                            }}
                            className="text-left font-semibold text-[var(--color-ink)] hover:underline"
                          >
                            {member.user_name ?? member.user_email ?? "Removed user"}
                          </button>
                        ) : (
                          "Shared keys - no person assigned"
                        )}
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

      {/* No Card around these: the loading, empty and table states each draw their own
          frame, and the wrapper doubled every border. */}
      {failure ? (
        <LoadFailureState failure={failure} onRetry={() => setAttempt((n) => n + 1)} />
      ) : loading ? (
        <LoadingState label="Loading requests…" rows={5} />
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
          action={
            userId ? (
              <Button variant="secondary" onClick={() => setUserId("")}>
                Show all members
              </Button>
            ) : teamId ? (
              <Button variant="secondary" onClick={() => setTeamId("")}>
                Show all projects
              </Button>
            ) : (
              <FirstKeyAction />
            )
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
              <Th compact align="right" className="w-[82px]"><span title="Prompt tokens context compression removed before the request was sent, and what that left. Blank when the conversation already fitted the model's context window: compression only compacts to fit.">Compressed</span></Th>
              <Th compact align="right" className="w-[68px]">Cost</Th>
              <Th compact align="right" className="w-[60px]">Saved</Th>
              <Th compact align="right" className="w-[50px]"><span title="Time to first token (TTFT) for streaming; total latency for non-streaming">Latency</span></Th>
              <Th compact align="right" className="w-[45px]">Status</Th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <Fragment key={row.request_id}>
              {/* The row opens the request's decision trace. Focusable, with Enter and
                  Space, and announced as expanded or not: a click-only row hid the
                  detail view from anyone not using a mouse. */}
              <tr
                onClick={() =>
                  setExpandedId((current) =>
                    current === row.request_id ? null : row.request_id,
                  )
                }
                onKeyDown={(event) => {
                  if (event.key !== "Enter" && event.key !== " ") return;
                  event.preventDefault();
                  setExpandedId((current) =>
                    current === row.request_id ? null : row.request_id,
                  );
                }}
                tabIndex={0}
                aria-expanded={expandedId === row.request_id}
                className="cursor-pointer hover:bg-[var(--color-surface2)] focus-visible:bg-[var(--color-surface2)] focus-visible:outline-2 focus-visible:outline-[var(--color-accent)]"
                title="Show this request's decision trace"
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
                    {/* Written into the provider's prompt cache, and billed. Without this
                        line an agent's first turn showed "83 / 16" next to a cost only a
                        4,000-token request could produce, which read as a billing fault. */}
                    {row.cache_write_tokens && row.cache_write_tokens > 0 ? (
                      <span
                        className="text-[9px] text-[var(--color-muted)] font-sans whitespace-nowrap mt-0.5"
                        title={`${row.cache_write_tokens.toLocaleString()} tokens written into the provider's prompt cache on this request. They are charged now, at a small premium, and make the next turn's reread cheap — which is why the cost here is larger than the ${row.input_tokens.toLocaleString()} fresh input tokens alone would suggest.`}
                      >
                        {formatTokens(row.cache_write_tokens)} written
                      </span>
                    ) : null}
                  </div>
                </Td>
                {/* Compression gets its own column rather than a third line under Tokens:
                    the saving is the pillar's whole claim, and buried as a footnote it read
                    as a rounding note on the token count. Amber, because it is the one
                    figure here that says something was changed on the way out. */}
                <Td compact align="right" mono>
                  {row.tokens_saved_by_compression && row.tokens_saved_by_compression > 0 ? (
                    <div className="flex flex-col items-end leading-none">
                      <span
                        className="text-[11px] font-bold text-[var(--color-amber)] whitespace-nowrap"
                        title={compressionTitle(row)}
                      >
                        -{formatTokens(row.tokens_saved_by_compression)}
                      </span>
                      <span className="text-[9px] text-[var(--color-muted-light)] font-sans whitespace-nowrap mt-0.5">
                        {formatTokens(row.input_tokens + row.tokens_saved_by_compression)} →{" "}
                        {formatTokens(row.input_tokens)}
                      </span>
                    </div>
                  ) : (
                    <span className="text-[var(--color-muted-light)] text-[11px]">-</span>
                  )}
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
                    <div className="flex flex-col items-end leading-none">
                      {/* Since D-024 this figure already includes what compression removed,
                          because the baseline prices the tokens the requested model would
                          have been sent. Nothing is added here — doing so would count the
                          compression saving twice. */}
                      <span
                        className="text-[var(--color-positive)] font-bold text-[11px] whitespace-nowrap"
                        title={savedTitle(row)}
                      >
                        {formatUsd(row.gross_savings_mc)}
                      </span>
                      {compressionWorth(row) > 0 && (
                        <span className="text-[9px] text-[var(--color-muted-light)] font-sans whitespace-nowrap mt-0.5">
                          incl. {formatUsd(compressionWorth(row))} compression
                        </span>
                      )}
                    </div>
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
                      Tokens + Compressed + Cost + Saved + Latency + Status. Counted from
                      the header above so a column added there can't silently desync this
                      row. */}
                  <td
                    colSpan={teams.length > 0 ? 12 : 11}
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
    </>
  );
}

function getRoutingTooltip(row: RequestLogRow): string {
  // Plain statements of what happened, nothing the log cannot show: the old copy promised
  // "instant zero-cost" cache hits, routing "without quality loss" and a requested model
  // "already optimal for this tier" - none of which a request record can verify.
  if (row.cache_hit) {
    return `Served from the Aegis cache (${row.cache_type ?? "exact"} match) without calling a provider.`;
  }
  const score = row.complexity_score_milli != null ? row.complexity_score_milli / 1000 : null;
  if (row.routing_reason === "fallback" || row.routing_reason === "provider_unavailable") {
    return `Fallback: the requested model failed or was unavailable, so ${row.served_model} on ${row.provider} answered instead.`;
  }
  if (row.routing_reason === "complexity") {
    const scored = score != null ? `Scored ${complexityBand(score)} (${score.toFixed(2)}), so it` : "It";
    return `Routed: ${scored} was served by ${row.served_model} on ${row.provider} instead of ${row.requested_model}.`;
  }
  if (row.routing_reason === "policy") {
    return `Policy: an organisation or project policy chose ${row.served_model}.`;
  }
  if (row.routing_reason === "user_override") {
    return `Override: the caller's X-Aegis-Routing-Hint header set the routing.`;
  }
  // A concrete model id (provider/model) was named, so routing was deliberately skipped:
  // naming a model opts out of substitution (A-020 — a named model is never silently served
  // by something measurably worse). A virtual name like "auto" is what lets Aegis route.
  if (row.requested_model.includes("/")) {
    return `Passthrough: you asked for ${row.requested_model} by name, so Aegis served exactly that and did not substitute a cheaper model. To let Aegis route to the cheapest model that still clears the quality bar, request "auto" (or set your tool's model to "auto").`;
  }
  return `Passthrough: served by the requested model, ${row.requested_model}, on ${row.provider}.`;
}

function RoutingBadge({ row }: { row: RequestLogRow }) {
  const tooltip = getRoutingTooltip(row);
  const score = row.complexity_score_milli != null ? (row.complexity_score_milli / 1000).toFixed(2) : null;
  const tier = score ? complexityBand(Number(score)) : null;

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
          title={`Complexity score: ${score} (${tier})`}
        >
          {score} · <span className="font-semibold text-[var(--color-ink)]">{tier}</span>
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
