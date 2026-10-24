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
  if ((entry.action === "key.created" || entry.action === "api_key.created") && (m.name || m.prefix)) {
    return (
      <div className="flex flex-col gap-0.5">
        <span>
          Created key <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || m.prefix)}</strong>
          {m.prefix ? <span className="font-mono text-[11px] text-[var(--color-muted-light)]"> ({String(m.prefix)}…)</span> : null}
        </span>
      </div>
    );
  }
  if (entry.action === "key.revealed") {
    return (
      <span>
        Revealed key <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || m.prefix || "")}</strong>
      </span>
    );
  }
  if (entry.action === "key.revoked" || entry.action === "api_key.revoked") {
    return (
      <span>
        Revoked key <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || m.prefix || "")}</strong>
      </span>
    );
  }
  if (entry.action === "key_request.created") {
    return (
      <span>
        Requested key <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || "")}</strong>
      </span>
    );
  }
  if (entry.action === "key_request.approved") {
    return (
      <span>
        Approved key request for <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || "")}</strong>
      </span>
    );
  }
  if (entry.action === "key_request.rejected") {
    return (
      <span>
        Rejected key request for <strong className="font-semibold text-[var(--color-ink)]">{String(m.name || "")}</strong>
        {m.reason ? <span className="text-[11px] text-[var(--color-muted-light)]"> ({String(m.reason)})</span> : null}
      </span>
    );
  }
  if (entry.action === "org.settings_updated") {
    return <span>Updated organization settings</span>;
  }
  if (entry.action === "org.key_reveal_enabled") {
    return <span>Allowed API key reveal</span>;
  }
  if (entry.action === "org.key_reveal_disabled") {
    const purged = Number(m.purged_key_copies ?? 0);
    return (
      <span>
        Turned off API key reveal
        {purged > 0 ? ` (deleted ${purged} stored key cop${purged === 1 ? "y" : "ies"})` : ""}
      </span>
    );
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
  return (
    <span className="font-mono text-xs text-[var(--color-muted)] max-w-sm block truncate" title={JSON.stringify(m)}>
      {JSON.stringify(m)}
    </span>
  );
}

export default function OrganizationAuditPage() {
  const { planFeatures, canWrite } = useAuth();
  const hasEnterprise = planFeatures.enterprise === true;

  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");

  useEffect(() => {
    if (!hasEnterprise || !canWrite) {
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
  }, [hasEnterprise, canWrite]);

  const filteredEntries = filter
    ? entries.filter(
        (e) =>
          e.action.toLowerCase().includes(filter.toLowerCase()) ||
          e.resource_type.toLowerCase().includes(filter.toLowerCase()) ||
          (e.actor_name && e.actor_name.toLowerCase().includes(filter.toLowerCase())) ||
          (e.actor_email && e.actor_email.toLowerCase().includes(filter.toLowerCase())) ||
          JSON.stringify(e.metadata ?? {}).toLowerCase().includes(filter.toLowerCase()),
      )
    : entries;

  if (!canWrite) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Audit Logs"
          description="Immutable record of every server-side administrative action performed in this organization."
        />
        <Card className="p-8 text-center">
          <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-full bg-[var(--color-surface2)] text-[var(--color-muted)] mb-3">
            <svg className="w-6 h-6" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v2h8z" />
            </svg>
          </div>
          <h3 className="text-base font-semibold text-[var(--color-ink)]">Access Restricted</h3>
          <p className="mt-1 text-xs text-[var(--color-muted-light)] max-w-md mx-auto">
            Audit logs contain security-sensitive governance trails and are strictly restricted to Organisation Owners and Admins.
          </p>
        </Card>
      </>
    );
  }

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
              placeholder="Filter actions, resources, or actors…"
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
                  <Th className="w-28 sm:w-32">When (IST)</Th>
                  <Th className="w-28 sm:w-36">Action</Th>
                  <Th className="w-24 sm:w-32">Resource</Th>
                  <Th>Details</Th>
                  <Th className="w-32 sm:w-44">Actor</Th>
                </tr>
              </thead>
              <tbody>
                {filteredEntries.map((entry) => {
                  const tsFormatted = formatTimestamp(entry.created_at);
                  const parts = tsFormatted.split(", ");
                  const datePart = parts[0] ?? "";
                  const timePart = parts[1] ?? "";

                  return (
                    <tr key={entry.id}>
                      <Td muted mono>
                        <div className="leading-tight">
                          <span className="font-semibold text-[var(--color-ink)]">{timePart || tsFormatted}</span>
                          {datePart && (
                            <span className="block text-[10px] text-[var(--color-muted-light)]">
                              {datePart}
                            </span>
                          )}
                        </div>
                      </Td>
                      <Td mono className="text-xs">
                        {entry.action}
                      </Td>
                      <Td muted mono className="text-xs">
                        {entry.resource_type}
                        {entry.resource_id ? ` #${entry.resource_id.slice(0, 8)}` : ""}
                      </Td>
                      <Td className="text-xs">{renderAuditDetails(entry)}</Td>
                      <Td>
                        {entry.actor_name || entry.actor_email ? (
                          <div className="flex flex-col max-w-[160px]">
                            <span className="truncate text-xs font-semibold text-[var(--color-ink)]" title={(entry.actor_name ?? entry.actor_email) || undefined}>
                              {entry.actor_name ?? entry.actor_email}
                            </span>
                            {entry.actor_name && entry.actor_email && (
                              <span className="truncate text-[10px] font-mono text-[var(--color-muted-light)]" title={entry.actor_email || undefined}>
                                {entry.actor_email}
                              </span>
                            )}
                          </div>
                        ) : entry.user_id ? (
                          <span className="text-xs font-mono text-[var(--color-muted)]">
                            User #{entry.user_id.slice(0, 8)}
                          </span>
                        ) : (
                          <span className="text-xs font-medium text-[var(--color-muted-light)]">
                            System
                          </span>
                        )}
                      </Td>
                    </tr>
                  );
                })}
              </tbody>
            </TableShell>
          )}
        </Card>
      )}
    </>
  );
}
