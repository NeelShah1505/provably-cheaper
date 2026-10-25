"use client";

import Link from "next/link";
import { useEffect, useState } from "react";
import {
  api,
  type OrgResponse,
  type UsageSummaryResponse,
  type ProviderCredential,
  type ModelPrice,
} from "@/lib/api";
import {
  Badge,
  Card,
  EmptyState,
  LoadFailureState,
  LoadingState,
  SectionHeader,
  Stat,
} from "@/components/ui";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import {
  formatCount,
  formatPercent,
  formatTokens,
  formatUsd,
  formatUsdCompact,
} from "@/lib/format";
import { copyToClipboard } from "@/lib/clipboard";
import { SmartRoutingGuideModal } from "@/components/smart-routing-guide";

/**
 * The overview.
 *
 * `MASTER_BUILD.md` calls this "the money page". The single number that matters is what
 * the customer *kept* - not gross savings, which flatters us by including our own fee.
 * Showing the gross figure as the headline would be the small dishonesty that makes
 * everything else on the page suspect.
 */
export default function DashboardPage() {
  const [org, setOrg] = useState<OrgResponse | null>(null);
  const [usage, setUsage] = useState<UsageSummaryResponse | null>(null);
  const [providers, setProviders] = useState<ProviderCredential[]>([]);
  const [models, setModels] = useState<ModelPrice[]>([]);
  const [copiedModelId, setCopiedModelId] = useState<string | null>(null);
  const [showRoutingGuide, setShowRoutingGuide] = useState(false);
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  const [loading, setLoading] = useState(true);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setFailure(null);

    Promise.all([
      api.org(),
      api.usageSummary(),
      api.listProviders().catch(() => ({ providers: [] })),
      api.models().catch(() => ({ models: [] })),
    ])
      .then(([orgResponse, usageResponse, provResponse, modelsResponse]) => {
        if (cancelled) return;
        setOrg(orgResponse);
        setUsage(usageResponse);
        if (provResponse?.providers) setProviders(provResponse.providers);
        if (modelsResponse?.models) setModels(modelsResponse.models);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        setFailure(describeLoadFailure(caught, "Could not load your overview."));
        setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [attempt]);

  async function handleCopy(id: string) {
    await copyToClipboard(id);
    setCopiedModelId(id);
    setTimeout(() => setCopiedModelId(null), 2000);
  }

  if (loading) {
    return <LoadingState label="Loading overview…" rows={4} />;
  }

  if (failure) {
    return (
      <>
        <SectionHeader title="Overview" />
        <LoadFailureState failure={failure} onRetry={() => setAttempt((n) => n + 1)} />
      </>
    );
  }

  const summary = usage?.summary;
  const derived = usage?.derived;
  const hasTraffic = (summary?.requests ?? 0) > 0;
  const reachableModels = models.filter((m) => m.is_reachable);

  const providerLabels: Record<string, string> = {
    openai: "OpenAI",
    anthropic: "Anthropic",
    google: "Google Gemini",
    vertex: "Google Vertex",
    zai: "Zhipu AI (GLM)",
    qwen: "Alibaba Qwen",
    nvidia: "NVIDIA NIM",
    deepseek: "DeepSeek",
    groq: "Groq",
    mistral: "Mistral",
    bedrock: "AWS Bedrock",
    minimax: "MiniMax",
    grok: "xAI Grok",
    openrouter: "OpenRouter",
    custom: "Custom Endpoint",
  };

  return (
    <>
      <SectionHeader
        title="Overview"
        description={
          org
            ? `${org.organization.name} · ${org.organization.plan} plan · last 30 days`
            : undefined
        }
        action={
          <button
            type="button"
            onClick={() => setShowRoutingGuide(true)}
            className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
          >
            <svg className="w-3.5 h-3.5 text-[var(--color-accent)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
              <circle cx="12" cy="12" r="10" />
              <path d="M12 16v-4M12 8h.01" />
            </svg>
            How Smart Routing Works
          </button>
        }
      />

      {showRoutingGuide && (
        <SmartRoutingGuideModal
          onClose={() => setShowRoutingGuide(false)}
          models={models}
        />
      )}

      {/* Active Providers & Available Models Panel */}
      <Card className="mb-6 p-5">
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[var(--color-line)] pb-3.5">
          <div className="flex items-center gap-2.5">
            <span className="flex h-3 w-3 rounded-full bg-[var(--color-positive)] animate-pulse" />
            <div>
              <h3 className="text-sm font-bold text-[var(--color-ink)] flex items-center gap-2">
                Active Providers & Available Models
                <Badge tone="success">{reachableModels.length} Models Reachable</Badge>
              </h3>
              <p className="mt-0.5 text-xs text-[var(--color-muted-light)]">
                Models accessible with your BYOK keys across your organization. Click any model ID to copy for Cline, Cursor, or your SDKs.
              </p>
            </div>
          </div>
          <div className="flex items-center gap-2">
            <Link
              href="/providers"
              className="rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1.5 font-mono text-xs font-semibold text-[var(--color-ink)] hover:border-[var(--color-ink)] hover:bg-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)] transition-all"
            >
              Configure Providers ({providers.length}) →
            </Link>
          </div>
        </div>

        {/* Connected Provider Badges */}
        <div className="mt-3.5 flex flex-wrap items-center gap-2">
          <span className="text-xs font-mono font-medium text-[var(--color-muted)]">Connected:</span>
          {providers.length === 0 ? (
            <span className="text-xs font-mono text-[var(--color-muted-light)]">
              No BYOK keys connected yet (routing on shared fallbacks). Add a key in <Link href="/providers" className="underline text-[var(--color-accent)]">Providers</Link> to unlock full model access.
            </span>
          ) : (
            providers.map((p) => (
              <span
                key={p.id}
                className="inline-flex items-center gap-1.5 rounded-full border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-0.5 text-xs font-medium text-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)]"
              >
                <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />
                {providerLabels[p.provider] || p.provider}
                {p.last_test_ok && (
                  <svg className="w-2.5 h-2.5 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                    <polyline points="20 6 9 17 4 12" />
                  </svg>
                )}
              </span>
            ))
          )}
        </div>

        {/* Reachable Models Quick Chips */}
        {reachableModels.length > 0 && (
          <div className="mt-4">
            <div className="mb-2 flex items-center justify-between text-xs text-[var(--color-muted-light)]">
              <span className="font-mono text-[11px]">Ready-to-Route Models (1-Click Copy):</span>
              <Link href="/models" className="font-mono text-[11px] text-[var(--color-accent)] hover:underline">
                View pricing ledger for all {reachableModels.length} models →
              </Link>
            </div>
            <div className="flex flex-wrap gap-1.5">
              {reachableModels.slice(0, 16).map((m) => {
                const isCopied = copiedModelId === m.model_id;
                return (
                  <button
                    key={m.model_id}
                    type="button"
                    onClick={() => handleCopy(m.model_id)}
                    title={`Click to copy "${m.model_id}" into your client`}
                    className="inline-flex items-center gap-1.5 rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1 font-mono text-[11px] text-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)] hover:border-[var(--color-ink)] transition-colors cursor-pointer"
                  >
                    <span className="font-bold">{m.model_id}</span>
                    <span className="text-[10px] text-[var(--color-muted)]">
                      · {formatUsd(m.blended_per_mtok_mc)}/M
                    </span>
                    {isCopied ? (
                      <span className="inline-flex items-center gap-1 text-[10px] text-[var(--color-positive)] font-bold">
                        <svg className="w-2.5 h-2.5 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                          <polyline points="20 6 9 17 4 12" />
                        </svg>
                        copied
                      </span>
                    ) : (
                      <svg className="w-3 h-3 text-[var(--color-muted-light)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                        <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z" />
                      </svg>
                    )}
                  </button>
                );
              })}
              {reachableModels.length > 16 && (
                <Link
                  href="/providers"
                  className="inline-flex items-center rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-1 font-mono text-[11px] font-bold text-[var(--color-accent)] hover:underline"
                >
                  +{reachableModels.length - 16} more reachable models…
                </Link>
              )}
            </div>
          </div>
        )}
      </Card>

      {!hasTraffic ? (
        <Card>
          <EmptyState
            title="No requests yet"
            description="Point a client at the gateway and your first request will appear here within seconds, along with what it cost and what it saved."
            action={
              <Link
                href="/keys"
                className="inline-block rounded-[var(--radius)] bg-[var(--color-accent)] px-3 py-1.5 text-sm font-medium text-[var(--color-surface)]"
              >
                Create an API key
              </Link>
            }
          />
        </Card>
      ) : (
        <>
          {/* The headline: what the customer kept, after our fee. */}
          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
            <Stat
              label="Net Saved"
              value={formatUsdCompact(derived?.customer_net_mc ?? 0)}
              sublabel={`after Aegis ${((org?.organization.savings_share_bp ?? 0) / 100).toFixed(0)}% performance fee`}
              accent
            />
            <Stat
              label="Actual Spend"
              value={formatUsdCompact(summary?.actual_cost_mc ?? 0)}
              sublabel={`vs ${formatUsd(summary?.baseline_cost_mc ?? 0)} unoptimized baseline`}
            />
            <Stat
              label="Total Requests"
              value={formatCount(summary?.requests ?? 0)}
              sublabel={`${formatPercent(derived?.cache_hit_rate ?? 0)} served via 0ms cache`}
            />
            <Stat
              label="Cost Reduction"
              value={formatPercent(derived?.savings_percent ?? 0)}
              sublabel="total budget saved"
            />
          </div>

          {/* The full arithmetic, unaggregated. Anyone can check it. */}
          <Card className="mt-6 p-6">
            <h3 className="text-sm font-medium text-[var(--color-ink)]">
              Financial Optimization & Savings Ledger
            </h3>
            <p className="mt-1 text-xs text-[var(--color-muted-light)]">
              Verifiable accounting of cost reduction across semantic caching, intelligent model routing, and prompt compression.
            </p>

            <dl className="mt-5 space-y-3">
              <LedgerRow
                label="Unoptimized Baseline Cost (what requests would cost on requested frontier models)"
                value={formatUsd(summary?.baseline_cost_mc ?? 0)}
              />
              <LedgerRow
                label="Actual Provider Spend (direct upstream charges on your BYOK keys)"
                value={`− ${formatUsd(summary?.actual_cost_mc ?? 0)}`}
              />
              <div className="border-t border-[var(--color-line)] pt-3">
                <LedgerRow
                  label="Gross Savings Avoided (total optimization delta)"
                  value={formatUsd(summary?.gross_savings_mc ?? 0)}
                  emphasis
                />
              </div>
              <LedgerRow
                label={`Aegis Software Fee (${((org?.organization.savings_share_bp ?? 0) / 100).toFixed(0)}% performance share)`}
                value={`− ${formatUsd(summary?.aegis_fee_mc ?? 0)}`}
              />
              <div className="border-t border-[var(--color-line)] pt-3">
                <LedgerRow
                  label="Your Net Bottom-Line Savings"
                  value={formatUsd(derived?.customer_net_mc ?? 0)}
                  emphasis
                  accent
                />
              </div>
            </dl>
          </Card>

          <div className="mt-6 grid gap-4 sm:grid-cols-3">
            <Card className="p-5">
              <div className="text-xs uppercase tracking-wide text-[var(--color-muted-light)]">
                Tokens processed
              </div>
              <div className="tabular mt-2 text-xl text-[var(--color-ink)]">
                {formatTokens(
                  (summary?.input_tokens ?? 0) + (summary?.output_tokens ?? 0),
                )}
              </div>
              <div className="mt-1 text-xs text-[var(--color-muted-light)]">
                {formatTokens(summary?.input_tokens ?? 0)} in ·{" "}
                {formatTokens(summary?.output_tokens ?? 0)} out
              </div>
            </Card>

            <Card className="p-5">
              <div className="text-xs uppercase tracking-wide text-[var(--color-muted-light)]">
                Cache hits
              </div>
              <div className="tabular mt-2 text-xl text-[var(--color-ink)]">
                {formatCount(summary?.cache_hits ?? 0)}
              </div>
              <div className="mt-1 text-xs text-[var(--color-muted-light)]">
                served without an upstream call
              </div>
            </Card>

            <Card className="p-5">
              <div className="text-xs uppercase tracking-wide text-[var(--color-muted-light)]">
                This month
              </div>
              <div className="tabular mt-2 text-xl text-[var(--color-ink)]">
                {formatCount(org?.usage.month_to_date_requests ?? 0)}
              </div>
              <div className="mt-1 text-xs text-[var(--color-muted-light)]">
                requests month to date
              </div>
            </Card>
          </div>
        </>
      )}
    </>
  );
}

function LedgerRow({
  label,
  value,
  emphasis = false,
  accent = false,
}: {
  label: string;
  value: string;
  emphasis?: boolean;
  accent?: boolean;
}) {
  return (
    <div className="flex items-baseline justify-between gap-6">
      <dt
        className={`text-sm ${
          emphasis ? "text-[var(--color-ink)]" : "text-[var(--color-muted-light)]"
        }`}
      >
        {label}
      </dt>
      <dd
        className={`tabular shrink-0 ${
          accent
            ? "text-[var(--color-accent)]"
            : emphasis
              ? "text-[var(--color-ink)]"
              : "text-[var(--color-muted)]"
        }`}
      >
        {value}
      </dd>
    </div>
  );
}
