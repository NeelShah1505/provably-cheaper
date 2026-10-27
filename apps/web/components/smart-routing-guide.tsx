"use client";

import { useEffect, useId, useMemo, useState } from "react";
import { Badge } from "./ui";
import { api, getApiUrl, UNREACHABLE_LABELS, type ModelPrice, type UnreachableReason } from "@/lib/api";

/**
 * "How routing works" - the explainer behind the button on Overview, Request Logs, Models
 * and Providers.
 *
 * Everything here describes what the gateway actually does, from `RoutingHint` in
 * apps/gateway/src/types.rs and the planner in engine/routing/ (docs/ai-architecture.md).
 * The previous version promised "<0.2ms" classification, "sub-10ms" failover, requests
 * that "never halt", "guarantees 100% frontier intelligence" and fixed savings
 * percentages per tier; it described `quality` as locking to frontier models (it
 * substitutes the least of all modes) and offered a `premium` mode the gateway does not
 * have. Its model lists were hard-coded and had gone stale, and its setup snippet pointed
 * every install at one production hostname. Counts and model lists now come from the
 * live catalogue, and the base URL from the gateway address this dashboard talks to.
 */
export interface SmartRoutingGuideModalProps {
  onClose: () => void;
  models?: Array<{
    model_id: string;
    provider: string;
    tier: string | number;
    is_reachable?: boolean;
    unreachable_reason?: UnreachableReason | null;
    is_active?: boolean;
    blended_per_mtok_mc?: number;
  }>;
  configuredProviders?: string[];
}

type Tab = "modes" | "decision" | "tiers" | "setup";

const TABS: { id: Tab; label: string }[] = [
  { id: "modes", label: "Routing modes" },
  { id: "decision", label: "How a model is chosen" },
  { id: "tiers", label: "Models by tier" },
  { id: "setup", label: "Connect a client" },
];

/**
 * Wire values from `RoutingHint::parse` (types.rs); `cheap` is accepted for economy.
 *
 * `margin` is the mode's own tolerance from `Objective::preset` (engine/routing/planner.rs):
 * the predicted-acceptance drop it will accept against the reference model. It is quoted
 * because it is the only number that explains why two modes choose differently on the same
 * prompt, and it is the one the request's own trace prints as its bar.
 */
const MODES: { id: string; summary: string; margin: string | null; detail: string }[] = [
  {
    id: "auto",
    summary: "Default",
    margin: "same as balanced",
    detail:
      "Used when nothing else is set. Behaves like balanced. When the model field itself is \"auto\", the comparison is against the strongest capable model instead of a named one.",
  },
  {
    id: "passthrough",
    summary: "Exactly the model you asked for",
    margin: "none",
    detail:
      "No substitution at all, even over an organisation policy. Metering, budgets and the request log still apply.",
  },
  {
    id: "quality",
    summary: "Substitutes the least",
    margin: "0.5%",
    detail:
      "Moves to a cheaper model only where its predicted quality is essentially the same as the requested model's. For customer-facing output.",
  },
  {
    id: "balanced",
    summary: "The default trade-off",
    margin: "2%",
    detail:
      "Accepts a small predicted quality margin in exchange for a cheaper model.",
  },
  {
    id: "economy",
    summary: "Saves the most",
    margin: "8%",
    detail:
      "Accepts a wider margin. For internal tools, batch jobs and other low-stakes traffic. \"cheap\" is accepted as the same mode.",
  },
  {
    id: "speed",
    summary: "Fastest acceptable model",
    margin: "3%",
    detail:
      "Takes the lowest-latency model among those that clear the bar, rather than the cheapest. Available as a model value only — as a routing-hint header it is not recognised and falls back to auto.",
  },
];

const TIER_GROUPS: { id: string; label: string; tiers: string[] }[] = [
  { id: "cheap", label: "Economy", tiers: ["cheap"] },
  { id: "mid", label: "Standard", tiers: ["mid"] },
  { id: "top", label: "Premium and frontier", tiers: ["premium", "frontier"] },
];

function perMtok(microCents: number): string {
  const dollars = microCents / 1_000_000;
  if (dollars === 0) return "$0";
  return dollars < 1 ? `$${dollars.toFixed(3)}` : `$${dollars.toFixed(2)}`;
}

