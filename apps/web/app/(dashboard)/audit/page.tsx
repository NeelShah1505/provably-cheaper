"use client";

import { useEffect, useState } from "react";
import { api, type AuditEntry } from "@/lib/api";
import {
  AccessNotice,
  Button,
  EmptyState,
  LoadFailureState,
  LinkButton,
  LoadingState,
  SectionHeader,
  TableShell,
  Td,
  Th,
  UpgradeRequired,
} from "@/components/ui";
import { formatTimestamp } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";

const DESCRIPTION =
  "Administrative changes in this organisation - what changed, who changed it and when. Times are in Indian Standard Time (IST).";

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
  // The gateway records an invite as `{role, name}` (name may be null; no email), which
  // fell through to raw JSON - `{"name":"Neel Shah","role":"member"}` on the live log.
  if (entry.action === "member.invited") {
    const who = m.name || m.email;
    return (
      <span>
        Invited{" "}
        {who ? (
          <strong className="font-semibold text-[var(--color-ink)]">{String(who)}</strong>
        ) : (
          "a colleague"
        )}{" "}
        as {String(m.role || "member")}
      </span>
    );
  }
  if (entry.action === "member.removed") {
    return <span className="text-[var(--color-ink)]">Member removed from the organisation</span>;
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
    return <span>Updated organisation settings</span>;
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
  if (entry.action === "team.allocation_set") {
    const tokens = typeof m.limit_tokens === "number" ? m.limit_tokens : null;
    return (
      <span>
        Set a member&rsquo;s project allocation
        {tokens !== null ? ` to ${tokens.toLocaleString("en-US")} tokens` : ""}
        {m.hard_limit === true ? " (hard limit)" : m.hard_limit === false ? " (soft limit)" : ""}
      </span>
    );
  }
  if ((entry.action.startsWith("byok.") || entry.action.startsWith("credential.")) && m.provider) {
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
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);
  const [filter, setFilter] = useState("");

  useEffect(() => {
    if (!hasEnterprise || !canWrite) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setFailure(null);
    api
      .auditLog(200, 0)
      .then((response) => {
        if (cancelled) return;
        setEntries(response.entries);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load the audit log."));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [hasEnterprise, canWrite, attempt]);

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
        <SectionHeader eyebrow="Governance" title="Audit Logs" description={DESCRIPTION} />
        <AccessNotice
          title="Owners and admins only"
          message="The audit log records every administrative change, so only an organisation owner or admin can read or export it."
        />
      </>
    );
  }

  if (!hasEnterprise) {
    return (
      <>
        <SectionHeader eyebrow="Governance" title="Audit Logs" description={DESCRIPTION} />
        <UpgradeRequired feature="Audit Logs" requiredPlan="Enterprise" />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        eyebrow="Governance"
        title="Audit Logs"
        description={DESCRIPTION}
        action={
          <div className="flex flex-wrap items-center gap-3">
            {/* A width that fits its placeholder: at the default size the live page cut it
                to "Filter actions, resources, c". */}
            <input
              type="search"
              aria-label="Filter the audit log"
              placeholder="Filter by action, resource or person…"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              className="w-full min-w-0 rounded-[12px] border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs text-[var(--color-ink)] placeholder-[var(--color-muted-light)] focus:border-[var(--color-accent)] focus:outline-none sm:w-64"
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

      {failure ? (
        <LoadFailureState
          failure={failure}
          onRetry={() => setAttempt((n) => n + 1)}
          feature="Audit Logs"
          requiredPlan="Enterprise"
        />
      ) : loading ? (
        <LoadingState label="Loading the audit log…" rows={6} />
      ) : filteredEntries.length === 0 ? (
        <EmptyState
          title={filter ? "No entries match this filter" : "Nothing recorded yet"}
          description={
            filter
              ? "Try a different word - the filter matches the action, resource, actor and details."
              : "Administrative changes - a member added, a project created, a key issued - are listed here as they happen."
          }
          action={
            filter ? (
              <Button variant="secondary" onClick={() => setFilter("")}>
                Clear the filter
              </Button>
            ) : (
              <LinkButton href="/team" variant="secondary">
                Go to Projects &amp; People
              </LinkButton>
            )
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
    </>
  );
}
