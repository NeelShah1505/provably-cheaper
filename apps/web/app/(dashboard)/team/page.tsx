"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import {
  api,
  ApiError,
  ROUTING_MODES,
  type Member,
  type RoutingMode,
  type Team,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Field,
  SectionHeader,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
} from "@/components/ui";
import { formatRelative, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";

const ROUTING_MODE_LABEL: Record<RoutingMode, string> = {
  auto: "Auto",
  quality: "Quality",
  balanced: "Balanced",
  economy: "Economy",
  passthrough: "Passthrough",
};

const ROLES = [
  {
    id: "owner",
    label: "Owner",
    description: "Full control, including billing and deleting the organisation.",
  },
  {
    id: "admin",
    label: "Admin",
    description: "Manage keys, providers, policies and members. No billing changes.",
  },
  {
    id: "member",
    label: "Member",
    description: "Create and use API keys. Cannot change organisation settings.",
  },
  {
    id: "viewer",
    label: "Viewer",
    description: "Read-only. Sees usage and savings, changes nothing.",
  },
] as const;

/**
 * Projects and people.
 *
 * Two things live here and nothing else: the organisation's people with their org roles,
 * and the list of projects. Everything *inside* a project — its lead, its roster, each
 * person's allocation, what it spent — is on that project's own page (`/team/[id]`),
 * because the standing needed to see it is different: an org owner/admin reaches any
 * project, a project lead reaches only theirs, and everyone else gets a 404. See
 * `docs/rbac.md`.
 */
export default function TeamPage() {
  const router = useRouter();
  const { canWrite, planFeatures } = useAuth();
  const hasTeamManagement = planFeatures.team_management === true;
  const [members, setMembers] = useState<Member[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [inviteEmail, setInviteEmail] = useState("");
  const [inviteRole, setInviteRole] = useState<string>("member");
  const [inviting, setInviting] = useState(false);
  const [lastInviteUrl, setLastInviteUrl] = useState<string | null>(null);
  const [copiedLink, setCopiedLink] = useState(false);

  const [teamName, setTeamName] = useState("");
  const [teamBudget, setTeamBudget] = useState("");
  const [teamMode, setTeamMode] = useState<RoutingMode | "">("");
  const [creatingTeam, setCreatingTeam] = useState(false);

  async function load() {
    try {
      const [memberResponse, teamResponse] = await Promise.all([
        api.listMembers(),
        api.listTeams(),
      ]);
      setMembers(memberResponse.members);
      setTeams(teamResponse.teams);
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? caught.message
          : "Could not load the organisation.",
      );
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!hasTeamManagement) {
      setLoading(false);
      return;
    }
    void load();
  }, [hasTeamManagement]);

  async function handleInvite(event: React.FormEvent) {
    event.preventDefault();
    if (!inviteEmail.trim()) return;

    setInviting(true);
    setNotice(null);
    setLastInviteUrl(null);
    try {
      const res = await api.inviteMember(inviteEmail.trim(), inviteRole);
      if (res && "invite_url" in res && res.invite_url) {
        try {
          const url = new URL(res.invite_url);
          url.protocol = window.location.protocol;
          url.host = window.location.host;
          setLastInviteUrl(url.toString());
        } catch {
          setLastInviteUrl(res.invite_url);
        }
      }
      if (res && "email_sent" in res && res.email_sent) {
        setNotice(`Invitation email sent to ${inviteEmail.trim()} via Resend!`);
      } else {
        setNotice(`Member added. Direct activation link generated for ${inviteEmail.trim()}.`);
      }
      setInviteEmail("");
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not send the invitation.",
      );
    } finally {
      setInviting(false);
    }
  }

  async function handleRemove(member: Member) {
    const confirmed = window.confirm(
      `Remove ${member.email}? Every API key they created is revoked at the same time — leaving those keys live is how a departed employee keeps access.`,
    );
    if (!confirmed) return;

    try {
      await api.removeMember(member.user_id);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not remove the member.",
      );
    }
  }

  async function handleRoleChange(member: Member, newRole: string) {
    if (member.role === newRole) return;
    try {
      await api.updateMemberRole(member.user_id, newRole);
      setNotice(`Updated ${member.email}'s role to ${newRole}.`);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not update member role.",
      );
    }
  }

  async function handleCreateTeam(event: React.FormEvent) {
    event.preventDefault();
    if (!teamName.trim()) return;

    const dollars = Number.parseFloat(teamBudget);
    const budget =
      teamBudget.trim() && Number.isFinite(dollars) && dollars > 0
        ? Math.round(dollars * 1_000_000)
        : null;

    setCreatingTeam(true);
    setError(null);
    try {
      const response = await api.createTeam(
        teamName.trim(),
        budget,
        teamMode || undefined,
      );
      setTeamName("");
      setTeamBudget("");
      setTeamMode("");
      await load();
      // Make → pick a lead → add members, as one sequence: go straight to the new
      // project's own page instead of leaving the founder to find their way to a
      // project that has nobody in it yet.
      router.push(`/team/${response.team.id}`);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not create the project.",
      );
    } finally {
      setCreatingTeam(false);
    }
  }

  async function handleDeleteTeam(team: Team) {
    const confirmed = window.confirm(
      `Delete the project "${team.name}"? Keys assigned to it keep working but lose their cost-center attribution.`,
    );
    if (!confirmed) return;

    try {
      await api.deleteTeam(team.id);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not delete the project.",
      );
    }
  }

  if (!hasTeamManagement) {
    return (
      <>
        <SectionHeader
          eyebrow="Organisation"
          title="Projects & People"
          description="Organise work into projects, give each person their own token share inside one, and see each project's spend on its own."
        />
        <UpgradeRequired feature="Projects & People" requiredPlan="Team" />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        eyebrow="Organisation"
        title="Projects & People"
        description="Every person and every dollar lands in a project. Projects carry the budgets and the cost centers on the chargeback report, and each member inside one can hold their own enforced token share."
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

      {lastInviteUrl && (
        <div className="mb-6 rounded-2xl border border-[var(--color-accent)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_var(--shadow-color)]">
          <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0 flex-1">
              <div className="text-xs font-bold text-[var(--color-accent)] uppercase tracking-wider mb-1">
                Direct Activation Link
              </div>
              <p className="font-mono text-xs text-[var(--color-ink)] truncate select-all bg-[var(--color-surface2)] px-3 py-1.5 rounded-lg border border-[var(--color-desk-line)]">
                {lastInviteUrl}
              </p>
            </div>
            <button
              type="button"
              onClick={() => {
                void navigator.clipboard.writeText(lastInviteUrl);
                setCopiedLink(true);
                setTimeout(() => setCopiedLink(false), 2000);
              }}
              className="shrink-0 rounded-xl bg-[var(--color-accent)] px-4 py-2 text-xs font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent-dark)]"
            >
              {copiedLink ? "Copied Link!" : "Copy Link"}
            </button>
          </div>
        </div>
      )}

      {canWrite ? (
        <Card className="mb-8 p-5">
          <h3 className="mb-4 text-sm font-bold text-[var(--color-ink)]">Invite a member</h3>
          <form
            onSubmit={handleInvite}
            className="grid gap-4 sm:grid-cols-[1fr_auto_auto] sm:items-end"
          >
            <Field
              label="Email address"
              id="invite-email"
              type="email"
              value={inviteEmail}
              onChange={setInviteEmail}
              required
              placeholder="colleague@company.com"
            />

            <div>
              <label
                htmlFor="invite-role"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Role
              </label>
              <select
                id="invite-role"
                value={inviteRole}
                onChange={(event) => setInviteRole(event.target.value)}
                className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
              >
                {ROLES.map((role) => (
                  <option key={role.id} value={role.id}>
                    {role.label}
                  </option>
                ))}
              </select>
            </div>

            <Button type="submit" disabled={inviting || !inviteEmail.trim()}>
              {inviting ? "Sending…" : "Send invite"}
            </Button>
          </form>

          <p className="mt-3 text-xs font-medium leading-relaxed text-[var(--color-muted-light)]">
            {ROLES.find((role) => role.id === inviteRole)?.description}
          </p>
        </Card>
      ) : (
        <Card className="mb-8 p-5">
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            Only an owner or admin can invite members, create projects, or change anyone
            else&rsquo;s access. Ask one of them, or see your own usage on the{" "}
            <a href="/usage" className="font-bold text-[var(--color-accent)]">
              Usage
            </a>{" "}
            page.
          </p>
        </Card>
      )}

      <div className="mb-10">
        <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Members</h3>
        {loading ? (
          <Card className="p-10 text-center text-xs font-bold text-[var(--color-muted-light)]">
            Loading members…
          </Card>
        ) : members.length === 0 ? (
          <EmptyState
            title="No members yet"
            description="You are the only person on this organisation. Invite a colleague above to give them dashboard access."
          />
        ) : (
          <TableShell>
            <thead>
              <tr>
                <Th>Member</Th>
                <Th>Role</Th>
                <Th>Joined</Th>
                <Th align="right">
                  <span className="sr-only">Actions</span>
                </Th>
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
                      <div className="text-[11px] text-[var(--color-muted-light)]">{member.email}</div>
                    )}
                  </Td>
                  <Td>
                    {member.role === "owner" ? (
                      <Badge tone="accent" size="sm">
                        owner
                      </Badge>
                    ) : (
                      <select
                        value={member.role}
                        onChange={(e) => void handleRoleChange(member, e.target.value)}
                        className="rounded-lg border border-[var(--color-desk-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs font-bold text-[var(--color-ink)] hover:border-[var(--color-accent)] focus:outline-none transition-colors cursor-pointer"
                      >
                        <option value="admin">admin</option>
                        <option value="member">member</option>
                        <option value="viewer">viewer</option>
                      </select>
                    )}
                  </Td>
                  <Td muted>{formatRelative(member.joined_at)}</Td>
                  <Td align="right">
                    {member.role !== "owner" && canWrite && (
                      <Button variant="danger" onClick={() => handleRemove(member)}>
                        Remove
                      </Button>
                    )}
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableShell>
        )}
      </div>

      {canWrite && (
      <div className="mb-8 overflow-hidden rounded-[var(--radius-lg)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] shadow-[3px_3px_0px_var(--color-line-dark)]">
        {/* Card Header */}
        <div className="flex flex-col gap-3 border-b border-[var(--color-line)] bg-[var(--color-surface2)]/60 px-6 py-4 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex items-center gap-3">
            <div className="flex h-9 w-9 items-center justify-center rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)] shadow-[1px_1px_0px_var(--color-line-dark)]">
              <svg className="h-5 w-5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                <path strokeLinecap="round" strokeLinejoin="round" d="M19 11H5m14 0a2 2 0 012 2v6a2 2 0 01-2 2H5a2 2 0 01-2-2v-6a2 2 0 012-2m14 0V9a2 2 0 00-2-2M5 11V9a2 2 0 012-2m0 0V5a2 2 0 012-2h6a2 2 0 012 2v2M7 7h10" />
              </svg>
            </div>
            <div>
              <h3 className="font-serif text-base font-bold text-[var(--color-ink)]">Create a project</h3>
              <p className="text-xs text-[var(--color-muted)]">
                Isolate budgets, routing policies, and API keys per service or AI coding tool.
              </p>
            </div>
          </div>

          {/* Quick Presets */}
          <div className="flex flex-wrap items-center gap-1.5 text-xs text-[var(--color-muted-light)]">
            <span className="font-medium text-[var(--color-muted)]">Quick presets:</span>
            <button
              type="button"
              onClick={() => setTeamName("Cursor IDE")}
              className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)]"
            >
              🤖 Cursor IDE
            </button>
            <button
              type="button"
              onClick={() => setTeamName("Claude Code")}
              className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)]"
            >
              💻 Claude Code
            </button>
            <button
              type="button"
              onClick={() => setTeamName("Platform API")}
              className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)]"
            >
              ⚡ Platform API
            </button>
          </div>
        </div>

        {/* Card Form Body */}
        <form onSubmit={handleCreateTeam} className="p-6">
          {error && (
            <div className="mb-4">
              <ErrorState message={error} />
            </div>
          )}
          <div className="grid gap-4 sm:grid-cols-3">
            {/* Project Name */}
            <div>
              <label htmlFor="team-name" className="mb-1.5 block text-xs font-bold uppercase tracking-wider text-[var(--color-muted)]">
                Project name <span className="text-[var(--color-accent)]">*</span>
              </label>
              <input
                id="team-name"
                type="text"
                value={teamName}
                onChange={(e) => setTeamName(e.target.value)}
                required
                placeholder="e.g. Cursor IDE or Platform"
                className="w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-2 text-sm text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] placeholder:text-[var(--color-muted-light)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
              />
              <p className="mt-1.5 text-xs text-[var(--color-muted-light)]">
                Cost center identifier on chargeback & telemetry reports.
              </p>
            </div>

            {/* Monthly Budget */}
            <div>
              <div className="mb-1.5 flex items-center justify-between">
                <label htmlFor="team-budget" className="block text-xs font-bold uppercase tracking-wider text-[var(--color-muted)]">
                  Monthly budget (USD)
                </label>
                <div className="flex items-center gap-1 text-[11px]">
                  <button
                    type="button"
                    onClick={() => setTeamBudget("100")}
                    className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  >
                    $100
                  </button>
                  <button
                    type="button"
                    onClick={() => setTeamBudget("500")}
                    className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  >
                    $500
                  </button>
                  <button
                    type="button"
                    onClick={() => setTeamBudget("1000")}
                    className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  >
                    $1k
                  </button>
                  <button
                    type="button"
                    onClick={() => setTeamBudget("")}
                    className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  >
                    None
                  </button>
                </div>
              </div>
              <div className="relative">
                <span className="pointer-events-none absolute inset-y-0 left-0 flex items-center pl-3 font-mono text-sm text-[var(--color-muted-light)]">
                  $
                </span>
                <input
                  id="team-budget"
                  type="number"
                  min="0"
                  step="any"
                  value={teamBudget}
                  onChange={(e) => setTeamBudget(e.target.value)}
                  placeholder="e.g. 50, 250, 1500 (Optional)"
                  className="w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] py-2 pl-7 pr-3 font-mono text-sm text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] placeholder:text-[var(--color-muted-light)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                />
              </div>
              <p className="mt-1.5 text-xs text-[var(--color-muted-light)]">
                Hard monthly spend cap enforced across all project keys.
              </p>
            </div>

            {/* Default Routing Mode */}
            <div>
              <label htmlFor="team-mode" className="mb-1.5 block text-xs font-bold uppercase tracking-wider text-[var(--color-muted)]">
                Default routing mode
              </label>
              <select
                id="team-mode"
                value={teamMode}
                onChange={(event) => setTeamMode(event.target.value as RoutingMode | "")}
                className="w-full cursor-pointer rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-2 text-sm text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
              >
                <option value="">Inherit from organisation</option>
                {ROUTING_MODES.map((mode) => (
                  <option key={mode} value={mode}>
                    {ROUTING_MODE_LABEL[mode]}
                  </option>
                ))}
              </select>
              <p className="mt-1.5 text-xs text-[var(--color-muted-light)]">
                Fallback policy when keys omit an explicit routing hint.
              </p>
            </div>
          </div>

          {/* Action & Info Footer */}
          <div className="mt-6 flex flex-col items-start justify-between gap-4 border-t border-[var(--color-line)] pt-4 sm:flex-row sm:items-center">
            <div className="flex max-w-xl items-start gap-2.5 text-xs text-[var(--color-muted)]">
              <div className="mt-0.5 flex-shrink-0 text-[var(--color-accent)]">
                <svg className="h-4 w-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                  <path strokeLinecap="round" strokeLinejoin="round" d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
                </svg>
              </div>
              <p className="leading-relaxed">
                Budgets are enforced atomically from request #1 under the organisation ceiling.
                Callers can dynamically override mode via{" "}
                <code className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--color-ink)]">
                  X-Aegis-Routing-Hint
                </code>.
              </p>
            </div>

            <Button
              type="submit"
              disabled={creatingTeam || !teamName.trim()}
              className="min-w-[150px] shadow-[2px_2px_0px_var(--color-line-dark)]"
            >
              {creatingTeam ? "Creating…" : "＋ Create project"}
            </Button>
          </div>
        </form>
      </div>
      )}

      {!loading &&
        (teams.length === 0 ? (
          <EmptyState
            title="No projects yet"
            description="Without projects, all spend lands in a single unattributed bucket. Create one per cost center to get a chargeback report finance can use directly."
          />
        ) : (
          <TableShell>
            <thead>
              <tr>
                <Th>Project</Th>
                <Th>Default mode</Th>
                <Th align="right">Monthly budget</Th>
                <Th>Created</Th>
                <Th align="right">
                  <span className="sr-only">Actions</span>
                </Th>
              </tr>
            </thead>
            <tbody>
              {teams.map((team) => (
                <tr key={team.id}>
                  <Td>{team.name}</Td>
                  <Td muted={!team.default_routing_mode}>
                    {team.default_routing_mode
                      ? ROUTING_MODE_LABEL[team.default_routing_mode]
                      : "inherited"}
                  </Td>
                  <Td align="right" mono muted={team.monthly_budget_mc === null}>
                    {team.monthly_budget_mc === null
                      ? "uncapped"
                      : formatUsd(team.monthly_budget_mc)}
                  </Td>
                  <Td muted>{formatRelative(team.created_at)}</Td>
                  <Td align="right">
                    <div className="flex justify-end gap-2">
                      <Link
                        href={`/team/${team.id}`}
                        className="inline-flex items-center rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] transition-colors hover:bg-[var(--color-accent-bg)]"
                      >
                        Open
                      </Link>
                      {canWrite && (
                        <Button variant="danger" onClick={() => handleDeleteTeam(team)}>
                          Delete
                        </Button>
                      )}
                    </div>
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableShell>
        ))}
    </>
  );
}
