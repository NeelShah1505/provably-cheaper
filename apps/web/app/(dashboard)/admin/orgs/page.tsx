"use client";

import { useRouter } from "next/navigation";
import { useEffect, useMemo, useState } from "react";
import { api, ApiError, type AdminOrgSummary } from "@/lib/api";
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
import { formatCount, formatRelative, formatUsd } from "@/lib/format";

const PLANS = ["free", "pro", "team", "enterprise"] as const;

/**
 * Every tenant on the platform - staff only. Aegis's own org-scoped session never reaches
 * this data for any org but its own; this is the deliberate exception, the same trust
 * boundary the cross-org audit trail already sits behind.
 */
export default function AdminOrgsPage() {
  const router = useRouter();
  const [orgs, setOrgs] = useState<AdminOrgSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [name, setName] = useState("");
  const [plan, setPlan] = useState<string>("free");
  const [ownerEmail, setOwnerEmail] = useState("");
  const [creating, setCreating] = useState(false);
  const [inviteUrl, setInviteUrl] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  async function load() {
    try {
      const response = await api.admin.listOrgs();
      setOrgs(response.organizations);
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not load tenants.",
      );
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    void load();
  }, []);

  const platformTotals = useMemo(
    () =>
      orgs.reduce(
        (accumulator, org) => ({
          spend: accumulator.spend + org.month_to_date_spend_mc,
          requests: accumulator.requests + org.month_to_date_requests,
          paying: accumulator.paying + (org.plan === "free" ? 0 : 1),
        }),
        { spend: 0, requests: 0, paying: 0 },
      ),
    [orgs],
  );

  async function handleCreate(event: React.FormEvent) {
    event.preventDefault();
    if (!name.trim()) return;

    setCreating(true);
    setError(null);
    setInviteUrl(null);
    try {
      const result = await api.admin.createOrg({
        name: name.trim(),
        plan,
        owner_email: ownerEmail.trim() || undefined,
      });
      setName("");
      setOwnerEmail("");
      setPlan("free");
      if (result.invite_url) setInviteUrl(result.invite_url);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not create the tenant.",
      );
    } finally {
      setCreating(false);
    }
  }

  return (
    <>
      <SectionHeader
        eyebrow="Admin"
        title="Tenants"
        description="Every organisation on the platform. Create one, hand-provision a plan, or open a tenant to see and edit its settings, budgets, and policies as staff."
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {!loading && orgs.length > 0 && (
        <div className="mb-8 grid gap-4 sm:grid-cols-3">
          <Stat label="Tenants" value={formatCount(orgs.length)} />
          <Stat
            label="On a paid plan"
            value={formatCount(platformTotals.paying)}
            sublabel={`of ${formatCount(orgs.length)} total`}
          />
          <Stat
            label="MTD spend, platform-wide"
            value={formatUsd(platformTotals.spend)}
            sublabel={`${formatCount(platformTotals.requests)} requests`}
            accent
          />
        </div>
      )}

      {inviteUrl && (
        <div className="mb-6 rounded-2xl border border-[var(--color-accent)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_var(--shadow-color)]">
          <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0 flex-1">
              <div className="mb-1 text-xs font-bold uppercase tracking-wider text-[var(--color-accent)]">
                Owner invite link
              </div>
              <p className="select-all truncate rounded-lg border border-[var(--color-desk-line)] bg-[var(--color-surface2)] px-3 py-1.5 font-mono text-xs text-[var(--color-ink)]">
                {inviteUrl}
              </p>
            </div>
            <button
              type="button"
              onClick={() => {
                void navigator.clipboard.writeText(inviteUrl);
                setCopied(true);
                setTimeout(() => setCopied(false), 2000);
              }}
              className="shrink-0 rounded-xl bg-[var(--color-accent)] px-4 py-2 text-xs font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent-dark)]"
            >
              {copied ? "Copied!" : "Copy link"}
            </button>
          </div>
        </div>
      )}

      <Card className="mb-8 p-5">
        <h3 className="mb-4 text-sm font-bold text-[var(--color-ink)]">Create a tenant</h3>
        <form
          onSubmit={handleCreate}
          className="grid gap-4 sm:grid-cols-[1fr_1fr_1fr_auto] sm:items-end"
        >
          <Field
            label="Name"
            id="org-name"
            value={name}
            onChange={setName}
            required
            placeholder="e.g. Acme Corp"
          />
          <div>
            <label
              htmlFor="org-plan"
              className="block text-sm font-medium text-[var(--color-muted)]"
            >
              Plan
            </label>
            <select
              id="org-plan"
              value={plan}
              onChange={(event) => setPlan(event.target.value)}
              className="mt-1.5 w-full rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-sm capitalize text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
            >
              {PLANS.map((p) => (
                <option key={p} value={p} className="capitalize">
                  {p}
                </option>
              ))}
            </select>
          </div>
          <Field
            label="Owner email"
            id="org-owner-email"
            type="email"
            value={ownerEmail}
            onChange={setOwnerEmail}
            placeholder="Optional - invites them as owner"
          />
          <Button type="submit" disabled={creating || !name.trim()}>
            {creating ? "Creating…" : "Create tenant"}
          </Button>
        </form>
      </Card>

      {loading ? (
        <Card className="p-10 text-center text-xs font-bold text-[var(--color-muted-light)]">
          Loading…
        </Card>
      ) : orgs.length === 0 ? (
        <EmptyState
          title="No tenants yet"
          description="Every organisation that signs up, or that you provision above, appears here."
        />
      ) : (
        <TableShell>
          <thead>
            <tr>
              <Th>Tenant</Th>
              <Th>Plan</Th>
              <Th align="right">MTD spend</Th>
              <Th align="right">MTD requests</Th>
              <Th>Created</Th>
              <Th align="right">
                <span className="sr-only">Actions</span>
              </Th>
            </tr>
          </thead>
          <tbody>
            {orgs.map((org) => (
              <tr key={org.id}>
                <Td>
                  <div className="font-bold text-[var(--color-ink)]">{org.name}</div>
                  <div className="text-[11px] text-[var(--color-muted-light)]">{org.slug}</div>
                </Td>
                <Td>
                  <Badge tone={org.plan === "free" ? "neutral" : "accent"} size="sm">
                    {org.plan}
                  </Badge>
                </Td>
                <Td align="right" mono>
                  {formatUsd(org.month_to_date_spend_mc)}
                </Td>
                <Td align="right" mono>
                  {org.month_to_date_requests.toLocaleString()}
                </Td>
                <Td muted>{formatRelative(org.created_at)}</Td>
                <Td align="right">
                  <Button
                    variant="secondary"
                    onClick={() => router.push(`/admin/orgs/${org.id}`)}
                  >
                    Manage
                  </Button>
                </Td>
              </tr>
            ))}
          </tbody>
        </TableShell>
      )}
    </>
  );
}
