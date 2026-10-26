"use client";

export const dynamic = "force-dynamic";

import { useEffect, useMemo, useState } from "react";
import { api, UNREACHABLE_LABELS, type ModelPrice } from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  LoadFailureState,
  LoadingState,
  SectionHeader,
  TableShell,
  Td,
  Th,
  LinkButton,
} from "@/components/ui";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import { SmartRoutingGuideModal } from "@/components/smart-routing-guide";
import { ModelModalityBadge } from "@/components/model-modality-badge";
import { copyToClipboard as universalCopy } from "@/lib/clipboard";

// Wire values from `ModelTier::as_str()` (apps/gateway/src/types.rs) - must match exactly,
// or a filter button silently matches nothing. Previously "economy"/"standard", which never
// matched the real "cheap"/"mid" the API sends, so two of four buttons always showed an
// empty table.
const TIERS = ["all", "cheap", "mid", "premium", "frontier"] as const;
type Tier = (typeof TIERS)[number];

/** Customer-facing label for a tier button - the wire value stays the comparison key. */
const TIER_LABELS: Record<Tier, string> = {
  all: "All",
  cheap: "Economy",
  mid: "Standard",
  premium: "Premium",
  frontier: "Frontier",
};

/**
 * The model catalogue, framed as a substitution question.
 *
 * A price list on its own answers nothing useful - nobody memorises dollars per million
 * tokens. What a customer actually wants to know is: if the router moves off this model,
 * what does it move to, and what does that save? So every row carries the cheapest
 * equivalent in its own tier and the resulting percentage, which is precisely the
 * comparison the router makes.
 */
