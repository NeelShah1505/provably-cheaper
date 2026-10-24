"use client";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  getErrorMessage,
  ROUTING_MODES,
  type BillingPlan,
  type EmailSettings,
  type OrgResponse,
  type RoutingMode,
} from "@/lib/api";
import { Badge, Button, Card, ErrorState, Field, SectionHeader } from "@/components/ui";
import { formatCount, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { OnboardingTour } from "@/components/onboarding-tour";

const ROUTING_MODE_LABEL: Record<RoutingMode, string> = {
  auto: "Auto",
  quality: "Quality",
  balanced: "Balanced",
  economy: "Economy",
  passthrough: "Passthrough",
};

/**
 * Organisation settings and plan.
 *
 * The privacy settings are read-only here on purpose: toggling zero-retention invalidates
 * the cache and is audit-logged, so it belongs behind a deliberate confirmation flow
 * rather than a switch someone can flip while scrolling past.
 */
export default function SettingsPage() {
  const { canWrite, role } = useAuth();
  const [org, setOrg] = useState<OrgResponse | null>(null);
  const [plan, setPlan] = useState<BillingPlan | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [replayingTour, setReplayingTour] = useState(false);

  const [routingMode, setRoutingMode] = useState<RoutingMode | "">("");
  const [savingMode, setSavingMode] = useState(false);
  const [modeNotice, setModeNotice] = useState<string | null>(null);

  // API Key Governance Defaults
  const [defaultRateLimit, setDefaultRateLimit] = useState<string>("60");
  const [defaultMonthlyBudget, setDefaultMonthlyBudget] = useState<string>("");
  const [savingKeyDefaults, setSavingKeyDefaults] = useState(false);
  const [keyDefaultsNotice, setKeyDefaultsNotice] = useState<string | null>(null);
  const [keyDefaultsError, setKeyDefaultsError] = useState<string | null>(null);

  // API key reveal (audit A-008)
  const [savingReveal, setSavingReveal] = useState(false);
  const [revealNotice, setRevealNotice] = useState<string | null>(null);
  const [revealError, setRevealError] = useState<string | null>(null);

  // Email Delivery Configuration
  const [emailConfig, setEmailConfig] = useState<EmailSettings | null>(null);
  const [emailProvider, setEmailProvider] = useState<"smtp" | "resend" | "none">("smtp");
  const [smtpHost, setSmtpHost] = useState("");
  const [smtpPort, setSmtpPort] = useState("587");
  const [smtpUsername, setSmtpUsername] = useState("");
  const [smtpPassword, setSmtpPassword] = useState("");
  const [smtpSecure, setSmtpSecure] = useState("starttls");
  const [fromEmail, setFromEmail] = useState("");
  const [resendApiKey, setResendApiKey] = useState("");
  const [savingEmail, setSavingEmail] = useState(false);
  const [emailNotice, setEmailNotice] = useState<string | null>(null);
  const [emailError, setEmailError] = useState<string | null>(null);

  // Test Email
  const [testRecipient, setTestRecipient] = useState("");
  const [testingEmail, setTestingEmail] = useState(false);
  const [testResult, setTestResult] = useState<{ sent: boolean; message: string } | null>(null);

  useEffect(() => {
    let cancelled = false;

    Promise.all([api.org(), api.billingPlan()])
      .then(([orgResponse, planResponse]) => {
        if (cancelled) return;
        setOrg(orgResponse);
        setPlan(planResponse);
        setRoutingMode(orgResponse.organization.default_routing_mode ?? "");
        if (orgResponse.organization.default_rate_limit_per_minute != null) {
          setDefaultRateLimit(String(orgResponse.organization.default_rate_limit_per_minute));
        } else {
          setDefaultRateLimit("60");
        }
        if (orgResponse.organization.default_key_budget_mc != null) {
          setDefaultMonthlyBudget(String(orgResponse.organization.default_key_budget_mc / 1_000_000));
        } else {
          setDefaultMonthlyBudget("");
        }
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setError(
          caught instanceof ApiError ? caught.message : "Could not load settings.",
        );
        setLoading(false);
      });

    if (canWrite) {
      api
        .getEmailSettings()
        .then((res) => {
          if (cancelled) return;
          setEmailConfig(res);
          if (res.provider && res.provider !== "none") {
            setEmailProvider(res.provider);
          }
          if (res.smtp_host) setSmtpHost(res.smtp_host);
          if (res.smtp_port) setSmtpPort(String(res.smtp_port));
          if (res.smtp_username) setSmtpUsername(res.smtp_username);
          if (res.smtp_secure) setSmtpSecure(res.smtp_secure);
          if (res.from_email) setFromEmail(res.from_email);
        })
        .catch(() => {
          // Non-fatal if email settings cannot be read
        });
    }

    return () => {
      cancelled = true;
    };
  }, [canWrite]);

  async function handleSaveRoutingMode() {
    if (!routingMode) return;
    setSavingMode(true);
    setModeNotice(null);
    try {
      const updated = await api.updateOrg({ default_routing_mode: routingMode });
      setOrg((current) =>
        current ? { ...current, organization: updated } : current,
      );
      setModeNotice("Saved.");
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not save the routing default.",
      );
    } finally {
      setSavingMode(false);
    }
  }

  async function handleSaveKeyDefaults() {
    setSavingKeyDefaults(true);
    setKeyDefaultsNotice(null);
    setKeyDefaultsError(null);
    try {
      const rlNum = defaultRateLimit.trim() ? Number(defaultRateLimit) : null;
      if (rlNum !== null && (!Number.isFinite(rlNum) || rlNum <= 0)) {
        throw new Error("Default rate limit must be a positive number.");
      }
      const budgetNum = defaultMonthlyBudget.trim() ? Number(defaultMonthlyBudget) : null;
      if (budgetNum !== null && (!Number.isFinite(budgetNum) || budgetNum <= 0)) {
        throw new Error("Default monthly budget must be a positive number in USD.");
      }
      const budgetMc = budgetNum !== null ? Math.round(budgetNum * 1_000_000) : null;

      const updated = await api.updateOrg({
        default_rate_limit_per_minute: rlNum,
        default_key_budget_mc: budgetMc,
      });
      setOrg((current) =>
        current ? { ...current, organization: updated } : current,
      );
      setKeyDefaultsNotice("Key defaults saved successfully.");
    } catch (caught) {
      setKeyDefaultsError(getErrorMessage(caught, "Could not save key defaults."));
    } finally {
      setSavingKeyDefaults(false);
    }
  }

  /**
   * Turn key reveal on or off - or, while it is off, delete copies kept from before the
   * setting existed (the same request: `false` always deletes every stored copy).
   *
   * Like the privacy settings below, this is not a switch to flip while scrolling past:
   * "off" deletes stored copies permanently, and "on" is a security trade-off. So every
   * path confirms first and says exactly which of those it is (audit A-008).
   */
  async function handleKeyReveal(allow: boolean) {
    const copies = org?.stored_key_copies ?? 0;
    const keys = `${copies} key${copies === 1 ? "" : "s"}`;
    const wasAllowed = org?.organization.allow_key_reveal === true;
    const message = allow
      ? [
          "Allow API key reveal?",
          "",
          "New keys will keep an encrypted copy so they can be shown again: a key assigned to a person only to that person, a shared key only to owners and admins. Every reveal is recorded in the audit log.",
          copies > 0
            ? `The ${keys} that already have a stored copy become revealable too.`
            : "Keys created before now stay unrevealable.",
          "",
          "The trade-off: anyone who obtained both a copy of the database and the server's master key could decrypt these copies and use the keys.",
        ].join("\n")
      : [
          wasAllowed ? "Turn off API key reveal?" : `Delete the stored copies of ${keys}?`,
          "",
          copies > 0
            ? `The stored copies of ${keys} will be deleted permanently. The keys keep working, but they can never be revealed again - not even if reveal is turned back on.`
            : "New keys will be shown once, when they are created, and never again.",
          "",
          "This cannot be undone.",
        ].join("\n");
    if (!window.confirm(message)) return;

    setSavingReveal(true);
    setRevealNotice(null);
    setRevealError(null);
    try {
      await api.updateOrg({ allow_key_reveal: allow });
      // Re-read rather than patch locally: the stored-copy count only the server knows.
      setOrg(await api.org());
      setRevealNotice(
        allow
          ? "Key reveal is on."
          : copies > 0
            ? `Key reveal is off. Deleted the stored copies of ${keys}.`
            : "Key reveal is off.",
      );
    } catch (caught) {
      setRevealError(getErrorMessage(caught, "Could not change key reveal."));
    } finally {
      setSavingReveal(false);
    }
  }

  function applyPreset(preset: "gmail" | "brevo" | "sendgrid" | "ses") {
    setEmailProvider("smtp");
    if (preset === "gmail") {
      setSmtpHost("smtp.gmail.com");
      setSmtpPort("587");
      setSmtpSecure("starttls");
      if (!fromEmail && smtpUsername) {
        setFromEmail(`Aegis <${smtpUsername}>`);
      }
    } else if (preset === "brevo") {
      setSmtpHost("smtp-relay.brevo.com");
      setSmtpPort("587");
      setSmtpSecure("starttls");
    } else if (preset === "sendgrid") {
      setSmtpHost("smtp.sendgrid.net");
      setSmtpPort("587");
      setSmtpUsername("apikey");
      setSmtpSecure("starttls");
    } else if (preset === "ses") {
      setSmtpPort("587");
      setSmtpSecure("starttls");
    }
  }

  async function handleSaveEmailSettings(event?: React.FormEvent) {
    if (event) event.preventDefault();
    setSavingEmail(true);
    setEmailNotice(null);
    setEmailError(null);
    setTestResult(null);

    try {
      const portNum = Number(smtpPort);
      const res = await api.updateEmailSettings({
        provider: emailProvider,
        smtp_host: smtpHost.trim() || undefined,
        smtp_port: Number.isFinite(portNum) && portNum > 0 ? portNum : undefined,
        smtp_username: smtpUsername.trim() || undefined,
        smtp_password: smtpPassword ? smtpPassword.trim() : undefined,
        smtp_secure: smtpSecure || undefined,
        from_email: fromEmail.trim() || undefined,
        resend_api_key: resendApiKey ? resendApiKey.trim() : undefined,
      });

      setEmailNotice(res.message ?? "Email settings saved successfully.");
      const updated = await api.getEmailSettings();
      setEmailConfig(updated);
      setSmtpPassword("");
      setResendApiKey("");
    } catch (caught) {
      setEmailError(getErrorMessage(caught, "Could not save email settings."));
    } finally {
      setSavingEmail(false);
    }
  }

  async function handleSendTestEmail() {
    setTestingEmail(true);
    setTestResult(null);
    setEmailError(null);
    try {
      const res = await api.testEmailDelivery(testRecipient.trim() || undefined);
      if (res.sent) {
        setTestResult({
          sent: true,
          message: `Test email successfully sent to ${res.recipient} via ${res.provider}! Check your inbox.`,
        });
      } else {
        setTestResult({
          sent: false,
          message: res.error || "Email delivery failed. Please verify your credentials.",
        });
      }
    } catch (caught) {
      setTestResult({
        sent: false,
        message: getErrorMessage(caught, "Failed to dispatch test email."),
      });
    } finally {
      setTestingEmail(false);
    }
  }

  if (loading) {
    return <p className="text-sm text-[var(--color-muted-on-desk)]">Loading…</p>;
  }
  if (error) {
    return <ErrorState message={error} />;
  }

  const organization = org?.organization;
  // The walkthrough covers Team/Enterprise features, so it follows the plan features are
  // evaluated at (a self-hosted plan floor included); the Plan card shows the billed plan.
  const featurePlan = plan?.effective_plan ?? plan?.plan;

  return (
    <>
      <SectionHeader title="Settings" description="Organisation, plan, and data handling." />

      <div className="space-y-6">
        <Card className="p-6">
          <h3 className="text-sm font-medium text-[var(--color-ink)]">Organisation</h3>
          <dl className="mt-4 space-y-3">
            <SettingRow label="Name" value={organization?.name ?? "-"} />
            <SettingRow label="Slug" value={organization?.slug ?? "-"} mono />
            <SettingRow label="Region" value={organization?.region ?? "-"} mono />
            <SettingRow
              label="Billing email"
              value={organization?.billing_email ?? "not set"}
            />
          </dl>
        </Card>

        <Card className="p-6">
          <div className="flex items-start justify-between gap-4">
            <div>
              <h3 className="text-sm font-medium text-[var(--color-ink)]">Plan</h3>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                We charge a share of savings only when there are savings to share.
              </p>
            </div>
            <Badge tone="accent">{plan?.plan ?? "free"}</Badge>
          </div>

          <dl className="mt-4 space-y-3">
            <SettingRow
              label="Subscription"
              value={
                plan && plan.subscription_mc > 0
                  ? `${formatUsd(plan.subscription_mc)}/month`
                  : "Free"
              }
            />
            <SettingRow
              label="Savings share"
              value={`${plan?.savings_share_percent.toFixed(0) ?? 0}% of verified savings`}
            />
            <SettingRow
              label="Rate limit"
              value={`${formatCount(plan?.limits.requests_per_minute ?? 0)} requests/minute`}
            />
            <SettingRow
              label="Monthly allowance"
              value={
                plan?.limits.monthly_request_allowance
                  ? `${formatCount(plan.limits.monthly_request_allowance)} requests`
                  : "Unlimited"
              }
            />
            <SettingRow
              label="Bring your own keys"
              value={plan?.limits.byok ? "Enabled" : "Upgrade required"}
            />
          </dl>

          <div className="mt-5 border-t border-[var(--color-line)] pt-4">
            <div className="flex items-baseline justify-between gap-4 text-sm">
              <span className="text-[var(--color-muted-light)]">
                Month-to-date spend
              </span>
              <span className="tabular text-[var(--color-ink)]">
                {formatUsd(org?.usage.month_to_date_spend_mc ?? 0)}
              </span>
            </div>
            <div className="mt-2 flex items-baseline justify-between gap-4 text-sm">
              <span className="text-[var(--color-muted-light)]">
                Month-to-date savings
              </span>
              <span className="tabular text-[var(--color-accent)]">
                {formatUsd(org?.usage.month_to_date_savings_mc ?? 0)}
              </span>
            </div>
          </div>
        </Card>

        {(role === "owner" || role === "admin") &&
          (featurePlan === "team" || featurePlan === "enterprise") && (
            <Card className="p-6">
              <div className="flex items-center justify-between gap-4">
                <div>
                  <h3 className="text-sm font-medium text-[var(--color-ink)]">
                    Walkthrough
                  </h3>
                  <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                    The tour shown automatically the first time an owner or admin signs in.
                  </p>
                </div>
                <Button variant="secondary" onClick={() => setReplayingTour(true)}>
                  Replay walkthrough
                </Button>
              </div>
            </Card>
          )}

        <Card className="p-6">
          <h3 className="text-sm font-medium text-[var(--color-ink)]">Routing</h3>
          <p className="mt-1 text-xs text-[var(--color-muted-light)]">
            The mode a request uses when the caller sends no{" "}
            <code className="text-[var(--color-muted)]">X-Aegis-Routing-Hint</code> header
            and its key or project sets no default of its own - the last rung before the
            ladder&rsquo;s own <code className="text-[var(--color-muted)]">auto</code>.
          </p>

          <div className="mt-4 flex flex-wrap items-end gap-3">
            <div>
              <label
                htmlFor="org-routing-mode"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Organisation default
              </label>
              <select
                id="org-routing-mode"
                value={routingMode}
                disabled={!canWrite}
                onChange={(event) => {
                  setRoutingMode(event.target.value as RoutingMode);
                  setModeNotice(null);
                }}
                className="mt-1.5 w-56 rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] disabled:opacity-50"
              >
                {ROUTING_MODES.map((mode) => (
                  <option key={mode} value={mode}>
                    {ROUTING_MODE_LABEL[mode]}
                  </option>
                ))}
              </select>
            </div>
            {canWrite && (
              <Button
                onClick={handleSaveRoutingMode}
                disabled={
                  savingMode || routingMode === (organization?.default_routing_mode ?? "auto")
                }
              >
                {savingMode ? "Saving…" : "Save"}
              </Button>
            )}
            {modeNotice && (
              <span className="text-xs font-bold text-[var(--color-positive)]">
                {modeNotice}
              </span>
            )}
          </div>
        </Card>

        <Card className="p-6">
          <h3 className="text-sm font-medium text-[var(--color-ink)]">API Key Defaults</h3>
          <p className="mt-1 text-xs text-[var(--color-muted-light)]">
            Baseline governance thresholds applied automatically to all newly created or approved keys.
          </p>

          <div className="mt-4 grid grid-cols-1 sm:grid-cols-2 gap-4 max-w-xl">
            <div>
              <label
                htmlFor="org-default-rate-limit"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Default rate limit (req/min)
              </label>
              <input
                id="org-default-rate-limit"
                type="number"
                min="1"
                step="1"
                placeholder="60"
                value={defaultRateLimit}
                disabled={!canWrite}
                onChange={(e) => {
                  setDefaultRateLimit(e.target.value);
                  setKeyDefaultsNotice(null);
                  setKeyDefaultsError(null);
                }}
                className="mt-1.5 w-full rounded-[12px] border border-[var(--color-line)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] disabled:opacity-50"
              />
              <p className="mt-1 text-[11px] text-[var(--color-muted-light)]">
                Fallback if key does not specify a rate limit.
              </p>
            </div>

            <div>
              <label
                htmlFor="org-default-budget"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Default monthly budget (USD)
              </label>
              <input
                id="org-default-budget"
                type="number"
                min="0.01"
                step="0.01"
                placeholder="Leave blank for unlimited"
                value={defaultMonthlyBudget}
                disabled={!canWrite}
                onChange={(e) => {
                  setDefaultMonthlyBudget(e.target.value);
                  setKeyDefaultsNotice(null);
                  setKeyDefaultsError(null);
                }}
                className="mt-1.5 w-full rounded-[12px] border border-[var(--color-line)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] disabled:opacity-50"
              />
              <p className="mt-1 text-[11px] text-[var(--color-muted-light)]">
                Default spend cap applied to new keys.
              </p>
            </div>
          </div>

          <div className="mt-4 flex items-center gap-3">
            {canWrite && (
              <Button
                onClick={handleSaveKeyDefaults}
                disabled={savingKeyDefaults}
              >
                {savingKeyDefaults ? "Saving…" : "Save key defaults"}
              </Button>
            )}
            {keyDefaultsNotice && (
              <span className="text-xs font-bold text-[var(--color-positive)]">
                {keyDefaultsNotice}
              </span>
            )}
            {keyDefaultsError && (
              <span className="text-xs font-bold text-[var(--color-accent)]">
                {keyDefaultsError}
              </span>
            )}
          </div>
        </Card>

        {/* API key reveal (audit A-008) - off by default; the copy says what each
            state costs rather than selling either. */}
        <div id="key-reveal">
          <Card className="p-6">
            <div className="flex items-start justify-between gap-4">
              <div>
                <h3 className="text-sm font-medium text-[var(--color-ink)]">API key reveal</h3>
                <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                  Whether an API key can be shown again after it is created.
                </p>
              </div>
              <Badge tone={organization?.allow_key_reveal ? "warn" : "neutral"}>
                {organization?.allow_key_reveal ? "On" : "Off"}
              </Badge>
            </div>

            {organization?.allow_key_reveal ? (
              <>
                <p className="mt-4 text-xs leading-relaxed text-[var(--color-muted)]">
                  New keys keep an encrypted copy, sealed with a key derived for this
                  organisation, so they can be shown again: a key assigned to a person only to
                  that person, a shared key only to owners and admins. Every reveal is recorded
                  in the audit log.
                </p>
                <p className="mt-2 text-xs leading-relaxed text-[var(--color-muted-light)]">
                  The trade-off: anyone who obtained both a copy of the database and the
                  server&rsquo;s master key could decrypt these copies and use the keys. Turning
                  reveal off deletes every stored copy permanently.
                </p>
              </>
            ) : (
              <p className="mt-4 text-xs leading-relaxed text-[var(--color-muted)]">
                Recommended. Aegis keeps only a one-way hash of each key, so a key is shown once,
                when it is created, and nobody - owners and admins included - can retrieve it
                later. A lost key is revoked and replaced.
              </p>
            )}

            {!organization?.allow_key_reveal && (org?.stored_key_copies ?? 0) > 0 && (
              <p className="mt-3 rounded-[var(--radius)] border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs leading-relaxed text-[var(--color-muted-light)]">
                {org?.stored_key_copies === 1
                  ? "1 key created before this setting existed still has a recoverable copy stored. It stays hidden while reveal is off."
                  : `${org?.stored_key_copies} keys created before this setting existed still have a recoverable copy stored. They stay hidden while reveal is off.`}{" "}
                Deleting the copies is permanent; the keys keep working.
              </p>
            )}

            {canWrite && (
              <div className="mt-4 flex flex-wrap items-center gap-3">
                <Button
                  variant={organization?.allow_key_reveal ? "danger" : "secondary"}
                  onClick={() => handleKeyReveal(!organization?.allow_key_reveal)}
                  disabled={savingReveal}
                >
                  {savingReveal
                    ? "Saving…"
                    : organization?.allow_key_reveal
                      ? "Turn off key reveal"
                      : "Allow key reveal"}
                </Button>
                {!organization?.allow_key_reveal && (org?.stored_key_copies ?? 0) > 0 && (
                  <Button
                    variant="danger"
                    onClick={() => handleKeyReveal(false)}
                    disabled={savingReveal}
                  >
                    Delete stored copies
                  </Button>
                )}
                {revealNotice && (
                  <span className="text-xs font-bold text-[var(--color-positive)]">
                    {revealNotice}
                  </span>
                )}
                {revealError && (
                  <span className="text-xs font-bold text-[var(--color-red)]">{revealError}</span>
                )}
              </div>
            )}
          </Card>
        </div>

        {/* Transactional Email & SMTP Configuration */}
        <div id="email">
          <Card className="p-6">
            <div className="flex flex-wrap items-start justify-between gap-4 border-b border-[var(--color-line)] pb-4 mb-5">
              <div>
                <div className="flex items-center gap-2">
                  <h3 className="text-sm font-bold text-[var(--color-ink)]">
                    Transactional Email &amp; SMTP
                  </h3>
                  {emailConfig?.configured ? (
                    <Badge tone="success">
                      Active ({emailConfig.provider.toUpperCase()})
                    </Badge>
                  ) : (
                    <Badge tone="neutral">Not Configured</Badge>
                  )}
                {emailConfig?.source && emailConfig.source !== "none" && (
                  <span className="text-[11px] text-[var(--color-muted-light)]">
                    via {emailConfig.source}
                  </span>
                )}
              </div>
              <p className="mt-1 text-xs text-[var(--color-muted-light)]">
                Configure how Aegis automatically delivers team invitations, password resets, and notifications.
              </p>
            </div>

            {/* Quick Provider Switcher */}
            {canWrite && (
              <div className="flex items-center rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-1 text-xs font-semibold">
                <button
                  type="button"
                  onClick={() => {
                    setEmailProvider("smtp");
                    setEmailNotice(null);
                    setEmailError(null);
                  }}
                  className={`rounded-md px-3 py-1.5 transition-colors cursor-pointer ${
                    emailProvider === "smtp"
                      ? "bg-[var(--color-accent)] text-white"
                      : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  }`}
                >
                  SMTP Relay
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setEmailProvider("resend");
                    setEmailNotice(null);
                    setEmailError(null);
                  }}
                  className={`rounded-md px-3 py-1.5 transition-colors cursor-pointer ${
                    emailProvider === "resend"
                      ? "bg-[var(--color-accent)] text-white"
                      : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  }`}
                >
                  Resend API
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setEmailProvider("none");
                    setEmailNotice(null);
                    setEmailError(null);
                  }}
                  className={`rounded-md px-3 py-1.5 transition-colors cursor-pointer ${
                    emailProvider === "none"
                      ? "bg-[var(--color-accent)] text-white"
                      : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  }`}
                >
                  Disabled
                </button>
              </div>
            )}
          </div>

          {emailProvider === "smtp" && (
            <div className="space-y-4">
              {/* Presets */}
              {canWrite && (
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  <span className="font-semibold text-[var(--color-muted-light)]">Quick Presets:</span>
                  <button
                    type="button"
                    onClick={() => applyPreset("gmail")}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] cursor-pointer transition-colors"
                  >
                    Gmail
                  </button>
                  <button
                    type="button"
                    onClick={() => applyPreset("brevo")}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] cursor-pointer transition-colors"
                  >
                    Brevo (Sendinblue)
                  </button>
                  <button
                    type="button"
                    onClick={() => applyPreset("sendgrid")}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] cursor-pointer transition-colors"
                  >
                    SendGrid
                  </button>
                  <button
                    type="button"
                    onClick={() => applyPreset("ses")}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs font-medium text-[var(--color-ink)] hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] cursor-pointer transition-colors"
                  >
                    Amazon SES
                  </button>
                </div>
              )}

              {/* Informative tips */}
              {smtpHost.includes("gmail.com") && (
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs text-[var(--color-muted-light)] leading-relaxed">
                  <span className="font-bold text-[var(--color-ink)]">Gmail Setup:</span> To send emails through Gmail, enable 2-Step Verification on your Google account, then create a 16-character App Password at{" "}
                  <a
                    href="https://myaccount.google.com/apppasswords"
                    target="_blank"
                    rel="noreferrer"
                    className="text-[var(--color-accent)] underline hover:text-[var(--color-accent-dark)]"
                  >
                    myaccount.google.com/apppasswords
                  </a>
                  . Enter that 16-character password below (spaces will be stripped automatically).
                </div>
              )}

              <form onSubmit={handleSaveEmailSettings} className="grid gap-4 sm:grid-cols-2 md:grid-cols-3">
                <Field
                  label="SMTP Host"
                  id="smtp-host"
                  value={smtpHost}
                  onChange={setSmtpHost}
                  placeholder="e.g. smtp.gmail.com"
                  disabled={!canWrite}
                  required
                />

                <Field
                  label="SMTP Port"
                  id="smtp-port"
                  value={smtpPort}
                  onChange={setSmtpPort}
                  placeholder="587"
                  disabled={!canWrite}
                  required
                />

                <div>
                  <label
                    htmlFor="smtp-secure"
                    className="block text-sm font-medium text-[var(--color-muted)]"
                  >
                    Encryption
                  </label>
                  <select
                    id="smtp-secure"
                    value={smtpSecure}
                    onChange={(e) => setSmtpSecure(e.target.value)}
                    disabled={!canWrite}
                    className="mt-1.5 w-full rounded-[12px] border border-[var(--color-accent)] bg-[var(--color-surface2)] px-3 py-2 text-sm text-[var(--color-ink)] disabled:opacity-50"
                  >
                    <option value="starttls">STARTTLS (Port 587 - Recommended)</option>
                    <option value="tls">Direct SSL / TLS (Port 465)</option>
                    <option value="none">Plain / Unencrypted (Port 25 or Local)</option>
                  </select>
                </div>

                <Field
                  label="SMTP Username / Email"
                  id="smtp-username"
                  value={smtpUsername}
                  onChange={setSmtpUsername}
                  placeholder="e.g. user@company.com"
                  disabled={!canWrite}
                />

                <Field
                  label="SMTP Password / App Password"
                  id="smtp-password"
                  type="password"
                  value={smtpPassword}
                  onChange={setSmtpPassword}
                  placeholder={
                    emailConfig?.has_password
                      ? "•••••••• (stored securely)"
                      : "Password or App Password"
                  }
                  disabled={!canWrite}
                />

                <Field
                  label="Sender Address (From)"
                  id="smtp-from"
                  value={fromEmail}
                  onChange={setFromEmail}
                  placeholder="Aegis <noreply@company.com>"
                  disabled={!canWrite}
                />

                {canWrite && (
                  <div className="sm:col-span-2 md:col-span-3 flex flex-wrap items-center gap-3 pt-2">
                    <Button type="submit" disabled={savingEmail}>
                      {savingEmail ? "Saving…" : "Save SMTP Settings"}
                    </Button>
                    {emailNotice && (
                      <span className="text-xs font-bold text-[var(--color-positive)]">
                        {emailNotice}
                      </span>
                    )}
                    {emailError && (
                      <span className="text-xs font-bold text-[var(--color-accent)]">
                        {emailError}
                      </span>
                    )}
                  </div>
                )}
              </form>
            </div>
          )}

          {emailProvider === "resend" && (
            <div className="space-y-4">
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs text-[var(--color-muted-light)] leading-relaxed">
                <span className="font-bold text-[var(--color-ink)]">Resend API:</span> Use your API key from resend.com. If you have not verified your custom domain in Resend, use <code className="text-[var(--color-ink)]">Aegis &lt;onboarding@resend.dev&gt;</code> as your From address.
              </div>

              <form onSubmit={handleSaveEmailSettings} className="grid gap-4 sm:grid-cols-2">
                <Field
                  label="Resend API Key"
                  id="resend-key"
                  type="password"
                  value={resendApiKey}
                  onChange={setResendApiKey}
                  placeholder={
                    emailConfig?.has_api_key
                      ? "re_•••••••• (stored securely)"
                      : "re_123456789..."
                  }
                  disabled={!canWrite}
                  required
                />

                <Field
                  label="Sender Address (From)"
                  id="resend-from"
                  value={fromEmail}
                  onChange={setFromEmail}
                  placeholder="Aegis <onboarding@resend.dev>"
                  disabled={!canWrite}
                />

                {canWrite && (
                  <div className="sm:col-span-2 flex flex-wrap items-center gap-3 pt-2">
                    <Button type="submit" disabled={savingEmail}>
                      {savingEmail ? "Saving…" : "Save Resend Settings"}
                    </Button>
                    {emailNotice && (
                      <span className="text-xs font-bold text-[var(--color-positive)]">
                        {emailNotice}
                      </span>
                    )}
                    {emailError && (
                      <span className="text-xs font-bold text-[var(--color-accent)]">
                        {emailError}
                      </span>
                    )}
                  </div>
                )}
              </form>
            </div>
          )}

          {emailProvider === "none" && (
            <div className="space-y-3">
              <p className="text-xs text-[var(--color-muted-light)]">
                Transactional email delivery is disabled. Member invitations will generate a direct single-use activation link that can be copied manually from the Teams page.
              </p>
              {canWrite && (
                <Button onClick={() => handleSaveEmailSettings()} disabled={savingEmail}>
                  {savingEmail ? "Saving…" : "Save Setting (Disable Email)"}
                </Button>
              )}
            </div>
          )}

          {/* Test Email Verification Box */}
          {canWrite && emailProvider !== "none" && (
            <div className="mt-6 border-t border-[var(--color-line)] pt-5">
              <div className="flex flex-wrap items-end justify-between gap-4">
                <div>
                  <h4 className="text-xs font-bold text-[var(--color-ink)]">
                    Verify Email Delivery
                  </h4>
                  <p className="text-[11px] text-[var(--color-muted-light)]">
                    Dispatch a real test message to verify your SMTP server or Resend connection.
                  </p>
                </div>
                <div className="flex flex-wrap items-end gap-2.5">
                  <div className="w-56">
                    <Field
                      label="Test Recipient (Optional)"
                      id="test-recipient"
                      type="email"
                      value={testRecipient}
                      onChange={setTestRecipient}
                      placeholder="Defaults to your email"
                    />
                  </div>
                  <Button
                    variant="secondary"
                    type="button"
                    onClick={handleSendTestEmail}
                    disabled={testingEmail}
                  >
                    {testingEmail ? "Testing…" : "Send Test Email"}
                  </Button>
                </div>
              </div>

              {testResult && (
                <div
                  className={`mt-3 rounded-xl border p-3.5 text-xs font-medium ${
                    testResult.sent
                      ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)] text-[var(--color-positive)]"
                      : "border-[var(--color-accent)] bg-[var(--color-accent-bg)] text-[var(--color-accent)]"
                  }`}
                >
                  <div className="font-bold mb-0.5">
                    {testResult.sent ? "Delivery Successful" : "Delivery Refused"}
                  </div>
                  <p className="leading-relaxed">{testResult.message}</p>
                </div>
              )}
            </div>
          )}
        </Card>
      </div>

        <Card className="p-6">
          <h3 className="text-sm font-medium text-[var(--color-ink)]">Data handling</h3>
          <p className="mt-1 text-xs text-[var(--color-muted-light)]">
            Prompt and response content is never stored unless you explicitly opt in.
          </p>

          <dl className="mt-4 space-y-3">
            <SettingRow
              label="Zero retention"
              value={organization?.zero_retention ? "Enabled" : "Disabled"}
              hint={
                organization?.zero_retention
                  ? "Caching is disabled and nothing is written. Savings come from routing alone."
                  : "Responses are cached to your organisation only. Cache keys are scoped so cross-tenant hits are impossible."
              }
            />
            <SettingRow
              label="Content capture"
              value={organization?.content_capture ? "Enabled" : "Disabled"}
              hint={
                organization?.content_capture
                  ? "Prompts and responses are stored encrypted with a key derived for this organisation."
                  : "Only operational metadata is stored: model, tokens, cost, latency, cache status."
              }
            />
          </dl>

          <p className="mt-5 rounded-[var(--radius)] border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs leading-relaxed text-[var(--color-muted-light)]">
            Changing either setting invalidates your cache and is recorded in the audit
            log. Contact support to change them, or use{" "}
            <code className="text-[var(--color-muted)]">PATCH /api/org</code>.
          </p>
        </Card>
      </div>

      {replayingTour && (
        <OnboardingTour onFinish={() => setReplayingTour(false)} />
      )}
    </>
  );
}

function SettingRow({
  label,
  value,
  hint,
  mono = false,
}: {
  label: string;
  value: string;
  hint?: string;
  mono?: boolean;
}) {
  return (
    <div>
      <div className="flex items-baseline justify-between gap-4">
        <dt className="text-sm text-[var(--color-muted-light)]">{label}</dt>
        <dd
          className={`text-sm text-[var(--color-muted)] ${mono ? "tabular" : ""}`}
        >
          {value}
        </dd>
      </div>
      {hint && (
        <p className="mt-1 text-xs leading-relaxed text-[var(--color-muted-light)]">
          {hint}
        </p>
      )}
    </div>
  );
}
