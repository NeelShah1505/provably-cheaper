"use client";

import { useState } from "react";
import { Badge, Stamp } from "./ui";

export interface SmartRoutingGuideModalProps {
  onClose: () => void;
}

export function SmartRoutingGuideModal({ onClose }: SmartRoutingGuideModalProps) {
  const [activeTab, setActiveTab] = useState<"tiers" | "formula" | "passthrough" | "10x">("tiers");

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-xs animate-in fade-in duration-150">
      <div className="w-full max-w-3xl rounded-xl border-2 border-[var(--color-line)] bg-[var(--color-surface)] p-6 shadow-[6px_6px_0_0_var(--color-ink)] max-h-[92vh] flex flex-col overflow-hidden">
        {/* Modal Header */}
        <div className="flex items-start justify-between border-b border-[var(--color-line)] pb-4 shrink-0">
          <div>
            <div className="flex items-center gap-2">
              <span className="flex h-6 w-6 items-center justify-center rounded-full bg-[var(--color-accent)] text-white font-mono text-xs font-black">
                ?
              </span>
              <h2 className="font-serif text-xl font-bold text-[var(--color-ink)]">
                Dynamic Smart Routing &amp; Capability Tiers
              </h2>
              <Badge tone="accent">v2.5 Engine</Badge>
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
        <div className="flex gap-2 border-b border-[var(--color-line)] pt-3 pb-2 shrink-0">
          <button
            type="button"
            onClick={() => setActiveTab("tiers")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all ${
              activeTab === "tiers"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            1. The 3 Tiers (Google, Anthropic, OpenAI)
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("10x")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all ${
              activeTab === "10x"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            2. Why Dynamic Routing is 100x Better
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("passthrough")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all ${
              activeTab === "passthrough"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            3. Passthrough &amp; Cline Setup
          </button>
          <button
            type="button"
            onClick={() => setActiveTab("formula")}
            className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all ${
              activeTab === "formula"
                ? "bg-[var(--color-ink)] text-white shadow-[2px_2px_0_0_var(--color-accent)]"
                : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)]"
            }`}
          >
            4. Scoring Signals
          </button>
        </div>

        {/* Tab Contents */}
        <div className="overflow-y-auto py-4 space-y-4 pr-1 text-xs">
          {activeTab === "tiers" && (
            <div>
              <div className="mb-3 text-[var(--color-muted)]">
                All 190+ reachable models are dissected into three deterministic capability tiers. In Smart Routing mode, Aegis matches your task complexity to the optimal tier:
              </div>

              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                {/* Cheap / Economy Tier */}
                <div className="rounded-xl border-2 border-[#3F6B34]/30 bg-[#DCE6CC]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#3F6B34]">&lt; 0.30 Score</span>
                      <Stamp tone="other">Economy</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Cheap Tier</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Ultra-low latency, sub-dollar tokens. Ideal for summaries, classification, extraction, and lightweight chat.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#3F6B34]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#2F5226]">gpt-4o-mini, gpt-4.1-nano, gpt-5-nano</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#2F5226]">claude-3-5-haiku</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#2F5226]">gemini-2.5-flash-lite, 1.5-flash</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#2F5226] border border-[#3F6B34]/20">
                    Target: $0.05 – $0.80 / Mtok (Avg 92% savings)
                  </div>
                </div>

                {/* Mid / Balanced Tier */}
                <div className="rounded-xl border-2 border-[#93630F]/30 bg-[#F1E0B4]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#93630F]">0.30 – 0.69 Score</span>
                      <Stamp tone="pending">Balanced</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Mid Tier</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      The daily workhorse. Fast reasoning, single-file code drafting, structured workflows, and high context.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#93630F]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#6D490B]">o3-mini, gpt-5-mini, gpt-4.1-mini</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#6D490B]">claude-haiku-4-5</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#6D490B]">gemini-2.5-flash, gemini-3.6-flash</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#6D490B] border border-[#93630F]/20">
                    Target: $0.25 – $1.25 / Mtok (Avg 65% savings)
                  </div>
                </div>

                {/* Frontier / Quality Tier */}
                <div className="rounded-xl border-2 border-[#A8341E]/30 bg-[#FBD5D5]/40 p-3.5 flex flex-col justify-between">
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-[#A8341E]">&ge; 0.70 Score</span>
                      <Stamp tone="agent">Frontier</Stamp>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-[var(--color-ink)]">Frontier Tier</h3>
                    <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                      Flagship foundation models. Multi-file refactoring, autonomous agent loops, deep STEM, zero error tolerance.
                    </p>
                    <div className="mt-3 space-y-1.5 border-t border-[#A8341E]/20 pt-2 font-mono text-[11px]">
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Anthropic:</span>{" "}
                        <span className="text-[#7A2414]">claude-3-5-sonnet, 3-7-sonnet, opus</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">OpenAI:</span>{" "}
                        <span className="text-[#7A2414]">gpt-4o, o1, o3, gpt-5</span>
                      </div>
                      <div>
                        <span className="font-bold text-[var(--color-ink)]">Google:</span>{" "}
                        <span className="text-[#7A2414]">gemini-2.5-pro, 3.1-pro</span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 rounded bg-white/70 p-2 font-mono text-[10px] text-[#7A2414] border border-[#A8341E]/20">
                    Target: $1.25 – $15.00+ / Mtok (Full Intelligence)
                  </div>
                </div>
              </div>
            </div>
          )}

          {activeTab === "10x" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-positive)] font-mono">✓</span> 1. Zero Quality Degradation Floor
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Requests with score &ge; 0.70 or containing <code>tools/functions</code> automatically trigger the Tool-use Floor and are <strong>never downgraded</strong>. Complex reasoning requests always run on frontier intelligence (Claude 3.5 Sonnet, GPT-4o, or Gemini 2.5 Pro).
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">⚡</span> 2. In-Flight Multi-Provider Failover
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  If your primary provider encounters rate limits (HTTP 429), server downtime (503), or network timeouts, Aegis immediately reroutes to an equivalent model on another provider (e.g. OpenAI GPT-4o ➔ Anthropic Claude 3.5 Sonnet ➔ Google Gemini 2.5 Pro) in sub-10ms. Your agents never crash.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🧠</span> 3. Reinforcement Learning Bandit (UCB1)
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Aegis dynamically updates model weights using empirical success rates, latency percentiles, and provider health. The bandit continuously finds the optimal cost-quality frontier across all reachable provider keys.
                </p>
              </div>

              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
                <h4 className="font-bold text-[var(--color-ink)] flex items-center gap-1.5">
                  <span className="text-[var(--color-accent)] font-mono">🔒</span> 4. Exact Micro-Cent Traceability
                </h4>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Every single token is billed at official provider micro-cents ($1/Mtok = 1,000,000 µ¢). Discounts for prefix prompt caching (e.g. 50% for OpenAI, 90% for Anthropic, 75% for Google) are calculated token-by-token with zero fabricated numbers.
                </p>
              </div>
            </div>
          )}

          {activeTab === "passthrough" && (
            <div className="space-y-3">
              <div className="rounded-lg border border-[var(--color-accent)]/30 bg-[var(--color-accent)]/5 p-3">
                <div className="font-bold text-[var(--color-ink)]">What is Passthrough Mode?</div>
                <p className="mt-1 text-[11px] text-[var(--color-muted)]">
                  Passthrough mode instructs Aegis to bypass complexity classification, semantic caching substitution, and bandit downgrades. The exact model requested is passed straight to the upstream provider while Aegis tracks budgets, logs metrics, and protects your enterprise keys.
                </p>
              </div>

              <div>
                <h4 className="font-bold text-[var(--color-ink)] mb-2">Connecting Cline Extension to Aegis:</h4>
                <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px] space-y-1.5">
                  <div><span className="text-[var(--color-muted)]">API Provider:</span> <strong>OpenAI Compatible</strong></div>
                  <div><span className="text-[var(--color-muted)]">Base URL:</span> <strong>https://aegis.aitglobalindia.com/api/v1</strong> <span className="text-red-500 font-sans">(no :8080!)</span></div>
                  <div><span className="text-[var(--color-muted)]">API Key:</span> <strong>aegis_sk_your_key_here</strong></div>
                  <div><span className="text-[var(--color-muted)]">Model ID:</span> <strong>anthropic/claude-3-5-sonnet</strong> or <strong>openai/gpt-4o</strong></div>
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

              <div className="text-[11px] text-[var(--color-muted)] bg-[var(--color-surface2)] p-2.5 rounded border border-[var(--color-line)]">
                💡 <strong>Pro Tip:</strong> You can also set your API Key&apos;s Default Routing Mode to <code>passthrough</code> on the Aegis Dashboard under <strong>API Keys</strong>. Then Cline doesn&apos;t need any custom headers at all!
              </div>
            </div>
          )}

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
            Aegis Gateway Router · Sub-0.2ms overhead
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
