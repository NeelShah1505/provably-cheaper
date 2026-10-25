"use client";

import { useEffect, useState } from "react";
import { api, ApiError, type AdminOrgSummary, type AuditEntry } from "@/lib/api";
import {
  Card,
  EmptyState,
  ErrorState,
  SectionHeader,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { formatTimestamp } from "@/lib/format";

/**
 * Every mutating action across every organisation, with the actor and what changed -
 * the operator view. `GET /api/admin/audit` with no `org_id` is genuinely cross-org; the
 * filter below narrows it, same idea as the Request Logs page's own project filter.
 */
function renderAuditDetails(entry: AuditEntry) {
  if (!entry.metadata || Object.keys(entry.metadata).length === 0) {
    return <span className="text-[var(--color-muted-light)]">-</span>;
  }
  const m = entry.metadata;
  if (entry.action === "team.created" && m.name) {
    return (
      <span>
        Project: <strong className="font-semibold text-[var(--color-ink)]">{String(m.name)}</strong>
      </span>
    );
  }
  if (entry.action === "member.invited" && m.email) {
    return (
      <span>
        Invited: <strong className="font-semibold text-[var(--color-ink)]">{String(m.email)}</strong>{" "}
        ({String(m.role || "member")})
      </span>
    );
  }
  if (entry.action === "api_key.created" && (m.name || m.prefix)) {
    return (
      <span>
        Key: <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || m.prefix)}</strong>
      </span>
    );
  }
  if (entry.action.startsWith("budget.") && m.scope) {
    return <span>Scope: {String(m.scope)}</span>;
  }
  if (entry.action.startsWith("byok.") && m.provider) {
    return (
      <span>
        Provider: <strong className="font-semibold text-[var(--color-ink)]">{String(m.provider)}</strong>
      </span>
    );
  }
  return <span className="font-mono text-xs text-[var(--color-muted)]">{JSON.stringify(m)}</span>;
}

export default function AdminAuditPage() {
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [orgs, setOrgs] = useState<AdminOrgSummary[]>([]);
  const [orgId, setOrgId] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.admin
      .listOrgs()
      .then((response) => setOrgs(response.organizations))
      .catch(() => setOrgs([]));
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    api.admin
      .auditLog(orgId || undefined, 200)
      .then((response) => {
        if (cancelled) return;
        setEntries(response.entries);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setError(
          caught instanceof ApiError ? caught.message : "Could not load the audit trail.",
        );
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [orgId]);

  const orgName = (id: string) => orgs.find((o) => o.id === id)?.name ?? id.slice(0, 8);

  return (
    <>
      <SectionHeader
        eyebrow="Admin"
        title="Audit trail"
        description="Every mutating action across every organisation, before/after detail. Operator view."
        action={
          <select
            value={orgId}
            onChange={(event) => setOrgId(event.target.value)}
            className="rounded-[12px] border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 text-xs font-bold text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
          >
            <option value="">All tenants</option>
            {orgs.map((org) => (
              <option key={org.id} value={org.id}>
                {org.name}
              </option>
            ))}
          </select>
        }
      />

      {error ? (
        <ErrorState message={error} />
      ) : (
        <Card>
          {loading ? (
            <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
              Loading…
            </p>
          ) : entries.length === 0 ? (
            <EmptyState
              title="No audit entries"
              description="Nothing has been recorded yet for this scope."
            />
          ) : (
            <TableShell>
              <thead>
                <tr>
                  <Th>When (IST)</Th>
                  <Th>Tenant</Th>
                  <Th>Action</Th>
                  <Th>Resource</Th>
                  <Th>Details</Th>
                  <Th>Actor</Th>
                </tr>
              </thead>
              <tbody>
                {entries.map((entry) => (
                  <tr key={entry.id}>
                    <Td muted mono>{formatTimestamp(entry.created_at)}</Td>
                    <Td>{orgName(entry.org_id)}</Td>
                    <Td mono>{entry.action}</Td>
                    <Td muted mono>
                      {entry.resource_type}
                      {entry.resource_id ? ` #${entry.resource_id.slice(0, 8)}` : ""}
                    </Td>
                    <Td>{renderAuditDetails(entry)}</Td>
                    <Td muted mono>{entry.user_id ? entry.user_id.slice(0, 8) : "System"}</Td>
                  </tr>
                ))}
              </tbody>
            </TableShell>
          )}
        </Card>
      )}
    </>
  );
}
