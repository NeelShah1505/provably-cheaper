"use client";

import { useState, useEffect, useRef, useCallback } from "react";

// ---------------------------------------------------------------------------
// Station 1: "The Request Journey" - Animated Pipeline Visualizer
// A glowing request orb travels through Aegis's 5-stage pipeline. Visitors
// type a prompt and watch it get classified, cached, and routed in real-time.
// ---------------------------------------------------------------------------

interface PipelineScenario {
  id: string;
  prompt: string;
  features: {
    tokenCount: number;
    codeBlocks: number;
    reasoningKeywords: number;
    mathSyntax: number;
    questionDensity: number;
  };
  complexityScore: number;
  complexityBand: "Simple" | "Medium" | "Complex";
  cacheResult: "L1 Hit" | "L2 Hit" | "L3 Semantic" | "Miss";
  cacheTier: number; // 0=miss, 1=L1, 2=L2, 3=L3
  requestedModel: string;
  routedModel: string;
  routingReason: string;
  compressionBefore: number;
  compressionAfter: number;
  baselineCostMc: number;
  actualCostMc: number;
  latencyMs: number;
  overheadMs: number;
}

const PIPELINE_SCENARIOS: PipelineScenario[] = [
  {
    id: "classify",
    prompt: "Classify this ticket: 'My card was billed twice for the annual plan.'",
    features: { tokenCount: 18, codeBlocks: 0, reasoningKeywords: 0, mathSyntax: 0, questionDensity: 0.06 },
    complexityScore: 0.14,
    complexityBand: "Simple",
    cacheResult: "Miss",
    cacheTier: 0,
    requestedModel: "gpt-4o",
    routedModel: "gpt-4o-mini",
    routingReason: "Complexity downscale - simple classification",
    compressionBefore: 312,
    compressionAfter: 298,
    baselineCostMc: 7500,
    actualCostMc: 450,
    latencyMs: 284,
    overheadMs: 0.24,
  },
  {
    id: "cached-qa",
    prompt: "What is our refund policy for subscriptions canceled within 14 days?",
    features: { tokenCount: 14, codeBlocks: 0, reasoningKeywords: 0, mathSyntax: 0, questionDensity: 0.07 },
    complexityScore: 0.22,
    complexityBand: "Simple",
    cacheResult: "L1 Hit",
    cacheTier: 1,
    requestedModel: "claude-3.5-sonnet",
    routedModel: "cache-layer",
    routingReason: "Exact match - L1 in-memory hit (<50ns)",
    compressionBefore: 0,
    compressionAfter: 0,
    baselineCostMc: 15000,
    actualCostMc: 0,
    latencyMs: 14,
    overheadMs: 0.19,
  },
  {
    id: "code-gen",
    prompt: "Write a recursive PostgreSQL CTE for monthly cohort retention with dynamic churn windows.",
    features: { tokenCount: 22, codeBlocks: 0, reasoningKeywords: 3, mathSyntax: 1, questionDensity: 0 },
    complexityScore: 0.91,
    complexityBand: "Complex",
    cacheResult: "Miss",
    cacheTier: 0,
    requestedModel: "claude-3.5-sonnet",
    routedModel: "claude-3.5-sonnet",
    routingReason: "High reasoning - flagship passthrough",
    compressionBefore: 1840,
    compressionAfter: 1620,
    baselineCostMc: 24000,
    actualCostMc: 24000,
    latencyMs: 1420,
    overheadMs: 0.31,
  },
  {
    id: "semantic-cache",
    prompt: "Explain the company's return policy for items purchased in the last two weeks.",
    features: { tokenCount: 16, codeBlocks: 0, reasoningKeywords: 0, mathSyntax: 0, questionDensity: 0 },
    complexityScore: 0.19,
    complexityBand: "Simple",
    cacheResult: "L3 Semantic",
    cacheTier: 3,
    requestedModel: "gpt-4o",
    routedModel: "cache-layer",
    routingReason: "Semantic match - Qdrant cosine similarity 0.96",
    compressionBefore: 0,
    compressionAfter: 0,
    baselineCostMc: 10500,
    actualCostMc: 120,
    latencyMs: 42,
    overheadMs: 0.22,
  },
];

const STAGE_NAMES = [
  "Feature Extraction",
  "Cache Lookup",
  "Smart Routing",
  "Compression",
  "Provider Dispatch",
] as const;

