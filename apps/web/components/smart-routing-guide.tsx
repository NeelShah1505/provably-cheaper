"use client";

import { useState, useEffect, useMemo } from "react";
import { Badge, Stamp } from "./ui";
import { api, type ModelPrice } from "@/lib/api";

export interface SmartRoutingGuideModalProps {
  onClose: () => void;
  models?: Array<{
    model_id: string;
    provider: string;
    tier: string | number;
    is_reachable?: boolean;
    is_active?: boolean;
    context_window?: number;
    blended_per_mtok_mc?: number;
    supports_vision?: boolean;
    supports_tools?: boolean;
  }>;
  configuredProviders?: string[];
}

const PROVIDER_NAMES: Record<string, string> = {
  openai: "OpenAI",
  anthropic: "Anthropic",
  google: "Google Gemini",
  deepseek: "DeepSeek",
  groq: "Groq",
  mistral: "Mistral AI",
  openrouter: "OpenRouter",
  together: "Together AI",
  fireworks: "Fireworks AI",
  cohere: "Cohere",
  bedrock: "Amazon Bedrock",
  vertex: "Google Vertex AI",
  nim: "NVIDIA NIM",
  zai: "ZAI (Zhipu)",
  custom: "Custom / Self-Hosted",
};

export function SmartRoutingGuideModal({
  onClose,
  models: propModels,
  configuredProviders: propProviders,
}: SmartRoutingGuideModalProps) {
  // Default active tab is now "modes" (Auto, Passthrough, Economy, Balanced) as requested
  const [activeTab, setActiveTab] = useState<"modes" | "logic" | "tiers" | "setup">("modes");

  const [fetchedModels, setFetchedModels] = useState<ModelPrice[]>([]);
  const [fetchedProviders, setFetchedProviders] = useState<string[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedProviderFilter, setSelectedProviderFilter] = useState<string>("all");

  useEffect(() => {
    let isMounted = true;
    if (!propModels || propModels.length === 0 || !propProviders || propProviders.length === 0) {
      Promise.all([
        api.models().catch(() => null),
        api.listProviders().catch(() => null),
      ]).then(([modelsRes, providersRes]) => {
        if (!isMounted) return;
        if (modelsRes?.models && (!propModels || propModels.length === 0)) {
          setFetchedModels(modelsRes.models);
        }
        if (providersRes?.providers && (!propProviders || propProviders.length === 0)) {
          setFetchedProviders(providersRes.providers.map((p) => p.provider));
        }
      });
    }
    return () => {
      isMounted = false;
    };
  }, [propModels, propProviders]);

  const rawModels = (propModels && propModels.length > 0) ? propModels : fetchedModels;
  const configuredProviders = (propProviders && propProviders.length > 0) ? propProviders : fetchedProviders;

  // Real-time dynamic counts computed strictly from live model & key state
  const {
    activeModels,
    totalReachable,
    totalSupported,
    t1Reachable,
    t1Total,
    t2Reachable,
    t2Total,
    t3Reachable,
    t3Total,
    uniqueProviders,
  } = useMemo(() => {
    const active = rawModels.filter((m) => m.is_active !== false);
    const reachable = active.filter((m) => m.is_reachable);

    const isT1 = (t: string | number) => t === "economy" || t === "cheap" || t === 1;
    const isT2 = (t: string | number) => t === "standard" || t === "mid" || t === 2;
    const isT3 = (t: string | number) => t === "premium" || t === "frontier" || t === 3;

    const t1All = active.filter((m) => isT1(m.tier));
    const t2All = active.filter((m) => isT2(m.tier));
    const t3All = active.filter((m) => isT3(m.tier));

    const providers = Array.from(new Set(active.map((m) => m.provider.toLowerCase()))).sort();

    return {
      activeModels: active,
      reachableModels: reachable,
      totalReachable: reachable.length,
      totalSupported: active.length,
      t1Reachable: t1All.filter((m) => m.is_reachable).length,
      t1Total: t1All.length,
      t2Reachable: t2All.filter((m) => m.is_reachable).length,
      t2Total: t2All.length,
      t3Reachable: t3All.filter((m) => m.is_reachable).length,
      t3Total: t3All.length,
      uniqueProviders: providers,
    };
  }, [rawModels]);

  const filteredModels = useMemo(() => {
    return activeModels.filter((m) => {
      if (selectedProviderFilter !== "all" && m.provider.toLowerCase() !== selectedProviderFilter) {
        return false;
      }
      if (searchQuery.trim()) {
        const q = searchQuery.toLowerCase();
        return m.model_id.toLowerCase().includes(q) || m.provider.toLowerCase().includes(q);
      }
      return true;
    });
  }, [activeModels, selectedProviderFilter, searchQuery]);

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--color-ink)]/50 p-4 backdrop-blur-xs animate-in fade-in duration-150">
      <div className="w-full max-w-4xl rounded-xl border-2 border-[var(--color-line)] bg-[var(--color-surface)] p-6 shadow-[6px_6px_0_0_var(--color-ink)] max-h-[92vh] flex flex-col overflow-hidden">
        {/* Modal Header without emojis */}
        <div className="flex items-start justify-between border-b border-[var(--color-line)] pb-4 shrink-0">
          <div>
            <div className="flex items-center gap-2">
              <div className="flex h-6 w-6 items-center justify-center rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface2)] text-[var(--color-accent)]">
                <svg className="w-3.5 h-3.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                  <circle cx="12" cy="12" r="10" />
                  <path d="M12 16v-4M12 8h.01" />
                </svg>
              </div>
              <h2 className="font-serif text-xl font-bold text-[var(--color-ink)]">
                Dynamic Smart Routing &amp; Model Tiers
              </h2>
              <Badge tone="accent">
                {totalReachable > 0
                  ? `${totalReachable} Reachable Models Live`
                  : `${totalSupported} Models Available`}
              </Badge>
            </div>
            <p className="mt-1 text-xs text-[var(--color-muted)]">
              How Aegis analyzes prompt complexity in &lt;0.2ms, dynamically routes across reachable models, and guarantees 100% frontier intelligence.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close modal"
            className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-2 text-xs font-bold text-[var(--color-ink)] hover:bg-[var(--color-line)] transition-colors cursor-pointer"
          >
            <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
              <line x1="18" y1="6" x2="6" y2="18" strokeLinecap="round" strokeLinejoin="round" />
              <line x1="6" y1="6" x2="18" y2="18" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        </div>

        {/* Tab Navigation */}
        <div className="flex gap-1.5 border-b border-[var(--color-line)] pt-3 pb-2 shrink-0 overflow-x-auto">
          <button
            type="button"
            onClick={() => setActiveTab("modes")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap cursor-pointer ${
              activeTab === "modes"
                ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            1. Routing Modes (Auto / Passthrough / ...)
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("logic")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap cursor-pointer ${
              activeTab === "logic"
                ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            2. Routing Logic &amp; Decision Engine
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("tiers")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap cursor-pointer ${
              activeTab === "tiers"
                ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            3. Dynamic Tiers ({totalReachable > 0 ? `${totalReachable} Live` : `${totalSupported} Models`})
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("setup")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap cursor-pointer ${
              activeTab === "setup"
                ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            4. Cline &amp; Code Setup
          </button>
        </div>

        {/* Tab Contents */}
        <div className="overflow-y-auto py-4 space-y-4 pr-1 text-xs">
          {/* TAB 1: ROUTING MODES & BASIS OF ROUTING */}
          {activeTab === "modes" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface2)] p-3">
                <span className="font-bold text-[var(--color-ink)] block">
                  On What Basis Aegis Routes Requests:
                </span>
                <p className="mt-1 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Aegis inspects each incoming payload in under 0.2ms. Depending on the requested routing mode, it analyzes prompt complexity, token count, reasoning markers, and tool definitions to dynamically route to the lowest-cost, lowest-latency reachable model.
                </p>
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                {/* Auto Mode */}
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)] text-sm">auto</span>
                    <Badge tone="accent">Default Dynamic</Badge>
                  </div>
                  <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                    Dynamic classification engine. Simple queries route to Economy (Tier 1), standard coding and chat route to Balanced (Tier 2), and complex tasks stay on Frontier (Tier 3).
                  </p>
                  <div className="mt-2.5 font-mono text-[10px] text-[var(--color-muted-light)] bg-[var(--color-surface2)] p-2 rounded border border-[var(--color-line)]">
                    <code>model: &quot;auto&quot;</code> or <code>X-Aegis-Routing-Hint: auto</code>
                  </div>
                </div>

                {/* Passthrough Mode */}
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)] text-sm">passthrough</span>
                    <Badge tone="neutral">Direct Model</Badge>
                  </div>
                  <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                    Zero semantic substitution. The exact model requested is dispatched directly to upstream providers with zero changes while maintaining token metering, budget limits, and audit logs.
                  </p>
                  <div className="mt-2.5 font-mono text-[10px] text-[var(--color-muted-light)] bg-[var(--color-surface2)] p-2 rounded border border-[var(--color-line)]">
                    <code>X-Aegis-Routing-Hint: passthrough</code> or specific model ID
                  </div>
                </div>

                {/* Economy Mode */}
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)] text-sm">economy</span>
                    <Badge tone="success">Max Savings (80%–95%)</Badge>
                  </div>
                  <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                    Routes exclusively within Tier 1 models (score &lt; 0.35). Best for high-throughput classifications, data parsing, summarization, and lightweight chat where speed and cost dominate.
                  </p>
                  <div className="mt-2.5 font-mono text-[10px] text-[var(--color-muted-light)] bg-[var(--color-surface2)] p-2 rounded border border-[var(--color-line)]">
                    <code>model: &quot;economy&quot;</code> or <code>X-Aegis-Routing-Hint: economy</code>
                  </div>
                </div>

                {/* Balanced Mode */}
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)] text-sm">balanced</span>
                    <Badge tone="warm">Production Standard</Badge>
                  </div>
                  <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                    Balanced trade-off between cost and capability. Simple queries drop to Economy (Tier 1), while standard multi-turn code drafting and JSON generation use Tier 2 workhorses.
                  </p>
                  <div className="mt-2.5 font-mono text-[10px] text-[var(--color-muted-light)] bg-[var(--color-surface2)] p-2 rounded border border-[var(--color-line)]">
                    <code>model: &quot;balanced&quot;</code> or <code>X-Aegis-Routing-Hint: balanced</code>
                  </div>
                </div>

                {/* Quality / Premium Mode */}
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3 col-span-1 md:col-span-2">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)] text-sm">quality (or premium)</span>
                    <Badge tone="warn">Zero Compromise</Badge>
                  </div>
                  <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                    Locks execution to Tier 3 Frontier intelligence (Claude 3.7 Sonnet, GPT-4o, o3-mini, Gemini 2.5 Pro). Eliminates model downgrades, reserving capacity for deep STEM reasoning, architecture, and complex tool agents.
                  </p>
                  <div className="mt-2.5 font-mono text-[10px] text-[var(--color-muted-light)] bg-[var(--color-surface2)] p-2 rounded border border-[var(--color-line)]">
                    <code>model: &quot;quality&quot;</code> or <code>X-Aegis-Routing-Hint: quality</code>
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* TAB 2: ROUTING LOGIC & DECISION ENGINE */}
          {activeTab === "logic" && (
            <div className="space-y-3">
              {/* Point 1 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-positive)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                  </span>
                  1. Zero Quality Degradation Floor
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Requests containing <code>tools</code> or <code>functions</code> automatically lock to the Tool-use Floor (0.75 score) and are <strong>never downgraded</strong>. Complex reasoning requests (score &ge; 0.70) always execute on Tier 3 Frontier models.
                </p>
              </div>

              {/* Point 2 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                      <polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2" />
                    </svg>
                  </span>
                  2. In-Flight Multi-Provider Failover &amp; Circuit Breaking
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  If your primary provider encounters rate limits (HTTP 429), server downtime (503), or network timeouts, Aegis immediately reroutes to an equivalent model on an alternative provider in sub-10ms. Your agent loops and user requests never halt.
                </p>
              </div>

              {/* Point 3 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                      <rect x="4" y="4" width="16" height="16" rx="2" />
                      <rect x="9" y="9" width="6" height="6" />
                      <line x1="9" y1="1" x2="9" y2="4" />
                      <line x1="15" y1="1" x2="15" y2="4" />
                      <line x1="9" y1="20" x2="9" y2="23" />
                      <line x1="15" y1="20" x2="15" y2="23" />
                      <line x1="20" y1="9" x2="23" y2="9" />
                      <line x1="20" y1="14" x2="23" y2="14" />
                      <line x1="1" y1="9" x2="4" y2="9" />
                      <line x1="1" y1="14" x2="4" y2="14" />
                    </svg>
                  </span>
                  3. Dynamic Key Reachability &amp; Candidate Pool Filter
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Before routing, Aegis filters candidate models strictly by <code>is_provider_configured</code>. Only models supported by your organization&apos;s active provider credentials participate in candidate selection. Adding or revoking keys takes effect in real time without restart.
                </p>
              </div>

              {/* Point 4 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                      <rect x="3" y="11" width="18" height="11" rx="2" ry="2" />
                      <path d="M7 11V7a5 5 0 0 1 10 0v4" />
                    </svg>
                  </span>
                  4. Exact Micro-Cent Traceability ($1/Mtok = 1,000,000 &micro;&cent;)
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Every token is metered at official provider micro-cents. Upstream discounts for prefix prompt caching (e.g. 50% for OpenAI, 90% for Anthropic, 75% for Google) are calculated token-by-token with zero fabricated numbers.
                </p>
              </div>

              {/* Point 5 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                      <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
                      <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
                    </svg>
                  </span>
                  5. Prompt KV-Cache Multi-Turn Session Affinity
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Multi-turn chat sessions with identical system prompts hash to a shared affinity key, pinning conversation turns to the same model so you retain upstream KV prompt cache discounts.
                </p>
              </div>

              {/* Point 6 */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2 font-bold text-[var(--color-ink)]">
                  <span className="flex h-5 w-5 items-center justify-center rounded border border-[var(--color-line-dark)] bg-[var(--color-surface)] text-[var(--color-accent)]">
                    <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                    </svg>
                  </span>
                  6. Adaptive Budget Headroom Protection
                </div>
                <p className="mt-1.5 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  When an organization or API key nears budget exhaustion, the router smoothly tightens the target tier to Economy before hard cap enforcement, preventing sudden 402 outages.
                </p>
              </div>
            </div>
          )}

          {/* TAB 3: DYNAMIC TIERS & REAL-TIME REACHABLE MODELS */}
          {activeTab === "tiers" && (
            <div className="space-y-4">
              {/* Dynamic Real-Time Reachability Summary */}
              <div className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center justify-between">
                  <div className="flex items-center gap-2">
                    <span className="flex h-2.5 w-2.5 rounded-full bg-[var(--color-positive)] animate-pulse" />
                    <span className="font-bold text-[var(--color-ink)]">
                      Real-Time Key Reachability Breakdown:
                    </span>
                  </div>
                  <Badge tone={totalReachable > 0 ? "success" : "neutral"}>
                    {totalReachable} / {totalSupported} Reachable Live
                  </Badge>
                </div>
                <p className="mt-1 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  {configuredProviders.length > 0 ? (
                    <>
                      You currently have <strong>{configuredProviders.length} active provider credentials</strong> configured ({configuredProviders.join(", ")}). Models supported by these keys are marked live and dynamically participate in smart routing.
                    </>
                  ) : (
                    <>
                      No provider credentials configured yet. Add your OpenAI, Anthropic, Google, or Groq keys in the Providers page to make models live and reachable.
                    </>
                  )}
                </p>
              </div>

              {/* 3 Tier Dynamic Cards */}
              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                {/* Economy Tier */}
                <div className="rounded-xl border-2 border-[var(--color-positive)]/30 bg-[var(--color-positive-bg)]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[var(--color-positive)]">&lt; 0.35 Score</span>
                      <Stamp tone="other">Tier 1 · Economy</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">
                      Tier 1: Economy ({t1Reachable} Live / {t1Total} Total)
                    </h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Ultra-low latency, sub-$1/Mtok. High-throughput classification, parsing, entity extraction, and fast chat.
                    </p>
                    <div className="mt-3 space-y-1 border-t border-[var(--color-positive)]/20 pt-2 font-mono text-[10px] text-[var(--color-positive)]">
                      <div>OpenAI: gpt-4o-mini, gpt-4.1-nano, 3.5-turbo</div>
                      <div>Anthropic: claude-3-5-haiku, claude-3-haiku</div>
                      <div>Google: gemini-2.5-flash-lite, 2.0-flash</div>
                      <div>Groq / Open: llama-3.1-8b, deepseek-v4-flash</div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-[var(--color-surface)]/70 p-2 font-mono text-[10px] text-[var(--color-positive)] border border-[var(--color-positive)]/20">
                    Blended Target: $0.05 – $0.80 / Mtok (80%–95% savings)
                  </div>
                </div>

                {/* Balanced Tier */}
                <div className="rounded-xl border-2 border-[var(--color-amber)]/30 bg-[var(--color-amber-bg)]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[var(--color-amber)]">0.35 – 0.70 Score</span>
                      <Stamp tone="pending">Tier 2 · Balanced</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">
                      Tier 2: Balanced ({t2Reachable} Live / {t2Total} Total)
                    </h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Enterprise production workhorses. Multi-turn reasoning, single-file code drafting, and structured JSON output.
                    </p>
                    <div className="mt-3 space-y-1 border-t border-[var(--color-amber)]/20 pt-2 font-mono text-[10px] text-[var(--color-amber)]">
                      <div>OpenAI: o3-mini, o1-mini, gpt-4.1-mini</div>
                      <div>Anthropic: claude-haiku-4-5, sonnet snapshots</div>
                      <div>Google: gemini-2.5-flash, gemini-3.6-flash</div>
                      <div>Groq / Open: llama-3.3-70b, deepseek-v3, qwen-72b</div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-[var(--color-surface)]/70 p-2 font-mono text-[10px] text-[var(--color-amber)] border border-[var(--color-amber)]/20">
                    Blended Target: $0.25 – $2.50 / Mtok (50%–70% savings)
                  </div>
                </div>

                {/* Frontier Tier */}
                <div className="rounded-xl border-2 border-[var(--color-accent)]/30 bg-[var(--color-accent-bg)]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[var(--color-accent)]">&gt; 0.70 Score</span>
                      <Stamp tone="agent">Tier 3 · Frontier</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">
                      Tier 3: Frontier ({t3Reachable} Live / {t3Total} Total)
                    </h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Flagship foundation models. Complex multi-file architecture, tool execution, math, and autonomous agent loops.
                    </p>
                    <div className="mt-3 space-y-1 border-t border-[var(--color-accent)]/20 pt-2 font-mono text-[10px] text-[var(--color-accent-dark)]">
                      <div>OpenAI: gpt-4o, o1, o3, gpt-5, gpt-4.1</div>
                      <div>Anthropic: claude-3-7-sonnet, claude-3-5-sonnet, opus</div>
                      <div>Google: gemini-2.5-pro, gemini-3.1-pro</div>
                      <div>Frontier Open: llama-3.1-405b, deepseek-r1, grok-4</div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-[var(--color-surface)]/70 p-2 font-mono text-[10px] text-[var(--color-accent-dark)] border border-[var(--color-accent)]/20">
                    Blended Target: $1.25 – $15.00+ / Mtok (Full Intelligence)
                  </div>
                </div>
              </div>

              {/* Search & Provider Filter for Live Models */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--color-line)] pb-3">
                  <div className="font-bold text-[var(--color-ink)] text-xs">
                    Live Model Inspection ({filteredModels.length} models):
                  </div>
                  <div className="flex items-center gap-2">
                    <input
                      type="text"
                      placeholder="Search model ID or provider…"
                      value={searchQuery}
                      onChange={(e) => setSearchQuery(e.target.value)}
                      className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-2.5 py-1 text-[11px] font-mono text-[var(--color-ink)] placeholder-[var(--color-muted-light)] focus:outline-none"
                    />
                  </div>
                </div>

                <div className="mt-2 flex flex-wrap gap-1">
                  <button
                    type="button"
                    onClick={() => setSelectedProviderFilter("all")}
                    className={`rounded px-2 py-0.5 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                      selectedProviderFilter === "all"
                        ? "bg-[var(--color-ink)] text-[var(--color-surface)]"
                        : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                    }`}
                  >
                    All ({activeModels.length})
                  </button>
                  {uniqueProviders.map((p) => {
                    const count = activeModels.filter((m) => m.provider.toLowerCase() === p).length;
                    const isConfigured = configuredProviders.some((cp) => cp.toLowerCase() === p);
                    return (
                      <button
                        key={p}
                        type="button"
                        onClick={() => setSelectedProviderFilter(p)}
                        className={`inline-flex items-center gap-1 rounded px-2 py-0.5 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                          selectedProviderFilter === p
                            ? "bg-[var(--color-ink)] text-[var(--color-surface)]"
                            : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                        }`}
                      >
                        {isConfigured && <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />}
                        <span>{PROVIDER_NAMES[p] || p}</span>
                        <span className="opacity-60">({count})</span>
                      </button>
                    );
                  })}
                </div>

                {/* Model preview table */}
                <div className="mt-3 max-h-48 overflow-y-auto rounded border border-[var(--color-line)]">
                  <table className="w-full text-left font-mono text-[10px]">
                    <thead className="bg-[var(--color-surface2)] border-b border-[var(--color-line)] sticky top-0 text-[var(--color-muted)]">
                      <tr>
                        <th className="p-1.5">Model ID</th>
                        <th className="p-1.5">Provider</th>
                        <th className="p-1.5">Tier</th>
                        <th className="p-1.5">Reachable</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--color-line)]">
                      {filteredModels.slice(0, 30).map((m) => (
                        <tr key={m.model_id} className="hover:bg-[var(--color-surface2)]/50">
                          <td className="p-1.5 font-bold text-[var(--color-ink)]">{m.model_id}</td>
                          <td className="p-1.5 text-[var(--color-muted)]">{PROVIDER_NAMES[m.provider.toLowerCase()] || m.provider}</td>
                          <td className="p-1.5">
                            <span className="uppercase text-[9px] font-bold px-1 py-0.2 rounded border border-[var(--color-line)]">
                              {String(m.tier)}
                            </span>
                          </td>
                          <td className="p-1.5">
                            {m.is_reachable ? (
                              <span className="inline-flex items-center gap-1 text-[var(--color-positive)] font-bold">
                                <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />
                                Live
                              </span>
                            ) : (
                              <span className="text-[var(--color-muted-light)]">Key unconfigured</span>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                  {filteredModels.length > 30 && (
                    <div className="p-1.5 text-center text-[10px] font-mono text-[var(--color-muted)] bg-[var(--color-surface2)]">
                      +{filteredModels.length - 30} more models… Use search above to filter.
                    </div>
                  )}
                </div>
              </div>
            </div>
          )}

          {/* TAB 4: CLINE & CODE SETUP */}
          {activeTab === "setup" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <div className="font-bold text-[var(--color-ink)]">Passthrough vs Dynamic Routing:</div>
                <p className="mt-1 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  Passthrough mode instructs Aegis to bypass semantic substitution and bandit selection. The exact model requested is dispatched straight to the upstream provider while Aegis tracks budgets, logs metrics, and protects your enterprise keys.
                </p>
              </div>

              <div>
                <h4 className="font-bold text-[var(--color-ink)] mb-2">1. Connecting Cline Extension to Aegis:</h4>
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px] space-y-1.5">
                  <div><span className="text-[var(--color-muted)]">API Provider:</span> <strong>OpenAI Compatible</strong></div>
                  <div><span className="text-[var(--color-muted)]">Base URL:</span> <strong>https://aegis.aitglobalindia.com/api/v1</strong> <span className="text-[var(--color-muted)] font-sans">(Port 443)</span></div>
                  <div><span className="text-[var(--color-muted)]">API Key:</span> <strong>aegis_sk_your_key_here</strong></div>
                  <div><span className="text-[var(--color-muted)]">Model ID:</span> <strong>auto</strong> (or exact model like <strong>anthropic/claude-3-5-sonnet</strong>)</div>
                  <div>
                    <span className="text-[var(--color-muted)]">Custom Headers:</span>
                    <pre className="mt-1 rounded bg-[var(--color-surface)] p-2 text-[10px] text-[var(--color-accent)] border border-[var(--color-line)]">
{`{
  "X-Aegis-Routing-Hint": "passthrough"
}`}
                    </pre>
                  </div>
                </div>
              </div>

              <div>
                <h4 className="font-bold text-[var(--color-ink)] mb-2">2. Python &amp; TypeScript SDK Integration:</h4>
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[10px] space-y-2">
                  <span className="text-[var(--color-muted)] block">Python (OpenAI SDK with Passthrough or Auto):</span>
                  <pre className="rounded bg-[var(--color-surface)] p-2.5 text-[var(--color-ink)] border border-[var(--color-line)] overflow-x-auto">
{`from openai import OpenAI

client = OpenAI(
    base_url="https://aegis.aitglobalindia.com/api/v1",
    api_key="aegis_sk_your_key_here",
    default_headers={"X-Aegis-Routing-Hint": "passthrough"} # or "auto"
)

# Request passes through directly to the requested model
response = client.chat.completions.create(
    model="anthropic/claude-3-5-sonnet",
    messages=[{"role": "user", "content": "Analyze system architecture"}]
)`}
                  </pre>
                </div>
              </div>
            </div>
          )}
        </div>

        {/* Modal Footer */}
        <div className="mt-3 pt-3 border-t border-[var(--color-line)] flex items-center justify-between shrink-0 font-mono text-[10px] text-[var(--color-muted)]">
          <div>Aegis Gateway Router &middot; Sub-0.2ms classification overhead</div>
          <button
            type="button"
            onClick={onClose}
            className="rounded border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1 font-bold text-[var(--color-ink)] hover:bg-[var(--color-ink)] hover:text-[var(--color-surface)] transition-colors cursor-pointer"
          >
            Close Guide
          </button>
        </div>
      </div>
    </div>
  );
}
