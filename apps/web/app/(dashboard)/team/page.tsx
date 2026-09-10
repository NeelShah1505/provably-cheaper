"use client";

import { useEffect, useRef, useState } from "react";
import {
  api,
  ApiError,
  ROUTING_MODES,
  type Member,
  type ProjectUsageResponse,
  type RoutingMode,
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
  Field,
  SectionHeader,
  Stat,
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
 * A project is the container spend is attributed to — the cost center on the chargeback
 * report — and the unit budgets are scoped to. Each person inside a project can carry
 * their own token allocation (ADR-013), enforced at the gateway and shown as a meter
 * under their roster row.
 */

/** Used/limit as a percentage for an allocation meter. A zero limit is "spend anything
 *  and you're at the cap", not a division by zero. */
function meterPct(used: number, limit: number): number {
  if (limit <= 0) return used > 0 ? 100 : 0;
  return (used / limit) * 100;
}

/** The meters under one roster row — or the quiet line that says there is no allocation.
 *  The token and money sides are independent: a token-only allocation carries the
 *  UNCAPPED_MC sentinel on the money side, a number larger than MAX_SAFE_INTEGER, which
 *  is how "no money cap" is told from a real one without a second boolean. Amber at
 *  90%+ so a near-exhausted allocation reads as a warning, not a coincidence. */
function AllocationMeters({ member }: { member: TeamMember }) {
  const tokenPct =
    member.allocation_tokens === null
      ? null
      : meterPct(member.used_tokens, member.allocation_tokens);
  const moneyCapped =
    member.allocation_mc !== null && member.allocation_mc < Number.MAX_SAFE_INTEGER;
  const moneyPct = moneyCapped ? meterPct(member.used_mc, member.allocation_mc ?? 0) : null;

  if (tokenPct === null && moneyPct === null) {
    return (
      <p className="text-[11px] font-medium text-[var(--color-muted-light)]">
        No allocation set — bounded by this project&rsquo;s budget and the organisation
        ceiling.
      </p>
    );
  }

  const suffix = member.hard_limit ? "" : " · alert only";
  return (
    <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:gap-6">
      {tokenPct !== null && (
        <div className="min-w-0 flex-1">
          <DisclosureMeter
            label={`${member.used_tokens.toLocaleString()} / ${member.allocation_tokens?.toLocaleString()} tokens${suffix}`}
            committedPct={tokenPct}
            tone={tokenPct >= 90 ? "pending" : "verdict"}
          />
        </div>
      )}
      {moneyPct !== null && (
        <div className="min-w-0 flex-1">
          <DisclosureMeter
            label={`${formatUsd(member.used_mc)} / ${formatUsd(member.allocation_mc ?? 0)}${suffix}`}
            committedPct={moneyPct}
            tone={moneyPct >= 90 ? "pending" : "verdict"}
          />
        </div>
      )}
    </div>
  );
}
export default function TeamPage() {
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

  // The project (team) currently expanded below the table — its roster and usage load
  // lazily, on selection, rather than N+1 fetching every team up front for a page that
  // usually shows one org's handful of projects.
  const [managingTeam, setManagingTeam] = useState<Team | null>(null);
  const [teamMembers, setTeamMembers] = useState<TeamMember[]>([]);
  const [teamUsage, setTeamUsage] = useState<ProjectUsageResponse | null>(null);
  const [panelLoading, setPanelLoading] = useState(false);
  const [panelError, setPanelError] = useState<string | null>(null);
  const [newMemberId, setNewMemberId] = useState("");
  const [newMemberRole, setNewMemberRole] = useState<"lead" | "member">("member");
  const [addingMember, setAddingMember] = useState(false);
  // Optional token figure handed over with an add — applied as the person's allocation
  // in this project the moment they're on the roster, so the common flow is one action.
  const [newMemberAllocation, setNewMemberAllocation] = useState("");

  // Set the instant a "Create team" submit succeeds, cleared on "Done" or once the panel
  // is closed. Distinguishes "the panel is open because someone clicked Manage on an
  // existing project" from "the panel is open because a project was just created and has
  // nobody in it yet" — the two states call for different framing, not different code.
  const [justCreatedTeamId, setJustCreatedTeamId] = useState<string | null>(null);
  const managePanelRef = useRef<HTMLDivElement | null>(null);

  // Renaming the currently-managed project. Analytics need no reload of their own —
  // usage_summary_for_team is keyed by team_id, never by name — so a successful rename
  // just needs the team list and the open panel's own copy refreshed.
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState("");
  const [renaming, setRenaming] = useState(false);

  // Editing one roster member's token allocation — same inline pattern as `editingName`:
  // the member's user_id while editing, null when nobody is. Token-only by design; the
  // money side of an allocation stays on the Budgets page where every other figure of
  // that kind lives.
  const [editingAllocationFor, setEditingAllocationFor] = useState<string | null>(null);
  const [allocationDraft, setAllocationDraft] = useState("");
  const [savingAllocation, setSavingAllocation] = useState(false);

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

  // The panel renders below a table that can already be a full page tall, so opening it
  // (whether via "Manage" or straight off a fresh "Create team") has to actually bring it
  // into view — otherwise "pick a lead" step of the flow is invisible below the fold.
  useEffect(() => {
    if (managingTeam) {
      managePanelRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }, [managingTeam]);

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
      // Make → pick a lead → add members, as one sequence: land straight in this
      // project's own management panel instead of leaving the founder to find the
      // "Manage" button for a project that has nobody in it yet.
      setJustCreatedTeamId(response.team.id);
      await openManagePanel(response.team, "lead");
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not create the project.",
      );
    } finally {
      setCreatingTeam(false);
    }
  }

  /**
   * Load and open the roster/usage panel for one project.
   *
   * `defaultRole` seeds the "Add a person" role selector — `"lead"` right after creation,
   * since the very next thing a founder does with a brand-new project is almost always
   * naming who runs it, not adding a rank-and-file member first.
   */
  async function openManagePanel(team: Team, defaultRole: "lead" | "member" = "member") {
    setManagingTeam(team);
    setPanelError(null);
    setPanelLoading(true);
    setNewMemberId("");
    setNewMemberRole(defaultRole);
    setNewMemberAllocation("");
    setEditingName(false);
    setEditingAllocationFor(null);
    try {
      const [membersRes, usageRes] = await Promise.all([
        api.listTeamMembers(team.id),
        api.projectUsage(team.id),
      ]);
      setTeamMembers(membersRes.members);
      setTeamUsage(usageRes);
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError
          ? caught.message
          : "Could not load this project's roster and usage.",
      );
    } finally {
      setPanelLoading(false);
    }
  }

  async function handleManage(team: Team) {
    if (managingTeam?.id === team.id) {
      setManagingTeam(null);
      setJustCreatedTeamId(null);
      return;
    }
    setJustCreatedTeamId(null);
    await openManagePanel(team);
  }

  async function handleAddTeamMember(event: React.FormEvent) {
    event.preventDefault();
    if (!managingTeam || !newMemberId) return;

    const allocationTokens = Number.parseInt(
      newMemberAllocation.replace(/[,\s]/g, ""),
      10,
    );

    setAddingMember(true);
    setPanelError(null);
    try {
      await api.addTeamMember(managingTeam.id, newMemberId, newMemberRole);
      // Handing over a token figure at the same time as the seat: applied immediately
      // after the roster add, so the new member is capped before they can spend.
      if (Number.isFinite(allocationTokens) && allocationTokens > 0) {
        await api.setMemberAllocation(managingTeam.id, newMemberId, {
          limit_tokens: allocationTokens,
          hard_limit: true,
        });
      }
      const membersRes = await api.listTeamMembers(managingTeam.id);
      setTeamMembers(membersRes.members);
      setNewMemberId("");
      setNewMemberAllocation("");
      // Once a lead is set, the next add is far more likely to be an ordinary member —
      // the role picker should follow that, not keep defaulting to "lead" for everyone.
      if (newMemberRole === "lead") {
        setNewMemberRole("member");
      }
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError ? caught.message : "Could not add that person.",
      );
    } finally {
      setAddingMember(false);
    }
  }

  async function handleRemoveTeamMember(member: TeamMember) {
    if (!managingTeam) return;
    const confirmed = window.confirm(
      `Remove ${member.email} from "${managingTeam.name}"? They keep their organisation access — this only removes them from the project.`,
    );
    if (!confirmed) return;

    try {
      await api.removeTeamMember(managingTeam.id, member.user_id);
      setTeamMembers((current) => current.filter((m) => m.user_id !== member.user_id));
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError ? caught.message : "Could not remove that person.",
      );
    }
  }

  function startEditingAllocation(member: TeamMember) {
    setEditingAllocationFor(member.user_id);
    setAllocationDraft(member.allocation_tokens?.toLocaleString("en-US") ?? "");
  }

  async function handleSetAllocation(event: React.FormEvent, member: TeamMember) {
    event.preventDefault();
    if (!managingTeam) return;

    const tokens = Number.parseInt(allocationDraft.replace(/[,\s]/g, ""), 10);
    if (!Number.isFinite(tokens) || tokens < 0) {
      setPanelError("Token allocation must be a non-negative whole number.");
      return;
    }

    setSavingAllocation(true);
    setPanelError(null);
    try {
      await api.setMemberAllocation(managingTeam.id, member.user_id, {
        limit_tokens: tokens,
        hard_limit: true,
      });
      setEditingAllocationFor(null);
      const membersRes = await api.listTeamMembers(managingTeam.id);
      setTeamMembers(membersRes.members);
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError ? caught.message : "Could not set that allocation.",
      );
    } finally {
      setSavingAllocation(false);
    }
  }

  async function handleClearAllocation(member: TeamMember) {
    if (!managingTeam) return;
    const confirmed = window.confirm(
      `Remove ${member.email}'s allocation in "${managingTeam.name}"? Their spend here goes back to being bounded by this project's budget and the organisation ceiling.`,
    );
    if (!confirmed) return;

    try {
      await api.clearMemberAllocation(managingTeam.id, member.user_id);
      const membersRes = await api.listTeamMembers(managingTeam.id);
      setTeamMembers(membersRes.members);
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError ? caught.message : "Could not clear that allocation.",
      );
    }
  }

  async function handleRenameTeam(event: React.FormEvent) {
    event.preventDefault();
    if (!managingTeam || !nameDraft.trim() || nameDraft.trim() === managingTeam.name) {
      setEditingName(false);
      return;
    }

    setRenaming(true);
    setPanelError(null);
    try {
      const updated = await api.updateTeam(managingTeam.id, nameDraft.trim());
      setManagingTeam(updated);
      setEditingName(false);
      await load();
    } catch (caught) {
      setPanelError(
        caught instanceof ApiError ? caught.message : "Could not rename this project.",
      );
    } finally {
      setRenaming(false);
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
      <Card className="mb-6 p-5">
        <h3 className="mb-4 text-sm font-bold text-[var(--color-ink)]">Create a project</h3>
        <form
          onSubmit={handleCreateTeam}
          className="grid gap-4 sm:grid-cols-[1fr_1fr_1fr_auto] sm:items-end"
        >
          <Field
            label="Project name"
            id="team-name"
            value={teamName}
            onChange={setTeamName}
            required
            placeholder="e.g. Platform"
            hint="This becomes the cost center on chargeback reports."
          />
          <Field
            label="Monthly budget (USD)"
            id="team-budget"
            value={teamBudget}
            onChange={setTeamBudget}
            placeholder="Optional"
            hint="Enforced as this project's hard monthly cap."
          />
          <div>
            <label
              htmlFor="team-mode"
              className="block text-sm font-medium text-[var(--color-muted)]"
            >
              Default routing mode
            </label>
            <select
              id="team-mode"
              value={teamMode}
              onChange={(event) => setTeamMode(event.target.value as RoutingMode | "")}
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
            >
              <option value="">Inherit from organisation</option>
              {ROUTING_MODES.map((mode) => (
                <option key={mode} value={mode}>
                  {ROUTING_MODE_LABEL[mode]}
                </option>
              ))}
            </select>
          </div>
          <Button type="submit" disabled={creatingTeam || !teamName.trim()}>
            {creatingTeam ? "Creating…" : "Create project"}
          </Button>
        </form>
        <p className="mt-3 text-xs font-medium leading-relaxed text-[var(--color-muted-light)]">
          The mode a key on this project falls back to when it sets no default of its own,
          and the caller sends no <code className="font-mono">X-Aegis-Routing-Hint</code>{" "}
          header. A budget here is enforced from the first request — the project&rsquo;s own
          cap, under the organisation ceiling.
        </p>
      </Card>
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
                      <Button variant="secondary" onClick={() => handleManage(team)}>
                        {managingTeam?.id === team.id ? "Close" : "Manage"}
                      </Button>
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

      {managingTeam && (
        <div ref={managePanelRef}>
        <Card className="mt-6 p-5">
          {justCreatedTeamId === managingTeam.id && (
            <div className="mb-5 rounded-xl border border-[var(--color-accent)] bg-[var(--color-accent-bg)] px-4 py-3">
              <p className="text-xs font-bold text-[var(--color-accent-dark)]">
                &ldquo;{managingTeam.name}&rdquo; is created — now add its people.
              </p>
              <p className="mt-1 text-xs font-medium leading-relaxed text-[var(--color-ink)]">
                Pick a lead first: they can manage this project&rsquo;s keys, budget, and
                routing default without full organisation admin access. Add as many
                members below as this project needs, then Done.
              </p>
              <div className="mt-2 flex items-center gap-3">
                <button
                  type="button"
                  onClick={() => setJustCreatedTeamId(null)}
                  className="text-xs font-bold text-[var(--color-accent-dark)] hover:underline"
                >
                  Done
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setJustCreatedTeamId(null);
                    setManagingTeam(null);
                  }}
                  className="text-xs font-bold text-[var(--color-muted-light)] hover:underline"
                >
                  Skip for now
                </button>
              </div>
            </div>
          )}
          <div className="mb-4 flex items-start justify-between gap-4">
            <div className="min-w-0 flex-1">
              {editingName ? (
                <form onSubmit={handleRenameTeam} className="flex items-end gap-2">
                  <div className="max-w-xs flex-1">
                    <Field
                      label="Project name"
                      id="rename-team"
                      value={nameDraft}
                      onChange={setNameDraft}
                      required
                    />
                  </div>
                  <Button type="submit" disabled={renaming || !nameDraft.trim()}>
                    {renaming ? "Saving…" : "Save"}
                  </Button>
                  <Button
                    variant="ghost"
                    type="button"
                    onClick={() => setEditingName(false)}
                  >
                    Cancel
                  </Button>
                </form>
              ) : (
                <div className="flex items-center gap-2">
                  <h3 className="text-sm font-bold text-[var(--color-ink)]">
                    {managingTeam.name}
                  </h3>
                  {canWrite && (
                    <button
                      type="button"
                      onClick={() => {
                        setNameDraft(managingTeam.name);
                        setEditingName(true);
                      }}
                      className="text-[10px] font-bold text-[var(--color-accent)] hover:underline"
                    >
                      Rename
                    </button>
                  )}
                </div>
              )}
              <p className="mt-0.5 text-xs font-medium text-[var(--color-muted-light)]">
                Roster and this month&rsquo;s spend for this project. Renaming it does not
                change its usage history — figures follow the new name.
              </p>
            </div>
            <Button
              variant="ghost"
              onClick={() => {
                setManagingTeam(null);
                setJustCreatedTeamId(null);
              }}
            >
              Close
            </Button>
          </div>

          {panelError && (
            <div className="mb-4">
              <ErrorState message={panelError} />
            </div>
          )}

          {panelLoading ? (
            <p className="py-6 text-center text-xs font-bold text-[var(--color-muted-light)]">
              Loading…
            </p>
          ) : (
            <>
              {teamUsage && (
                <div className="mb-6 grid gap-3 sm:grid-cols-3">
                  <Stat
                    label="This project spent"
                    value={formatUsd(teamUsage.summary.actual_cost_mc)}
                    sublabel={`${teamUsage.summary.requests.toLocaleString()} requests, last 30 days`}
                  />
                  <Stat
                    label="Saved"
                    value={formatUsd(teamUsage.summary.gross_savings_mc)}
                    sublabel={`${teamUsage.derived.savings_percent.toFixed(1)}% of what the requested models would have cost`}
                    accent
                  />
                  <Stat
                    label="Cache hit rate"
                    value={`${teamUsage.derived.cache_hit_rate.toFixed(1)}%`}
                  />
                </div>
              )}

              <h4 className="mb-2 text-xs font-bold uppercase tracking-wide text-[var(--color-muted)]">
                Members
              </h4>
              {teamMembers.length === 0 ? (
                <p className="mb-4 text-xs font-medium text-[var(--color-muted-light)]">
                  Nobody has been added to this project yet.
                </p>
              ) : (
                <ul className="mb-4 divide-y divide-[var(--color-line)] rounded-xl border border-[var(--color-line)]">
                  {teamMembers.map((member) => (
                    <li key={member.user_id} className="flex flex-col gap-2 px-4 py-2.5">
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
                        </div>
                        <div className="flex shrink-0 items-center gap-2">
                          <Badge tone={member.role === "lead" ? "accent" : "neutral"} size="sm">
                            {member.role}
                          </Badge>
                          {canWrite && (
                            <>
                              <button
                                type="button"
                                onClick={() => startEditingAllocation(member)}
                                className="text-[10px] font-bold text-[var(--color-accent)] hover:underline"
                              >
                                {member.allocation_tokens !== null ||
                                member.allocation_mc !== null
                                  ? "Edit cap"
                                  : "Set cap"}
                              </button>
                              {(member.allocation_tokens !== null ||
                                member.allocation_mc !== null) && (
                                <button
                                  type="button"
                                  onClick={() => handleClearAllocation(member)}
                                  className="text-[10px] font-bold text-[var(--color-muted-light)] hover:underline"
                                >
                                  Clear
                                </button>
                              )}
                            </>
                          )}
                          {canWrite && (
                            <Button
                              variant="danger"
                              onClick={() => handleRemoveTeamMember(member)}
                            >
                              Remove
                            </Button>
                          )}
                        </div>
                      </div>
                      {editingAllocationFor === member.user_id ? (
                        <form
                          onSubmit={(event) => handleSetAllocation(event, member)}
                          className="flex flex-wrap items-end gap-2"
                        >
                          <div className="w-44">
                            <Field
                              label="Token allocation"
                              id={`allocation-${member.user_id}`}
                              value={allocationDraft}
                              onChange={setAllocationDraft}
                              placeholder="e.g. 100,000"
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
                  ))}
                </ul>
              )}

              {canWrite && (
              <form
                onSubmit={handleAddTeamMember}
                className="grid gap-3 sm:grid-cols-[1fr_1fr_auto_auto] sm:items-end"
              >
                <div>
                  <label
                    htmlFor="new-member"
                    className="block text-sm font-medium text-[var(--color-muted)]"
                  >
                    Add a person
                  </label>
                  <select
                    id="new-member"
                    value={newMemberId}
                    onChange={(event) => setNewMemberId(event.target.value)}
                    className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
                  >
                    <option value="">Choose an organisation member…</option>
                    {members
                      .filter(
                        (candidate) =>
                          !teamMembers.some((m) => m.user_id === candidate.user_id),
                      )
                      .map((candidate) => (
                        <option key={candidate.user_id} value={candidate.user_id}>
                          {candidate.name ?? candidate.email}
                        </option>
                      ))}
                  </select>
                </div>
                <Field
                  label="Token allocation"
                  id="new-member-allocation"
                  value={newMemberAllocation}
                  onChange={setNewMemberAllocation}
                  placeholder="Optional — e.g. 100,000"
                />
                <div>
                  <label
                    htmlFor="new-member-role"
                    className="block text-sm font-medium text-[var(--color-muted)]"
                  >
                    Role
                  </label>
                  <select
                    id="new-member-role"
                    value={newMemberRole}
                    onChange={(event) =>
                      setNewMemberRole(event.target.value as "lead" | "member")
                    }
                    className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
                  >
                    <option value="member">Member</option>
                    <option value="lead">Lead</option>
                  </select>
                </div>
                <Button type="submit" disabled={addingMember || !newMemberId}>
                  {addingMember ? "Adding…" : "Add to project"}
                </Button>
              </form>
              )}
              <p className="mt-2 text-xs font-medium leading-relaxed text-[var(--color-muted-light)]">
                A lead may manage this project&rsquo;s keys, budget, and routing default
                without full organisation admin. A member has read access to the
                project&rsquo;s own usage only.
              </p>
            </>
          )}
        </Card>
        </div>
      )}
    </>
  );
}
