"use client";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  type AuditEntry,
  type ScimToken,
  type SsoConnection,
} from "@/lib/api";
import {
  AccessNotice,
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
import { formatRelative } from "@/lib/format";
import { copyToClipboard } from "@/lib/clipboard";
import { useAuth } from "@/lib/auth-context";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";

// Plain scope, not "everything a compliance review asks for" - a claim no page can make.
const DESCRIPTION =
  "Single sign-on, SCIM provisioning, the audit log and data residency for this organisation.";

/**
 * Security & Compliance - the Enterprise administration surface.
 *
 * This page is the fix for a real gap: the onboarding tour has told every Enterprise
 * admin since it was written that "Settings includes SSO/SCIM configuration, an
 * exportable audit log, and data-residency controls" - none of which existed anywhere
 * in the dashboard. `GET /api/auth/sso/connections` was read-only (nothing could ever
 * write the row it reads), SCIM tokens had a full API and no UI, and the audit-log
 * endpoints had no plan gate at all despite being sold as Enterprise-exclusive. All four
 * are real here: SSO is configurable, SCIM tokens are issued and revoked from this page,
 * the audit log is browsable and exportable, and data residency is shown as what it
 * actually is - a value fixed at provisioning, not a toggle a dashboard should offer.
 */
export default function SecurityPage() {
  const { canWrite, planFeatures, organization } = useAuth();
  const hasEnterprise = planFeatures.enterprise === true;

  const [connection, setConnection] = useState<SsoConnection | null>(null);
  const [scimEndpoint, setScimEndpoint] = useState("");
  const [tokens, setTokens] = useState<ScimToken[]>([]);
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  // The audit card's own failure: "Nothing recorded yet" is false when the list simply
  // failed to load, and the SSO and SCIM cards above it are unaffected.
  const [auditFailed, setAuditFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  // A failed *load* replaces the page (`failure`); a failed *action* is a banner (`error`).
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  const [error, setError] = useState<string | null>(null);

  // SSO form
  const [issuer, setIssuer] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [emailDomain, setEmailDomain] = useState("");
  const [savingSso, setSavingSso] = useState(false);
  const [ssoNotice, setSsoNotice] = useState<string | null>(null);

  // SCIM
  const [issuingToken, setIssuingToken] = useState(false);
  const [justIssued, setJustIssued] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [copiedEndpoint, setCopiedEndpoint] = useState(false);

  async function load() {
    setFailure(null);
    setAuditFailed(false);
    try {
      const [ssoResponse, tokenResponse, auditResponse] = await Promise.all([
        api.ssoConnection(),
        api.listScimTokens(),
        // The audit log is owner/admin only (`require_writer` on GET /api/audit-log). A
        // member or viewer is never sent there: the live dashboard asked anyway and every
        // member visit logged a 403 (QA 2026-10-25). Their audit card shows the
        // permission state instead. For a writer a failure here still must not take the
        // SSO and SCIM cards down with it.
        canWrite
          ? api.auditLog(20, 0).catch(() => {
              setAuditFailed(true);
              return { entries: [], limit: 20, offset: 0 };
            })
          : Promise.resolve({ entries: [], limit: 20, offset: 0 }),
      ]);
      setConnection(ssoResponse.connection);
      setScimEndpoint(ssoResponse.scim_endpoint);
      setTokens(
        Array.isArray(tokenResponse)
          ? tokenResponse
          : tokenResponse?.tokens ?? [],
      );
      setEntries(auditResponse?.entries ?? []);
    } catch (caught) {
      setFailure(describeLoadFailure(caught, "Could not load security settings."));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!hasEnterprise) {
      setLoading(false);
      return;
    }
    void load();
    // canWrite is read inside load() to decide whether the audit log is worth asking for.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasEnterprise, canWrite]);

  async function handleSaveSso(event: React.FormEvent) {
    event.preventDefault();
    setSavingSso(true);
    setSsoNotice(null);
    setError(null);
    try {
      const response = await api.setSsoConnection({
        issuer: issuer.trim(),
        client_id: clientId.trim(),
        client_secret: clientSecret,
        email_domain: emailDomain.trim(),
      });
      setConnection(response.connection);
      setClientSecret("");
      setSsoNotice("Saved. Employees at this domain can now sign in with SSO.");
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not save the SSO connection.",
      );
    } finally {
      setSavingSso(false);
    }
  }

  async function handleDisableSso() {
    const confirmed = window.confirm(
      "Turn off single sign-on? Anyone provisioned only through SSO or SCIM keeps their account, but will need a password reset to sign in again. Your issuer and client ID stay saved, so reconnecting later doesn't mean re-entering them.",
    );
    if (!confirmed) return;
    try {
      await api.disableSso();
      setConnection(null);
      setSsoNotice("Single sign-on is now off.");
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not disable SSO.",
      );
    }
  }

  async function handleIssueToken() {
    setIssuingToken(true);
    setError(null);
    try {
      const response = await api.createScimToken();
      setJustIssued(response.token);
      setCopied(false);
      const list = await api.listScimTokens();
      setTokens(
        Array.isArray(list)
          ? list
          : list?.tokens ?? [],
      );
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not issue a SCIM token.",
      );
    } finally {
      setIssuingToken(false);
    }
  }

  async function handleRevokeToken(token: ScimToken) {
    const confirmed = window.confirm(
      "Revoke this SCIM token? Your identity provider will stop being able to provision or deprovision users immediately.",
    );
    if (!confirmed) return;
    try {
      await api.revokeScimToken(token.id);
      const list = await api.listScimTokens();
      setTokens(
        Array.isArray(list)
          ? list
          : list?.tokens ?? [],
      );
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not revoke that token.",
      );
    }
  }

  // One helper for both copy buttons, through lib/clipboard (which falls back when the
  // Clipboard API is unavailable), each with its own "Copied" state.
  async function copyText(value: string, which: "token" | "endpoint") {
    const ok = await copyToClipboard(value);
    if (which === "token") setCopied(ok);
    else setCopiedEndpoint(ok);
    if (ok) {
      window.setTimeout(() => (which === "token" ? setCopied(false) : setCopiedEndpoint(false)), 2000);
    }
  }

  if (!hasEnterprise) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Security & Compliance"
          description={DESCRIPTION}
        />
        <UpgradeRequired feature="Security & Compliance" requiredPlan="Enterprise" />
      </>
    );
  }

  if (failure) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Security & Compliance"
          description={DESCRIPTION}
        />
        <LoadFailureState
          failure={failure}
          onRetry={() => {
            setLoading(true);
            void load();
          }}
          feature="Security & Compliance"
          requiredPlan="Enterprise"
        />
      </>
    );
  }

  if (loading) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Security & Compliance"
          description={DESCRIPTION}
        />
        <LoadingState label="Loading security settings…" rows={5} />
      </>
    );
  }

  const activeTokens = (tokens ?? []).filter((t) => !t.revoked_at);
  const setupComplete = {
    sso: connection !== null,
    scim: activeTokens.length > 0,
  };

  return (
    <>
      <SectionHeader
        eyebrow="Governance"
        title="Security & Compliance"
        description={DESCRIPTION}
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {/* Setup steps only for the people who can take them. */}
      {canWrite && !setupComplete.sso && !setupComplete.scim && (
        <Card className="mb-6 border-[var(--color-accent-dark)] bg-[var(--color-accent-bg)] p-5">
          <h3 className="text-sm font-bold text-[var(--color-accent-dark)]">
            Getting this organisation set up
          </h3>
          <p className="mt-1 text-xs font-medium text-[var(--color-ink)]">
            Two things most Enterprise teams configure before rolling this out
            org-wide - neither is required to keep using Aegis in the meantime.
          </p>
          <ul className="mt-3 space-y-1.5 text-xs font-medium text-[var(--color-ink)]">
            <li>1. Connect your identity provider below, so people sign in with SSO instead of a password.</li>
            <li>2. Issue a SCIM token and hand it to your identity provider, so new hires and leavers are provisioned automatically.</li>
          </ul>
        </Card>
      )}

      <Card className="mb-6 p-6">
        <div className="flex items-start justify-between gap-4">
          <div>
            <h3 className="text-sm font-medium text-[var(--color-ink)]">
              Single sign-on
            </h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              OIDC only. Once configured, anyone at your email domain signs in through
              your identity provider instead of an Aegis password.
            </p>
          </div>
          <Badge tone={connection ? "success" : "neutral"}>
            {connection ? "Active" : "Not configured"}
          </Badge>
        </div>

        {connection && (
          <dl className="mt-4 space-y-2 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
            <div className="flex items-baseline justify-between gap-4 text-xs">
              <dt className="text-[var(--color-muted-light)]">Issuer</dt>
              <dd className="tabular max-w-[70%] truncate text-[var(--color-ink)]">
                {connection.issuer}
              </dd>
            </div>
            <div className="flex items-baseline justify-between gap-4 text-xs">
              <dt className="text-[var(--color-muted-light)]">Email domain</dt>
              <dd className="tabular text-[var(--color-ink)]">
                {connection.email_domain}
              </dd>
            </div>
          </dl>
        )}

        {canWrite ? (
          <form onSubmit={handleSaveSso} className="mt-4 grid gap-4 sm:grid-cols-2">
            <Field
              label="Issuer URL"
              id="sso-issuer"
              value={issuer}
              onChange={setIssuer}
              placeholder="https://login.microsoftonline.com/…/v2.0"
              required
              hint="From your identity provider's OIDC application settings."
            />
            <Field
              label="Client ID"
              id="sso-client-id"
              value={clientId}
              onChange={setClientId}
              required
            />
            <Field
              label="Client secret"
              id="sso-client-secret"
              type="password"
              value={clientSecret}
              onChange={setClientSecret}
              required
              hint={
                connection
                  ? "Leave set to rotate it - it's never shown back once saved."
                  : "Stored encrypted, never returned by the API."
              }
            />
            <Field
              label="Email domain"
              id="sso-domain"
              value={emailDomain}
              onChange={setEmailDomain}
              placeholder="acme.com"
              required
              hint="Employees signing in with this domain are routed here."
            />
            <div className="flex items-center gap-3 sm:col-span-2">
              <Button
                type="submit"
                disabled={
                  savingSso || !issuer.trim() || !clientId.trim() ||
                  !clientSecret.trim() || !emailDomain.trim()
                }
              >
                {savingSso ? "Saving…" : connection ? "Update connection" : "Connect"}
              </Button>
              {connection && (
                <button
                  type="button"
                  onClick={handleDisableSso}
                  className="text-xs font-bold text-[var(--color-red)] hover:underline"
                >
                  Turn off SSO
                </button>
              )}
              {ssoNotice && (
                <span className="text-xs font-bold text-[var(--color-positive)]">
                  {ssoNotice}
                </span>
              )}
            </div>
          </form>
        ) : (
          <p className="mt-4 text-xs font-medium text-[var(--color-muted-light)]">
            Only an owner or admin can configure single sign-on.
          </p>
        )}
      </Card>

      <Card className="mb-6 p-6">
        <div className="flex items-start justify-between gap-4">
          <div>
            <h3 className="text-sm font-medium text-[var(--color-ink)]">
              SCIM provisioning
            </h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              Give this token to your identity provider so it can create, update and
              deactivate Aegis accounts itself, instead of someone doing it by hand.
            </p>
          </div>
          {canWrite && (
            <Button
              variant="secondary"
              onClick={handleIssueToken}
              disabled={issuingToken}
            >
              {issuingToken ? "Issuing…" : "Generate token"}
            </Button>
          )}
        </div>

        {scimEndpoint && (
          <div className="mt-4 flex flex-wrap items-center gap-2 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
            <span className="text-xs font-bold text-[var(--color-ink)]">
              SCIM base URL
            </span>
            <code className="tabular min-w-0 flex-1 overflow-x-auto text-xs text-[var(--color-muted)]">
              {scimEndpoint}
            </code>
            <button
              type="button"
              onClick={() => copyText(scimEndpoint, "endpoint")}
              className="text-xs font-bold text-[var(--color-accent)] hover:underline"
            >
              {copiedEndpoint ? "Copied" : "Copy"}
            </button>
          </div>
        )}

        {justIssued && (
          <div className="mt-4 rounded-xl border border-[var(--color-accent-dark)] bg-[var(--color-accent-bg)] p-4">
            <p className="text-xs font-bold text-[var(--color-accent-dark)]">
              Copy this token now - it will not be shown again
            </p>
            <div className="mt-2 flex flex-wrap items-center gap-2">
              <code className="tabular flex-1 overflow-x-auto rounded-lg border border-[var(--color-terminal-line)] bg-[var(--color-terminal)] px-3 py-2 text-xs text-[var(--color-ink-on-terminal)]">
                {justIssued}
              </code>
              <Button variant="secondary" onClick={() => copyText(justIssued, "token")}>
                {copied ? "Copied" : "Copy"}
              </Button>
              <Button variant="ghost" onClick={() => setJustIssued(null)}>
                Done
              </Button>
            </div>
          </div>
        )}

        {tokens.length > 0 && (
          <ul className="mt-4 divide-y divide-[var(--color-line)] rounded-xl border border-[var(--color-line)]">
            {tokens.map((token) => (
              <li
                key={token.id}
                className="flex items-center justify-between gap-3 px-4 py-2.5"
              >
                <div className="text-xs">
                  <span className="font-bold text-[var(--color-ink)]">
                    Issued {formatRelative(token.created_at)}
                  </span>
                  {token.revoked_at && (
                    <span className="ml-2">
                      <Badge tone="danger" size="sm">
                        revoked
                      </Badge>
                    </span>
                  )}
                </div>
                {canWrite && !token.revoked_at && (
                  <button
                    type="button"
                    onClick={() => handleRevokeToken(token)}
                    className="text-xs font-bold text-[var(--color-red)] hover:underline"
                  >
                    Revoke
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}
      </Card>

      <Card className="mb-6 p-6">
        <h3 className="text-sm font-medium text-[var(--color-ink)]">Data residency</h3>
        <p className="mt-1 text-xs text-[var(--color-muted-light)]">
          Set when the organisation was provisioned. Changing it means migrating the
          organisation&rsquo;s data, so it is not a setting on this page.
        </p>
        <div className="mt-4 flex items-baseline justify-between gap-4 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-sm">
          <span className="text-[var(--color-muted-light)]">Region</span>
          <span className="tabular font-bold text-[var(--color-ink)]">
            {organization?.region ?? "-"}
          </span>
        </div>
        <p className="mt-3 text-xs font-medium text-[var(--color-muted-light)]">
          Contact your account team to plan a region migration.
        </p>
      </Card>

      <Card className="p-6">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div>
            <h3 className="text-sm font-medium text-[var(--color-ink)]">Audit log</h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              Administrative changes in this organisation. The latest 20 are below; export
              the full log as JSONL for your SIEM.
            </p>
          </div>
          {canWrite && (
            <a
              href={api.auditLogExportUrl()}
              className="inline-block rounded-[var(--radius)] border border-[var(--color-line-dark)] px-3 py-1.5 text-sm text-[var(--color-muted)] transition-colors hover:bg-[var(--color-surface2)] hover:text-[var(--color-ink)]"
            >
              Export JSONL
            </a>
          )}
        </div>

        {!canWrite ? (
          <div className="mt-4">
            <AccessNotice
              title="Owners and admins only"
              message="The audit log records every administrative change, so only an owner or admin can read or export it. Ask one of them if you need an entry."
            />
          </div>
        ) : auditFailed ? (
          <div className="mt-4">
            <ErrorState
              message="Could not load the audit log. Single sign-on and SCIM above are unaffected."
              onRetry={() => void load()}
            />
          </div>
        ) : entries.length === 0 ? (
          <div className="mt-4">
            <EmptyState
              title="Nothing recorded yet"
              description="Administrative changes - an SSO connection saved, a SCIM token issued, a member added - are listed here as they happen."
              action={
                <Button variant="secondary" onClick={() => focusField("sso-issuer")}>
                  Connect your identity provider
                </Button>
              }
            />
          </div>
        ) : (
          <div className="mt-4">
            <TableShell>
              <thead>
                <tr>
                  <Th>When</Th>
                  <Th>Action</Th>
                  <Th>Resource</Th>
                </tr>
              </thead>
              <tbody>
                {entries.map((entry) => (
                  <tr key={entry.id}>
                    <Td muted mono>
                      {formatRelative(entry.created_at)}
                    </Td>
                    <Td mono>{entry.action}</Td>
                    <Td muted>{entry.resource_type}</Td>
                  </tr>
                ))}
              </tbody>
            </TableShell>
          </div>
        )}
      </Card>
    </>
  );
}