export default function ModelsPage() {
  const [models, setModels] = useState<ModelPrice[]>([]);
  const [configuredProviders, setConfiguredProviders] = useState<string[]>([]);
  const [plan, setPlan] = useState<string>("free");
  const [planTierCeiling, setPlanTierCeiling] = useState<Tier | null>(null);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  // Bumped by "Try again": re-runs the load without a full page reload.
  const [attempt, setAttempt] = useState(0);
  const [tier, setTier] = useState<Tier>("all");
  const [showRetired, setShowRetired] = useState(false);
  const [reachableOnly, setReachableOnly] = useState(false);
  const [showGuide, setShowGuide] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [copiedModelId, setCopiedModelId] = useState<string | null>(null);

  function copyToClipboard(text: string) {
    void universalCopy(text);
    setCopiedModelId(text);
    setTimeout(() => setCopiedModelId(null), 2000);
  }

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setFailure(null);
    api
      .models()
      .then((response) => {
        if (!cancelled) {
          setModels(response.models);
          const provs = response.configured_providers ?? [];
          setConfiguredProviders(provs);
          setPlan(response.plan);
          setPlanTierCeiling(response.plan_tier_ceiling);
          if (provs.length > 0) {
            setReachableOnly(true);
          }
        }
      })
      .catch((caught: unknown) => {
        if (!cancelled) {
          setFailure(describeLoadFailure(caught, "Could not load the model catalogue."));
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [attempt]);

  const visible = useMemo(
    () =>
      models.filter((model) => {
        if (tier !== "all" && model.tier !== tier) return false;
        if (!showRetired && !model.is_active) return false;
        if (reachableOnly && configuredProviders.length > 0 && !model.is_reachable) return false;
        if (searchQuery.trim()) {
          const q = searchQuery.toLowerCase().trim();
          if (!model.model_id.toLowerCase().includes(q) && !model.provider.toLowerCase().includes(q)) {
            return false;
          }
        }
        return true;
      }),
    [models, tier, showRetired, reachableOnly, configuredProviders, searchQuery],
  );

  const retiredCount = models.filter((model) => !model.is_active).length;
  const reachableCount = models.filter(
    (model) => model.is_reachable && (showRetired || model.is_active),
  ).length;

  // Tier totals count what the list shows: /api/models also returns retired, alias and
  // unverified rows, which inflated every "N of M" while "show retired" was off.
  const shown = models.filter((m) => showRetired || m.is_active);
  const tier1Models = shown.filter((m) => m.tier === "cheap");
  const tier1Reachable = tier1Models.filter((m) => m.is_reachable).length;

  const tier2Models = shown.filter((m) => m.tier === "mid");
  const tier2Reachable = tier2Models.filter((m) => m.is_reachable).length;

  const tier3Models = shown.filter((m) => m.tier === "frontier" || m.tier === "premium");
  const tier3Reachable = tier3Models.filter((m) => m.is_reachable).length;

  const header = (
    <SectionHeader
      eyebrow="Catalogue"
      title="Models and pricing"
      description="Every model Aegis can route to, priced per million tokens at a 3:1 input-to-output blend. Models matching your configured provider API keys are highlighted as reachable."
      action={
        <button
          type="button"
          onClick={() => setShowGuide(true)}
          className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
        >
          <svg className="w-3.5 h-3.5 text-[var(--color-accent)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
            <circle cx="12" cy="12" r="10" />
            <path d="M12 16v-4M12 8h.01" />
          </svg>
          How routing works
        </button>
      }
    />
  );

  // A failed load replaces the page: the tier cards, filters and table below all read the
  // catalogue, and showing them at "0 reachable of 0" under the error read as an empty
  // catalogue rather than an unloaded one.
  if (failure) {
    return (
      <>
        {header}
        <LoadFailureState failure={failure} onRetry={() => setAttempt((n) => n + 1)} />
      </>
    );
  }

  return (
    <>
      {header}

      {showGuide && (
        <SmartRoutingGuideModal
          onClose={() => setShowGuide(false)}
          models={models}
          configuredProviders={configuredProviders}
        />
      )}

      {configuredProviders.length > 0 && (
        <div className="mb-4 flex flex-wrap items-center justify-between gap-3 rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_var(--shadow-color)]">
          <div className="flex items-center gap-2">
            <span className="flex h-2.5 w-2.5 rounded-full bg-[var(--color-positive)] animate-pulse" />
            <span className="text-xs font-bold text-[var(--color-ink)]">
              Active Provider Keys:
            </span>
            <div className="flex flex-wrap gap-1.5">
              {configuredProviders.map((p) => (
                <Badge key={p} tone="accent" size="sm">
                  {p}
                </Badge>
              ))}
            </div>
          </div>
          <span className="text-xs font-medium text-[var(--color-muted)]">
            Routing can choose among the {reachableCount} active models these keys reach.
          </span>
        </div>
      )}

      {/* The three tier groups. Each card's price range is computed from the catalogue
          rows themselves (priceRange below), not a fixed "Sub-$1/Mtok" claim that drifts
          as prices change. */}
      <div className="mb-6 grid grid-cols-1 gap-3 sm:grid-cols-3">
        <button
          type="button"
          onClick={() => setTier(tier === "cheap" ? "all" : "cheap")}
          className={`text-left rounded-xl border-2 p-3.5 transition-all cursor-pointer ${
            tier === "cheap"
              ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]/50 shadow-[3px_3px_0_0_var(--color-positive)]"
              : "border-[var(--color-positive)]/30 bg-[var(--color-positive-bg)]/20 hover:border-[var(--color-positive)] hover:bg-[var(--color-positive-bg)]/30"
          }`}
        >
          <div className="flex items-center justify-between">
            <span className="font-mono text-[10px] font-black uppercase tracking-wider text-[var(--color-positive)]">Tier 1 · Economy</span>
            <span className="rounded-full bg-[var(--color-positive)] px-1.5 py-0.5 font-mono text-[10px] font-bold text-[var(--color-surface)]">
              {tier1Reachable} of {tier1Models.length} reachable
            </span>
          </div>
          <div className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Cheap / Economy</div>
          <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
            {priceRange(tier1Models)} · short, simple requests: summaries, extraction, quick answers
          </p>
        </button>

        <button
          type="button"
          onClick={() => setTier(tier === "mid" ? "all" : "mid")}
          className={`text-left rounded-xl border-2 p-3.5 transition-all cursor-pointer ${
            tier === "mid"
              ? "border-[var(--color-amber)] bg-[var(--color-amber-bg)]/50 shadow-[3px_3px_0_0_var(--color-amber)]"
              : "border-[var(--color-amber)]/30 bg-[var(--color-amber-bg)]/20 hover:border-[var(--color-amber)] hover:bg-[var(--color-amber-bg)]/30"
          }`}
        >
          <div className="flex items-center justify-between">
            <span className="font-mono text-[10px] font-black uppercase tracking-wider text-[var(--color-amber)]">Tier 2 · Balanced</span>
            <span className="rounded-full bg-[var(--color-amber)] px-1.5 py-0.5 font-mono text-[10px] font-bold text-[var(--color-surface)]">
              {tier2Reachable} of {tier2Models.length} reachable
            </span>
          </div>
          <div className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Mid / Balanced</div>
          <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
            {priceRange(tier2Models)} · code, longer context, multi-turn work and tool calls
          </p>
        </button>

        <button
          type="button"
          onClick={() => setTier(tier === "frontier" || tier === "premium" ? "all" : "frontier")}
          className={`text-left rounded-xl border-2 p-3.5 transition-all cursor-pointer ${
            tier === "frontier" || tier === "premium"
              ? "border-[var(--color-accent)] bg-[var(--color-accent-bg)]/50 shadow-[3px_3px_0_0_var(--color-accent)]"
              : "border-[var(--color-accent)]/30 bg-[var(--color-accent-bg)]/20 hover:border-[var(--color-accent)] hover:bg-[var(--color-accent-bg)]/30"
          }`}
        >
          <div className="flex items-center justify-between">
            <span className="font-mono text-[10px] font-black uppercase tracking-wider text-[var(--color-accent)]">Tier 3 · Frontier</span>
            <span className="rounded-full bg-[var(--color-accent)] px-1.5 py-0.5 font-mono text-[10px] font-bold text-[var(--color-surface)]">
              {tier3Reachable} of {tier3Models.length} reachable
            </span>
          </div>
          <div className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Frontier / Quality</div>
          <p className="mt-0.5 text-[11px] text-[var(--color-muted)]">
            {priceRange(tier3Models)} · the hardest requests: multi-step reasoning and analysis
          </p>
        </button>
      </div>

      {planTierCeiling && (
        <div className="mb-6 rounded-2xl border-[1.5px] border-[var(--color-line-dark)] bg-[var(--color-surface2)] p-4">
          <p className="text-xs font-bold text-[var(--color-ink)]">
            Your {plan} plan routes at {TIER_LABELS[planTierCeiling]} or below.
          </p>
          <p className="mt-1 text-xs font-medium text-[var(--color-muted)]">
            Every model below is listed for comparison, whether or not your plan can be
            routed there - a request naming one marked{" "}
            <span className="font-bold">above your plan</span> is not refused, it is
            silently served by the best model your plan allows instead. Upgrade to route
            to it directly.
          </p>
        </div>
      )}

      <Card className="mb-6 p-4">
        <div className="flex flex-wrap items-center gap-3">
          {/* flex-wrap: five tier buttons are wider than a 390px screen's card, and
              without wrapping they pushed the page 8px sideways (live QA 2026-10-25). */}
          <div
            className="flex flex-wrap gap-1 rounded-xl border border-[var(--color-ink)] bg-[var(--color-surface2)] p-1"
            role="group"
            aria-label="Filter by tier"
          >
            {TIERS.map((option) => (
              <button
                key={option}
                type="button"
                onClick={() => setTier(option)}
                aria-pressed={tier === option}
                className={`rounded-lg px-3 py-1.5 text-xs font-bold capitalize transition-colors cursor-pointer ${
                  tier === option
                    ? "border border-[var(--color-ink)] bg-[var(--color-surface)] text-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)]"
                    : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                }`}
              >
                {TIER_LABELS[option]}
              </button>
            ))}
          </div>

          <div className="relative min-w-0 flex-1 basis-48 sm:max-w-xs">
            <input
              type="search"
              aria-label="Search models or providers"
              placeholder="Search models or providers..."
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              className="w-full rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1.5 text-xs text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)] focus:border-[var(--color-ink)]"
            />
            {searchQuery && (
              <button
                type="button"
                onClick={() => setSearchQuery("")}
                className="absolute right-2 top-1/2 -translate-y-1/2 text-xs font-bold text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
              >
                Clear
              </button>
            )}
          </div>

          {configuredProviders.length > 0 && (
            <label className="flex items-center gap-2 text-xs font-bold text-[var(--color-ink)] cursor-pointer">
              <input
                type="checkbox"
                checked={reachableOnly}
                onChange={(event) => setReachableOnly(event.target.checked)}
                className="h-3.5 w-3.5 accent-[var(--color-accent)]"
              />
              Reachable only ({reachableCount})
            </label>
          )}

          {retiredCount > 0 && (
            <label className="flex items-center gap-2 text-xs font-bold text-[var(--color-muted)] cursor-pointer">
              <input
                type="checkbox"
                checked={showRetired}
                onChange={(event) => setShowRetired(event.target.checked)}
                className="h-3.5 w-3.5 accent-[var(--color-accent)]"
              />
              Show {retiredCount} retired model{retiredCount === 1 ? "" : "s"}
            </label>
          )}

          <span className="ml-auto font-mono text-[11px] font-bold text-[var(--color-muted-light)]">
            {visible.length} shown
          </span>
        </div>
      </Card>

      {loading ? (
        <LoadingState label="Loading catalogue…" rows={6} />
      ) : visible.length === 0 ? (
        <EmptyState
          title={models.length === 0 ? "The catalogue is empty" : "No models match these filters"}
          description={
            models.length === 0
              ? "The gateway's pricing table has no models yet. Once it loads, every model Aegis can route to is listed here with its price."
              : reachableOnly && configuredProviders.length > 0
                ? "Nothing reachable with your current provider keys matches. Include unreachable models, or add a key for another provider."
                : "Try a different tier, include retired models, or clear the search."
          }
          action={
            models.length === 0 ? (
              <LinkButton href="/providers">Go to Providers</LinkButton>
            ) : (
              <Button
                variant="secondary"
                onClick={() => {
                  setTier("all");
                  setSearchQuery("");
                  setReachableOnly(false);
                  setShowRetired(true);
                }}
              >
                Clear filters
              </Button>
            )
          }
        />
      ) : (
        <TableShell>
          <thead>
            <tr>
              <Th>Model &amp; Modality</Th>
              <Th>Provider</Th>
              <Th>Reachability</Th>
              <Th>Tier</Th>
              <Th align="right">Input /Mtok</Th>
              <Th align="right">Output /Mtok</Th>
              <Th align="right">Blended</Th>
              <Th align="right">Best in tier</Th>
              <Th align="right">Save %</Th>
              <Th align="right">Context</Th>
            </tr>
          </thead>
          <tbody>
            {visible.map((model) => (
              <tr key={`${model.provider}:${model.model_id}`}>
                <Td>
                  <div className="flex items-center gap-2">
                    <span className="font-mono font-bold text-[var(--color-ink)]">{model.model_id}</span>
                    <button
                      type="button"
                      onClick={() => copyToClipboard(model.model_id)}
                      title="Copy Model ID for API calls"
                      className="rounded p-0.5 text-[var(--color-muted-light)] hover:text-[var(--color-ink)] transition-colors cursor-pointer"
                    >
                      {copiedModelId === model.model_id ? (
                        <span className="font-mono text-[9px] text-[var(--color-accent)] font-bold">Copied!</span>
                      ) : (
                        <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z" />
                        </svg>
                      )}
                    </button>
                    {!model.is_active && (
                      <Badge tone="warn" size="sm">
                        retired
                      </Badge>
                    )}
                  </div>
                  <div className="mt-1">
                    <ModelModalityBadge
                      modelId={model.model_id}
                      supportsChat={model.supports_chat}
                      supportsVision={model.supports_vision}
                      supportsTools={model.supports_tools}
                      compact
                    />
                  </div>
                </Td>
                <Td muted>{model.provider}</Td>
                <Td>
                  {model.is_reachable ? (
                    <Badge tone="success" size="sm">
                      Reachable
                    </Badge>
                  ) : model.unreachable_reason === "above_plan_tier" ||
                    (!model.unreachable_reason && model.within_plan_tier === false) ? (
                    <Badge tone="warn" size="sm">
                      Above your plan
                    </Badge>
                  ) : (
                    <Badge tone="neutral" size="sm">
                      {model.unreachable_reason
                        ? UNREACHABLE_LABELS[model.unreachable_reason]
                        : "Key needed"}
                    </Badge>
                  )}
                </Td>
                <Td>
                  <Badge
                    tone={
                      model.tier === "premium" || model.tier === "frontier"
                        ? "accent"
                        : "neutral"
                    }
                    size="sm"
                  >
                    {model.tier}
                  </Badge>
                </Td>
                <Td align="right" mono>
                  {perMtok(model.input_per_mtok_mc)}
                </Td>
                <Td align="right" mono>
                  {perMtok(model.output_per_mtok_mc)}
                </Td>
                <Td align="right" mono>
                  {perMtok(model.blended_per_mtok_mc)}
                </Td>
                <Td align="right" mono muted>
                  {perMtok(model.cheapest_in_tier_mc)}
                </Td>
                <Td align="right" mono>
                  {model.potential_saving_pct > 0 ? (
                    <span className="font-bold text-[var(--color-positive)]">
                      &minus;{model.potential_saving_pct}%
                    </span>
                  ) : (
                    <span className="text-[var(--color-muted-light)]">cheapest</span>
                  )}
                </Td>
                <Td align="right" mono muted>
                  {formatContext(model.context_window)}
                </Td>
              </tr>
            ))}
          </tbody>
        </TableShell>
      )}

      <p className="mt-4 text-[11px] font-medium leading-relaxed text-[var(--color-muted-light)]">
        Prices are list prices published by each provider, carried with their source date
        in the pricing table. Aegis does not mark them up: under BYOK the provider bills you
        directly, and Aegis&rsquo;s own charge is your plan fee plus a share of measured
        savings.
      </p>
    </>
  );
}

/** "$0.020-$0.900/Mtok" across a tier's active models, blended price; "" if none. */
function priceRange(models: ModelPrice[]): string {
  const prices = models.filter((m) => m.is_active).map((m) => m.blended_per_mtok_mc);
  if (prices.length === 0) return "No active models";
  const low = Math.min(...prices);
  const high = Math.max(...prices);
  return low === high ? `${perMtok(low)}/Mtok` : `${perMtok(low)}-${perMtok(high)}/Mtok`;
}

/** Micro-cents per million tokens, rendered as dollars. */
function perMtok(microCents: number): string {
  const dollars = microCents / 1_000_000;
  if (dollars === 0) return "$0";
  return dollars < 1 ? `$${dollars.toFixed(3)}` : `$${dollars.toFixed(2)}`;
}

function formatContext(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}K`;
  return String(tokens);
}
