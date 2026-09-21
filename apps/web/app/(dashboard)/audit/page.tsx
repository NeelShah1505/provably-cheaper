"use client";

import { useEffect, useState } from "react";
import { api, ApiError, type AuditEntry } from "@/lib/api";
import {
  Card,
  EmptyState,
  ErrorState,
  SectionHeader,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
} from "@/components/ui";
import { formatTimestamp } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";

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
  if (entry.action === "team.member_added") {
    return (
      <span>
        Added user to project ({String(m.project_role || "member")})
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
  if (entry.action === "member.removed") {
    return <span className="text-[var(--color-ink)]">Member removed from organization</span>;
  }
  if (entry.action === "member.role_updated" && m.role) {
    return (
      <span>
        Role changed to: <strong className="font-semibold text-[var(--color-ink)]">{String(m.role)}</strong>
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
  if (entry.action === "api_key.revoked") {
    return <span className="text-[var(--color-ink)]">API key revoked</span>;
  }
  if (entry.action.startsWith("budget.") && (m.scope || m.limit_mc)) {
    return <span>Scope: {String(m.scope || "org")}</span>;
  }
  if (entry.action.startsWith("policy.") && m.name) {
    return <span>Policy: {String(m.name)}</span>;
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

export default function OrganizationAuditPage() {
  const { planFeatures } = useAuth();
  const hasEnterprise = planFeatures.enterprise === true;

  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");

  useEffect(() => {
    if (!hasEnterprise) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    api
      .auditLog(200, 0)
      .then((response) => {
        if (cancelled) return;
        setEntries(response.entries);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setError(
          caught instanceof ApiError ? caught.message : "Could not load the audit logs.",
        );
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [hasEnterprise]);

  const filteredEntries = filter
    ? entries.filter(
        (e) =>
          e.action.toLowerCase().includes(filter.toLowerCase()) ||
          e.resource_type.toLowerCase().includes(filter.toLowerCase()) ||
          JSON.stringify(e.metadata ?? {}).toLowerCase().includes(filter.toLowerCase()),
      )
    : entries;

  if (!hasEnterprise) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Audit Logs"
          description="Immutable record of every server-side administrative action performed in this organization with timestamps in Indian Standard Time (IST)."
        />
        <UpgradeRequired feature="Audit Logs" requiredPlan="Enterprise" />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        eyebrow="Governance"
        title="Audit Logs"
        description="Immutable record of every server-side administrative action performed in this organization with timestamps in Indian Standard Time (IST)."
        action={
          <div className="flex items-center gap-3">
            <input
              type="text"
              placeholder="Filter actions or resources…"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              className="rounded-[12px] border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs text-[var(--color-ink)] placeholder-[var(--color-muted-light)] focus:border-[var(--color-accent)] focus:outline-none"
            />
            <a
              href={api.auditLogExportUrl()}
              className="rounded-[12px] border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-semibold text-[var(--color-ink)] transition-colors hover:bg-[var(--color-surface2)]"
            >
              Export JSONL
            </a>
          </div>
        }
      />

      {error ? (
        <ErrorState message={error} />
      ) : (
        <Card>
          {loading ? (
            <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
              Loading audit logs…
            </p>
          ) : filteredEntries.length === 0 ? (
            <EmptyState
              title="No audit entries found"
              description={
                filter
                  ? "No audit events match your filter criteria."
                  : "Every administrative change (members added, projects created, keys issued) will appear here."
              }
            />
          ) : (
            <TableShell>
              <thead>
                <tr>
                  <Th>When (IST)</Th>
                  <Th>Action</Th>
                  <Th>Resource</Th>
                  <Th>Details</Th>
                  <Th>Actor</Th>
                </tr>
              </thead>
              <tbody>
                {filteredEntries.map((entry) => (
                  <tr key={entry.id}>
                    <Td muted mono>
                      {formatTimestamp(entry.created_at)}
                    </Td>
                    <Td mono>
                      {entry.action}
                    </Td>
                    <Td muted mono>
                      {entry.resource_type}
                      {entry.resource_id ? ` #${entry.resource_id.slice(0, 8)}` : ""}
                    </Td>
                    <Td>{renderAuditDetails(entry)}</Td>
                    <Td muted mono>
                      {entry.user_id ? entry.user_id.slice(0, 8) : "System"}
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
