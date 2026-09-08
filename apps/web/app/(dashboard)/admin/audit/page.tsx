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
 * Every mutating action across every organisation, with the actor and what changed —
 * the operator view. `GET /api/admin/audit` with no `org_id` is genuinely cross-org; the
 * filter below narrows it, same idea as the Request Logs page's own project filter.
 */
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
            className="rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-xs font-bold text-[var(--color-ink)]"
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
                  <Th>When</Th>
                  <Th>Tenant</Th>
                  <Th>Action</Th>
                  <Th>Resource</Th>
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
