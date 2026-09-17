"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import {
  api,
  ApiError,
  getErrorMessage,
  type ApiKey,
  type EmailSettings,
  type MemberUsageRow,
  type Member,
  type ProjectUsageResponse,
  type Team,
  type TeamMember,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Field,
  SectionHeader,
  Stat,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { AllocationMeters } from "@/components/allocation-meters";
import { formatRelative, formatTokens, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { copyToClipboard } from "@/lib/clipboard";

/**
 * One project: its lead, its members, their allocations, and what it spent.
 *
 * Split out of the Projects & People list deliberately. A project is the unit spend is
 * attributed to and budgets are scoped to, so it earns a page rather than an expander -
 * and the standing needed to see it is different from the standing needed to see the
 * organisation's people: an org owner/admin reaches any project, a project **lead** reaches
 * only the one they lead, and everyone else gets a 404 from the gateway rather than a 403,
 * because a project they have no standing in must not be confirmed to exist. See
 * `docs/rbac.md` and `assert_project_access`.
 */
export default function ProjectPage() {
  const params = useParams<{ id: string }>();
  const teamId = params.id;
  const { canWrite } = useAuth();

  const [team, setTeam] = useState<Team | null>(null);
  const [roster, setRoster] = useState<TeamMember[]>([]);
  const [orgMembers, setOrgMembers] = useState<Member[]>([]);
  const [usage, setUsage] = useState<ProjectUsageResponse | null>(null);
  // Per-person input/output tokens for this project. Same standing as the roster, so a
  // lead sees it too; settled separately so a refusal costs this table and not the page.
  const [tokensByMember, setTokensByMember] = useState<MemberUsageRow[] | null>(null);
  // Keys scoped to this project. `GET /api/keys` narrows itself by the caller's own
  // standing (an owner/admin sees every key; anyone else sees only their own plus
  // shared ones) - filtered here by team_id rather than needing a project-scoped
  // endpoint of its own, since the visibility rule already lives in one place.
  const [projectKeys, setProjectKeys] = useState<ApiKey[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notFound, setNotFound] = useState(false);

  // Roster mutations
  const [emailConfig, setEmailConfig] = useState<EmailSettings | null>(null);
  const [addMode, setAddMode] = useState<"existing" | "invite">("existing");
  const [newMemberId, setNewMemberId] = useState("");
  const [newMemberRole, setNewMemberRole] = useState<"lead" | "member">("member");
  const [newMemberDollarAllocation, setNewMemberDollarAllocation] = useState("");
  const [newMemberTokenAllocation, setNewMemberTokenAllocation] = useState("");
  const [addingMember, setAddingMember] = useState(false);
  const [inviteEmail, setInviteEmail] = useState("");
  const [inviteName, setInviteName] = useState("");
  const [invitingMember, setInvitingMember] = useState(false);
  const [lastInviteUrl, setLastInviteUrl] = useState<string | null>(null);
  const [copiedLink, setCopiedLink] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [editingAllocationFor, setEditingAllocationFor] = useState<string | null>(null);
  const [allocationDollarDraft, setAllocationDollarDraft] = useState("");
  const [allocationTokenDraft, setAllocationTokenDraft] = useState("");
  const [savingAllocation, setSavingAllocation] = useState(false);

  // Rename
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState("");
  const [renaming, setRenaming] = useState(false);

  const refreshRoster = useCallback(async () => {
    const response = await api.listTeamMembers(teamId);
    setRoster(response.members);
  }, [teamId]);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      // The project itself comes from the org's project list rather than a dedicated
      // endpoint: the gateway has no GET /api/org/teams/{id}, and inventing one here
      // would be a second access path to keep in step with `assert_project_access`.
      const [teamsResponse, rosterResponse] = await Promise.all([
        api.listTeams(),
        api.listTeamMembers(teamId),
      ]);
      const found = teamsResponse.teams.find((t) => t.id === teamId) ?? null;
      if (!found) {
        setNotFound(true);
        setLoading(false);
        return;
      }
      setTeam(found);
      setRoster(rosterResponse.members);
      setError(null);
    } catch (caught) {
      // A 404 here is the honest answer for a caller with no standing in this project,
      // not an error state - say so plainly rather than showing a scary failure.
      if (caught instanceof ApiError && caught.status === 404) {
        setNotFound(true);
      } else {
        setError(getErrorMessage(caught, "Could not load this project."));
      }
    }
    setLoading(false);
  }, [teamId]);

  useEffect(() => {
    void load();
  }, [load]);

  // Figures are advisory next to the roster: each is allowed to fail on its own without
  // costing the page the roster it exists to manage.
  useEffect(() => {
    let cancelled = false;
    api
      .projectUsage(teamId)
      .then((response) => {
        if (!cancelled) setUsage(response);
      })
      .catch(() => {
        if (!cancelled) setUsage(null);
      });
    api
      .analyticsMembers(teamId)
      .then((response) => {
        if (!cancelled) setTokensByMember(response.members);
      })
      .catch(() => {
        if (!cancelled) setTokensByMember(null);
      });
    api
      .listKeys()
      .then((response) => {
        if (!cancelled) {
          setProjectKeys(response.keys.filter((key) => key.team_id === teamId));
        }
      })
      .catch(() => {
        if (!cancelled) setProjectKeys(null);
      });
    return () => {
      cancelled = true;
    };
  }, [teamId]);

  // Only writers can add someone, and only an org member can be added - so the candidate
  // list is worth fetching only for them.
  useEffect(() => {
    if (!canWrite) return;
    api
      .listMembers()
      .then((response) => setOrgMembers(response.members))
      .catch(() => setOrgMembers([]));
    api
      .getEmailSettings()
      .then(setEmailConfig)
      .catch(() => setEmailConfig(null));
  }, [canWrite]);

  async function handleAddMember(event: React.FormEvent) {
    event.preventDefault();
    if (!newMemberId) return;
    setAddingMember(true);
    try {
      await api.addTeamMember(teamId, newMemberId, newMemberRole);

      const dollarStr = newMemberDollarAllocation.replace(/[$,_\s]/g, "");
      const tokenStr = newMemberTokenAllocation.replace(/[,_\s]/g, "");
      const dollarVal = dollarStr ? Number(dollarStr) : null;
      const tokenVal = tokenStr ? Number(tokenStr) : null;

      if (dollarVal !== null && (!Number.isFinite(dollarVal) || dollarVal <= 0)) {
        setError("Dollar budget must be a positive number.");
        setAddingMember(false);
        return;
      }
      if (tokenVal !== null && (!Number.isFinite(tokenVal) || tokenVal <= 0)) {
        setError("Token allocation must be a positive number.");
        setAddingMember(false);
        return;
      }

      const hasDollar = dollarVal !== null && dollarVal > 0;
      const hasToken = tokenVal !== null && tokenVal > 0;

      if (hasDollar || hasToken) {
        await api.setMemberAllocation(teamId, newMemberId, {
          limit_mc: hasDollar ? Math.round(dollarVal! * 1_000_000) : null,
          limit_tokens: hasToken ? Math.round(tokenVal!) : null,
          hard_limit: true,
        });
      }

      await refreshRoster();
      setNewMemberId("");
      setNewMemberDollarAllocation("");
      setNewMemberTokenAllocation("");
      // Back to "member" once this project has a lead: the first person added usually
      // should be one, everyone after usually should not.
      setNewMemberRole("member");
      setError(null);
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not add that person."));
    }
    setAddingMember(false);
  }

  async function handleInviteAndAddToProject(event: React.FormEvent) {
    event.preventDefault();
    if (!inviteEmail.trim()) return;
    setInvitingMember(true);
    setError(null);
    setNotice(null);
    setLastInviteUrl(null);
    try {
      const inviteRes = await api.inviteMember(
        inviteEmail.trim(),
        "member",
        inviteName.trim() || undefined,
      );

      if (inviteRes.user_id) {
        await api.addTeamMember(teamId, inviteRes.user_id, newMemberRole);

        const dollarStr = newMemberDollarAllocation.replace(/[$,_\s]/g, "");
        const tokenStr = newMemberTokenAllocation.replace(/[,_\s]/g, "");
        const dollarVal = dollarStr ? Number(dollarStr) : null;
        const tokenVal = tokenStr ? Number(tokenStr) : null;

        const hasDollar = dollarVal !== null && dollarVal > 0;
        const hasToken = tokenVal !== null && tokenVal > 0;

        if (hasDollar || hasToken) {
          await api.setMemberAllocation(teamId, inviteRes.user_id, {
            limit_mc: hasDollar ? Math.round(dollarVal! * 1_000_000) : null,
            limit_tokens: hasToken ? Math.round(tokenVal!) : null,
            hard_limit: true,
          });
        }
      }

      if (inviteRes.invite_url) {
        let linkToUse = inviteRes.invite_url;
        try {
          const url = new URL(inviteRes.invite_url);
          url.protocol = window.location.protocol;
          url.host = window.location.host;
          linkToUse = url.toString();
        } catch {
          linkToUse = inviteRes.invite_url;
        }
        setLastInviteUrl(linkToUse);
        await copyToClipboard(linkToUse);
        setCopiedLink(true);
        setTimeout(() => setCopiedLink(false), 3000);
      }

      if (inviteRes.email_sent) {
        setNotice(
          `Invitation email delivered to ${inviteEmail.trim()} via ${inviteRes.email_provider ?? "email service"} and added to ${team?.name ?? "project"}!`,
        );
      } else {
        const errDetail = inviteRes.email_error ? ` (Email delivery note: ${inviteRes.email_error})` : "";
        setNotice(
          `Colleague invited and added to project! Direct activation link generated and copied for ${inviteEmail.trim()}.${errDetail}`,
        );
      }

      setInviteEmail("");
      setInviteName("");
      setNewMemberDollarAllocation("");
      setNewMemberTokenAllocation("");
      setNewMemberRole("member");

      await Promise.all([
        refreshRoster(),
        api.listMembers().then((res) => setOrgMembers(res.members)).catch(() => {}),
      ]);
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not invite and add that person."));
    } finally {
      setInvitingMember(false);
    }
  }

  async function handleRemoveMember(member: TeamMember) {
    if (
      !window.confirm(
        `Remove ${member.email} from "${team?.name ?? "this project"}"? They keep their organisation access: this only removes them from the project, along with any allocation they had here.`,
      )
    ) {
      return;
    }
    try {
      await api.removeTeamMember(teamId, member.user_id);
      await refreshRoster();
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not remove that person."));
    }
  }

  async function handleSetAllocation(event: React.FormEvent, member: TeamMember) {
    event.preventDefault();
    setSavingAllocation(true);
    try {
      const dollarStr = allocationDollarDraft.replace(/[$,_\s]/g, "");
      const tokenStr = allocationTokenDraft.replace(/[,_\s]/g, "");
      const dollarVal = dollarStr ? Number(dollarStr) : null;
      const tokenVal = tokenStr ? Number(tokenStr) : null;

      if (dollarVal !== null && (!Number.isFinite(dollarVal) || dollarVal <= 0)) {
        setError("Dollar budget must be a positive number.");
        setSavingAllocation(false);
        return;
      }
      if (tokenVal !== null && (!Number.isFinite(tokenVal) || tokenVal <= 0)) {
        setError("Token allocation must be a positive number.");
        setSavingAllocation(false);
        return;
      }

      if (dollarVal === null && tokenVal === null) {
        // Both cleared - clear the allocation row entirely
        await api.clearMemberAllocation(teamId, member.user_id);
      } else {
        await api.setMemberAllocation(teamId, member.user_id, {
          limit_mc: dollarVal !== null ? Math.round(dollarVal * 1_000_000) : null,
          limit_tokens: tokenVal !== null ? Math.round(tokenVal) : null,
          hard_limit: true,
        });
      }
      await refreshRoster();
      setEditingAllocationFor(null);
      setError(null);
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not save that allocation."));
    }
    setSavingAllocation(false);
  }

  async function handleClearAllocation(member: TeamMember) {
    if (
      !window.confirm(
        `Remove ${member.email}'s allocation in "${team?.name ?? "this project"}"? Their spend here goes back to being bounded by this project's budget and the organisation ceiling.`,
      )
    ) {
      return;
    }
    try {
      await api.clearMemberAllocation(teamId, member.user_id);
      await refreshRoster();
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not clear that allocation."));
    }
  }

  async function handleRename(event: React.FormEvent) {
    event.preventDefault();
    if (!team || !nameDraft.trim() || nameDraft.trim() === team.name) {
      setEditingName(false);
      return;
    }
    setRenaming(true);
    try {
      await api.updateTeam(teamId, nameDraft.trim());
      setTeam({ ...team, name: nameDraft.trim() });
      setEditingName(false);
      setError(null);
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not rename this project."));
    }
    setRenaming(false);
  }

  const lead = roster.find((m) => m.role === "lead") ?? null;
  const tokensFor = (userId: string) =>
    tokensByMember?.find((row) => row.user_id === userId) ?? null;

  if (notFound) {
    return (
      <>
        <SectionHeader
          title="Project not found"
          description="Either it does not exist, or you have no standing in it. Only an organisation owner or admin, or this project's own lead, can open a project."
        />
        <Card>
          <EmptyState
            title="Nothing to show"
            description="Ask an organisation admin to add you to this project, or pick one you lead."
          />
        </Card>
        <div className="mt-4">
          <Link
            href="/team"
            className="text-xs font-bold text-[var(--color-accent)] hover:underline"
          >
            ← Back to Projects &amp; People
          </Link>
        </div>
      </>
    );
  }

  return (
    <>
      <div className="mb-2">
        <Link
          href="/team"
          className="text-xs font-bold text-[var(--color-muted)] hover:text-[var(--color-accent)] hover:underline"
        >
          ← Projects &amp; People
        </Link>
      </div>

      <SectionHeader
        title={team?.name ?? "Project"}
        description="This project's lead, its people, what each of them may spend here, and what it has actually cost. Renaming does not move its usage history; the figures follow the new name."
        action={
          canWrite && team && !editingName ? (
            <Button
              variant="secondary"
              onClick={() => {
                setNameDraft(team.name);
                setEditingName(true);
              }}
            >
              Rename
            </Button>
          ) : undefined
        }
      />

      {editingName && team && (
        <Card className="mb-4 p-5">
          <form onSubmit={handleRename} className="flex flex-wrap items-end gap-2">
            <div className="max-w-xs flex-1">
              <Field
                label="Project name"
                id="rename-project"
                value={nameDraft}
                onChange={setNameDraft}
                required
              />
            </div>
            <Button type="submit" disabled={renaming || !nameDraft.trim()}>
              {renaming ? "Saving…" : "Save"}
            </Button>
            <Button variant="ghost" type="button" onClick={() => setEditingName(false)}>
              Cancel
            </Button>
          </form>
        </Card>
      )}

      {error && (
        <div className="mb-4">
          <ErrorState message={error} />
        </div>
      )}

      {notice && (
        <div className="mb-4 flex items-center justify-between gap-3 rounded-xl border border-[var(--color-positive-line)] bg-[var(--color-positive-surface)] p-3.5 text-xs font-medium text-[var(--color-positive)]">
          <span>{notice}</span>
          <button
            type="button"
            onClick={() => setNotice(null)}
            className="text-[11px] font-bold underline cursor-pointer shrink-0"
          >
            Dismiss
          </button>
        </div>
      )}

      {lastInviteUrl && (
        <div className="mb-6 rounded-2xl border-2 border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
          <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-4">
            <div className="flex-1 min-w-0">
              <div className="flex items-center gap-2">
                <span className="font-mono text-xs font-bold uppercase tracking-wider text-[var(--color-accent)]">
                  One-Click Invite Link
                </span>
                <span className="rounded bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--color-muted)]">
                  Single-use
                </span>
              </div>
              <div
                onClick={async () => {
                  await copyToClipboard(lastInviteUrl);
                  setCopiedLink(true);
                  setTimeout(() => setCopiedLink(false), 3000);
                }}
                className="mt-2 block cursor-pointer select-all truncate rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-xs text-[var(--color-ink)] transition-colors hover:border-[var(--color-accent)]"
                title="Click to copy"
              >
                {lastInviteUrl}
              </div>
              <p className="mt-1.5 text-[11px] text-[var(--color-muted-light)]">
                Send this link directly to your colleague to activate their account and access this project.
              </p>
            </div>
            <button
              type="button"
              onClick={async () => {
                await copyToClipboard(lastInviteUrl);
                setCopiedLink(true);
                setTimeout(() => setCopiedLink(false), 3000);
              }}
              className="shrink-0 rounded-xl bg-[var(--color-accent)] px-5 py-2.5 text-xs font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent-dark)] transition-all cursor-pointer flex items-center gap-1.5"
            >
              {copiedLink ? "Copied to clipboard!" : "Copy Link"}
            </button>
          </div>
        </div>
      )}

      {loading ? (
        <Card>
          <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
            Loading…
          </p>
        </Card>
      ) : (
        <>
          {usage && (
            <div className="mb-6 grid gap-3 sm:grid-cols-3">
              <Stat
                label="This project spent"
                value={formatUsd(usage.summary.actual_cost_mc)}
                sublabel={`${usage.summary.requests.toLocaleString()} requests, last 30 days`}
              />
              <Stat
                label="Saved"
                value={formatUsd(usage.summary.gross_savings_mc)}
                sublabel={`${usage.derived.savings_percent.toFixed(1)}% of what the requested models would have cost`}
                accent
              />
              <Stat
                label="Cache hit rate"
                value={`${usage.derived.cache_hit_rate.toFixed(1)}%`}
              />
            </div>
          )}

          <Card className="mb-6 p-5">
            <div className="mb-1 flex items-center gap-2">
              <h3 className="text-sm font-bold text-[var(--color-ink)]">Project lead</h3>
              {lead && (
                <Badge tone="accent" size="sm">
                  lead
                </Badge>
              )}
            </div>
            {lead ? (
              <p className="text-xs font-medium text-[var(--color-muted)]">
                <span className="font-bold text-[var(--color-ink)]">
                  {lead.name ?? lead.email}
                </span>{" "}
                leads this project. A lead can open it, manage its roster and allocations,
                and read its spend, without full organisation admin.
              </p>
            ) : (
              <p className="text-xs font-medium text-[var(--color-muted-light)]">
                No lead yet. Until one is named, only organisation owners and admins can
                open this project. Add someone below with the role set to{" "}
                <span className="font-bold">Lead</span>.
              </p>
            )}
          </Card>

          <Card className="mb-6 p-5">
            <h3 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
              People in this project
            </h3>
            <p className="mb-4 text-xs font-medium text-[var(--color-muted-light)]">
              Each person&rsquo;s allocation is their own cap inside this project,
              enforced at the gateway under the project&rsquo;s budget and the
              organisation ceiling.
            </p>

            {roster.length === 0 ? (
              <p className="mb-4 text-xs font-medium text-[var(--color-muted-light)]">
                Nobody has been added to this project yet.
              </p>
            ) : (
              <ul className="mb-4 divide-y divide-[var(--color-line)] rounded-xl border border-[var(--color-line)]">
                {roster.map((member) => {
                  const tokens = tokensFor(member.user_id);
                  const isCapped =
                    member.allocation_tokens !== null ||
                    (member.allocation_mc !== null &&
                      member.allocation_mc < Number.MAX_SAFE_INTEGER);
                  return (
                    <li key={member.user_id} className="flex flex-col gap-2 px-4 py-3">
                      <div className="flex items-center justify-between gap-3">
                        <div className="min-w-0">
                          <div className="truncate text-xs font-bold text-[var(--color-ink)]">
                            {member.name ?? member.email}
                          </div>
                          {member.name && (
                            <div className="truncate text-[11px] text-[var(--color-muted-light)]">
                              {member.email}
                            </div>
                          )}
                          {tokens && (
                            <div className="mt-0.5 text-[11px] font-medium text-[var(--color-muted)]">
                              {tokens.requests.toLocaleString()} requests ·{" "}
                              {formatTokens(tokens.input_tokens)} in ·{" "}
                              {formatTokens(tokens.output_tokens)} out
                            </div>
                          )}
                        </div>
                        <div className="flex shrink-0 items-center gap-2">
                          <Badge
                            tone={member.role === "lead" ? "accent" : "neutral"}
                            size="sm"
                          >
                            {member.role}
                          </Badge>
                          {canWrite && (
                            <>
                              <button
                                type="button"
                                onClick={() => {
                                  setEditingAllocationFor(member.user_id);
                                  const existingDollars =
                                    member.allocation_mc !== null &&
                                    member.allocation_mc < Number.MAX_SAFE_INTEGER
                                      ? (member.allocation_mc / 1_000_000).toString()
                                      : "";
                                  setAllocationDollarDraft(existingDollars);
                                  setAllocationTokenDraft(
                                    member.allocation_tokens !== null
                                      ? member.allocation_tokens.toString()
                                      : "",
                                  );
                                }}
                                className="text-[10px] font-bold text-[var(--color-accent)] hover:underline"
                              >
                                {isCapped ? "Edit cap" : "Set cap"}
                              </button>
                              {isCapped && (
                                <button
                                  type="button"
                                  onClick={() => handleClearAllocation(member)}
                                  className="text-[10px] font-bold text-[var(--color-muted-light)] hover:underline"
                                >
                                  Clear
                                </button>
                              )}
                              <Button
                                variant="danger"
                                onClick={() => handleRemoveMember(member)}
                              >
                                Remove
                              </Button>
                            </>
                          )}
                        </div>
                      </div>
                      {editingAllocationFor === member.user_id ? (
                        <form
                          onSubmit={(event) => handleSetAllocation(event, member)}
                          className="flex flex-wrap items-end gap-3 pt-1"
                        >
                          <div className="w-36">
                            <Field
                              label="Dollar budget ($)"
                              id={`allocation-dollar-${member.user_id}`}
                              value={allocationDollarDraft}
                              onChange={setAllocationDollarDraft}
                              placeholder="Optional (e.g. 50.00)"
                            />
                          </div>
                          <div className="w-36">
                            <Field
                              label="Token allocation"
                              id={`allocation-token-${member.user_id}`}
                              value={allocationTokenDraft}
                              onChange={setAllocationTokenDraft}
                              placeholder="Optional (e.g. 100,000)"
                            />
                          </div>
                          <Button type="submit" disabled={savingAllocation}>
                            {savingAllocation ? "Saving…" : "Save"}
                          </Button>
                          <Button
                            variant="ghost"
                            type="button"
                            onClick={() => setEditingAllocationFor(null)}
                          >
                            Cancel
                          </Button>
                        </form>
                      ) : (
                        <AllocationMeters member={member} />
                      )}
                    </li>
                  );
                })}
              </ul>
            )}

            {canWrite && (
              <div className="mt-4 border-t border-[var(--color-line)] pt-4">
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <span className="text-xs font-bold text-[var(--color-ink)]">
                      Add to this project:
                    </span>
                    <div className="flex rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-0.5 text-[11px] font-semibold">
                      <button
                        type="button"
                        onClick={() => setAddMode("existing")}
                        className={`rounded-md px-2.5 py-1 transition-colors cursor-pointer ${
                          addMode === "existing"
                            ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                            : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                        }`}
                      >
                        Existing Member
                      </button>
                      <button
                        type="button"
                        onClick={() => setAddMode("invite")}
                        className={`rounded-md px-2.5 py-1 transition-colors cursor-pointer ${
                          addMode === "invite"
                            ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                            : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                        }`}
                      >
                        ＋ Invite by Email
                      </button>
                    </div>
                  </div>

                  {emailConfig?.configured ? (
                    <span className="inline-flex items-center gap-1.5 text-[11px] text-[var(--color-positive)] font-bold">
                      <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />
                      Auto-mail active ({emailConfig.provider.toUpperCase()})
                    </span>
                  ) : (
                    <Link
                      href="/settings#email"
                      className="text-[11px] text-[var(--color-muted-light)] hover:text-[var(--color-accent)] underline"
                    >
                      Configure Auto-Email &rarr;
                    </Link>
                  )}
                </div>

                {addMode === "existing" ? (
                  <form
                    onSubmit={handleAddMember}
                    className="grid gap-3 sm:grid-cols-[1.5fr_1fr_1fr_auto_auto] sm:items-end"
                  >
                    <div>
                      <label
                        htmlFor="new-member"
                        className="block text-xs font-bold text-[var(--color-ink)]"
                      >
                        Add a person
                      </label>
                      <select
                        id="new-member"
                        value={newMemberId}
                        onChange={(event) => setNewMemberId(event.target.value)}
                        className="mt-1.5 w-full rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3.5 py-2.5 text-xs text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:ring-1 focus:ring-[var(--color-accent)] focus:outline-none transition-colors"
                      >
                        <option value="">Choose an organisation member…</option>
                        {orgMembers
                          .filter(
                            (candidate) =>
                              !roster.some((m) => m.user_id === candidate.user_id),
                          )
                          .map((candidate) => (
                            <option key={candidate.user_id} value={candidate.user_id}>
                              {candidate.name ?? candidate.email}
                            </option>
                          ))}
                      </select>
                    </div>
                    <Field
                      label="Dollar budget ($)"
                      id="new-member-dollar-allocation"
                      value={newMemberDollarAllocation}
                      onChange={setNewMemberDollarAllocation}
                      placeholder="Optional (e.g. 50.00)"
                    />
                    <Field
                      label="Token allocation"
                      id="new-member-token-allocation"
                      value={newMemberTokenAllocation}
                      onChange={setNewMemberTokenAllocation}
                      placeholder="Optional (e.g. 100,000)"
                    />
                    <div>
                      <label
                        htmlFor="new-member-role"
                        className="block text-xs font-bold text-[var(--color-ink)]"
                      >
                        Role
                      </label>
                      <select
                        id="new-member-role"
                        value={newMemberRole}
                        onChange={(event) =>
                          setNewMemberRole(event.target.value as "lead" | "member")
                        }
                        className="mt-1.5 w-full rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3.5 py-2.5 text-xs text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:ring-1 focus:ring-[var(--color-accent)] focus:outline-none transition-colors"
                      >
                        <option value="member">Member</option>
                        <option value="lead">Lead</option>
                      </select>
                    </div>
                    <Button type="submit" disabled={addingMember || !newMemberId}>
                      {addingMember ? "Adding…" : "Add to project"}
                    </Button>
                  </form>
                ) : (
                  <form
                    onSubmit={handleInviteAndAddToProject}
                    className="grid gap-3 sm:grid-cols-[1.3fr_1.1fr_0.9fr_0.9fr_auto_auto] sm:items-end"
                  >
                    <Field
                      label="Colleague's work email"
                      id="project-invite-email"
                      type="email"
                      value={inviteEmail}
                      onChange={setInviteEmail}
                      required
                      placeholder="colleague@company.com"
                    />
                    <Field
                      label="Full name (optional)"
                      id="project-invite-name"
                      value={inviteName}
                      onChange={setInviteName}
                      placeholder="Alex Mercer"
                    />
                    <Field
                      label="Dollar budget ($)"
                      id="invite-member-dollar-allocation"
                      value={newMemberDollarAllocation}
                      onChange={setNewMemberDollarAllocation}
                      placeholder="e.g. 50.00"
                    />
                    <Field
                      label="Token allocation"
                      id="invite-member-token-allocation"
                      value={newMemberTokenAllocation}
                      onChange={setNewMemberTokenAllocation}
                      placeholder="e.g. 100,000"
                    />
                    <div>
                      <label
                        htmlFor="invite-member-role"
                        className="block text-xs font-bold text-[var(--color-ink)]"
                      >
                        Role
                      </label>
                      <select
                        id="invite-member-role"
                        value={newMemberRole}
                        onChange={(event) =>
                          setNewMemberRole(event.target.value as "lead" | "member")
                        }
                        className="mt-1.5 w-full rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3.5 py-2.5 text-xs text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:ring-1 focus:ring-[var(--color-accent)] focus:outline-none transition-colors"
                      >
                        <option value="member">Member</option>
                        <option value="lead">Lead</option>
                      </select>
                    </div>
                    <Button type="submit" disabled={invitingMember || !inviteEmail.trim()}>
                      {invitingMember ? "Inviting…" : "Invite & Add"}
                    </Button>
                  </form>
                )}
              </div>
            )}
            <p className="mt-2 text-xs font-medium leading-relaxed text-[var(--color-muted-light)]">
              A <span className="font-bold">lead</span> may open this project and manage
              its roster, allocations, and routing default without full organisation
              admin. A <span className="font-bold">member</span> is an attribution and
              allocation target: their spend here is tracked and capped, but reading this
              page needs org admin or lead standing.
            </p>
          </Card>

          {projectKeys && (
            <Card className="mb-6 p-5">
              <div className="mb-1 flex items-center justify-between gap-3">
                <h3 className="text-sm font-bold text-[var(--color-ink)]">
                  Keys in this project
                </h3>
                <Link
                  href="/keys"
                  className="text-xs font-bold text-[var(--color-accent)] hover:underline"
                >
                  Manage keys →
                </Link>
              </div>
              <p className="mb-4 text-xs font-medium text-[var(--color-muted-light)]">
                Every key here is fixed to this project: its rate limit and routing
                default apply only to the traffic it sends. Create or edit one from the
                API Keys page.
              </p>
              {projectKeys.length === 0 ? (
                <p className="text-xs font-medium text-[var(--color-muted-light)]">
                  No keys are scoped to this project yet.
                </p>
              ) : (
                <ul className="divide-y divide-[var(--color-line)] rounded-xl border border-[var(--color-line)]">
                  {projectKeys.map((key) => {
                    const assignee = key.assigned_to_user_id
                      ? roster.find((m) => m.user_id === key.assigned_to_user_id)
                      : null;
                    return (
                      <li
                        key={key.id}
                        className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5"
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="truncate text-xs font-bold text-[var(--color-ink)]">
                              {key.name}
                            </span>
                            {assignee ? (
                              <Badge tone="neutral" size="sm">
                                {assignee.name ?? assignee.email}
                              </Badge>
                            ) : (
                              <span className="text-[10px] text-[var(--color-muted-light)]">
                                shared
                              </span>
                            )}
                          </div>
                          <div className="text-[11px] font-mono text-[var(--color-muted-light)]">
                            {key.key_prefix}… · last used {formatRelative(key.last_used_at)}
                          </div>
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
                    );
                  })}
                </ul>
              )}
            </Card>
          )}

          {tokensByMember && tokensByMember.length > 0 && (
            <Card className="p-5">
              <h3 className="mb-1 text-sm font-bold text-[var(--color-ink)]">
                Tokens by member
              </h3>
              <p className="mb-4 text-xs font-medium text-[var(--color-muted-light)]">
                What each person actually sent and received in this project. Includes
                traffic from shared project keys with nobody assigned, so these rows sum
                to the project total above.
              </p>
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
                  {tokensByMember.map((row) => (
                    <tr key={row.user_id ?? "unattributed"}>
                      <Td muted={!row.user_id}>
                        {row.user_id
                          ? (row.user_name ?? row.user_email ?? "Removed user")
                          : "Shared keys (no person assigned)"}
                      </Td>
                      <Td align="right">{row.requests.toLocaleString()}</Td>
                      <Td align="right">
                        <div>{formatTokens(row.input_tokens)}</div>
                        {row.cached_input_tokens > 0 && (
                          <div className="text-[11px] text-[var(--color-muted-light)]">
                            +{formatTokens(row.cached_input_tokens)} cached
                          </div>
                        )}
                      </Td>
                      <Td align="right">{formatTokens(row.output_tokens)}</Td>
                      <Td align="right">{formatUsd(row.actual_cost_mc)}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableShell>
            </Card>
          )}
        </>
      )}
    </>
  );
}