function formatMicroCents(mc: number): string {
  return `$${(mc / 1_000_000).toFixed(mc < 1000 ? 6 : 4)}`;
}

export function PipelineVisualizer() {
  const [selectedId, setSelectedId] = useState(PIPELINE_SCENARIOS[0]!.id);
  const [activeStage, setActiveStage] = useState(5); // 0-5, 5 = all complete
  const [orbPosition, setOrbPosition] = useState(100); // percentage across the track
  const [isAnimating, setIsAnimating] = useState(false);
  const [expandedStage, setExpandedStage] = useState<number | null>(null);
  const timeoutsRef = useRef<NodeJS.Timeout[]>([]);

  const current = PIPELINE_SCENARIOS.find((s) => s.id === selectedId) ?? PIPELINE_SCENARIOS[0]!;

  const runPipeline = useCallback(
    (id: string) => {
      if (isAnimating) return;
      setSelectedId(id);
      setIsAnimating(true);
      setActiveStage(0);
      setOrbPosition(0);
      setExpandedStage(null);

      // Clear any prior timeouts
      timeoutsRef.current.forEach(clearTimeout);
      timeoutsRef.current = [];

      const scenario = PIPELINE_SCENARIOS.find((s) => s.id === id) ?? PIPELINE_SCENARIOS[0]!;
      // Cache hits skip stages 3-4 (routing + compression)
      const isCacheHit = scenario.cacheTier > 0;
      const stageDuration = 400;

      // Stage 1: Feature Extraction
      const t1 = setTimeout(() => { setActiveStage(1); setOrbPosition(20); }, stageDuration * 0);
      // Stage 2: Cache Lookup
      const t2 = setTimeout(() => { setActiveStage(2); setOrbPosition(40); }, stageDuration * 1);
      timeoutsRef.current.push(t1, t2);

      if (isCacheHit) {
        // Skip routing + compression, jump to dispatch
        const tEnd = setTimeout(() => { setActiveStage(5); setOrbPosition(100); setIsAnimating(false); }, stageDuration * 2);
        timeoutsRef.current.push(tEnd);
      } else {
        // Stage 3: Smart Routing
        const t3 = setTimeout(() => { setActiveStage(3); setOrbPosition(60); }, stageDuration * 2);
        // Stage 4: Compression
        const t4 = setTimeout(() => { setActiveStage(4); setOrbPosition(80); }, stageDuration * 3);
        // Stage 5: Provider Dispatch
        const t5 = setTimeout(() => { setActiveStage(5); setOrbPosition(100); setIsAnimating(false); }, stageDuration * 4);
        timeoutsRef.current.push(t3, t4, t5);
      }
    },
    [isAnimating],
  );

  // Clear all pending timeouts on unmount
  useEffect(() => {
    return () => {
      timeoutsRef.current.forEach(clearTimeout);
    };
  }, []);

  const orbColor =
    current.cacheTier > 0
      ? "var(--color-positive)"
      : current.complexityBand === "Complex"
        ? "var(--color-accent)"
        : "var(--color-ochre)";

  const savingsPercent =
    current.baselineCostMc > 0
      ? Math.round(((current.baselineCostMc - current.actualCostMc) / current.baselineCostMc) * 100)
      : 0;

  return (
    <div className="space-y-6">
      {/* Prompt Selector */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
        <div className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-muted-light)] mb-3">
          Choose a workload - or watch the request travel
        </div>
        <div className="flex flex-wrap gap-2">
          {PIPELINE_SCENARIOS.map((s) => (
            <button
              key={s.id}
              type="button"
              onClick={() => runPipeline(s.id)}
              disabled={isAnimating}
              className={`rounded-lg px-3.5 py-2 text-xs font-bold transition-all border ${
                s.id === selectedId
                  ? "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)] shadow-[2px_2px_0_var(--shadow-color)]"
                  : "bg-[var(--color-surface2)] text-[var(--color-muted)] border-[var(--color-ink)] hover:bg-[var(--color-line)] hover:text-[var(--color-ink)]"
              } ${isAnimating ? "opacity-50 cursor-not-allowed" : ""}`}
            >
              {s.id === "classify" && "Classification"}
              {s.id === "cached-qa" && "L1 Cache Hit"}
              {s.id === "code-gen" && "Deep Reasoning"}
              {s.id === "semantic-cache" && "Semantic Cache"}
            </button>
          ))}
        </div>

        {/* Current Prompt Display */}
        <div className="mt-3 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3">
          <div className="flex items-center gap-2 text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted-light)] mb-1">
            <span>Inbound Prompt</span>
            <span className="text-[var(--color-accent)]">→ {current.requestedModel}</span>
          </div>
          <p className="text-xs font-mono text-[var(--color-ink)] leading-relaxed">
            &ldquo;{current.prompt}&rdquo;
          </p>
        </div>
      </div>

      {/* Pipeline Track - the visual journey */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)] overflow-hidden">
        <div className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-ink)] mb-4">
          Deterministic Microsecond Pipeline
        </div>

        {/* Orb Track */}
        <div className="relative mb-6">
          <div className="h-1.5 rounded-full bg-[var(--color-surface2)] border border-[var(--color-line)]" />
          {/* Completed track */}
          <div
            className="absolute top-0 left-0 h-1.5 rounded-full transition-all duration-400 ease-out"
            style={{
              width: `${orbPosition}%`,
              backgroundColor: orbColor,
              transitionDuration: "400ms",
            }}
          />
          {/* The orb */}
          <div
            className="absolute top-1/2 -translate-y-1/2 w-4 h-4 rounded-full transition-all ease-out"
            style={{
              left: `${orbPosition}%`,
              transform: `translateX(-50%) translateY(-50%)`,
              backgroundColor: orbColor,
              boxShadow: `0 0 12px ${orbColor}, 0 0 24px ${orbColor}40`,
              transitionDuration: "400ms",
            }}
          />
          {/* Stage markers */}
          {STAGE_NAMES.map((_, i) => (
            <div
              key={i}
              className="absolute top-1/2 -translate-y-1/2 w-2.5 h-2.5 rounded-full border-2 transition-colors duration-300"
              style={{
                left: `${(i + 1) * 20}%`,
                transform: "translateX(-50%) translateY(-50%)",
                backgroundColor: activeStage > i ? orbColor : "var(--color-surface2)",
                borderColor: activeStage > i ? orbColor : "var(--color-line)",
              }}
            />
          ))}
        </div>

        {/* Stage Cards */}
        <div className="grid grid-cols-5 gap-2">
          {STAGE_NAMES.map((name, i) => {
            const isActive = activeStage > i;
            const isExpanded = expandedStage === i;
            const isCacheHit = current.cacheTier > 0;
            const isSkipped = isCacheHit && (i === 2 || i === 3); // routing + compression skipped on cache hit

            return (
              <button
                key={i}
                type="button"
                onClick={() => setExpandedStage(isExpanded ? null : i)}
                className={`rounded-xl border p-3 text-left transition-all ${
                  isSkipped
                    ? "opacity-30 border-dashed border-[var(--color-muted-light)] bg-[var(--color-surface2)]"
                    : isActive
                      ? "border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)]"
                      : "border-[var(--color-line)] bg-[var(--color-surface2)] opacity-40"
                } ${isExpanded ? "ring-2 ring-[var(--color-accent)]" : ""}`}
              >
                <div className="text-[9px] font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
                  {i + 1}. {name}
                </div>
                <div className="mt-1.5 text-[10px] font-bold text-[var(--color-ink)]">
                  {isSkipped && "Skipped"}
                  {!isSkipped && i === 0 && isActive && `Score: ${current.complexityScore.toFixed(2)}`}
                  {!isSkipped && i === 1 && isActive && current.cacheResult}
                  {!isSkipped && i === 2 && isActive && current.routedModel.split("/").pop()}
                  {!isSkipped && i === 3 && isActive && `${current.compressionBefore - current.compressionAfter} tokens saved`}
                  {!isSkipped && i === 4 && isActive && `${current.latencyMs}ms`}
                  {!isActive && !isSkipped && "Waiting..."}
                </div>
              </button>
            );
          })}
        </div>

        {/* Expanded Stage Detail */}
        {expandedStage !== null && (
          <div className="mt-4 rounded-xl border border-[var(--color-accent)] bg-[var(--color-accent-bg)] p-4 transition-all">
            {expandedStage === 0 && (
              <StageFeatureExtraction features={current.features} score={current.complexityScore} band={current.complexityBand} />
            )}
            {expandedStage === 1 && (
              <StageCacheLookup result={current.cacheResult} tier={current.cacheTier} />
            )}
            {expandedStage === 2 && (
              <StageSmartRouting requested={current.requestedModel} routed={current.routedModel} reason={current.routingReason} />
            )}
            {expandedStage === 3 && (
              <StageCompression before={current.compressionBefore} after={current.compressionAfter} />
            )}
            {expandedStage === 4 && (
              <StageDispatch latency={current.latencyMs} overhead={current.overheadMs} model={current.routedModel} />
            )}
          </div>
        )}
      </div>

      {/* Result Card */}
      {activeStage >= 5 && (
        <div className="rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-terminal)] p-5 shadow-[4px_4px_0_var(--shadow-color)] text-[var(--color-ink-on-terminal)]">
          <div className="flex items-center justify-between mb-3">
            <span className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-muted-on-terminal)]">Pipeline Result</span>
            <span
              className="rounded-full px-2.5 py-0.5 text-[10px] font-bold uppercase tracking-wider"
              style={{
                backgroundColor: savingsPercent > 0 ? "var(--color-positive)" : "var(--color-muted-light)",
                color: "var(--color-surface)",
              }}
            >
              {savingsPercent}% saved
            </span>
          </div>
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-xs font-mono">
            <div>
              <span className="text-[var(--color-muted-on-terminal)]">Baseline</span>
              <div className="text-[var(--color-ink-on-terminal)] font-bold">{formatMicroCents(current.baselineCostMc)}</div>
            </div>
            <div>
              <span className="text-[var(--color-muted-on-terminal)]">Actual</span>
              <div className="text-[var(--color-accent-on-terminal)] font-bold">{formatMicroCents(current.actualCostMc)}</div>
            </div>
            <div>
              <span className="text-[var(--color-muted-on-terminal)]">Overhead</span>
              <div className="text-[var(--color-ink-on-terminal)] font-bold">{current.overheadMs}ms</div>
            </div>
            <div>
              <span className="text-[var(--color-muted-on-terminal)]">Route</span>
              <div className="text-[var(--color-accent-on-terminal)] font-bold">{current.routedModel}</div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Expanded Stage Sub-Components
