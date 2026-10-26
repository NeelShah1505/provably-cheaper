"use client";

export const dynamic = "force-dynamic";

import { Fragment, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import {
  api,
  ApiError,
  ROUTING_MODES,
  type ApiKey,
  type CreatedKey,
  type KeyRequest,
  type Member,
  type ModelPrice,
  type OrgResponse,
  type ProviderCredential,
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
} from "@/components/ui";
import {
  ProviderModelScopePicker,
  parseScope,
} from "@/components/provider-model-scope-picker";
import { formatRelative, formatUsd } from "@/lib/format";
import { copyToClipboard } from "@/lib/clipboard";
import { useAuth } from "@/lib/auth-context";
import { exportToCsv, exportToJson } from "@/lib/export";

const ROUTING_MODE_LABEL: Record<RoutingMode, string> = {
  auto: "Auto",
  quality: "Quality",
  balanced: "Balanced",
  economy: "Economy",
  passthrough: "Passthrough",
};

/**
 * API key management.
 *
 * Two things this page has to make unmissable. First, key creation: the plaintext exists
 * exactly once, in the response, and is never recoverable - a user who dismisses the
 * dialog without copying has to create a new key - unless the organisation opted in to
 * key reveal (off by default, audit A-008), and then only for the key's assignee or, for a
 * shared key, an owner or admin. Second, a key's **project** - every key
 * belongs to at most one project, chosen at creation and fixed for the key's life (the
 * gateway has no endpoint to move one afterward, deliberately: a key's project is its
 * cost-center and routing-default source, and letting that shift silently under an
 * already-deployed credential would be a worse surprise than asking for a new key). A key
 * with no project is a genuine, supported state - a shared org-wide credential - not an
 * oversight, so it is labelled as a real choice rather than left blank.
 */
export default function KeysPage() {
  const { canManageKeys, canWrite, user } = useAuth();
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [configuredProviders, setConfiguredProviders] = useState<string[]>([]);
  const [allModels, setAllModels] = useState<ModelPrice[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [newKeyName, setNewKeyName] = useState("");
  const [newKeyTeam, setNewKeyTeam] = useState("");
  const [newKeyAssignee, setNewKeyAssignee] = useState("");
  const [newKeyRateLimit, setNewKeyRateLimit] = useState("");
  const [newKeyBudget, setNewKeyBudget] = useState("");
  const [newKeyScope, setNewKeyScope] = useState<Set<string>>(new Set());
  const [created, setCreated] = useState<CreatedKey | null>(null);
  const [copied, setCopied] = useState(false);
  const [savingModeFor, setSavingModeFor] = useState<string | null>(null);
  const [editingScopeFor, setEditingScopeFor] = useState<string | null>(null);
  const [draftScope, setDraftScope] = useState<Set<string>>(new Set());
  const [savingScope, setSavingScope] = useState(false);
  const [editingRateFor, setEditingRateFor] = useState<string | null>(null);
  const [rateDraft, setRateDraft] = useState("");
  const [savingRate, setSavingRate] = useState(false);

  // ---- Reveal Key state ---------------------------------------------------
  // Off by default (audit A-008): with it off no recoverable copy of a key is kept, so a
  // key is shown once, at creation, and the page says so rather than offering Reveal.
  const [revealEnabled, setRevealEnabled] = useState(false);
  const [revealedKey, setRevealedKey] = useState<{ id: string; key: string } | null>(null);
  const [revealCopied, setRevealCopied] = useState(false);
  const [revealing, setRevealing] = useState<string | null>(null);

  // ---- Key Request state (member: submit, admin: review) ------------------
  const [org, setOrg] = useState<OrgResponse | null>(null);
  const [keyRequests, setKeyRequests] = useState<KeyRequest[]>([]);
  const [showRequestForm, setShowRequestForm] = useState(false);
  const [requestType, setRequestType] = useState<"new" | "topup">("new");
  const [selectedKeyForTopup, setSelectedKeyForTopup] = useState("");
  const [reqName, setReqName] = useState("");
  const [reqReason, setReqReason] = useState("");
  const [reqTeam, setReqTeam] = useState("");
  const [reqBudget, setReqBudget] = useState("");
  const [submittingRequest, setSubmittingRequest] = useState(false);
  const [approvingId, setApprovingId] = useState<string | null>(null);
  const [rejectingId, setRejectingId] = useState<string | null>(null);
  const [rejectReason, setRejectReason] = useState("");
  // What an approval says when it hands the approver no key: with key reveal on, the new
  // key is the requester's to reveal from their own Keys page and is never shown to the
  // approver (audit A-008), so the server's message is the only feedback they get.
  const [approvalNotice, setApprovalNotice] = useState<string | null>(null);

  // ---- Inline Budget Top-Up State (Direct on Key) --------------------------
  const [topupKeyId, setTopupKeyId] = useState<string | null>(null);
  const [topupAmount, setTopupAmount] = useState<string>("");
  const [savingTopup, setSavingTopup] = useState(false);

  async function load() {
    try {
      const [keysResponse, teamsResponse, membersResponse, provsResponse, orgResponse, modelsResponse] = await Promise.all([
        api.listKeys(),
        api.listTeams().catch(() => ({ teams: [] as Team[] })),
        api.listMembers().catch(() => ({ members: [] as Member[] })),
        api.listProviders().catch(() => ({ providers: [] as ProviderCredential[] })),
        api.org().catch(() => null),
        api.models().catch(() => ({ models: [] as ModelPrice[] })),
      ]);
      setKeys(keysResponse.keys);
      setRevealEnabled(keysResponse.reveal_enabled ?? false);
      setTeams(teamsResponse.teams);
      setMembers(membersResponse.members);
      setOrg(orgResponse);
      // Current models only. /api/models also returns retired models, price aliases and
      // rows deactivated as unverified (each with the reason it is not reachable, for the
      // Models page); offered here, "Recommended" built a key from retired Gemini 2.5 ids
      // and aliases that virtual models cannot route to (reachability review, round 2).
      setAllModels(modelsResponse.models.filter((m) => m.is_active));
      if (provsResponse?.providers && provsResponse.providers.length > 0) {
        const provs = Array.from(new Set(provsResponse.providers.map((p) => p.provider)));
        setConfiguredProviders(provs);
      }
      // Load key requests for admin review or member status
      const reqRes = await api.listKeyRequests().catch(() => ({ requests: [] as KeyRequest[] }));
      setKeyRequests(reqRes.requests);
      setError(null);
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not load keys.");
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    void load();
  }, []);

  const projectName = (teamId: string | null) =>
    teamId ? (teams.find((t) => t.id === teamId)?.name ?? "Unknown project") : null;

  const memberMap = new Map(members.map((m) => [m.user_id, m]));

  const defaultRateLimit = org?.organization.default_rate_limit_per_minute ?? 60;
  const defaultBudgetFormatted = org?.organization.default_key_budget_mc
    ? `$${(org.organization.default_key_budget_mc / 1_000_000).toFixed(2)}`
    : null;

  const visibleKeys = canWrite
    ? keys
    : user?.id
      ? keys.filter((k) => k.assigned_to_user_id === user.id)
      : [];

  const myAssignedKeys = useMemo(() => {
    if (!user?.id) return [];
    return keys.filter((k) => k.assigned_to_user_id === user.id && !k.revoked_at);
  }, [keys, user?.id]);

  const chosenTopupKey = useMemo(
    () => myAssignedKeys.find((k) => k.id === selectedKeyForTopup),
    [myAssignedKeys, selectedKeyForTopup]
  );
  const topupAmountClean = reqBudget.replace(/[$,_\s]/g, "");
  const topupAmountVal = topupAmountClean ? Number(topupAmountClean) : null;
  const topupAmountMc =
    topupAmountVal !== null && Number.isFinite(topupAmountVal) && topupAmountVal > 0
      ? Math.round(topupAmountVal * 1_000_000)
      : 0;


  async function handleCreate(event: React.FormEvent) {
    event.preventDefault();
    if (!newKeyName.trim()) return;

    const rateLimit = Number.parseInt(newKeyRateLimit, 10);
    const budgetClean = newKeyBudget.replace(/[$,_\s]/g, "");
    const budgetVal = budgetClean ? Number(budgetClean) : null;
    const monthlyBudgetMc =
      budgetVal !== null && Number.isFinite(budgetVal) && budgetVal > 0
        ? Math.round(budgetVal * 1_000_000)
        : undefined;

    setCreating(true);
    try {
      const response = await api.createKey({
        name: newKeyName.trim(),
        team_id: newKeyTeam || undefined,
        assigned_to_user_id: newKeyAssignee || undefined,
        rate_limit_per_minute:
          newKeyRateLimit.trim() && Number.isFinite(rateLimit) && rateLimit > 0
            ? rateLimit
            : undefined,
        monthly_budget_mc: monthlyBudgetMc,
        allowed_models: newKeyScope.size > 0 ? [...newKeyScope] : undefined,
      });
      setCreated(response);
      setNewKeyName("");
      setNewKeyTeam("");
      setNewKeyAssignee("");
      setNewKeyRateLimit("");
      setNewKeyBudget("");
      setNewKeyScope(new Set());
      setCopied(false);
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not create the key.");
    } finally {
      setCreating(false);
    }
  }

  async function handleRevoke(key: ApiKey) {
    // A revoked key stops working immediately and cannot be restored, so this is one of
    // the few places a confirmation is genuinely warranted rather than reflexive.
    const confirmed = window.confirm(
      `Revoke "${key.name}"? Any application using it will start receiving 401 errors immediately. This cannot be undone.`,
    );
    if (!confirmed) return;

    try {
      await api.revokeKey(key.id);
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not revoke the key.");
    }
  }

  // ---- Reveal Key ---------------------------------------------------------
  async function handleReveal(key: ApiKey) {
    setRevealing(key.id);
    try {
      const res = await api.revealKey(key.id);
      setRevealedKey({ id: key.id, key: res.api_key });
      setRevealCopied(false);
    } catch (caught) {
      // Reveal was turned off since this page loaded: stop offering it.
      if (caught instanceof ApiError && caught.type === "key_reveal_disabled") {
        setRevealEnabled(false);
        setKeys((current) => current.map((k) => ({ ...k, can_reveal: false })));
      }
      setError(caught instanceof ApiError ? caught.message : "Could not reveal the key.");
    } finally {
      setRevealing(null);
    }
  }

  async function copyRevealedKey() {
    if (!revealedKey) return;
    const ok = await copyToClipboard(revealedKey.key);
    setRevealCopied(ok);
  }

  // ---- Direct Inline Budget Top-Up ----------------------------------------
  async function handleTopupSave(key: ApiKey) {
    const clean = topupAmount.replace(/[$,_\s]/g, "");
    const val = Number(clean);
    if (!Number.isFinite(val) || val <= 0) {
      setError("Please enter a valid top-up amount in USD (e.g. 50).");
      return;
    }
    const additionalMc = Math.round(val * 1_000_000);
    const newBudgetMc = (key.monthly_budget_mc ?? 0) + additionalMc;
    setSavingTopup(true);
    try {
      const updated = await api.updateKey(key.id, { monthly_budget_mc: newBudgetMc });
      setKeys((current) => current.map((k) => (k.id === key.id ? updated : k)));
      setTopupKeyId(null);
      setTopupAmount("");
      setError(null);
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not top up key budget.");
    } finally {
      setSavingTopup(false);
    }
  }

  // ---- Export Handlers ----------------------------------------------------
  function handleExportCsv() {
    const headers = [
      "Name",
      "Prefix",
      "Project",
      "Assigned To",
      "Rate Limit (/min)",
      "Monthly Budget (USD)",
      "Routing Mode",
      "Last Used",
      "Status",
    ];
    const rows = visibleKeys.map((k) => [
      k.name,
      k.key_prefix,
      projectName(k.team_id) || "Shared / Org-wide",
      k.assigned_to_user_id ? memberMap.get(k.assigned_to_user_id)?.email || "" : "Unassigned",
      k.rate_limit_per_minute,
      k.monthly_budget_mc !== null ? (k.monthly_budget_mc / 1_000_000).toFixed(2) : "Unlimited",
      k.default_routing_mode || "auto",
      k.last_used_at || "Never",
      k.revoked_at ? "Revoked" : "Active",
    ]);
    exportToCsv("api_keys_export", headers, rows);
  }

  function handleExportJson() {
    exportToJson("api_keys_export", visibleKeys);
  }

  // ---- Key Requests -------------------------------------------------------
  async function handleSubmitRequest(event: React.FormEvent) {
    event.preventDefault();
    if (!reqName.trim()) return;
    const budgetClean = reqBudget.replace(/[$,_\s]/g, "");
    const budgetVal = budgetClean ? Number(budgetClean) : null;
    const monthlyBudgetMc =
      budgetVal !== null && Number.isFinite(budgetVal) && budgetVal > 0
        ? Math.round(budgetVal * 1_000_000)
        : undefined;
    setSubmittingRequest(true);
    try {
      let finalName = reqName.trim();
      let finalReason = reqReason.trim() || undefined;
      let finalTeamId = reqTeam || undefined;
      let chosenKeyId: string | undefined = undefined;

      if (requestType === "topup") {
        const chosenKey = myAssignedKeys.find((k) => k.id === selectedKeyForTopup);
        if (!chosenKey) {
          setError("Please select one of your assigned API keys to request a top-up.");
          setSubmittingRequest(false);
          return;
        }
        chosenKeyId = chosenKey.id;
        finalName = `Top-up: ${chosenKey.name}`;
        finalTeamId = chosenKey.team_id ?? undefined;
        finalReason = `Top-up request for key "${chosenKey.name}" (${chosenKey.key_prefix}…): ${reqReason.trim() || "Requesting monthly budget top-up."}`;
      }

      await api.createKeyRequest({
        name: finalName,
        reason: finalReason,
        team_id: finalTeamId,
        monthly_budget_mc: monthlyBudgetMc,
        api_key_id: chosenKeyId,
      });
      setReqName(""); setReqReason(""); setReqTeam(""); setReqBudget(""); setSelectedKeyForTopup("");
      setShowRequestForm(false);
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not submit key request.");
    } finally {
      setSubmittingRequest(false);
    }
  }

  async function handleApproveRequest(id: string) {
    setApprovingId(id);
    try {
      const res = await api.approveKeyRequest(id);
      // The server sends a new key's plaintext only when it kept no recoverable copy: this
      // response is then the only place it ever appears, so show it to the approver once,
      // like a freshly created key, to be handed to the person who asked for it. With key
      // reveal on, `api_key` is null and the requester reveals the key themselves; only
      // the server's message is shown (audit A-008).
      if (res.api_key) {
        setApprovalNotice(null);
        setCreated({
          key: res.api_key,
          metadata: res.key,
          warning:
            res.warning ?? "This key is shown once and cannot be retrieved later. Store it now.",
        });
        setCopied(false);
        // The panel sits at the top of the page and the Approve button at the bottom.
        window.scrollTo({ top: 0, behavior: "smooth" });
      } else if (res.warning) {
        setApprovalNotice(res.warning);
        window.scrollTo({ top: 0, behavior: "smooth" });
      }
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not approve the request.");
    } finally {
      setApprovingId(null);
    }
  }

  async function handleRejectRequest(id: string) {
    setRejectingId(id);
    try {
      await api.rejectKeyRequest(id, rejectReason.trim() || undefined);
      setRejectReason("");
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not reject the request.");
    } finally {
      setRejectingId(null);
    }
  }

  async function handleDelete(key: ApiKey) {
    const confirmed = window.confirm(
      `Permanently delete "${key.name}"? This key is already revoked and will be removed completely from your list.`,
    );
    if (!confirmed) return;

    try {
      await api.deleteKey(key.id);
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not delete the key.");
    }
  }

  async function handleModeChange(key: ApiKey, mode: RoutingMode) {
    setSavingModeFor(key.id);
    try {
      const updated = await api.updateKey(key.id, { default_routing_mode: mode });
      setKeys((current) => current.map((k) => (k.id === key.id ? updated : k)));
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not update the routing default.",
      );
    } finally {
      setSavingModeFor(null);
    }
  }

  function startEditingScope(key: ApiKey) {
    setDraftScope(new Set(key.allowed_models ?? []));
    setEditingScopeFor(key.id);
    setEditingRateFor(null);
  }

  async function saveScope(key: ApiKey) {
    setSavingScope(true);
    try {
      // An empty selection means "all configured providers" - but `allowed_models: []`
      // does not carry that meaning on the wire (see the type's own doc comment), so
      // clearing every chip sends `clear_allowed_models: true` instead of an empty array.
      const updated =
        draftScope.size === 0
          ? await api.updateKey(key.id, { clear_allowed_models: true })
          : await api.updateKey(key.id, { allowed_models: [...draftScope] });
      setKeys((current) => current.map((k) => (k.id === key.id ? updated : k)));
      setEditingScopeFor(null);
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not update the scope.");
    } finally {
      setSavingScope(false);
    }
  }

  function startEditingRate(key: ApiKey) {
    setRateDraft(String(key.rate_limit_per_minute));
    setEditingRateFor(key.id);
    setEditingScopeFor(null);
  }

  async function saveRate(key: ApiKey) {
    const parsed = Number.parseInt(rateDraft, 10);
    if (!Number.isFinite(parsed) || parsed <= 0) {
      setError("Rate limit must be a positive number of requests per minute.");
      return;
    }
    setSavingRate(true);
    try {
      const updated = await api.updateKey(key.id, { rate_limit_per_minute: parsed });
      setKeys((current) => current.map((k) => (k.id === key.id ? updated : k)));
      setEditingRateFor(null);
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not update the rate limit.",
      );
    } finally {
      setSavingRate(false);
    }
  }

  async function copyKey() {
    if (!created) return;
    const success = await copyToClipboard(created.key);
    setCopied(success);
  }

  return (
    <>
      <SectionHeader
        title="API keys"
        description="Use these in place of your provider key. The base URL change is the only other thing your application needs. Every key belongs to one project, chosen when it's created - or none, for a shared credential."
        action={
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={handleExportCsv}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
            >
              Export CSV
            </button>
            <button
              type="button"
              onClick={handleExportJson}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
            >
              Export JSON
            </button>
          </div>
        }
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {/* An approval that handed over no key: the requester reveals it themselves. */}
      {approvalNotice && (
        <Card className="mb-6 flex flex-wrap items-center justify-between gap-3 border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-5">
          <p role="status" className="text-xs font-bold text-[var(--color-positive)]">
            {approvalNotice}
          </p>
          <Button variant="ghost" onClick={() => setApprovalNotice(null)}>
            Done
          </Button>
        </Card>
      )}

      {/* The key is shown once. Everything about this panel says so - unless key reveal
          is on and you are someone who could reveal it again, which `can_reveal` says. */}
      {created && (
        <Card className="mb-6 border-[var(--color-accent-dark)] bg-[var(--color-accent-bg)] p-5">
          <h3 className="text-sm font-medium text-[var(--color-accent)]">
            {created.metadata.can_reveal
              ? "Copy this key now"
              : "Copy this key now - it will not be shown again"}
          </h3>
          <p className="mt-1 text-xs text-[var(--color-muted)]">
            {created.warning}
          </p>

          <div className="mt-4 flex flex-wrap items-center gap-2">
            <code className="tabular flex-1 overflow-x-auto rounded-[var(--radius)] border border-[#3C3324] bg-[#201B14] px-3 py-2 text-xs text-[#F7F1E4]">
              {created.key}
            </code>
            <Button variant="secondary" onClick={copyKey}>
              {copied ? "Copied" : "Copy"}
            </Button>
            <Button variant="ghost" onClick={() => setCreated(null)}>
              Done
            </Button>
          </div>
        </Card>
      )}

      {canManageKeys ? (
        <Card className="mb-6 p-5">
          <form onSubmit={handleCreate} className="grid gap-4 sm:grid-cols-2">
            <Field
              label="Key name"
              id="key-name"
              value={newKeyName}
              onChange={setNewKeyName}
              placeholder="e.g. alice-prod-key"
              hint="A name you will recognise in six months."
              required
            />
            <div>
              <label
                htmlFor="key-team"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Project
              </label>
              <select
                id="key-team"
                value={newKeyTeam}
                onChange={(event) => setNewKeyTeam(event.target.value)}
                className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
              >
                <option value="">Shared / org-wide (no project)</option>
                {teams.map((team) => (
                  <option key={team.id} value={team.id}>
                    {team.name}
                  </option>
                ))}
              </select>
              <p className="mt-1.5 text-xs text-[var(--color-muted)]">
                {teams.length === 0
                  ? "You have no projects yet - this key will be a shared, org-wide credential."
                  : "Fixed for the life of this key. Its spend attributes to this project's budget and chargeback line."}
              </p>
            </div>
            <div>
              <label
                htmlFor="key-assignee"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Assigned to person
              </label>
              <select
                id="key-assignee"
                value={newKeyAssignee}
                onChange={(event) => setNewKeyAssignee(event.target.value)}
                className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
              >
                <option value="">Shared / unassigned (service key)</option>
                {members.map((member) => (
                  <option key={member.user_id} value={member.user_id}>
                    {member.name ? `${member.name} (${member.email})` : member.email}
                  </option>
                ))}
              </select>
              <p className="mt-1.5 text-xs text-[var(--color-muted)]">
                Issue this key to a specific person. Their individual token/dollar allocation is enforced, and requests are attributed to them.
              </p>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <div>
                <label
                  htmlFor="key-rate-limit"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Rate limit
                </label>
                <div className="relative mt-1.5">
                  <input
                    id="key-rate-limit"
                    type="number"
                    min={1}
                    value={newKeyRateLimit}
                    onChange={(event) => setNewKeyRateLimit(event.target.value)}
                    placeholder={`Org default (${defaultRateLimit} req/min)`}
                    className="w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 pr-16 text-sm text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                  />
                  <span className="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-xs font-bold text-[var(--color-muted-light)]">
                    req/min
                  </span>
                </div>
              </div>
              <div>
                <label
                  htmlFor="key-budget"
                  className="block text-sm font-medium text-[var(--color-muted)]"
                >
                  Key budget ($)
                </label>
                <div className="relative mt-1.5">
                  <input
                    id="key-budget"
                    type="text"
                    value={newKeyBudget}
                    onChange={(event) => setNewKeyBudget(event.target.value)}
                    placeholder={defaultBudgetFormatted ? `Org default (${defaultBudgetFormatted}/mo)` : "Optional (e.g. 50)"}
                    className="w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                  />
                </div>
              </div>
            </div>
            <div className="sm:col-span-2">
              <label className="mb-1.5 block text-sm font-semibold text-[var(--color-ink)]">
                Allowed scope &amp; model sub-options
              </label>
              <ProviderModelScopePicker
                selected={newKeyScope}
                onChange={setNewKeyScope}
                configuredProviders={configuredProviders}
                models={allModels}
                disabled={creating}
              />
            </div>
            <div className="sm:col-span-2 flex justify-end">
              <Button
                type="submit"
                disabled={creating || !newKeyName.trim()}
                className="w-full sm:w-auto"
              >
                {creating ? "Creating…" : "Create key"}
              </Button>
            </div>
          </form>
        </Card>
      ) : (
        <Card className="mb-6 p-5">
          <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
            <div>
              <p className="text-xs font-semibold text-[var(--color-ink)]">
                API Key Management & Governance
              </p>
              <p className="text-xs text-[var(--color-muted-light)] mt-0.5">
                Only Organisation Owners and Admins can create and configure API keys.{" "}
                {revealEnabled
                  ? "You can reveal your assigned keys or submit a request for a new key or budget top-up below."
                  : "Submit a request for a new key or budget top-up below. The admin who approves a new key sees it once and passes it to you - keys cannot be revealed later in this organisation."}
              </p>
            </div>
            <Button
              variant="secondary"
              onClick={() => setShowRequestForm((v) => !v)}
              className="text-xs shrink-0"
            >
              {showRequestForm ? "Cancel request" : "Request Key / Top-Up"}
            </Button>
          </div>
          {showRequestForm && (
            <form onSubmit={handleSubmitRequest} className="mt-4 grid gap-4 sm:grid-cols-2 border-t border-[var(--color-line)] pt-4">
              <div className="sm:col-span-2 flex items-center gap-3">
                <label className="text-xs font-medium text-[var(--color-muted)]">Request Type:</label>
                <div className="flex rounded-lg border border-[var(--color-line)] p-0.5 bg-[var(--color-surface2)]">
                  <button
                    type="button"
                    onClick={() => {
                      setRequestType("new");
                      setReqName("");
                    }}
                    className={`px-2.5 py-1 text-xs font-medium rounded-md transition-colors ${
                      requestType === "new"
                        ? "bg-[var(--color-accent)] text-white font-bold"
                        : "text-[var(--color-muted-light)] hover:text-[var(--color-ink)]"
                    }`}
                  >
                    New API Key
                  </button>
                  <button
                    type="button"
                    onClick={() => setRequestType("topup")}
                    className={`px-2.5 py-1 text-xs font-medium rounded-md transition-colors ${
                      requestType === "topup"
                        ? "bg-[var(--color-accent)] text-white font-bold"
                        : "text-[var(--color-muted-light)] hover:text-[var(--color-ink)]"
                    }`}
                  >
                    Budget Top-Up
                  </button>
                </div>
              </div>

              {requestType === "new" ? (
                <>
                  <Field
                    label="Key name"
                    id="req-name"
                    value={reqName}
                    onChange={setReqName}
                    placeholder="e.g. my-coding-agent"
                    required
                  />
                  <div>
                    <label htmlFor="req-team" className="block text-sm font-medium text-[var(--color-muted)]">
                      Project
                    </label>
                    <select
                      id="req-team"
                      value={reqTeam}
                      onChange={(e) => setReqTeam(e.target.value)}
                      className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
                    >
                      <option value="">Org-wide / no project</option>
                      {teams.map((t) => (
                        <option key={t.id} value={t.id}>{t.name}</option>
                      ))}
                    </select>
                  </div>
                </>
              ) : (
                <div className="sm:col-span-2">
                  <label htmlFor="req-topup-key" className="block text-sm font-medium text-[var(--color-muted)]">
                    Select Your Key to Top-Up
                  </label>
                  {myAssignedKeys.length > 0 ? (
                    <select
                      id="req-topup-key"
                      value={selectedKeyForTopup}
                      onChange={(e) => {
                        setSelectedKeyForTopup(e.target.value);
                        const chosen = myAssignedKeys.find((k) => k.id === e.target.value);
                        if (chosen) setReqName(`Top-up: ${chosen.name}`);
                      }}
                      className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)]"
                      required
                    >
                      <option value="">Select your key…</option>
                      {myAssignedKeys.map((k) => (
                        <option key={k.id} value={k.id}>
                          {k.name} ({k.key_prefix}…) — Current budget: {k.monthly_budget_mc ? formatUsd(k.monthly_budget_mc) : "Unlimited"}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <div className="mt-1.5 rounded-[12px] border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs text-[var(--color-muted)]">
                      You do not have any active personal API keys assigned to you yet. Budget top-ups can only be requested for keys assigned to your account. Please switch to{" "}
                      <button
                        type="button"
                        onClick={() => {
                          setRequestType("new");
                          setReqName("");
                        }}
                        className="font-bold text-[var(--color-accent)] underline hover:text-[var(--color-accent-dark)]"
                      >
                        New API Key
                      </button>{" "}
                      above to request a key.
                    </div>
                  )}
                  <p className="mt-1.5 text-xs text-[var(--color-muted-light)]">
                    Members may only request budget top-ups for credentials assigned directly to their account.
                  </p>
                </div>
              )}

              <div className="sm:col-span-2">
                <label htmlFor="req-reason" className="block text-sm font-medium text-[var(--color-muted)]">
                  Reason / justification
                </label>
                <textarea
                  id="req-reason"
                  value={reqReason}
                  onChange={(e) => setReqReason(e.target.value)}
                  rows={2}
                  placeholder={requestType === "topup" ? "e.g. Budget exhausted during evaluation tests; requesting $50 increase." : "What will you use this key for?"}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                />
              </div>

              <div>
                <label htmlFor="req-budget" className="block text-sm font-medium text-[var(--color-muted)]">
                  {requestType === "topup" ? "Top-up amount to add ($)" : "Requested monthly budget ($)"}
                </label>
                <input
                  id="req-budget"
                  type="text"
                  value={reqBudget}
                  onChange={(e) => setReqBudget(e.target.value)}
                  placeholder={requestType === "topup" ? "e.g. 50 (will be added to current budget)" : "Optional (e.g. 50)"}
                  className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                  required={requestType === "topup"}
                />
              </div>

              {requestType === "topup" && chosenTopupKey && (
                <div className="sm:col-span-2 rounded-[12px] border border-[var(--color-line)] bg-[var(--color-surface)] p-3.5 text-xs">
                  <div className="flex items-center justify-between mb-2">
                    <span className="font-semibold text-[var(--color-ink)]">
                      Budget Top-Up Breakdown for &ldquo;{chosenTopupKey.name}&rdquo;
                    </span>
                    <span className="text-[10px] font-mono font-medium text-[var(--color-accent)] bg-[var(--color-accent-bg)] px-2 py-0.5 rounded-full border border-[var(--color-accent-dark)]">
                      Updates Existing Key
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 text-sm font-mono">
                    <div className="flex items-center gap-1.5">
                      <span className="text-xs text-[var(--color-muted)] font-sans">Current Budget:</span>
                      <span className="font-bold text-[var(--color-ink)]">{formatUsd(chosenTopupKey.monthly_budget_mc ?? 0)}</span>
                    </div>
                    <span className="text-[var(--color-accent)] font-bold text-base">+</span>
                    <div className="flex items-center gap-1.5">
                      <span className="text-xs text-[var(--color-muted)] font-sans">Top-Up:</span>
                      <span className="font-bold text-[var(--color-accent)]">{topupAmountMc > 0 ? `+${formatUsd(topupAmountMc)}` : "$0.00"}</span>
                    </div>
                    <span className="text-[var(--color-muted)] font-bold text-base">=</span>
                    <div className="flex items-center gap-1.5">
                      <span className="text-xs text-[var(--color-muted)] font-sans">New Total:</span>
                      <span className="font-bold text-[var(--color-ink)] underline">{formatUsd((chosenTopupKey.monthly_budget_mc ?? 0) + topupAmountMc)}/mo</span>
                    </div>
                  </div>
                  <p className="mt-2 text-[11px] text-[var(--color-muted-light)] font-sans">
                    When approved by an administrator, the top-up is applied directly to this existing key&apos;s budget without issuing a new credential.
                  </p>
                </div>
              )}

              <div className="sm:col-span-2 flex justify-end">
                <Button
                  type="submit"
                  disabled={
                    submittingRequest ||
                    (requestType === "new"
                      ? !reqName.trim()
                      : !selectedKeyForTopup || myAssignedKeys.length === 0 || topupAmountMc <= 0)
                  }
                >
                  {submittingRequest ? "Submitting…" : requestType === "topup" ? "Submit top-up request" : "Submit key request"}
                </Button>
              </div>
            </form>
          )}
        </Card>
      )}

      {canWrite && !loading && !revealEnabled && (
        <p className="mb-3 text-xs leading-relaxed text-[var(--color-muted-on-desk)]">
          Key reveal is off: each key is shown once, when it is created, and nobody can retrieve
          it later - a lost key is revoked and replaced.{" "}
          <Link
            href="/settings#key-reveal"
            className="font-bold text-[var(--color-accent)] hover:underline"
          >
            Change in Settings
          </Link>
        </p>
      )}

      <Card>
        {loading ? (
          <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
            Loading…
          </p>
        ) : visibleKeys.length === 0 ? (
          <EmptyState
            title={canWrite ? "No API keys yet" : "No API keys assigned to you yet"}
            description={
              canWrite
                ? "Create one above to start sending requests through the gateway."
                : "Ask an organization admin to assign an API key to your account, or submit a request above."
            }
          />
        ) : (
          <TableShell tableClassName="text-xs">
            <thead>
              <tr>
                <Th compact>Name</Th>
                <Th compact>Key</Th>
                <Th compact>Project</Th>
                <Th compact>Assigned to</Th>
                <Th compact>Allowed Scope</Th>
                <Th compact>Rate limit</Th>
                <Th compact>Budget</Th>
                <Th compact>Routing mode</Th>
                <Th compact>Last used</Th>
                <Th compact align="right">&nbsp;</Th>
              </tr>
            </thead>
            <tbody>
              {visibleKeys.map((key) => {
                const revoked = key.revoked_at !== null;
                const isEditingScope = editingScopeFor === key.id;
                const isEditingRate = editingRateFor === key.id;
                const project = projectName(key.team_id);
                const assignee = key.assigned_to_user_id
                  ? memberMap.get(key.assigned_to_user_id)
                  : null;
                const keyApprovedTopups = keyRequests.filter(
                  (r) => r.api_key_id === key.id && r.status === "approved"
                );
                const totalApprovedTopupMc = keyApprovedTopups.reduce(
                  (sum, r) => sum + (r.monthly_budget_mc ?? 0),
                  0
                );
                const keyPendingTopup = keyRequests.find(
                  (r) => r.api_key_id === key.id && r.status === "pending"
                );
                return (
                  <Fragment key={key.id}>
                  <tr className={revoked ? "opacity-50" : undefined}>
                    <Td compact>
                      <div className="flex items-center gap-1.5 max-w-[120px]">
                        <span className="text-[var(--color-ink)] font-bold truncate" title={key.name}>
                          {key.name}
                        </span>
                        {revoked && (
                          <span className="shrink-0">
                            <Badge tone="danger">revoked</Badge>
                          </span>
                        )}
                      </div>
                    </Td>
                    <Td compact mono>
                      {revealedKey?.id === key.id ? (
                        <div className="flex items-center gap-1.5 flex-wrap">
                          <code className="text-xs font-mono font-bold text-[var(--color-ink)] bg-[var(--color-surface2)] px-1.5 py-0.5 rounded border border-[var(--color-line)] max-w-[160px] truncate" title={revealedKey.key}>
                            {revealedKey.key}
                          </code>
                          <button
                            type="button"
                            onClick={copyRevealedKey}
                            className="text-xs font-bold text-[var(--color-accent)] hover:underline cursor-pointer"
                          >
                            {revealCopied ? "Copied!" : "Copy"}
                          </button>
                          <button
                            type="button"
                            onClick={() => { setRevealedKey(null); setRevealCopied(false); }}
                            className="text-xs text-[var(--color-muted-light)] hover:text-[var(--color-ink)] cursor-pointer"
                            title="Hide"
                          >
                            <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                              <line x1="18" y1="6" x2="6" y2="18" />
                              <line x1="6" y1="6" x2="18" y2="18" />
                            </svg>
                          </button>
                        </div>
                      ) : (
                        <div className="flex items-center gap-1.5 whitespace-nowrap">
                          <span className="text-[var(--color-muted)] font-mono text-[11px]">{key.key_prefix}…</span>
                          {key.can_reveal && (
                            <button
                              type="button"
                              disabled={revealing === key.id}
                              onClick={() => handleReveal(key)}
                              title="Reveal full key"
                              className="inline-flex items-center gap-0.5 text-[10px] font-bold text-[var(--color-accent)] hover:underline disabled:opacity-50 cursor-pointer"
                            >
                              <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                                <path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" />
                                <circle cx="12" cy="12" r="3" />
                              </svg>
                              {revealing === key.id ? "…" : "Reveal"}
                            </button>
                          )}
                        </div>
                      )}
                    </Td>
                    <Td compact>
                      {project ? (
                        <Badge tone="accent" size="sm" className="truncate max-w-[95px] inline-block">
                          {project}
                        </Badge>
                      ) : (
                        <span className="text-[10px] font-medium text-[var(--color-muted-light)] whitespace-nowrap">
                          Shared
                        </span>
                      )}
                    </Td>
                    <Td compact>
                      {assignee ? (
                        <div className="flex flex-col max-w-[105px]">
                          <span className="truncate text-xs font-semibold text-[var(--color-ink)]" title={assignee.name ?? assignee.email}>
                            {assignee.name ?? assignee.email}
                          </span>
                          {assignee.name && (
                            <span className="truncate text-[10px] font-mono text-[var(--color-muted-light)]" title={assignee.email}>
                              {assignee.email}
                            </span>
                          )}
                        </div>
                      ) : (
                        <span className="text-[10px] font-medium text-[var(--color-muted-light)] whitespace-nowrap">
                          Shared
                        </span>
                      )}
                    </Td>
                    <Td compact>
                      <div className="flex flex-wrap items-center gap-1 max-w-[180px]">
                        {(() => {
                          const scopes = parseScope(key.allowed_models);
                          if (scopes.length === 0) {
                            return (
                              <Badge tone="neutral" size="sm">
                                All configured
                              </Badge>
                            );
                          }
                          return scopes.map((s) => (
                            <span
                              key={s.provider}
                              title={s.isAll ? `All ${s.provider} models permitted` : s.models.join(", ")}
                              className="inline-flex items-center gap-1"
                            >
                              <Badge tone={s.isAll ? "accent" : "warm"} size="sm">
                                {s.provider}: {s.isAll ? "all" : `${s.models.length} model${s.models.length === 1 ? "" : "s"}`}
                              </Badge>
                            </span>
                          ));
                        })()}
                        {!revoked && canManageKeys && (
                          <button
                            type="button"
                            onClick={() =>
                              isEditingScope
                                ? setEditingScopeFor(null)
                                : startEditingScope(key)
                            }
                            className="text-[11px] font-bold text-[var(--color-accent)] hover:underline cursor-pointer ml-0.5"
                          >
                            {isEditingScope ? "Cancel" : "Edit"}
                          </button>
                        )}
                      </div>
                    </Td>
                    <Td compact>
                      <div className="flex items-center gap-1 whitespace-nowrap">
                        <span className="tabular font-mono text-xs">
                          {key.rate_limit_per_minute}/min
                        </span>
                        {!revoked && canManageKeys && (
                          <button
                            type="button"
                            onClick={() =>
                              isEditingRate ? setEditingRateFor(null) : startEditingRate(key)
                            }
                            className="text-[10px] font-bold text-[var(--color-accent)] hover:underline"
                          >
                            {isEditingRate ? "Cancel" : "Edit"}
                          </button>
                        )}
                      </div>
                    </Td>
                    <Td compact mono>
                      <div className="flex flex-col max-w-[115px]">
                        <div className="flex items-center gap-1">
                          <span className="font-semibold text-xs text-[var(--color-ink)] whitespace-nowrap">
                            {key.monthly_budget_mc === null ? "Unlimited" : formatUsd(key.monthly_budget_mc)}
                          </span>
                          {!revoked && canManageKeys && (
                            <button
                              type="button"
                              onClick={() => {
                                setTopupKeyId(topupKeyId === key.id ? null : key.id);
                                setTopupAmount("");
                              }}
                              className="text-[9px] font-bold text-[var(--color-accent)] hover:underline cursor-pointer shrink-0"
                              title="Top up budget on this existing key without generating a new key"
                            >
                              {topupKeyId === key.id ? "Cancel" : "+ Top-up"}
                            </button>
                          )}
                        </div>
                        {totalApprovedTopupMc > 0 && (
                          <span
                            className="text-[9px] text-[var(--color-accent)] font-sans font-medium leading-tight truncate"
                            title={`Original: ${formatUsd(Math.max(0, (key.monthly_budget_mc ?? 0) - totalApprovedTopupMc))} + Approved Top-up: ${formatUsd(totalApprovedTopupMc)}`}
                          >
                            +{formatUsd(totalApprovedTopupMc)} top-up
                          </span>
                        )}
                        {keyPendingTopup?.monthly_budget_mc && (
                          <span className="text-[9px] text-yellow-600 dark:text-yellow-400 font-sans leading-tight truncate">
                            +{formatUsd(keyPendingTopup.monthly_budget_mc)} pending
                          </span>
                        )}
                      </div>
                    </Td>
                    <Td compact>
                      <select
                        value={key.default_routing_mode ?? ""}
                        disabled={revoked || !canManageKeys || savingModeFor === key.id}
                        onChange={(event) =>
                          handleModeChange(key, event.target.value as RoutingMode)
                        }
                        className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-1.5 py-0.5 text-[11px] text-[var(--color-ink)] disabled:opacity-50 max-w-[95px]"
                      >
                        <option value="" disabled>
                          Inherit
                        </option>
                        {ROUTING_MODES.map((mode) => (
                          <option key={mode} value={mode}>
                            {ROUTING_MODE_LABEL[mode]}
                          </option>
                        ))}
                      </select>
                    </Td>
                    <Td compact muted className="whitespace-nowrap text-[11px]">{formatRelative(key.last_used_at)}</Td>
                    <Td compact align="right">
                      <div className="flex items-center justify-end gap-2">
                        {canManageKeys && (
                          !revoked ? (
                            <button
                              type="button"
                              onClick={() => handleRevoke(key)}
                              className="text-xs text-[var(--color-muted-light)] transition-colors hover:text-[var(--color-red)] cursor-pointer"
                            >
                              Revoke
                            </button>
                          ) : (
                            <button
                              type="button"
                              onClick={() => handleDelete(key)}
                              className="text-xs font-medium text-[var(--color-red)] transition-colors hover:underline cursor-pointer"
                            >
                              Delete
                            </button>
                          )
                        )}
                      </div>
                    </Td>
                  </tr>
                  {topupKeyId === key.id && (
                    <tr className="bg-[var(--color-surface2)]/80">
                      <td colSpan={10} className="px-4 py-3 border-b border-[var(--color-line)]">
                        <div className="flex items-center gap-3 flex-wrap">
                          <span className="text-xs font-bold text-[var(--color-ink)]">
                            Top-Up Budget for &ldquo;{key.name}&rdquo;:
                          </span>
                          <span className="text-xs text-[var(--color-muted)]">
                            Current: {key.monthly_budget_mc !== null ? formatUsd(key.monthly_budget_mc) : "$0.00"}/mo
                          </span>
                          <div className="flex items-center gap-1.5">
                            <span className="text-xs font-bold text-[var(--color-accent)]">+ $</span>
                            <input
                              type="number"
                              min="1"
                              step="1"
                              placeholder="50"
                              value={topupAmount}
                              onChange={(e) => setTopupAmount(e.target.value)}
                              className="w-24 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-2 py-1 text-xs font-mono font-bold text-[var(--color-ink)]"
                            />
                            {topupAmount && Number(topupAmount) > 0 && (
                              <span className="text-xs font-mono text-[var(--color-muted)]">
                                &rarr; New: {formatUsd((key.monthly_budget_mc ?? 0) + Number(topupAmount) * 1_000_000)}/mo
                              </span>
                            )}
                          </div>
                          <Button
                            variant="secondary"
                            disabled={savingTopup || !topupAmount || Number(topupAmount) <= 0}
                            onClick={() => handleTopupSave(key)}
                            className="text-xs"
                          >
                            {savingTopup ? "Applying…" : "Apply Top-Up"}
                          </Button>
                          <button
                            type="button"
                            onClick={() => setTopupKeyId(null)}
                            className="text-xs text-[var(--color-muted-light)] hover:text-[var(--color-ink)] cursor-pointer"
                          >
                            Cancel
                          </button>
                        </div>
                      </td>
                    </tr>
                  )}
                  {isEditingRate && (
                    <tr>
                      <td
                        colSpan={10}
                        className="border-b border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-4"
                      >
                        <div className="flex flex-wrap items-end gap-3">
                          <div>
                            <label
                              htmlFor={`rate-${key.id}`}
                              className="mb-1 block text-xs font-bold text-[var(--color-ink)]"
                            >
                              Rate limit for &ldquo;{key.name}&rdquo;
                            </label>
                            <div className="relative">
                              <input
                                id={`rate-${key.id}`}
                                type="number"
                                min={1}
                                value={rateDraft}
                                onChange={(event) => setRateDraft(event.target.value)}
                                disabled={savingRate}
                                className="w-40 rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface)] px-3 py-2 pr-16 text-sm text-[var(--color-ink)]"
                              />
                              <span className="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-xs font-bold text-[var(--color-muted-light)]">
                                req/min
                              </span>
                            </div>
                          </div>
                          <Button
                            variant="secondary"
                            disabled={savingRate}
                            onClick={() => setEditingRateFor(null)}
                          >
                            Cancel
                          </Button>
                          <Button disabled={savingRate} onClick={() => saveRate(key)}>
                            {savingRate ? "Saving…" : "Save rate limit"}
                          </Button>
                        </div>
                      </td>
                    </tr>
                  )}
                  {isEditingScope && (
                    <tr>
                      <td
                        colSpan={10}
                        className="border-b border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-4"
                      >
                        <div className="space-y-3">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div>
                              <p className="text-xs font-bold text-[var(--color-ink)]">
                                Allowed scope for &ldquo;{key.name}&rdquo; ({key.key_prefix}&hellip;)
                              </p>
                              <p className="text-[11px] text-[var(--color-muted)]">
                                Add or subtract allowed providers and models for this key at any time.
                              </p>
                            </div>
                            <div className="flex gap-2">
                              <Button
                                variant="secondary"
                                disabled={savingScope}
                                onClick={() => setEditingScopeFor(null)}
                              >
                                Cancel
                              </Button>
                              <Button disabled={savingScope} onClick={() => saveScope(key)}>
                                {savingScope ? "Saving…" : "Save scope"}
                              </Button>
                            </div>
                          </div>
                          <ProviderModelScopePicker
                            selected={draftScope}
                            onChange={setDraftScope}
                            configuredProviders={configuredProviders}
                            models={allModels}
                            disabled={savingScope}
                            onSave={() => saveScope(key)}
                            isSaving={savingScope}
                          />
                        </div>
                      </td>
                    </tr>
                  )}
                  </Fragment>
                );
              })}
            </tbody>
          </TableShell>
        )}
      </Card>

      {/* ---- Reveal Key Modal ----------------------------------------- */}
      {revealedKey && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm">
          <Card className="w-full max-w-md p-6 border-[var(--color-accent-dark)] bg-[var(--color-accent-bg)]">
            <h3 className="text-sm font-semibold text-[var(--color-accent)] mb-1">Your API Key</h3>
            <p className="text-xs text-[var(--color-muted)] mb-4">
              Copy it now — closing this panel does not delete the key, but the full value will not be shown in this session again without another reveal. This reveal has been recorded in the audit log.
            </p>
            <div className="flex items-center gap-2">
              <code className="tabular flex-1 overflow-x-auto rounded-[var(--radius)] border border-[#3C3324] bg-[#201B14] px-3 py-2 text-xs text-[#F7F1E4] break-all">
                {revealedKey.key}
              </code>
            </div>
            <div className="mt-4 flex gap-2 justify-end">
              <Button variant="secondary" onClick={copyRevealedKey}>
                {revealCopied ? (
                  <span className="inline-flex items-center gap-1">
                    <svg className="w-3 h-3 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                    Copied
                  </span>
                ) : (
                  "Copy"
                )}
              </Button>
              <Button variant="ghost" onClick={() => { setRevealedKey(null); setRevealCopied(false); }}>
                Done
              </Button>
            </div>
          </Card>
        </div>
      )}

      {/* ---- Key Requests panel --------------------------------------- */}
      {keyRequests.length > 0 && (
        <Card className="mt-6">
          <div className="border-b border-[var(--color-line)] px-5 py-3">
            <h2 className="text-sm font-semibold text-[var(--color-ink)]">Key Requests</h2>
            <p className="text-xs text-[var(--color-muted)]">Pending and recent requests from team members.</p>
          </div>
          <div className="divide-y divide-[var(--color-line)]">
            {keyRequests.map((req) => {
              const targetKey = keys.find((k) => k.id === req.api_key_id);
              const isTopup = Boolean(req.api_key_id);
              const currentKeyBudgetMc = targetKey?.monthly_budget_mc ?? 0;
              const topupAmountMc = req.monthly_budget_mc ?? 0;
              const resultingBudgetMc = currentKeyBudgetMc + topupAmountMc;

              return (
                <div key={req.id} className="px-5 py-4 flex flex-col gap-1 sm:flex-row sm:items-start sm:gap-4">
                  <div className="flex-1">
                    <div className="flex items-center gap-2 flex-wrap">
                      {isTopup && (
                        <Badge tone="accent" size="sm">Top-Up Request</Badge>
                      )}
                      <span className="font-semibold text-sm text-[var(--color-ink)]">
                        {targetKey ? targetKey.name : req.name}
                      </span>
                      {targetKey && (
                        <span className="text-xs font-mono text-[var(--color-muted-light)]">
                          ({targetKey.key_prefix}…)
                        </span>
                      )}
                      <span className={`rounded-full px-2 py-0.5 text-[10px] font-bold uppercase ${
                        req.status === "pending" ? "bg-yellow-500/20 text-yellow-400"
                        : req.status === "approved" ? "bg-green-500/20 text-green-400"
                        : "bg-red-500/20 text-red-400"
                      }`}>{req.status}</span>
                    </div>
                    {req.requester_email && (
                      <p className="text-xs text-[var(--color-muted)]">From: {req.requester_email}</p>
                    )}
                    {req.reason && (
                      <p className="text-xs text-[var(--color-muted)] mt-0.5">{req.reason}</p>
                    )}
                    {req.monthly_budget_mc !== null && (
                      isTopup ? (
                        <div className="mt-1 flex flex-wrap items-center gap-2 text-xs font-mono text-[var(--color-ink)]">
                          <span className="font-bold text-[var(--color-accent)]">
                            +{formatUsd(topupAmountMc)} top-up
                          </span>
                          {targetKey && (
                            <span className="text-[var(--color-muted)] font-sans">
                              (Current: {targetKey.monthly_budget_mc !== null ? formatUsd(targetKey.monthly_budget_mc) : "$0.00"} &rarr; New Total: <strong className="text-[var(--color-ink)] font-mono">{formatUsd(resultingBudgetMc)}/mo</strong>)
                            </span>
                          )}
                        </div>
                      ) : (
                        <p className="text-xs text-[var(--color-muted-light)] mt-0.5">Budget: ${(req.monthly_budget_mc / 1_000_000).toFixed(2)}/mo</p>
                      )
                    )}
                    {req.rejection_reason && (
                      <p className="text-xs text-red-400 mt-0.5">Rejected: {req.rejection_reason}</p>
                    )}
                  </div>
                  {canManageKeys && req.status === "pending" && (
                    <div className="flex items-center gap-2 flex-wrap">
                      <Button
                        variant="secondary"
                        disabled={approvingId === req.id}
                        onClick={() => handleApproveRequest(req.id)}
                        className="text-xs"
                      >
                        {approvingId === req.id ? "Approving…" : isTopup ? "Approve Top-Up" : "Approve"}
                      </Button>
                      <div className="flex items-center gap-1">
                        <input
                          type="text"
                          value={rejectingId === req.id ? rejectReason : ""}
                          placeholder="Reason (optional)"
                          onFocus={() => setRejectingId(req.id)}
                          onChange={(e) => setRejectReason(e.target.value)}
                          className="w-36 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-1 text-xs text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                        />
                        <button
                          type="button"
                          disabled={rejectingId !== req.id}
                          onClick={() => handleRejectRequest(req.id)}
                          className="text-xs font-bold text-[var(--color-red)] hover:underline disabled:opacity-40"
                        >
                          Reject
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </Card>
      )}
    </>
  );
}