export function SmartRoutingGuideModal({
  onClose,
  models: propModels,
  configuredProviders: propProviders,
}: SmartRoutingGuideModalProps) {
  const titleId = useId();
  const [activeTab, setActiveTab] = useState<Tab>("modes");
  const [fetchedModels, setFetchedModels] = useState<ModelPrice[]>([]);
  const [fetchedProviders, setFetchedProviders] = useState<string[]>([]);
  const [searchQuery, setSearchQuery] = useState("");

  // Callers that already hold the catalogue pass it in; otherwise fetch it once.
  useEffect(() => {
    let isMounted = true;
    const needModels = !propModels || propModels.length === 0;
    const needProviders = !propProviders || propProviders.length === 0;
    if (needModels || needProviders) {
      Promise.all([
        needModels ? api.models().catch(() => null) : Promise.resolve(null),
        needProviders ? api.listProviders().catch(() => null) : Promise.resolve(null),
      ]).then(([modelsRes, providersRes]) => {
        if (!isMounted) return;
        if (modelsRes?.models) setFetchedModels(modelsRes.models);
        if (providersRes?.providers) {
          setFetchedProviders(providersRes.providers.map((p) => p.provider));
        }
      });
    }
    return () => {
      isMounted = false;
    };
  }, [propModels, propProviders]);

  // Escape closes, like every other dialog.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") onClose();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const rawModels = propModels && propModels.length > 0 ? propModels : fetchedModels;
  const configuredProviders =
    propProviders && propProviders.length > 0 ? propProviders : fetchedProviders;

  const { activeModels, totalReachable, groups } = useMemo(() => {
    const active = rawModels.filter((m) => m.is_active !== false);
    return {
      activeModels: active,
      totalReachable: active.filter((m) => m.is_reachable).length,
      groups: TIER_GROUPS.map((group) => {
        const inGroup = active.filter((m) => group.tiers.includes(String(m.tier)));
        const prices = inGroup
          .map((m) => m.blended_per_mtok_mc)
          .filter((p): p is number => typeof p === "number");
        const low = prices.length > 0 ? Math.min(...prices) : null;
        const high = prices.length > 0 ? Math.max(...prices) : null;
        return {
          ...group,
          total: inGroup.length,
          reachable: inGroup.filter((m) => m.is_reachable).length,
          range:
            low === null || high === null
              ? null
              : low === high
                ? `${perMtok(low)}/Mtok`
                : `${perMtok(low)}-${perMtok(high)}/Mtok`,
        };
      }),
    };
  }, [rawModels]);

  const filteredModels = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const list = q
      ? activeModels.filter(
          (m) => m.model_id.toLowerCase().includes(q) || m.provider.toLowerCase().includes(q),
        )
      : activeModels;
    // Reachable first: those are the ones routing can actually pick for this organisation.
    return [...list].sort((a, b) => Number(Boolean(b.is_reachable)) - Number(Boolean(a.is_reachable)));
  }, [activeModels, searchQuery]);

  const baseUrl = `${getApiUrl()}/api/v1`;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--color-ink)]/50 p-4 backdrop-blur-xs">
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex max-h-[92vh] w-full max-w-4xl flex-col overflow-hidden rounded-xl border-2 border-[var(--color-line)] bg-[var(--color-surface)] p-4 shadow-[6px_6px_0_0_var(--color-ink)] sm:p-6"
      >
        <div className="flex shrink-0 items-start justify-between gap-3 border-b border-[var(--color-line)] pb-4">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h2 id={titleId} className="font-serif text-xl font-bold text-[var(--color-ink)]">
                How routing works
              </h2>
              {activeModels.length > 0 && (
                <Badge tone="neutral" size="sm">
                  {totalReachable} of {activeModels.length} models reachable
                </Badge>
              )}
            </div>
            <p className="mt-1 text-xs text-[var(--color-muted)]">
              For each request Aegis picks the cheapest model it predicts will answer about as
              well as the one you asked for, within the margin your routing mode allows.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close"
            className="shrink-0 cursor-pointer rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-2 text-xs font-bold text-[var(--color-ink)] transition-colors hover:bg-[var(--color-line)]"
          >
            <svg aria-hidden="true" className="h-4 w-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
              <line x1="18" y1="6" x2="6" y2="18" strokeLinecap="round" />
              <line x1="6" y1="6" x2="18" y2="18" strokeLinecap="round" />
            </svg>
          </button>
        </div>

        <div
          role="tablist"
          aria-label="Routing guide sections"
          className="flex shrink-0 gap-1.5 overflow-x-auto border-b border-[var(--color-line)] pb-2 pt-3"
        >
          {TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={activeTab === tab.id}
              onClick={() => setActiveTab(tab.id)}
              className={`cursor-pointer whitespace-nowrap rounded-lg px-3 py-1.5 text-xs font-bold transition-all ${
                activeTab === tab.id
                  ? "bg-[var(--color-ink)] text-[var(--color-surface)]"
                  : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
              }`}
            >
              {tab.label}
            </button>
          ))}
        </div>

        <div role="tabpanel" className="space-y-3 overflow-y-auto py-4 pr-1 text-xs">
          {activeTab === "modes" && (
            <>
              <p className="leading-relaxed text-[var(--color-muted)]">
                A request&rsquo;s mode comes from its{" "}
                <code className="font-mono text-[var(--color-ink)]">X-Aegis-Routing-Hint</code>{" "}
                header, or from <code className="font-mono text-[var(--color-ink)]">model</code>{" "}
                set to a mode name. Without either, the API key&rsquo;s default applies, then the
                project&rsquo;s, then the organisation&rsquo;s. An unknown value is treated as{" "}
                <code className="font-mono text-[var(--color-ink)]">auto</code> rather than
                failing the request.
              </p>
              <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                {MODES.map((mode) => (
                  <div
                    key={mode.id}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="font-mono text-sm font-bold text-[var(--color-ink)]">{mode.id}</span>
                      <span className="text-[11px] font-bold text-[var(--color-muted)]">{mode.summary}</span>
                    </div>
                    {mode.margin && (
                      <div className="mt-1 font-mono text-[10px] text-[var(--color-muted-light)]">
                        quality margin accepted: {mode.margin}
                      </div>
                    )}
                    <p className="mt-1.5 text-[11px] leading-relaxed text-[var(--color-muted)]">
                      {mode.detail}
                    </p>
                  </div>
                ))}
              </div>
            </>
          )}

          {activeTab === "decision" && (
            <ol className="space-y-3">
              {[
                {
                  title: "Profile the request",
                  body: "The task type, an estimate of how hard it is (with that estimate's own error), what it needs (tools, images, context length) and whether it looks critical.",
                },
                {
                  title: "Predict each capable model, then clear the bar",
                  body: "For every model the organisation's keys can reach, the chance it answers acceptably. The mode's margin sets a bar; the cheapest model whose prediction clears it is chosen. So the mode does not pick a model — it picks a bar. A named model is never replaced by one far below it, whatever the estimate says.",
                },
                {
                  title: "Treat critical requests as hard",
                  body: "Requests with medical, legal, financial, security or incident language, or that a policy marks critical, are planned as hard and are not sent to a cheaper first attempt.",
                },
                {
                  title: "Fit it to the context window",
                  body: "Lossless cleanup of tool output runs on every request. If the conversation still will not fit the chosen model's window, Aegis prefers a model with a larger window over compacting it; only when none is available are the oldest middle turns replaced by a block of lines quoted verbatim from them. The task, the first turn and the latest turn are never removed.",
                },
                {
                  title: "Check the answer",
                  body: "An empty, cut-off or refused answer, invalid JSON or a malformed tool call moves the request to the next model in its plan.",
                },
                {
                  title: "Fall back on provider errors",
                  body: "Another model from the same acceptable set is tried, other providers first. If nothing acceptable is reachable, a weaker model may answer, and the request's trace in Request Logs says so.",
                },
                {
                  title: "Reuse a cached answer only when it is safe",
                  body: "The same question in the same context, for a caller entitled to it, from a model at least as good as the one this request would get.",
                },
              ].map((step, index) => (
                <li
                  key={step.title}
                  className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3"
                >
                  <div className="font-bold text-[var(--color-ink)]">
                    {index + 1}. {step.title}
                  </div>
                  <p className="mt-1 text-[11px] leading-relaxed text-[var(--color-muted)]">{step.body}</p>
                </li>
              ))}
              <li className="text-[11px] leading-relaxed text-[var(--color-muted-light)]">
                Every request&rsquo;s actual decision - the models considered, the one chosen and
                why - is in its row on Request Logs.
              </li>
            </ol>
          )}

          {activeTab === "tiers" && (
            <>
              <p className="leading-relaxed text-[var(--color-muted)]">
                {configuredProviders.length > 0
                  ? `Counts from the live catalogue. "Reachable" means one of this organisation's provider keys (${configuredProviders.join(", ")}) can serve the model.`
                  : "Counts from the live catalogue. Without provider keys of your own, requests run on the shared keys; add a key on Providers to route to that provider directly."}
              </p>
              <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
                {groups.map((group) => (
                  <div
                    key={group.id}
                    className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3"
                  >
                    <div className="font-bold text-[var(--color-ink)]">{group.label}</div>
                    <div className="mt-1 font-mono text-[11px] text-[var(--color-muted)]">
                      {group.reachable} of {group.total} reachable
                    </div>
                    {group.range && (
                      <div className="mt-0.5 font-mono text-[11px] text-[var(--color-muted-light)]">
                        {group.range} blended
                      </div>
                    )}
                  </div>
                ))}
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="font-bold text-[var(--color-ink)]">
                    Active models ({filteredModels.length})
                  </div>
                  <input
                    type="search"
                    aria-label="Search models"
                    placeholder="Search model or provider…"
                    value={searchQuery}
                    onChange={(e) => setSearchQuery(e.target.value)}
                    className="w-full min-w-0 rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-2.5 py-1 font-mono text-[11px] text-[var(--color-ink)] placeholder-[var(--color-muted-light)] focus:outline-none sm:w-56"
                  />
                </div>
                <div className="mt-3 max-h-56 overflow-auto rounded border border-[var(--color-line)]">
                  <table className="w-full text-left font-mono text-[10px]">
                    <thead className="sticky top-0 border-b border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)]">
                      <tr>
                        <th className="p-1.5">Model</th>
                        <th className="p-1.5">Provider</th>
                        <th className="p-1.5">Tier</th>
                        <th className="p-1.5">Status</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--color-line)]">
                      {filteredModels.slice(0, 40).map((m) => (
                        <tr key={`${m.provider}:${m.model_id}`}>
                          <td className="p-1.5 font-bold text-[var(--color-ink)]">{m.model_id}</td>
                          <td className="p-1.5 text-[var(--color-muted)]">{m.provider}</td>
                          <td className="p-1.5 text-[var(--color-muted)]">{String(m.tier)}</td>
                          <td className="p-1.5">
                            {m.is_reachable ? (
                              <span className="font-bold text-[var(--color-positive)]">Reachable</span>
                            ) : (
                              <span className="text-[var(--color-muted-light)]">
                                {m.unreachable_reason ? UNREACHABLE_LABELS[m.unreachable_reason] : "Key needed"}
                              </span>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                  {filteredModels.length > 40 && (
                    <div className="bg-[var(--color-surface2)] p-1.5 text-center font-mono text-[10px] text-[var(--color-muted)]">
                      {filteredModels.length - 40} more - search to narrow the list, or see Models.
                    </div>
                  )}
                </div>
              </div>
            </>
          )}

          {activeTab === "setup" && (
            <>
              <p className="leading-relaxed text-[var(--color-muted)]">
                Any OpenAI-compatible client works: Cline, Cursor, Continue, or the OpenAI SDKs.
              </p>
              <dl className="space-y-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px]">
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-[var(--color-muted)]">Provider type:</dt>
                  <dd className="font-bold text-[var(--color-ink)]">OpenAI Compatible</dd>
                </div>
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-[var(--color-muted)]">Base URL:</dt>
                  <dd className="break-all font-bold text-[var(--color-ink)]">{baseUrl}</dd>
                </div>
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-[var(--color-muted)]">API key:</dt>
                  <dd className="font-bold text-[var(--color-ink)]">an Aegis key from API Keys</dd>
                </div>
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-[var(--color-muted)]">Model:</dt>
                  <dd className="font-bold text-[var(--color-ink)]">auto, a mode name, or a model id</dd>
                </div>
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-[var(--color-muted)]">Optional header:</dt>
                  <dd className="font-bold text-[var(--color-ink)]">X-Aegis-Routing-Hint: passthrough</dd>
                </div>
              </dl>
              <pre className="overflow-x-auto rounded-lg border border-[var(--color-terminal-line)] bg-[var(--color-terminal)] p-3 font-mono text-[10px] text-[var(--color-ink-on-terminal)]">
{`from openai import OpenAI

client = OpenAI(
    base_url="${baseUrl}",
    api_key="<your Aegis key>",
    # Optional: pin every request to the model it names.
    # default_headers={"X-Aegis-Routing-Hint": "passthrough"},
)

response = client.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Summarise this ticket"}],
)`}
              </pre>
            </>
          )}
        </div>

        <div className="mt-3 flex shrink-0 justify-end border-t border-[var(--color-line)] pt-3">
          <button
            type="button"
            onClick={onClose}
            className="cursor-pointer rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1 font-mono text-[10px] font-bold text-[var(--color-ink)] transition-colors hover:bg-[var(--color-ink)] hover:text-[var(--color-surface)]"
          >
            Close
          </button>
        </div>
      </div>
    </div>
  );
}