// ---------------------------------------------------------------------------

function StageFeatureExtraction({
  features,
  score,
  band,
}: {
  features: PipelineScenario["features"];
  score: number;
  band: string;
}) {
  const featureEntries: [string, number][] = [
    ["Token count", features.tokenCount],
    ["Code blocks", features.codeBlocks],
    ["Reasoning keywords", features.reasoningKeywords],
    ["Math syntax", features.mathSyntax],
    ["Question density", features.questionDensity],
  ];

  return (
    <div>
      <div className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-ink)] mb-2">
        14-Feature ML Classifier - Top 5 Signals
      </div>
      <div className="grid grid-cols-5 gap-2">
        {featureEntries.map(([label, value]) => (
          <div key={label} className="text-center">
            <div className="text-[10px] text-[var(--color-muted)] font-medium">{label}</div>
            <div className="text-sm font-bold text-[var(--color-ink)] font-mono">{value}</div>
          </div>
        ))}
      </div>
      <div className="mt-3 flex items-center gap-3">
        <div className="flex-1 h-2.5 rounded-full bg-[var(--color-surface)] border border-[var(--color-line)] overflow-hidden">
          <div
            className="h-full rounded-full transition-all duration-500"
            style={{
              width: `${score * 100}%`,
              backgroundColor:
                band === "Simple" ? "var(--color-positive)" : band === "Medium" ? "var(--color-ochre)" : "var(--color-accent)",
            }}
          />
        </div>
        <span className="text-xs font-bold font-mono text-[var(--color-ink)]">
          {score.toFixed(2)} - {band}
        </span>
      </div>
    </div>
  );
}

