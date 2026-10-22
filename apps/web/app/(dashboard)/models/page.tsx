"use client";

import { useEffect, useMemo, useState } from "react";
import { api, ApiError, type ModelPrice } from "@/lib/api";
import {
  Badge,
  Card,
  ErrorState,
  SectionHeader,
  TableShell,
  Td,
  Th,
} from "@/components/ui";
import { SmartRoutingGuideModal } from "@/components/smart-routing-guide";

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
  const [error, setError] = useState<string | null>(null);
  const [tier, setTier] = useState<Tier>("all");
  const [showRetired, setShowRetired] = useState(false);
  const [reachableOnly, setReachableOnly] = useState(false);
  const [showGuide, setShowGuide] = useState(false);

  useEffect(() => {
    let cancelled = false;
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
          setError(
            caught instanceof ApiError
              ? caught.message
              : "Could not load the model catalogue.",
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const visible = useMemo(
    () =>
      models.filter((model) => {
        if (tier !== "all" && model.tier !== tier) return false;
        if (!showRetired && !model.is_active) return false;
        if (reachableOnly && configuredProviders.length > 0 && !model.is_reachable) return false;
        return true;
      }),
    [models, tier, showRetired, reachableOnly, configuredProviders],
  );

  const retiredCount = models.filter((model) => !model.is_active).length;
  const reachableCount = models.filter(
    (model) => model.is_reachable && (showRetired || model.is_active),
  ).length;

  return (
    <>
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
            <span className="flex h-4 w-4 items-center justify-center rounded-full bg-[var(--color-accent)] text-white font-mono text-[10px] font-black">?</span>
            How Smart Routing Works
          </button>
        }
      />

      {showGuide && <SmartRoutingGuideModal onClose={() => setShowGuide(false)} />}

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {configuredProviders.length > 0 && (
        <div className="mb-6 flex flex-wrap items-center justify-between gap-3 rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_var(--shadow-color)]">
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
            Auto-routing strictly stays within these active endpoints.
          </span>
        </div>
      )}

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
        <div className="flex flex-wrap items-center gap-4">
          <div
            className="flex gap-1 rounded-xl border border-[var(--color-ink)] bg-[var(--color-surface2)] p-1"
            role="group"
            aria-label="Filter by tier"
          >
            {TIERS.map((option) => (
              <button
                key={option}
                type="button"
                onClick={() => setTier(option)}
                aria-pressed={tier === option}
                className={`rounded-lg px-3 py-1.5 text-xs font-bold capitalize transition-colors ${
                  tier === option
                    ? "border border-[var(--color-ink)] bg-[var(--color-surface)] text-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)]"
                    : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                }`}
              >
                {TIER_LABELS[option]}
              </button>
            ))}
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
        <Card className="p-10 text-center text-xs font-bold text-[var(--color-muted-light)]">
          Loading catalogue…
        </Card>
      ) : (
        <TableShell>
          <thead>
            <tr>
              <Th>Model</Th>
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
                    <span className="font-mono font-bold">{model.model_id}</span>
                    {!model.is_active && (
                      <Badge tone="warn" size="sm">
                        retired
                      </Badge>
                    )}
                  </div>
                  <div className="mt-0.5 flex gap-1.5">
                    {model.supports_tools && (
                      <span className="text-[10px] font-bold text-[var(--color-muted-light)]">
                        tools
                      </span>
                    )}
                    {model.supports_vision && (
                      <span className="text-[10px] font-bold text-[var(--color-muted-light)]">
                        vision
                      </span>
                    )}
                  </div>
                </Td>
                <Td muted>{model.provider}</Td>
                <Td>
                  {model.is_reachable && model.within_plan_tier === false ? (
                    <Badge tone="warn" size="sm">
                      Above your plan
                    </Badge>
                  ) : model.is_reachable ? (
                    <Badge tone="success" size="sm">
                      Reachable
                    </Badge>
                  ) : (
                    <Badge tone="neutral" size="sm">
                      Key needed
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
        in the pricing table. Aegis never marks them up: under BYOK you are billed by the
        provider directly, and Aegis charges only a share of verified savings.
      </p>
    </>
  );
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
