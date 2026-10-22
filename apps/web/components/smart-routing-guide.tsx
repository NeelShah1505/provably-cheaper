"use client";

import { useState } from "react";
import { Badge, Stamp } from "./ui";

export interface SmartRoutingGuideModalProps {
  onClose: () => void;
}

export function SmartRoutingGuideModal({ onClose }: SmartRoutingGuideModalProps) {
  const [activeTab, setActiveTab] = useState<"tiers" | "modes" | "10x" | "passthrough" | "formula">("tiers");

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-xs animate-in fade-in duration-150">
      <div className="w-full max-w-4xl rounded-xl border-2 border-[var(--color-line)] bg-[var(--color-surface)] p-6 shadow-[6px_6px_0_0_var(--color-ink)] max-h-[92vh] flex flex-col overflow-hidden">
        {/* Modal Header */}
        <div className="flex items-start justify-between border-b border-[var(--color-line)] pb-4 shrink-0">
          <div>
            <div className="flex items-center gap-2">
              <span className="flex h-6 w-6 items-center justify-center rounded-full bg-[var(--color-accent)] text-white font-mono text-xs font-black">
                ?
              </span>
              <h2 className="font-serif text-xl font-bold text-[var(--color-ink)]">
                Dynamic Smart Routing &amp; Model Tiers
              </h2>
              <Badge tone="accent">v2.5 Dynamic Engine</Badge>
            </div>
            <p className="mt-1 text-xs text-[var(--color-muted)]">
              How Aegis analyzes prompt complexity in &lt;0.2ms, dynamically balances 190+ reachable models across 3 tiers, and preserves 100% frontier intelligence.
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
            onClick={() => setActiveTab("tiers")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap ${
              activeTab === "tiers"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            1. 3 Tiers &amp; 190+ Models
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("modes")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap ${
              activeTab === "modes"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            2. Routing Modes (Auto / Passthrough / ...)
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("10x")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap ${
              activeTab === "10x"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            3. Why Dynamic Routing is 100x Better
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("passthrough")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap ${
              activeTab === "passthrough"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            4. Cline &amp; Code Setup
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("formula")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all whitespace-nowrap ${
              activeTab === "formula"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            5. Scoring Signals
          </button>
        </div>

        {/* Tab Contents */}
        <div className="overflow-y-auto py-4 space-y-4 pr-1 text-xs">
          {/* TAB 1: 3 TIERS & 190+ MODELS */}
          {activeTab === "tiers" && (
            <div className="space-y-4">
              <div className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface2)] p-3">
                <div className="flex items-center gap-2">
                  <span className="flex h-2.5 w-2.5 rounded-full bg-[var(--color-positive)] animate-pulse" />
                  <span className="font-bold text-[var(--color-ink)]">Real-Time Dynamic Key Ingestion:</span>
                </div>
                <p className="mt-1 text-[11px] text-[var(--color-muted)] leading-relaxed">
                  When you or your admin configure provider keys (OpenAI, Anthropic, Google, Groq, DeepSeek, Mistral, NVIDIA NIM, ZAI, etc.), Aegis dynamically unlocks <strong>all 180–190+ reachable models</strong> and automatically partitions them into the 3 deterministic capability tiers in real time. Dynamic routing is <strong>not</strong> limited to 3 hardcoded models—it dynamically evaluates, ranks, and failovers across the <strong>entire active candidate set</strong> unlocked by your credentials.
                </p>
              </div>

              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                {/* Cheap / Economy Tier */}
                <div className="rounded-xl border-2 border-[#3F6B34]/30 bg-[#DCE6CC]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#3F6B34]">&lt; 0.35 Score</span>
                      <Stamp tone="other">Tier 1 · Economy</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Tier 1: Cheap / Economy (~65 Models)</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Ultra-low latency, sub-$1/Mtok. Ideal for classification, summarization, entity extraction, semantic filtering, and lightweight chat.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#3F6B34]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#2F5226]">gpt-4o-mini, gpt-4.1-nano, gpt-5-nano, gpt-3.5-turbo, embeddings</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#2F5226]">claude-3-5-haiku, claude-3-haiku</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#2F5226]">gemini-2.5-flash-lite, gemini-2.0-flash, gemini-1.5-flash-8b</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Open Source:</span>{" "}
                        <span className="text-[#2F5226]">groq/llama-3.1-8b, deepseek-v4-flash, mistral-small, zai/glm-5.3-flash, nova-lite</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#2F5226] border border-[#3F6B34]/20">
                    Blended Target: $0.05 – $0.80 / Mtok (80%–95% savings)
                  </div>
                </div>

                {/* Mid / Balanced Tier */}
                <div className="rounded-xl border-2 border-[#93630F]/30 bg-[#F1E0B4]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#93630F]">0.35 – 0.70 Score</span>
                      <Stamp tone="pending">Tier 2 · Balanced</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Tier 2: Mid / Balanced (~75 Models)</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      The enterprise workhorse. Multi-turn reasoning, single-file code drafting, structured JSON output, tool execution, and 1M+ context.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#93630F]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#6D490B]">o3-mini, o1-mini, gpt-5-mini, gpt-4.1-mini, o4-mini</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#6D490B]">claude-haiku-4-5</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#6D490B]">gemini-2.5-flash, gemini-3.6-flash, gemini-3.7-flash, gemini-3.8-flash</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Open Source:</span>{" "}
                        <span className="text-[#6D490B]">llama-3.3-70b (Groq/NIM), deepseek-v4-pro, deepseek-v3, qwen-2.5-72b, mistral-large, nova-pro</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#6D490B] border border-[#93630F]/20">
                    Blended Target: $0.25 – $2.50 / Mtok (50%–70% savings)
                  </div>
                </div>

                {/* Frontier / Quality Tier */}
                <div className="rounded-xl border-2 border-[#A8341E]/30 bg-[#FBD5D5]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#A8341E]">&gt; 0.70 Score</span>
                      <Stamp tone="agent">Tier 3 · Frontier</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Tier 3: Frontier / Quality (~50 Models)</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Flagship foundation intelligence. Multi-file refactoring, autonomous agent loops, deep STEM/math reasoning, zero degradation floor.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#A8341E]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#7A2414]">gpt-4o, o1, o3, gpt-5, gpt-4.1, gpt-sol, gpt-terra, fine-tuned flagships</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#7A2414]">claude-3-7-sonnet, claude-3-5-sonnet, claude-3-opus, opus-4.5–5.1</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#7A2414]">gemini-2.5-pro, gemini-3.1-pro-preview, vertex variants</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Frontier Tier:</span>{" "}
                        <span className="text-[#7A2414]">nvidia/llama-3.1-405b, grok-4.6, kimi-k3, glm-5.3, deepseek-r1</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#7A2414] border border-[#A8341E]/20">
                    Blended Target: $1.25 – $15.00+ / Mtok (Full Intelligence)
                  </div>
                </div>
              </div>

              {/* Comprehensive Provider Capability Breakdown */}
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] text-xs mb-2">
                  Complete Provider Dissection Matrix Across All 190+ Reachable Models:
                </h4>
                <div className="grid grid-cols-1 sm:grid-cols-2 md:grid-cols-4 gap-2 font-mono text-[10px]">
                  <div className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] p-2">
                    <span className="font-bold text-[var(--color-ink)] block border-b border-[var(--color-line)] pb-1">OpenAI Family</span>
                    <div className="mt-1 space-y-0.5 text-[var(--color-muted)]">
                      <div><strong className="text-[#3F6B34]">T1:</strong> gpt-4o-mini, 4.1-nano, 5-nano, 3.5-turbo, text-embedding-3</div>
                      <div><strong className="text-[#93630F]">T2:</strong> o3-mini, o1-mini, 4.1-mini, 5-mini, o4-mini</div>
                      <div><strong className="text-[#A8341E]">T3:</strong> gpt-4o, o1, o3, gpt-5, gpt-4.1, gpt-sol, gpt-terra</div>
                    </div>
                  </div>

                  <div className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] p-2">
                    <span className="font-bold text-[var(--color-ink)] block border-b border-[var(--color-line)] pb-1">Anthropic Claude</span>
                    <div className="mt-1 space-y-0.5 text-[var(--color-muted)]">
                      <div><strong className="text-[#3F6B34]">T1:</strong> claude-3-5-haiku, claude-3-haiku</div>
                      <div><strong className="text-[#93630F]">T2:</strong> claude-haiku-4-5, sonnet snapshots</div>
                      <div><strong className="text-[#A8341E]">T3:</strong> claude-3-7-sonnet, 3-5-sonnet, 3-opus, opus-4.5–5.1</div>
                    </div>
                  </div>

                  <div className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] p-2">
                    <span className="font-bold text-[var(--color-ink)] block border-b border-[var(--color-line)] pb-1">Google Gemini</span>
                    <div className="mt-1 space-y-0.5 text-[var(--color-muted)]">
                      <div><strong className="text-[#3F6B34]">T1:</strong> gemini-2.5-flash-lite, 2.0-flash-lite, 1.5-flash-8b</div>
                      <div><strong className="text-[#93630F]">T2:</strong> gemini-2.5-flash, 3.6-flash, 3.7-flash, 3.8-flash</div>
                      <div><strong className="text-[#A8341E]">T3:</strong> gemini-2.5-pro, gemini-3.1-pro-preview</div>
                    </div>
                  </div>

                  <div className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] p-2">
                    <span className="font-bold text-[var(--color-ink)] block border-b border-[var(--color-line)] pb-1">Open Ecosystem</span>
                    <div className="mt-1 space-y-0.5 text-[var(--color-muted)]">
                      <div><strong className="text-[#3F6B34]">T1:</strong> llama-3.1-8b, deepseek-v4-flash, mistral-small, glm-5.3-flash</div>
                      <div><strong className="text-[#93630F]">T2:</strong> llama-3.3-70b, deepseek-v3, codestral, qwen-72b, nova-pro</div>
                      <div><strong className="text-[#A8341E]">T3:</strong> llama-3.1-405b, deepseek-r1, grok-4.6, kimi-k3, glm-5.3</div>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* TAB 2: ROUTING MODES */}
          {activeTab === "modes" && (
            <div className="space-y-3">
              <div className="text-[var(--color-muted)]">
                Aegis supports 5 deterministic routing modes selectable via virtual model names (<code>model: &quot;auto&quot;</code>) or HTTP headers (<code>X-Aegis-Routing-Hint</code>):
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)]">auto</span>
                    <Badge tone="accent">Default</Badge>
                  </div>
                  <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                    Dynamic complexity classification. Simple queries route to Cheap tier, medium to Mid tier, and complex queries stay on Frontier models.
                  </p>
                  <div className="mt-2 font-mono text-[10px] text-[var(--color-muted-light)]">
                    <code>model: &quot;auto&quot;</code> or <code>X-Aegis-Routing-Hint: auto</code>
                  </div>
                </div>

                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)]">passthrough</span>
                    <Badge tone="neutral">Escape Hatch</Badge>
                  </div>
                  <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                    Never substitutes. Passes the exact model requested directly to the provider while maintaining token billing, budget enforcement, and encryption.
                  </p>
                  <div className="mt-2 font-mono text-[10px] text-[var(--color-muted-light)]">
                    <code>X-Aegis-Routing-Hint: passthrough</code> (or set Key Default)
                  </div>
                </div>

                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)]">economy (or cheap)</span>
                    <Badge tone="success">Max Savings</Badge>
                  </div>
                  <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                    Trades harder for cost. Both simple and medium tasks drop to Cheap tier. Complex tasks still floor at Frontier tier (quality never breaks).
                  </p>
                  <div className="mt-2 font-mono text-[10px] text-[var(--color-muted-light)]">
                    <code>model: &quot;economy&quot;</code> or <code>X-Aegis-Routing-Hint: economy</code>
                  </div>
                </div>

                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)]">balanced</span>
                    <Badge tone="warm">Sweet Spot</Badge>
                  </div>
                  <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                    The enterprise standard: simple queries drop to Cheap tier, medium to Mid tier, and complex queries run on Frontier models.
                  </p>
                  <div className="mt-2 font-mono text-[10px] text-[var(--color-muted-light)]">
                    <code>model: &quot;balanced&quot;</code> or <code>X-Aegis-Routing-Hint: balanced</code>
                  </div>
                </div>

                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 col-span-1 md:col-span-2">
                  <div className="flex items-center justify-between">
                    <span className="font-mono font-bold text-[var(--color-ink)]">quality</span>
                    <Badge tone="warn">Minimal Substitution</Badge>
                  </div>
                  <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                    Substitutes only where the saving is essentially free. Simple queries drop to Mid tier; medium and complex queries run on the exact model requested.
                  </p>
                  <div className="mt-2 font-mono text-[10px] text-[var(--color-muted-light)]">
                    <code>model: &quot;quality&quot;</code> or <code>X-Aegis-Routing-Hint: quality</code>
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* TAB 3: WHY 100X BETTER */}
          {activeTab === "10x" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-positive)] font-mono">✓</span> 1. Zero Quality Degradation Floor
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Requests with score &ge; 0.70 or containing <code>tools/functions</code> automatically trigger the Tool-use Floor (0.75) and are <strong>never downgraded</strong>. Complex reasoning requests always run on frontier intelligence (Claude 3.5/3.7 Sonnet, GPT-4o, or Gemini 2.5 Pro).
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">⚡</span> 2. In-Flight Multi-Provider Failover &amp; Circuit Breaking
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  If your primary provider encounters rate limits (HTTP 429), server downtime (503), or network timeouts, Aegis immediately reroutes to an equivalent model on another provider (e.g. OpenAI GPT-4o ➔ Anthropic Claude 3.5 Sonnet ➔ Google Gemini 2.5 Pro) in sub-10ms. Your agents never halt.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🧠</span> 3. Reinforcement Learning Bandit (UCB1 &amp; Bayesian Scoring)
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Aegis dynamically updates model weights using empirical success rates, latency percentiles, and provider health. The bandit continuously finds the optimal cost-quality frontier across all reachable provider keys without manual configuration.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🔒</span> 4. Exact Micro-Cent Traceability ($1/Mtok = 1,000,000 µ¢)
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Every single token is billed at official provider micro-cents. Discounts for prefix prompt caching (e.g. 50% for OpenAI, 90% for Anthropic, 75% for Google) are calculated token-by-token with zero fabricated numbers.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🔗</span> 5. Prompt KV-Cache Multi-Turn Affinity
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Multi-turn chat sessions with identical system prompts hash to a shared affinity key, pinning turns to the same model so you retain upstream KV prompt cache discounts across the conversation.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🛡️</span> 6. Adaptive Budget Headroom Protection
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  When an organization or API key is within 10 requests of budget exhaustion, the router smoothly tightens the target tier to Economy before hard cap enforcement, preventing abrupt 402 outages.
                </p>
              </div>
            </div>
          )}

          {/* TAB 4: PASSTHROUGH & CLINE SETUP */}
          {activeTab === "passthrough" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-accent)]/30 bg-[var(--color-accent)]/5 p-3">
                <div className="font-bold text-[var(--color-ink)]">What is Passthrough Mode?</div>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Passthrough mode instructs Aegis to bypass complexity classification, semantic substitution, and bandit downgrades. The exact model requested is passed straight to the upstream provider while Aegis tracks budgets, logs metrics, and protects your enterprise keys.
                </p>
              </div>

              <div>
                <h4 className="font-bold text-[var(--color-ink)] mb-2">1. Connecting Cline Extension to Aegis:</h4>
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px] space-y-1.5">
                  <div><span className="text-[var(--color-muted)]">API Provider:</span> <strong>OpenAI Compatible</strong></div>
                  <div><span className="text-[var(--color-muted)]">Base URL:</span> <strong>https://aegis.aitglobalindia.com/api/v1</strong> <span className="text-red-500 font-sans font-bold">(port 443 — do NOT use :8080)</span></div>
                  <div><span className="text-[var(--color-muted)]">API Key:</span> <strong>aegis_sk_your_key_here</strong></div>
                  <div><span className="text-[var(--color-muted)]">Model ID:</span> <strong>anthropic/claude-3-5-sonnet</strong> or <strong>openai/gpt-4o</strong> or <strong>auto</strong></div>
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
                <h4 className="font-bold text-[var(--color-ink)] mb-2">2. In Python (OpenAI SDK):</h4>
                <pre className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[10px] text-[var(--color-ink)] overflow-x-auto">
{`from openai import OpenAI

client = OpenAI(
    base_url="https://aegis.aitglobalindia.com/api/v1",
    api_key="aegis_sk_your_key_here",
    default_headers={"X-Aegis-Routing-Hint": "passthrough"} # or "auto"
)

response = client.chat.completions.create(
    model="anthropic/claude-3-5-sonnet", # exact model
    messages=[{"role": "user", "content": "Write high-performance Rust"}]
)
print(response.choices[0].message.content)`}
                </pre>
              </div>

              <div className="text-[11px] text-[var(--color-muted)] bg-[var(--color-surface2)] p-2.5 rounded border border-[var(--color-line)]">
                💡 <strong>Pro Tip:</strong> You can also set your API Key&apos;s Default Routing Mode to <code>passthrough</code> on the Aegis Dashboard under <strong>API Keys</strong>. Then Cline and your SDKs don&apos;t need any custom headers at all!
              </div>
            </div>
          )}

          {/* TAB 5: SCORING SIGNALS */}
          {activeTab === "formula" && (
            <div>
              <div className="mb-2 text-[var(--color-muted)]">
                The sub-millisecond Rust classifier calculates a 0.00 – 1.00 score before routing:
              </div>
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] overflow-hidden text-xs">
                <div className="grid grid-cols-12 border-b border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 font-mono font-bold text-[var(--color-ink)]">
                  <div className="col-span-4">Signal</div>
                  <div className="col-span-3">Score Impact</div>
                  <div className="col-span-5">Purpose</div>
                </div>
                <div className="divide-y divide-[var(--color-line)] font-mono text-[11px]">
                  <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                    <div className="col-span-4 font-semibold text-[var(--color-ink)]">Baseline</div>
                    <div className="col-span-3 text-[var(--color-ink)] font-bold">+0.10</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]">Assumes baseline substance until proven trivial.</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center">
                    <div className="col-span-4 font-semibold text-[var(--color-accent)]">Reasoning Verbs</div>
                    <div className="col-span-3 text-[var(--color-accent)] font-bold">up to +0.48</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]">Words like <em>analyze, prove, debug, architect</em>.</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                    <div className="col-span-4 font-semibold text-[var(--color-accent)]">Code Writing / Blocks</div>
                    <div className="col-span-3 text-[var(--color-accent)] font-bold">+0.22 / +0.20</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]"><em>write, implement, refactor</em> or fenced code.</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center">
                    <div className="col-span-4 font-semibold text-[var(--color-accent)]">Explanatory Query</div>
                    <div className="col-span-3 text-[var(--color-accent)] font-bold">+0.28</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]"><em>explain, compare, summarize, overview</em>.</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center bg-[var(--color-surface)]">
                    <div className="col-span-4 font-semibold text-[var(--color-accent)]">Context Length &amp; Turns</div>
                    <div className="col-span-3 text-[var(--color-accent)] font-bold">up to +0.42</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]">Tokens &gt; 3,000 (+0.30) and multi-turn (+0.12).</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center">
                    <div className="col-span-4 font-semibold text-blue-600">Short Single Question</div>
                    <div className="col-span-3 text-blue-600 font-bold">-0.16</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]">Concise single question safely routed to Economy.</div>
                  </div>
                  <div className="grid grid-cols-12 px-3 py-2 items-center bg-[#F1E0B4]/40">
                    <div className="col-span-4 font-semibold text-[var(--color-amber)]">Tool Calling Floor</div>
                    <div className="col-span-3 text-[var(--color-amber)] font-bold">Floor 0.75</div>
                    <div className="col-span-5 font-sans text-[var(--color-muted)]">Tool/function calls always floor at 0.75 for frontier execution.</div>
                  </div>
                </div>
              </div>
            </div>
          )}
        </div>

        {/* Modal Footer */}
        <div className="mt-3 flex items-center justify-between border-t border-[var(--color-line)] pt-3 shrink-0">
          <div className="text-[11px] text-[var(--color-muted)] font-mono">
            Aegis Gateway Router · Sub-0.2ms classification overhead
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-4 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface)] transition-all cursor-pointer"
          >
            Close Guide
          </button>
        </div>
      </div>
    </div>
  );
}