function StageCacheLookup({ result, tier }: { result: string; tier: number }) {
  const tiers = [
    { name: "L1 Memory", speed: "<50ns", desc: "Lockless in-process LRU", active: tier >= 1 },
    { name: "L2 Redis", speed: "<2ms", desc: "Distributed cluster cache", active: tier >= 2 },
    { name: "L3 Qdrant", speed: "<15ms", desc: "Semantic vector search", active: tier >= 3 },
  ];

  return (
    <div>
      <div className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-ink)] mb-2">
        3-Tier Cache Cascade
      </div>
      <div className="grid grid-cols-3 gap-2">
        {tiers.map((t) => (
          <div
            key={t.name}
            className={`rounded-lg border p-2.5 text-center ${
              t.active
                ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]"
                : tier === 0
                  ? "border-[var(--color-accent)] bg-[var(--color-accent-bg)]"
                  : "border-[var(--color-line)] bg-[var(--color-surface2)] opacity-40"
            }`}
          >
            <div className="text-[10px] font-bold uppercase text-[var(--color-ink)]">{t.name}</div>
            <div className="text-xs font-mono font-bold text-[var(--color-muted)]">{t.speed}</div>
            <div className="text-[9px] text-[var(--color-muted-light)]">{t.desc}</div>
          </div>
        ))}
      </div>
      <div className="mt-2 text-xs font-bold text-[var(--color-ink)]">
        Result: <span className="font-mono">{result}</span>
        {tier === 0 && " - forwarding to routing engine"}
        {tier > 0 && " - served from the cache, no provider call"}
      </div>
    </div>
  );
}

