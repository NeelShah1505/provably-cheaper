"use client";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  type BillingPlan,
  type ChargebackReport,
  type CreditsResponse,
  type UsageSummaryResponse,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  LoadFailureState,
  LoadingState,
  SectionHeader,
  Stat,
  TableShell,
  Td,
  Th,
  LinkButton,
} from "@/components/ui";
import { formatCount, formatPercent, formatUsd } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import { copyToClipboard } from "@/lib/clipboard";

// The old line - "a share of the savings it produced, and nothing when it produced none"
// - left out the plan fee shown in the card right below it, and "they never pass through
// us" is untrue for an organisation running on the shared keys.
const DESCRIPTION =
  "Your plan fee, plus a share of measured savings. With your own provider keys (BYOK), each provider bills you directly for its usage.";

/**
 * Billing, credits and chargeback.
 *
 * The number that matters on this page is the customer net, not the fee. Aegis charges a
 * share of savings it created, so the honest framing is "you kept X after we took Y" -
 * and if that number is ever negative or zero the page should say so plainly rather than
 * showing a large gross-savings figure and hoping nobody subtracts.
 */
export default function BillingPage() {
  const { canWrite } = useAuth();
  const [plan, setPlan] = useState<BillingPlan | null>(null);
  const [usage, setUsage] = useState<UsageSummaryResponse | null>(null);
  const [credits, setCredits] = useState<CreditsResponse | null>(null);
  const [chargeback, setChargeback] = useState<ChargebackReport | null>(null);
  // "Nothing to attribute yet" is false when the report failed to load; the section shows
  // the failure with a retry instead, and the plan and usage figures above stay.
  const [chargebackFailed, setChargebackFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<LoadFailure | null>(null);

  const [referralCode, setReferralCode] = useState("");
  const [claiming, setClaiming] = useState(false);
  const [claimNotice, setClaimNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  async function load() {
    setFailure(null);
    try {
      const [planResponse, usageResponse] = await Promise.all([
        api.billingPlan(),
        api.usageSummary(),
      ]);
      setPlan(planResponse);
      setUsage(usageResponse);

      // Credits and chargeback are supplementary. A failure in either should not blank
      // out the plan and usage figures, which are the reason someone opened this page.
      const [creditResult, chargebackResult] = await Promise.allSettled([
        api.credits(),
        api.chargeback(),
      ]);
      if (creditResult.status === "fulfilled") setCredits(creditResult.value);
      if (chargebackResult.status === "fulfilled") {
        setChargeback(chargebackResult.value);
        setChargebackFailed(false);
      } else {
        setChargebackFailed(true);
      }
    } catch (caught) {
      setFailure(describeLoadFailure(caught, "Could not load billing."));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    void load();
  }, []);

  // `?upgrade=<plan>` arrives from signup when someone picked a paid plan; `?checkout=`
  // from Stripe's return URLs. Read from window rather than useSearchParams so this
  // client page needs no Suspense boundary.
  const [upgradeTarget, setUpgradeTarget] = useState<string | null>(null);
  const [checkoutResult, setCheckoutResult] = useState<string | null>(null);
  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    setUpgradeTarget(params.get("upgrade"));
    setCheckoutResult(params.get("checkout"));
  }, []);

  async function handleClaim(event: React.FormEvent) {
    event.preventDefault();
    if (!referralCode.trim()) return;

    setClaiming(true);
    setClaimNotice(null);
    try {
      const result = await api.claimReferral(referralCode.trim());
      setClaimNotice(result.message);
      setReferralCode("");
      setCredits(await api.credits());
    } catch (caught) {
      setClaimNotice(
        caught instanceof ApiError ? caught.message : "Could not claim that code.",
      );
    } finally {
      setClaiming(false);
    }
  }

  async function copyReferral() {
    if (!credits) return;
    // lib/clipboard falls back when the Clipboard API is unavailable or denied; if both
    // fail, say nothing - the URL is on screen and can be selected by hand.
    if (await copyToClipboard(credits.referral_url)) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    }
  }

  if (loading) {
    return (
      <>
        <SectionHeader eyebrow="Account" title="Billing and credits" />
        <LoadingState label="Loading billing…" rows={4} />
      </>
    );
  }

  if (failure) {
    return (
      <>
        <SectionHeader eyebrow="Account" title="Billing and credits" />
        <LoadFailureState
          failure={failure}
          onRetry={() => {
            setLoading(true);
            void load();
          }}
        />
      </>
    );
  }

  const summary = usage?.summary;
  const netKept = usage?.derived.customer_net_mc ?? 0;

  return (
    <>
      <SectionHeader
        eyebrow="Account"
        title="Billing and credits"
        description={DESCRIPTION}
      />

      {checkoutResult === "success" && (
        <Card className="mb-6 p-4 text-xs font-bold text-[var(--color-ink)]">
          Payment received. Your plan updates as soon as Stripe confirms the subscription,
          usually within a few seconds. Refresh this page if it still shows the old plan.
        </Card>
      )}
      {checkoutResult === "cancelled" && (
        <Card className="mb-6 p-4 text-xs font-medium text-[var(--color-muted)]">
          Checkout was cancelled. Nothing was charged; you&apos;re still on your current plan.
        </Card>
      )}

      {plan && upgradeTarget && upgradeTarget !== plan.plan && (
        <UpgradeCard target={upgradeTarget} canWrite={canWrite} />
      )}

      {plan && (
        <Card className="mb-6 p-5">
          <div className="flex flex-wrap items-start justify-between gap-4">
            <div>
              <div className="flex items-center gap-2">
                <h2 className="text-lg font-bold capitalize text-[var(--color-ink)]">
                  {plan.plan} plan
                </h2>
                <Badge tone="accent" size="sm">
                  {plan.savings_share_percent}% of savings
                </Badge>
              </div>
              <p className="mt-1 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                {plan.subscription_mc > 0
                  ? `${formatUsd(plan.subscription_mc)} per month, plus ${plan.savings_share_percent}% of measured savings.`
                  : `No subscription fee. You pay ${plan.savings_share_percent}% of measured savings.`}
              </p>
            </div>
            <dl className="flex flex-wrap gap-x-8 gap-y-3">
              <div>
                <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                  Rate limit
                </dt>
                <dd className="font-mono text-sm font-bold text-[var(--color-ink)]">
                  {formatCount(plan.limits.requests_per_minute)}/min
                </dd>
              </div>
              <div>
                <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                  Monthly allowance
                </dt>
                <dd className="font-mono text-sm font-bold text-[var(--color-ink)]">
                  {plan.limits.monthly_request_allowance === null
                    ? "unlimited"
                    : formatCount(plan.limits.monthly_request_allowance)}
                </dd>
              </div>
              <div>
                <dt className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                  BYOK
                </dt>
                <dd className="font-mono text-sm font-bold text-[var(--color-ink)]">
                  {plan.limits.byok ? "included" : "not on this plan"}
                </dd>
              </div>
            </dl>
          </div>
        </Card>
      )}

      {summary && (
        <div className="mb-8 grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
          <Stat
            label="Would have cost"
            value={formatUsd(summary.baseline_cost_mc)}
            sublabel="At the model you asked for"
          />
          <Stat
            label="Actually cost"
            value={formatUsd(summary.actual_cost_mc)}
            sublabel="On the models that served"
          />
          <Stat
            label="Aegis fee"
            value={formatUsd(summary.aegis_fee_mc)}
            sublabel={`${plan?.savings_share_percent ?? 0}% of gross savings`}
          />
          <Stat
            label="You kept"
            value={formatUsd(netKept)}
            sublabel={`${formatPercent(usage.derived.savings_percent)} gross saving, before the fee`}
            accent
          />
        </div>
      )}

      {credits && (
        <Card className="mb-8 p-5">
          <div className="flex flex-wrap items-start justify-between gap-4">
            <div className="min-w-0">
              <h2 className="text-sm font-bold text-[var(--color-ink)]">Referral credit</h2>
              <p className="mt-1 max-w-xl text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                {credits.terms} Each side receives{" "}
                {formatUsd(credits.credit_per_referral_mc)}, applied against future Aegis
                fees.
              </p>
            </div>
            <div className="sm:text-right">
              <div className="text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                Available credit
              </div>
              <div className="font-mono text-2xl font-bold text-[var(--color-ink)]">
                {formatUsd(credits.balance_mc)}
              </div>
            </div>
          </div>

          {/* `min-w-0` on each column: a grid item's automatic minimum is its min-content
              width, which for the one-line referral URL is the whole URL - the column grew
              to fit it and the page scrolled 209px sideways at 390px (live QA,
              2026-10-25), truncate or not. */}
          <div className="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div className="min-w-0">
              <div className="mb-1.5 text-xs font-bold text-[var(--color-muted)]">
                Your referral link
              </div>
              <div className="flex gap-2">
                <code className="min-w-0 flex-1 truncate rounded-xl border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-[11px] text-[var(--color-muted)]">
                  {credits.referral_url}
                </code>
                <Button variant="secondary" onClick={copyReferral}>
                  {copied ? "Copied" : "Copy"}
                </Button>
              </div>
            </div>

            {canWrite ? (
              <form onSubmit={handleClaim} className="min-w-0">
                <label
                  htmlFor="referral-code"
                  className="mb-1.5 block text-xs font-bold text-[var(--color-muted)]"
                >
                  Have a code?
                </label>
                <div className="flex gap-2">
                  <input
                    id="referral-code"
                    value={referralCode}
                    onChange={(event) => setReferralCode(event.target.value)}
                    placeholder="their-org-slug"
                    className="min-w-0 flex-1 rounded-xl border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-2 font-mono text-[11px] text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none focus:ring-1 focus:ring-[var(--color-accent)]"
                  />
                  <Button
                    type="submit"
                    variant="secondary"
                    disabled={claiming || !referralCode.trim()}
                  >
                    {claiming ? "Claiming…" : "Claim"}
                  </Button>
                </div>
                {claimNotice && (
                  <p className="mt-1.5 text-[11px] font-bold text-[var(--color-muted)]">
                    {claimNotice}
                  </p>
                )}
              </form>
            ) : (
              <p className="text-[11px] font-medium text-[var(--color-muted-light)]">
                Only an owner or admin can claim a referral credit.
              </p>
            )}
          </div>
        </Card>
      )}

      <div className="mb-3 flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-sm font-bold text-[var(--color-ink)]">Chargeback by cost center</h2>
          <p className="mt-0.5 text-xs font-medium text-[var(--color-muted-light)]">
            Spend attributed to projects, for internal recharge. Export as CSV for a
            finance system.
          </p>
        </div>
        <a
          href={api.chargebackCsvUrl()}
          className="inline-flex items-center gap-2 rounded-xl border border-[var(--color-ink)] bg-[var(--color-surface)] px-5 py-2.5 text-xs font-bold text-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)] transition-all hover:bg-[var(--color-surface2)]"
        >
          Download CSV
        </a>
      </div>

      {chargebackFailed ? (
        <ErrorState
          message="Could not load the chargeback report. The figures above are unaffected."
          onRetry={() => void load()}
        />
      ) : !chargeback || chargeback.lines.length === 0 ? (
        <EmptyState
          title="Nothing to attribute yet"
          // Members and viewers cannot create projects or assign keys, so they get who can
          // instead of a create-style action (as the budgets and providers empty states do).
          description={
            canWrite
              ? "Spend is attributed through the project an API key belongs to. Create projects and assign keys to them to get a breakdown here."
              : "Spend is attributed through the project an API key belongs to. An owner or admin can create projects and assign keys to them to get a breakdown here."
          }
          action={
            canWrite ? (
              <LinkButton href="/team">Go to Projects &amp; People</LinkButton>
            ) : (
              <LinkButton href="/team" variant="secondary">See who can</LinkButton>
            )
          }
        />
      ) : (
        <>
          <TableShell>
            <thead>
              <tr>
                <Th>Cost center</Th>
                <Th align="right">Requests</Th>
                <Th align="right">Spend</Th>
                <Th align="right">Saved</Th>
                <Th align="right">Aegis fee</Th>
                <Th align="right">Share</Th>
              </tr>
            </thead>
            <tbody>
              {chargeback.lines.map((line) => (
                <tr key={line.cost_center}>
                  <Td>{line.cost_center}</Td>
                  <Td align="right" mono>
                    {formatCount(line.requests)}
                  </Td>
                  <Td align="right" mono>
                    {formatUsd(line.spend_mc)}
                  </Td>
                  <Td align="right" mono>
                    {formatUsd(line.savings_mc)}
                  </Td>
                  <Td align="right" mono muted>
                    {formatUsd(line.fee_mc)}
                  </Td>
                  <Td align="right" mono muted>
                    {line.share_percent.toFixed(1)}%
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableShell>

          {chargeback.unattributed_mc > 0 && (
            <p className="mt-3 text-[11px] font-medium leading-relaxed text-[var(--color-muted-light)]">
              {formatUsd(chargeback.unattributed_mc)} of spend could not be attributed to
              a cost center, because the API keys behind it are not assigned to a project.
              It is reported separately rather than spread across the lines above.
            </p>
          )}
        </>
      )}
    </>
  );
}

// Empty is unset: an unset build ARG arrives as an empty string.
const SALES_EMAIL = process.env.NEXT_PUBLIC_SALES_EMAIL || "sales@aegis.dev";

/**
 * Finish the upgrade a user chose at signup. Pro and Team go to Stripe Checkout; the plan
 * only changes once Stripe's webhook confirms payment, never from this page. Enterprise is
 * sales-assisted.
 */
function UpgradeCard({ target, canWrite }: { target: string; canWrite: boolean }) {
  const [starting, setStarting] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const label = target.charAt(0).toUpperCase() + target.slice(1);
  const selfServe = target === "pro" || target === "team";

  async function startCheckout() {
    if (target !== "pro" && target !== "team") return;
    setStarting(true);
    setProblem(null);
    try {
      const { checkout_url } = await api.checkout(target);
      window.location.assign(checkout_url);
    } catch (caught) {
      setProblem(
        caught instanceof ApiError
          ? caught.message
          : "Could not reach the server. Check your connection and try again.",
      );
      setStarting(false);
    }
  }

  return (
    <Card className="mb-6 p-5">
      <h2 className="text-sm font-bold text-[var(--color-ink)]">Activate {label}</h2>
      <p className="mt-1 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
        {selfServe
          ? `Your organisation is ready on the Free plan. Check out to switch it to ${label}; you can cancel any time.`
          : "Enterprise includes SSO, SCIM, audit export, data residency and an SLA, and is set up with our team."}
      </p>
      {problem && (
        <div className="mt-3">
          <ErrorState message={`${problem} You can also reach us at ${SALES_EMAIL}.`} />
        </div>
      )}
      <div className="mt-4 flex flex-wrap gap-3">
        {selfServe ? (
          <Button onClick={startCheckout} disabled={starting || !canWrite}>
            {starting ? "Opening checkout…" : `Continue to ${label} checkout`}
          </Button>
        ) : (
          <a
            href={`mailto:${SALES_EMAIL}?subject=${encodeURIComponent("Aegis Enterprise")}`}
            className="inline-flex items-center justify-center rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-ink)] px-5 py-2.5 text-xs font-bold text-[var(--color-surface)]"
          >
            Contact sales
          </a>
        )}
      </div>
      {!canWrite && selfServe && (
        <p className="mt-3 text-xs font-medium text-[var(--color-muted)]">
          Only an owner or admin can change the plan.
        </p>
      )}
    </Card>
  );
}
