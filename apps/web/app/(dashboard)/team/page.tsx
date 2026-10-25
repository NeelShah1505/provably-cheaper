"use client";

import { useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import {
  api,
  ApiError,
  getErrorMessage,
  ROUTING_MODES,
  type EmailSettings,
  type Member,
  type RoutingMode,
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
  LoadFailureState,
  LoadingState,
  SectionHeader,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
  focusField,
} from "@/components/ui";
import { formatRelative, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { copyToClipboard } from "@/lib/clipboard";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";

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
    description: "Full control, including billing, members, and organisation deletion.",
  },
  {
    id: "admin",
    label: "Admin",
    description: "Manage keys, providers, policies, and members. No billing changes.",
  },
  {
    id: "member",
    label: "Member",
    description: "Create and use API keys. Cannot change organisation settings.",
  },
  {
    id: "viewer",
    label: "Viewer",
    description: "Read-only access. Sees usage and telemetry reports, changes nothing.",
  },
] as const;

export default function TeamPage() {
  const router = useRouter();
  const { canWrite, planFeatures } = useAuth();
  const hasTeamManagement = planFeatures.team_management === true;

  // Data state
  const [members, setMembers] = useState<Member[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [teamRosters, setTeamRosters] = useState<Record<string, TeamMember[]>>({});
  const [loading, setLoading] = useState(true);
  // A failed *load* replaces the page (`failure`); a failed *action* is a banner (`error`).
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Search and filter state
  const [memberSearch, setMemberSearch] = useState("");
  const [roleFilter, setRoleFilter] = useState<string>("all");

  // Create member state
  const [emailConfig, setEmailConfig] = useState<EmailSettings | null>(null);
  const [inviteName, setInviteName] = useState("");
  const [inviteEmail, setInviteEmail] = useState("");
  const [inviteRole, setInviteRole] = useState<string>("member");
  const [inviteProjectId, setInviteProjectId] = useState<string>("");
  const [inviteProjectRole, setInviteProjectRole] = useState<"lead" | "member">("member");
  const [inviting, setInviting] = useState(false);
  const [lastInviteUrl, setLastInviteUrl] = useState<string | null>(null);
  const [copiedLink, setCopiedLink] = useState(false);
  const [resendingEmail, setResendingEmail] = useState<string | null>(null);

  // Edit member modal state
  const [editingMember, setEditingMember] = useState<Member | null>(null);
  const [editName, setEditName] = useState("");
  const [editRole, setEditRole] = useState<string>("member");
  const [editProjectAssignments, setEditProjectAssignments] = useState<
    Record<string, { assigned: boolean; role: "lead" | "member" }>
  >({});
  const [savingMember, setSavingMember] = useState(false);

  // Remove confirmation modal state
  const [removingMember, setRemovingMember] = useState<Member | null>(null);
  const [removing, setRemoving] = useState(false);

  // Create team state
  const [teamName, setTeamName] = useState("");
  const [teamBudget, setTeamBudget] = useState("");
  const [teamMode, setTeamMode] = useState<RoutingMode | "">("");
  const [creatingTeam, setCreatingTeam] = useState(false);

  async function load() {
    setFailure(null);
    try {
      const [memberResponse, teamResponse, emailResponse] = await Promise.all([
        api.listMembers(),
        api.listTeams(),
        // Email settings are owner/admin only (`require_writer`); they only decide
        // whether an invite can be emailed, and only a writer can invite. A member was
        // asked anyway and every visit logged a 403 (live QA 2026-10-25).
        canWrite ? api.getEmailSettings().catch(() => null) : Promise.resolve(null),
      ]);
      setMembers(memberResponse.members);
      setTeams(teamResponse.teams);
      if (emailResponse) setEmailConfig(emailResponse);

      // Fetch team rosters in parallel so we know project assignments for each person
      const rosters: Record<string, TeamMember[]> = {};
      await Promise.all(
        teamResponse.teams.map(async (t) => {
          try {
            const res = await api.listTeamMembers(t.id);
            rosters[t.id] = res.members;
          } catch {
            rosters[t.id] = [];
          }
        }),
      );
      setTeamRosters(rosters);
    } catch (caught) {
      setFailure(describeLoadFailure(caught, "Could not load people and projects."));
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
    // canWrite is read inside load() to decide whether email settings are worth asking for.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasTeamManagement, canWrite]);

  // Helper: Get all projects a person belongs to
  function getMemberProjects(userId: string) {
    return teams
      .filter((t) => {
        const roster = teamRosters[t.id] || [];
        return roster.some((tm) => tm.user_id === userId);
      })
      .map((t) => {
        const tm = teamRosters[t.id]?.find((m) => m.user_id === userId);
        return {
          team: t,
          role: tm?.role ?? "member",
        };
      });
  }

  // CREATE: Invite/Add new member
  async function handleInvite(event: React.FormEvent) {
    event.preventDefault();
    if (!inviteEmail.trim()) return;

    setInviting(true);
    setNotice(null);
    setLastInviteUrl(null);
    try {
      const res = await api.inviteMember(
        inviteEmail.trim(),
        inviteRole,
        inviteName.trim() || undefined,
      );

      // If user selected an initial project, add them to it
      if (inviteProjectId && res.user_id) {
        try {
          await api.addTeamMember(inviteProjectId, res.user_id, inviteProjectRole);
        } catch {
          // Non-fatal: membership was already created
        }
      }

      if (res && "invite_url" in res && res.invite_url) {
        let linkToUse = res.invite_url;
        try {
          const url = new URL(res.invite_url);
          url.protocol = window.location.protocol;
          url.host = window.location.host;
          linkToUse = url.toString();
        } catch {
          linkToUse = res.invite_url;
        }
        setLastInviteUrl(linkToUse);
        await copyToClipboard(linkToUse);
        setCopiedLink(true);
        setTimeout(() => setCopiedLink(false), 3000);
      }

      if (res && "email_sent" in res && res.email_sent) {
        setNotice(`Invitation email sent automatically to ${inviteEmail.trim()} via ${res.email_provider ?? "configured email service"}!`);
      } else {
        const errDetail = res?.email_error ? ` (${res.email_error})` : "";
        setNotice(`Member added! Direct activation link generated and copied for ${inviteEmail.trim()}.${errDetail ? ` Note: Email was not sent${errDetail}` : ""}`);
      }

      setInviteName("");
      setInviteEmail("");
      setInviteProjectId("");
      await load();
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not add the member."));
    } finally {
      setInviting(false);
    }
  }

  // READ: Quick copy invite link for an existing member
  async function handleCopyInviteLink(member: Member) {
    try {
      const res = await api.inviteMember(member.email, member.role, member.name ?? undefined);
      if (res.invite_url) {
        let linkToUse = res.invite_url;
        try {
          const url = new URL(res.invite_url);
          url.protocol = window.location.protocol;
          url.host = window.location.host;
          linkToUse = url.toString();
        } catch {
          linkToUse = res.invite_url;
        }
        setLastInviteUrl(linkToUse);
        const copied = await copyToClipboard(linkToUse);
        setCopiedLink(true);
        setTimeout(() => setCopiedLink(false), 3000);
        if (copied) {
          setNotice(`Copied activation link for ${member.name ?? member.email} to your clipboard!`);
        } else {
          setNotice(`Activation link ready for ${member.name ?? member.email} (shown in banner above).`);
        }
      }
    } catch (caught) {
      setError(getErrorMessage(caught, "Could not generate invite link."));
    }
  }

  // RESEND: Dispatch fresh invite email
  async function handleResendInvite(member: Member) {
    setResendingEmail(member.user_id);
    setError(null);
    try {
      const res = await api.inviteMember(member.email, member.role, member.name ?? undefined);
      if (res.email_sent) {
        setNotice(`Invitation email sent to ${member.email} via ${res.email_provider ?? "email service"}!`);
      } else {
        const errorDetail = res.email_error ? `: ${res.email_error}` : "";
        setError(`Could not send email automatically${errorDetail}. You can copy and share the activation link directly using the Link button.`);
      }
      if (res.invite_url) {
        let linkToUse = res.invite_url;
        try {
          const url = new URL(res.invite_url);
          url.protocol = window.location.protocol;
          url.host = window.location.host;
          linkToUse = url.toString();
        } catch {
          linkToUse = res.invite_url;
        }
        setLastInviteUrl(linkToUse);
        await copyToClipboard(linkToUse);
      }
    } catch (caught) {
      setError(getErrorMessage(caught, "Failed to resend invite."));
    } finally {
      setResendingEmail(null);
    }
  }

  // UPDATE: Open Edit Modal
  function handleOpenEdit(member: Member) {
    setEditingMember(member);
    setEditName(member.name ?? "");
    setEditRole(member.role);

    // Build project assignment state
    const assignments: Record<string, { assigned: boolean; role: "lead" | "member" }> = {};
    for (const team of teams) {
      const roster = teamRosters[team.id] || [];
      const match = roster.find((tm) => tm.user_id === member.user_id);
      assignments[team.id] = {
        assigned: Boolean(match),
        role: match?.role ?? "member",
      };
    }
    setEditProjectAssignments(assignments);
  }

  // UPDATE: Save Member changes
  async function handleSaveEdit(e: React.FormEvent) {
    e.preventDefault();
    if (!editingMember) return;

    // Last owner demotion safeguard
    const owners = members.filter((m) => m.role === "owner");
    if (editingMember.role === "owner" && editRole !== "owner" && owners.length <= 1) {
      setError("Cannot demote the only owner. Promote another member to owner first.");
      return;
    }

    setSavingMember(true);
    try {
      // 1. Update name and role
      await api.updateMember(editingMember.user_id, {
        name: editName.trim(),
        role: editRole,
      });

      // 2. Sync project memberships
      for (const team of teams) {
        const currentAssignment = editProjectAssignments[team.id];
        const roster = teamRosters[team.id] || [];
        const wasInTeam = roster.some((tm) => tm.user_id === editingMember.user_id);
        const prevRole = roster.find((tm) => tm.user_id === editingMember.user_id)?.role;

        if (currentAssignment?.assigned && !wasInTeam) {
          // Add to team
          await api.addTeamMember(team.id, editingMember.user_id, currentAssignment.role);
        } else if (!currentAssignment?.assigned && wasInTeam) {
          // Remove from team
          await api.removeTeamMember(team.id, editingMember.user_id);
        } else if (currentAssignment?.assigned && wasInTeam && prevRole !== currentAssignment.role) {
          // Update role in team
          await api.addTeamMember(team.id, editingMember.user_id, currentAssignment.role);
        }
      }

      setNotice(`Saved changes for ${editName.trim() || editingMember.email}.`);
      setEditingMember(null);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not update member.",
      );
    } finally {
      setSavingMember(false);
    }
  }

  // DELETE: Remove Member initiation
  function handleInitiateRemove(member: Member) {
    const owners = members.filter((m) => m.role === "owner");
    if (member.role === "owner" && owners.length <= 1) {
      setError("Cannot remove the last owner of the organisation.");
      return;
    }
    setRemovingMember(member);
  }

  // DELETE: Confirm Removal
  async function handleConfirmRemove() {
    if (!removingMember) return;
    setRemoving(true);
    try {
      await api.removeMember(removingMember.user_id);
      setNotice(`Removed ${removingMember.name ?? removingMember.email}. All associated API keys have been revoked.`);
      setRemovingMember(null);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not remove member.",
      );
    } finally {
      setRemoving(false);
    }
  }

  // CREATE TEAM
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

  // Filtered members list
  const filteredMembers = useMemo(() => {
    return members.filter((m) => {
      if (roleFilter !== "all" && m.role !== roleFilter) {
        return false;
      }
      if (memberSearch.trim()) {
        const query = memberSearch.toLowerCase();
        return (
          (m.name && m.name.toLowerCase().includes(query)) ||
          m.email.toLowerCase().includes(query) ||
          m.role.toLowerCase().includes(query)
        );
      }
      return true;
    });
  }, [members, memberSearch, roleFilter]);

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

  if (failure) {
    return (
      <>
        <SectionHeader
          eyebrow="Organisation"
          title="Projects & People"
          description="Invite colleagues, set each person's organisation role, and group people into projects so spend is attributed to the project that made it."
        />
        <LoadFailureState
          failure={failure}
          onRetry={() => {
            setLoading(true);
            void load();
          }}
          feature="Projects & People"
          requiredPlan="Team"
        />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        eyebrow="Organisation"
        title="Projects & People"
        description="Invite colleagues, set each person's organisation role, and group people into projects so spend is attributed to the project that made it."
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {notice && (
        <div className="mb-6 rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-3 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_var(--shadow-color)] flex items-center justify-between">
          <span>{notice}</span>
          <button
            type="button"
            onClick={() => setNotice(null)}
            className="text-[var(--color-muted)] hover:text-[var(--color-ink)] p-1 rounded-md cursor-pointer"
            aria-label="Dismiss notice"
          >
            <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
              <path strokeLinecap="round" strokeLinejoin="round" d="M6 18L18 6M6 6l12 12" />
            </svg>
          </button>
        </div>
      )}

      {/* Generated Activation Link Banner */}
      {lastInviteUrl && (
        <div className="mb-8 rounded-2xl border-2 border-[var(--color-accent)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2 mb-1.5">
                <span className="flex h-2.5 w-2.5 rounded-full bg-[var(--color-positive)] animate-pulse" />
                <span className="text-xs font-bold uppercase tracking-wider text-[var(--color-accent)]">
                  Invite link ready
                </span>
                {copiedLink && (
                  <span className="rounded bg-[var(--color-positive)]/20 px-2 py-0.5 text-[10px] font-bold text-[var(--color-positive)]">
                    Copied to clipboard!
                  </span>
                )}
              </div>
              <div
                onClick={async () => {
                  if (lastInviteUrl) {
                    await copyToClipboard(lastInviteUrl);
                    setCopiedLink(true);
                    setTimeout(() => setCopiedLink(false), 3000);
                  }
                }}
                title="Click anywhere to copy"
                className="font-mono text-xs text-[var(--color-ink)] truncate select-all bg-[var(--color-surface2)] px-3 py-2.5 rounded-xl border border-[var(--color-line)] cursor-pointer hover:border-[var(--color-accent)] transition-colors"
              >
                {lastInviteUrl}
              </div>
              <p className="mt-1.5 text-[11px] text-[var(--color-muted-light)]">
                Send this link to your colleague. It lets them set a password and sign in.
              </p>
            </div>
            <button
              type="button"
              onClick={async () => {
                if (lastInviteUrl) {
                  await copyToClipboard(lastInviteUrl);
                  setCopiedLink(true);
                  setTimeout(() => setCopiedLink(false), 3000);
                }
              }}
              className="shrink-0 rounded-xl bg-[var(--color-accent)] px-5 py-2.5 text-xs font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent-dark)] transition-all cursor-pointer flex items-center gap-1.5"
            >
              {copiedLink ? "Copied to clipboard!" : "Copy Link"}
            </button>
          </div>
        </div>
      )}

      {/* CREATE: Add / Invite Colleague Form */}
      {canWrite ? (
        <Card className="mb-8 p-6 shadow-[2px_2px_0_var(--shadow-color)]">
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[var(--color-line)] pb-4 mb-5">
            <div>
              <h3 className="text-sm font-bold text-[var(--color-ink)]">Add a team member</h3>
              <p className="text-xs text-[var(--color-muted-light)]">
                Invite a colleague. What they can do depends on the role you give them.
              </p>
            </div>
            {/* No chip while the email status is unknown (the settings call failed): "Email
                not configured" would be a guess. The "CRUD: Add Member" badge that sat here
                was developer shorthand on a customer page. */}
            <div className="flex items-center gap-2">
              {emailConfig?.configured ? (
                <span className="inline-flex items-center gap-1.5 rounded-full bg-[var(--color-positive-bg)] border border-[var(--color-positive)] px-2.5 py-0.5 text-[11px] font-bold text-[var(--color-positive)]">
                  <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />
                  Invites sent by email ({emailConfig.provider.toUpperCase()})
                </span>
              ) : emailConfig ? (
                <Link
                  href="/settings#email"
                  className="inline-flex items-center gap-1 rounded-full border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--color-muted)] hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] transition-colors"
                >
                  <span>Email not configured</span>
                  <span className="font-bold">&rarr; Set up</span>
                </Link>
              ) : null}
            </div>
          </div>

          {emailConfig && !emailConfig.configured && (
            <div className="mb-4 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-3 text-xs">
              <div className="text-[var(--color-muted)] leading-relaxed max-w-2xl">
                <span className="font-bold text-[var(--color-ink)]">Automated invite emails are inactive.</span>{" "}
                When you add a member, a one-click direct activation link will be generated for you to copy. To have invitation emails delivered automatically to colleagues&apos; inboxes, configure your SMTP relay or Resend API in Settings.
              </div>
              <Link
                href="/settings#email"
                className="shrink-0 rounded-lg bg-[var(--color-ink)] text-[var(--color-surface)] px-3 py-1.5 text-xs font-bold hover:bg-[var(--color-accent)] transition-colors"
              >
                Configure Email Delivery
              </Link>
            </div>
          )}

          <form onSubmit={handleInvite} className="grid gap-4">
            <div className="grid gap-4 sm:grid-cols-2 md:grid-cols-4">
              {/* Full Name */}
              <Field
                label="Full name (optional)"
                id="invite-name"
                value={inviteName}
                onChange={setInviteName}
                placeholder="e.g. Alex Mercer"
              />

              {/* Email */}
              <Field
                label="Work email"
                id="invite-email"
                type="email"
                value={inviteEmail}
                onChange={setInviteEmail}
                required
                placeholder="colleague@company.com"
              />

              {/* Org Role */}
              <div>
                {/* Same label and control size as the Field inputs beside it - the live
                    form mixed two label styles and two control heights in one row. */}
                <label
                  htmlFor="invite-role"
                  className="block text-xs font-bold text-[var(--color-ink)]"
                >
                  Organisation role
                </label>
                <select
                  id="invite-role"
                  value={inviteRole}
                  onChange={(event) => setInviteRole(event.target.value)}
                  className="mt-1.5 w-full cursor-pointer rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3 py-2.5 text-xs text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none"
                >
                  {ROLES.map((role) => (
                    <option key={role.id} value={role.id}>
                      {role.label}
                    </option>
                  ))}
                </select>
              </div>

              {/* Optional Project Assignment */}
              <div>
                <label
                  htmlFor="invite-project"
                  className="block text-xs font-bold text-[var(--color-ink)]"
                >
                  Project (optional)
                </label>
                <select
                  id="invite-project"
                  value={inviteProjectId}
                  onChange={(e) => setInviteProjectId(e.target.value)}
                  className="mt-1.5 w-full cursor-pointer rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3 py-2.5 text-xs text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none"
                >
                  <option value="">No project</option>
                  {teams.map((t) => (
                    <option key={t.id} value={t.id}>
                      {t.name}
                    </option>
                  ))}
                </select>
              </div>
            </div>

            {/* Extra project role selector if project chosen */}
            {inviteProjectId && (
              <div className="flex items-center gap-3 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-2 text-xs">
                <span className="font-bold text-[var(--color-ink)]">Project standing in selected project:</span>
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="radio"
                    name="project-role"
                    value="member"
                    checked={inviteProjectRole === "member"}
                    onChange={() => setInviteProjectRole("member")}
                  />
                  <span>Member</span>
                </label>
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="radio"
                    name="project-role"
                    value="lead"
                    checked={inviteProjectRole === "lead"}
                    onChange={() => setInviteProjectRole("lead")}
                  />
                  <span className="font-bold text-[var(--color-accent)]">Project Lead</span>
                </label>
              </div>
            )}

            <div className="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3 pt-2">
              <p className="text-xs font-medium text-[var(--color-muted-light)]">
                {ROLES.find((role) => role.id === inviteRole)?.description}
              </p>
              <Button type="submit" disabled={inviting || !inviteEmail.trim()} className="shrink-0 min-w-[140px]">
                {inviting ? "Adding…" : "＋ Add Member"}
              </Button>
            </div>
          </form>
        </Card>
      ) : (
        <Card className="mb-8 p-5">
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            Only an owner or admin can invite members, create projects, or change anyone
            else&rsquo;s access. See your own usage on the{" "}
            <Link href="/usage" className="font-bold text-[var(--color-accent)]">
              Usage
            </Link>{" "}
            page.
          </p>
        </Card>
      )}

      {/* READ / DIRECTORY: Members Directory with Search & Filter */}
      <div className="mb-12">
        <div className="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3 mb-4">
          <div>
            <h3 className="text-sm font-bold text-[var(--color-ink)]">
              Organisation People ({members.length})
            </h3>
            <p className="text-xs text-[var(--color-muted-light)]">
              {canWrite
                ? "Change roles, assign projects, or remove access."
                : "Everyone in this organisation and their role."}
            </p>
          </div>

          {/* Search bar */}
          <div className="w-full sm:w-64">
            <input
              type="text"
              value={memberSearch}
              onChange={(e) => setMemberSearch(e.target.value)}
              placeholder="Search by name, email, or role…"
              className="w-full rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-1.5 font-mono text-xs text-[var(--color-ink)] placeholder-[var(--color-muted-light)] focus:outline-none focus:border-[var(--color-accent)]"
            />
          </div>
        </div>

        {/* Role filter chips */}
        <div className="flex flex-wrap gap-1.5 mb-4">
          {["all", "owner", "admin", "member", "viewer"].map((r) => {
            const count = r === "all" ? members.length : members.filter((m) => m.role === r).length;
            return (
              <button
                key={r}
                type="button"
                onClick={() => setRoleFilter(r)}
                className={`rounded-full px-3 py-1 font-mono text-[11px] font-bold transition-colors ${
                  roleFilter === r
                    ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                    : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:bg-[var(--color-surface)] cursor-pointer"
                }`}
              >
                {r === "all" ? "All Roles" : r.charAt(0).toUpperCase() + r.slice(1)} ({count})
              </button>
            );
          })}
        </div>

        {loading ? (
          <LoadingState label="Loading organisation members…" rows={4} />
        ) : filteredMembers.length === 0 ? (
          <EmptyState
            title={memberSearch || roleFilter !== "all" ? "No matching members" : "No members found"}
            description={
              memberSearch || roleFilter !== "all"
                ? "No people matched your search or role filter. Try a different query, or clear the filters."
                : canWrite
                  ? "Invite a colleague above to collaborate on this organisation."
                  : "An owner or admin can invite colleagues to this organisation."
            }
            action={
              memberSearch || roleFilter !== "all" ? (
                <Button
                  variant="secondary"
                  onClick={() => {
                    setMemberSearch("");
                    setRoleFilter("all");
                  }}
                >
                  Clear filters
                </Button>
              ) : canWrite ? (
                <Button onClick={() => focusField("invite-email")}>Invite a colleague</Button>
              ) : undefined
            }
          />
        ) : (
          <TableShell>
            <thead>
              <tr>
                <Th>Person</Th>
                <Th>Organisation Role</Th>
                <Th>Assigned Projects</Th>
                <Th>Joined</Th>
                <Th align="right">Actions</Th>
              </tr>
            </thead>
            <tbody>
              {filteredMembers.map((member) => {
                const memberProjects = getMemberProjects(member.user_id);
                const roleTone =
                  member.role === "owner"
                    ? "accent"
                    : member.role === "admin"
                      ? "success"
                      : "neutral";

                return (
                  <tr key={member.user_id} className="hover:bg-[var(--color-surface2)]/40 transition-colors">
                    {/* Member Info */}
                    <Td>
                      <div className="flex items-center gap-3">
                        <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface2)] font-mono text-xs font-bold text-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)]">
                          {(member.name || member.email).charAt(0).toUpperCase()}
                        </div>
                        <div>
                          <div className="font-bold text-[var(--color-ink)]">
                            {member.name || (
                              <span className="text-[var(--color-muted)] italic font-normal">
                                No name set
                              </span>
                            )}
                          </div>
                          <div className="font-mono text-[11px] text-[var(--color-muted-light)]">
                            {member.email}
                          </div>
                        </div>
                      </div>
                    </Td>

                    {/* Role Badge */}
                    <Td>
                      <Badge tone={roleTone} size="sm">
                        {member.role}
                      </Badge>
                    </Td>

                    {/* Assigned Projects */}
                    <Td>
                      <div className="flex flex-wrap gap-1">
                        {memberProjects.length === 0 ? (
                          <span className="text-[11px] font-mono text-[var(--color-muted-light)]">
                            None (Org-wide)
                          </span>
                        ) : (
                          memberProjects.map(({ team, role }) => (
                            <Link
                              key={team.id}
                              href={`/team/${team.id}`}
                              className="inline-flex items-center gap-1 rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-0.5 font-mono text-[10px] text-[var(--color-ink)] hover:border-[var(--color-ink)] transition-colors"
                            >
                              <span>{team.name}</span>
                              {role === "lead" && (
                                <span className="font-bold text-[var(--color-accent)]">· lead</span>
                              )}
                            </Link>
                          ))
                        )}
                      </div>
                    </Td>

                    {/* Joined Date */}
                    <Td muted>{formatRelative(member.joined_at)}</Td>

                    {/* Actions: Edit, Invite Link, Remove */}
                    <Td align="right">
                      <div className="flex items-center justify-end gap-1.5">
                        {canWrite && (
                          <>
                            <button
                              type="button"
                              onClick={() => handleOpenEdit(member)}
                              title="Edit person details and project assignments"
                              className="rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 font-mono text-xs font-bold text-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)] hover:border-[var(--color-accent)] hover:bg-[var(--color-surface2)] transition-colors cursor-pointer"
                            >
                              Edit
                            </button>

                            <button
                              type="button"
                              onClick={() => void handleResendInvite(member)}
                              disabled={resendingEmail === member.user_id}
                              title="Resend invitation email to this person"
                              className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-1 font-mono text-xs text-[var(--color-ink)] hover:border-[var(--color-accent)] hover:bg-[var(--color-surface)] transition-colors cursor-pointer disabled:opacity-50"
                            >
                              {resendingEmail === member.user_id ? "Sending…" : "Resend"}
                            </button>

                            <button
                              type="button"
                              onClick={() => void handleCopyInviteLink(member)}
                              title="Generate/Copy active activation link"
                              className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-1 font-mono text-xs text-[var(--color-muted)] hover:text-[var(--color-ink)] hover:border-[var(--color-ink)] transition-colors cursor-pointer"
                            >
                              Link
                            </button>

                            <Button
                              variant="danger"
                              onClick={() => handleInitiateRemove(member)}
                            >
                              Remove
                            </Button>
                          </>
                        )}
                      </div>
                    </Td>
                  </tr>
                );
              })}
            </tbody>
          </TableShell>
        )}
      </div>

      {/* UPDATE MODAL: Edit Person & Manage Projects */}
      {editingMember && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--color-ink)]/50 p-4 backdrop-blur-xs">
          <div className="w-full max-w-xl rounded-2xl border-2 border-[var(--color-line-dark)] bg-[var(--color-surface)] p-6 shadow-[6px_6px_0_var(--shadow-color)] animate-in fade-in zoom-in-95 duration-150">
            <div className="flex items-center justify-between border-b border-[var(--color-line)] pb-4 mb-5">
              <div>
                <h3 className="text-base font-bold text-[var(--color-ink)]">
                  Edit Person: {editingMember.name || editingMember.email}
                </h3>
                <p className="text-xs text-[var(--color-muted-light)]">
                  Update profile name, organisation role, and project memberships.
                </p>
              </div>
              <button
                type="button"
                onClick={() => setEditingMember(null)}
                className="rounded-lg border border-[var(--color-line)] p-1 text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                aria-label="Close modal"
              >
                <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                  <path strokeLinecap="round" strokeLinejoin="round" d="M6 18L18 6M6 6l12 12" />
                </svg>
              </button>
            </div>

            <form onSubmit={handleSaveEdit} className="space-y-4">
              {/* Name */}
              <Field
                label="Full Name"
                id="edit-name"
                value={editName}
                onChange={setEditName}
                placeholder="e.g. Jane Smith"
              />

              {/* Email (Read only) */}
              <div>
                <label className="block text-sm font-medium text-[var(--color-muted)] mb-1">
                  Email Address
                </label>
                <input
                  type="text"
                  disabled
                  value={editingMember.email}
                  className="w-full rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-sm text-[var(--color-muted)] cursor-not-allowed"
                />
              </div>

              {/* Organisation Role */}
              <div>
                <label
                  htmlFor="edit-role"
                  className="block text-sm font-medium text-[var(--color-muted)] mb-1"
                >
                  Organisation Role
                </label>
                <select
                  id="edit-role"
                  value={editRole}
                  onChange={(e) => setEditRole(e.target.value)}
                  className="w-full rounded-xl border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-2 text-sm font-bold text-[var(--color-ink)] focus:outline-none focus:border-[var(--color-accent)] cursor-pointer"
                >
                  {ROLES.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.label}: {r.description}
                    </option>
                  ))}
                </select>
              </div>

              {/* Project Memberships Section */}
              <div className="pt-2">
                <label className="block text-sm font-bold text-[var(--color-ink)] mb-1.5">
                  Project Memberships
                </label>
                <p className="text-xs text-[var(--color-muted-light)] mb-3">
                  Check projects this person should belong to, and set their role in each project.
                </p>

                {teams.length === 0 ? (
                  <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs text-[var(--color-muted)]">
                    No projects created yet. Create a project below to assign team members.
                  </div>
                ) : (
                  <div className="max-h-48 overflow-y-auto divide-y divide-[var(--color-line)] rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-2">
                    {teams.map((t) => {
                      const assignment = editProjectAssignments[t.id] ?? {
                        assigned: false,
                        role: "member",
                      };

                      return (
                        <div
                          key={t.id}
                          className="flex flex-wrap items-center justify-between gap-3 p-2.5 hover:bg-[var(--color-surface)]/60 rounded-lg transition-colors"
                        >
                          <label className="flex items-center gap-2 cursor-pointer text-xs font-bold text-[var(--color-ink)]">
                            <input
                              type="checkbox"
                              checked={assignment.assigned}
                              onChange={(e) =>
                                setEditProjectAssignments((prev) => ({
                                  ...prev,
                                  [t.id]: {
                                    ...assignment,
                                    assigned: e.target.checked,
                                  },
                                }))
                              }
                              className="h-4 w-4 rounded border-[var(--color-line)]"
                            />
                            <span>{t.name}</span>
                          </label>

                          {assignment.assigned && (
                            <div className="flex items-center gap-2">
                              <span className="text-[11px] text-[var(--color-muted)]">Role:</span>
                              <select
                                value={assignment.role}
                                onChange={(e) =>
                                  setEditProjectAssignments((prev) => ({
                                    ...prev,
                                    [t.id]: {
                                      ...assignment,
                                      role: e.target.value as "lead" | "member",
                                    },
                                  }))
                                }
                                className="rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2 py-0.5 font-mono text-xs text-[var(--color-ink)]"
                              >
                                <option value="member">Member</option>
                                <option value="lead">Project Lead</option>
                              </select>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Modal Footer */}
              <div className="flex justify-end gap-2.5 pt-4 border-t border-[var(--color-line)]">
                <Button
                  type="button"
                  variant="secondary"
                  onClick={() => setEditingMember(null)}
                >
                  Cancel
                </Button>
                <Button type="submit" disabled={savingMember}>
                  {savingMember ? "Saving Changes…" : "Save Changes"}
                </Button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* DELETE CONFIRMATION MODAL */}
      {removingMember && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--color-ink)]/50 p-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-2xl border-2 border-[var(--color-accent)] bg-[var(--color-surface)] p-6 shadow-[6px_6px_0_var(--shadow-color)] animate-in fade-in zoom-in-95 duration-150">
            <h3 className="text-base font-bold text-[var(--color-ink)] mb-2">
              Remove {removingMember.name || removingMember.email}?
            </h3>
            <p className="text-xs text-[var(--color-muted)] leading-relaxed mb-4">
              This action will permanently revoke this user&rsquo;s dashboard access, remove them from all projects, and revoke every API key they created.
            </p>

            <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs mb-5 font-mono">
              <div><strong>Email:</strong> {removingMember.email}</div>
              <div><strong>Role:</strong> {removingMember.role}</div>
            </div>

            <div className="flex justify-end gap-2.5">
              <Button
                type="button"
                variant="secondary"
                onClick={() => setRemovingMember(null)}
                disabled={removing}
              >
                Cancel
              </Button>
              <Button
                variant="danger"
                onClick={() => void handleConfirmRemove()}
                disabled={removing}
              >
                {removing ? "Removing…" : "Confirm Removal"}
              </Button>
            </div>
          </div>
        </div>
      )}

      {/* CREATE PROJECT SECTION */}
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
                  Give a service or tool its own budget, routing mode and API keys, and see its spend separately.
                </p>
              </div>
            </div>

            {/* Quick Presets */}
            <div className="flex flex-wrap items-center gap-1.5 text-xs text-[var(--color-muted-light)]">
              <span className="font-medium text-[var(--color-muted)]">Quick presets:</span>
              <button
                type="button"
                onClick={() => setTeamName("Cursor IDE")}
                className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)] cursor-pointer"
              >
                Cursor IDE
              </button>
              <button
                type="button"
                onClick={() => setTeamName("Claude Code")}
                className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)] cursor-pointer"
              >
                Claude Code
              </button>
              <button
                type="button"
                onClick={() => setTeamName("Platform API")}
                className="rounded-full border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0px_var(--color-line-dark)] transition hover:bg-[var(--color-surface-warm)] cursor-pointer"
              >
                Platform API
              </button>
            </div>
          </div>

          {/* Card Form Body */}
          <form onSubmit={handleCreateTeam} className="p-6">
            <div className="grid gap-5 md:grid-cols-3">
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
                  The cost centre name on chargeback reports.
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
                      className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                    >
                      $100
                    </button>
                    <button
                      type="button"
                      onClick={() => setTeamBudget("500")}
                      className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                    >
                      $500
                    </button>
                    <button
                      type="button"
                      onClick={() => setTeamBudget("1000")}
                      className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                    >
                      $1k
                    </button>
                    <button
                      type="button"
                      onClick={() => setTeamBudget("")}
                      className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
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
                  Used when a request does not set a routing mode itself.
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
                  The project budget is checked before every request, inside the
                  organisation&rsquo;s own ceiling. A caller can still choose a mode per
                  request with the{" "}
                  <code className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--color-ink)]">
                    X-Aegis-Routing-Hint
                  </code>{" "}
                  header.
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

      {/* PROJECTS LIST */}
      {!loading &&
        (teams.length === 0 ? (
          <EmptyState
            title="No projects yet"
            description={
              canWrite
                ? "Without projects, all spend lands in a single unattributed bucket. Create one per cost center to get a chargeback report finance can use directly."
                : "Without projects, all spend lands in a single unattributed bucket. An owner or admin can create one per cost center to get a chargeback report finance can use directly."
            }
            action={
              canWrite ? (
                <Button onClick={() => focusField("team-name")}>Create a project</Button>
              ) : undefined
            }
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
                  <Td><span className="font-bold">{team.name}</span></Td>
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