function StageSmartRouting({ requested, routed, reason }: { requested: string; routed: string; reason: string }) {
  const isDownscaled = requested !== routed;
  return (
    <div>
      <div className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-ink)] mb-2">
        UCB1 Bandit Re-Ranking + Budget Check
      </div>
      <div className="flex items-center gap-3">
        <div className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface)] px-3 py-2 text-center">
          <div className="text-[9px] text-[var(--color-muted-light)] uppercase">Requested</div>
          <div className="text-xs font-bold font-mono text-[var(--color-ink)]">{requested}</div>
        </div>
        <span className="text-[var(--color-accent)] flex items-center justify-center">
          {isDownscaled ? (
            <svg className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M19 19H9m10 0V9m0 10L5 5" />
            </svg>
          ) : (
            <svg className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M14 5l7 7m0 0l-7 7m7-7H3" />
            </svg>
          )}
        </span>
        <div
          className={`rounded-lg border px-3 py-2 text-center ${
            isDownscaled
              ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]"
              : "border-[var(--color-ink)] bg-[var(--color-surface)]"
          }`}
        >
          <div className="text-[9px] text-[var(--color-muted-light)] uppercase">Served</div>
          <div className="text-xs font-bold font-mono text-[var(--color-ink)]">{routed}</div>
        </div>
      </div>
      <div className="mt-2 text-xs text-[var(--color-muted)] font-medium">{reason}</div>
    </div>
  );
}

function StageCompression({ before, after }: { before: number; after: number }) {
  const saved = before - after;
  const pct = before > 0 ? Math.round((saved / before) * 100) : 0;
  return (
    <div>
      <div className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-ink)] mb-2">
        Context Compression Engine
      </div>
      <div className="flex items-center gap-4">
        <div className="text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">Before</div>
          <div className="text-lg font-bold font-mono text-[var(--color-ink)]">{before.toLocaleString()}</div>
          <div className="text-[9px] text-[var(--color-muted-light)]">tokens</div>
        </div>
        <span className="text-lg font-bold text-[var(--color-positive)]">→</span>
        <div className="text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">After</div>
          <div className="text-lg font-bold font-mono text-[var(--color-positive)]">{after.toLocaleString()}</div>
          <div className="text-[9px] text-[var(--color-muted-light)]">tokens</div>
        </div>
        <div className="ml-auto text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">Saved</div>
          <div className="text-lg font-bold font-mono text-[var(--color-accent)]">{pct}%</div>
        </div>
      </div>
    </div>
  );
}

function StageDispatch({ latency, overhead, model }: { latency: number; overhead: number; model: string }) {
  return (
    <div>
      <div className="text-[11px] font-bold uppercase tracking-wider text-[var(--color-ink)] mb-2">
        Provider Dispatch
      </div>
      <div className="grid grid-cols-3 gap-3">
        <div className="text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">Model</div>
          <div className="text-xs font-bold font-mono text-[var(--color-ink)]">{model}</div>
        </div>
        <div className="text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">Total Latency</div>
          <div className="text-lg font-bold font-mono text-[var(--color-ink)]">{latency}ms</div>
        </div>
        <div className="text-center">
          <div className="text-[10px] text-[var(--color-muted-light)] uppercase">Aegis Overhead</div>
          <div className="text-lg font-bold font-mono text-[var(--color-positive)]">{overhead}ms</div>
        </div>
      </div>
    </div>
  );
}
