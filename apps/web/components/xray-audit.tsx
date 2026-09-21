"use client";

import { useState, useEffect, useRef, useCallback } from "react";

// ---------------------------------------------------------------------------
// Station 3: "X-Ray Mode" - The Audit Trail
// Interactive terminal/receipt that shows exactly what Aegis adds to every
// response. Headers appear one-by-one with a typewriter effect, building
// the full audit trail. 1-click code export in Python, TypeScript, cURL.
// ---------------------------------------------------------------------------

interface AuditScenario {
  id: string;
  name: string;
  requestedModel: string;
  servedModel: string;
  baselineCostMc: number;
  actualCostMc: number;
  savingsMc: number;
  savingsPercent: string;
  overhead: string;
  routingReason: string;
  cacheStatus: string;
  compressionRatio: string;
  latency: string;
  budgetRemaining: string;
}

const AUDIT_SCENARIOS: AuditScenario[] = [
  {
    id: "downscale",
    name: "Smart Downscale",
    requestedModel: "openai/gpt-4o",
    servedModel: "openai/gpt-4o-mini",
    baselineCostMc: 7500,
    actualCostMc: 450,
    savingsMc: 7050,
    savingsPercent: "94.0%",
    overhead: "0.24ms",
    routingReason: "complexity_downscale",
    cacheStatus: "miss",
    compressionRatio: "0.96",
    latency: "284ms",
    budgetRemaining: "$847.32",
  },
  {
    id: "cache-hit",
    name: "Exact Cache Hit",
    requestedModel: "anthropic/claude-3-5-sonnet",
    servedModel: "aegis/cache-layer",
    baselineCostMc: 15000,
    actualCostMc: 0,
    savingsMc: 15000,
    savingsPercent: "100.0%",
    overhead: "0.19ms",
    routingReason: "exact_cache_hit",
    cacheStatus: "l1_hit",
    compressionRatio: "N/A",
    latency: "14ms",
    budgetRemaining: "$847.32",
  },
  {
    id: "passthrough",
    name: "Flagship Passthrough",
    requestedModel: "anthropic/claude-3-5-sonnet",
    servedModel: "anthropic/claude-3-5-sonnet",
    baselineCostMc: 24000,
    actualCostMc: 24000,
    savingsMc: 0,
    savingsPercent: "0.0%",
    overhead: "0.31ms",
    routingReason: "high_reasoning_passthrough",
    cacheStatus: "miss",
    compressionRatio: "0.88",
    latency: "1420ms",
    budgetRemaining: "$823.32",
  },
];

interface HeaderLine {
  key: string;
  value: string;
  highlight?: boolean;
}

function getHeaders(scenario: AuditScenario): HeaderLine[] {
  return [
    { key: "X-Aegis-Request-Id", value: `req_${Math.random().toString(36).slice(2, 10)}` },
    { key: "X-Aegis-Requested-Model", value: scenario.requestedModel },
    { key: "X-Aegis-Served-By", value: scenario.servedModel, highlight: true },
    { key: "X-Aegis-Routing-Reason", value: scenario.routingReason },
    { key: "X-Aegis-Cache-Status", value: scenario.cacheStatus },
    { key: "X-Aegis-Baseline-Cost-Mc", value: scenario.baselineCostMc.toString() },
    { key: "X-Aegis-Actual-Cost-Mc", value: scenario.actualCostMc.toString(), highlight: true },
    { key: "X-Aegis-Savings-Mc", value: scenario.savingsMc.toString(), highlight: true },
    { key: "X-Aegis-Savings-Percent", value: scenario.savingsPercent },
    { key: "X-Aegis-Compression-Ratio", value: scenario.compressionRatio },
    { key: "X-Aegis-Overhead-Ms", value: scenario.overhead },
    { key: "X-Aegis-Budget-Remaining", value: scenario.budgetRemaining },
  ];
}

function formatMicroCents(mc: number): string {
  return `$${(mc / 1_000_000).toFixed(mc < 1000 ? 6 : 4)}`;
}

function generateCurl(scenario: AuditScenario): string {
  return `curl https://gateway.aegis.dev/v1/chat/completions \\
  -H "Authorization: Bearer $AEGIS_API_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{
    "model": "${scenario.requestedModel}",
    "messages": [{"role": "user", "content": "Your prompt here"}]
  }'

# Response headers include:
# X-Aegis-Served-By: ${scenario.servedModel}
# X-Aegis-Savings-Percent: ${scenario.savingsPercent}`;
}

function generatePython(scenario: AuditScenario): string {
  return `from openai import OpenAI

client = OpenAI(
    base_url="https://gateway.aegis.dev/v1",
    api_key="your-aegis-key",
)

response = client.chat.completions.create(
    model="${scenario.requestedModel}",
    messages=[{"role": "user", "content": "Your prompt here"}],
)

# Aegis enriches every response with audit headers:
# X-Aegis-Served-By: ${scenario.servedModel}
# X-Aegis-Savings-Percent: ${scenario.savingsPercent}
# X-Aegis-Actual-Cost-Mc: ${scenario.actualCostMc}`;
}

function generateTypescript(scenario: AuditScenario): string {
  return `import OpenAI from "openai";

const client = new OpenAI({
  baseURL: "https://gateway.aegis.dev/v1",
  apiKey: "your-aegis-key",
});

const response = await client.chat.completions.create({
  model: "${scenario.requestedModel}",
  messages: [{ role: "user", content: "Your prompt here" }],
});

// Aegis enriches every response with audit headers:
// X-Aegis-Served-By: ${scenario.servedModel}
// X-Aegis-Savings-Percent: ${scenario.savingsPercent}
// X-Aegis-Actual-Cost-Mc: ${scenario.actualCostMc}`;
}

export function XrayAudit() {
  const [scenarioId, setScenarioId] = useState("downscale");
  const [visibleHeaders, setVisibleHeaders] = useState(0);
  const [isTyping, setIsTyping] = useState(false);
  const [showMath, setShowMath] = useState(false);
  const [activeCodeTab, setActiveCodeTab] = useState<"curl" | "python" | "typescript">("curl");
  const [copied, setCopied] = useState(false);
  const intervalRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const scenario = AUDIT_SCENARIOS.find((s) => s.id === scenarioId) ?? AUDIT_SCENARIOS[0]!;
  const headers = getHeaders(scenario);

  const runTypewriter = useCallback(
    (id: string) => {
      if (isTyping) return;
      setScenarioId(id);
      setIsTyping(true);
      setVisibleHeaders(0);
      setShowMath(false);

      const hdrs = getHeaders(AUDIT_SCENARIOS.find((s) => s.id === id) ?? AUDIT_SCENARIOS[0]!);
      let count = 0;

      intervalRef.current = setInterval(() => {
        count++;
        setVisibleHeaders(count);
        if (count >= hdrs.length) {
          if (intervalRef.current) clearInterval(intervalRef.current);
          setIsTyping(false);
        }
      }, 120);
    },
    [isTyping],
  );

  useEffect(() => {
    // Auto-run the first typewriter on mount
    const timer = setTimeout(() => runTypewriter("downscale"), 300);
    return () => {
      clearTimeout(timer);
      if (intervalRef.current) clearInterval(intervalRef.current);
    };
    // Run only once on mount
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handleCopy = useCallback(() => {
    const generators = { curl: generateCurl, python: generatePython, typescript: generateTypescript };
    const text = generators[activeCodeTab](scenario);
    void navigator.clipboard.writeText(text);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }, [activeCodeTab, scenario]);

  return (
    <div className="space-y-6">
      {/* Scenario Selector */}
      <div className="flex flex-wrap gap-2">
        {AUDIT_SCENARIOS.map((s) => (
          <button
            key={s.id}
            type="button"
            onClick={() => runTypewriter(s.id)}
            disabled={isTyping}
            className={`rounded-lg px-3.5 py-2 text-xs font-bold transition-all border ${
              s.id === scenarioId
                ? "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)] shadow-[2px_2px_0_var(--shadow-color)]"
                : "bg-[var(--color-surface2)] text-[var(--color-muted)] border-[var(--color-ink)] hover:bg-[var(--color-line)]"
            } ${isTyping ? "opacity-50 cursor-not-allowed" : ""}`}
          >
            {s.name}
          </button>
        ))}
      </div>

      {/* Terminal Window */}
      <div className="rounded-2xl border-[1.5px] border-[#3C3324] bg-[#201B14] text-[#F7F1E4] shadow-[4px_4px_0_var(--shadow-color)] overflow-hidden">
        {/* Title bar */}
        <div className="flex items-center justify-between px-4 py-2.5 border-b border-[#3C3324]">
          <div className="flex items-center gap-2">
            <div className="flex items-center gap-1.5">
              <span className="w-2.5 h-2.5 rounded-full bg-[#A8341E] border border-[#822712]" />
              <span className="w-2.5 h-2.5 rounded-full bg-[#B8912E] border border-[#93630F]" />
              <span className="w-2.5 h-2.5 rounded-full bg-[#5B8A4E] border border-[#3F6B34]" />
            </div>
            <span className="ml-2 text-[11px] font-mono uppercase tracking-wider text-[#F7F1E4] font-bold">
              X-Ray Audit Headers
            </span>
          </div>
          <div className="flex items-center gap-2">
            <span className="text-[10px] font-mono bg-[#3C3324] text-[#D9855E] px-2 py-0.5 rounded border border-[#4A3F2C] font-bold">
              RFC-9110
            </span>
            {isTyping && (
              <span className="text-[10px] font-mono text-[#5B8A4E] animate-pulse">● LIVE</span>
            )}
          </div>
        </div>

        {/* Header lines */}
        <div className="p-5 space-y-1 font-mono text-xs min-h-[280px]">
          {headers.slice(0, visibleHeaders).map((h, i) => (
            <div key={`${scenarioId}-${i}`} className="flex gap-1 leading-relaxed header-line-appear">
              <span className="text-[#B8AC8E] shrink-0">{h.key}:</span>
              <span className={h.highlight ? "text-[#D9855E] font-bold" : "text-[#F7F1E4]"}>{h.value}</span>
            </div>
          ))}
          {/* Blinking cursor */}
          {isTyping && (
            <span className="inline-block w-2 h-4 bg-[#D9855E] animate-pulse" />
          )}
        </div>
      </div>

      {/* Verify the Math */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] overflow-hidden">
        <button
          type="button"
          onClick={() => setShowMath(!showMath)}
          className="w-full flex items-center justify-between p-4 text-left hover:bg-[var(--color-surface2)] transition-colors"
        >
          <div className="flex items-center gap-2">
            <span className="text-sm font-bold text-[var(--color-ink)]">Verify the math</span>
            <span className="text-[10px] font-mono text-[var(--color-muted-light)] bg-[var(--color-surface2)] px-2 py-0.5 rounded border border-[var(--color-line)]">
              Auditable micro-cents arithmetic
            </span>
          </div>
          <span className="text-[var(--color-muted)] font-bold transition-transform flex items-center" style={{ transform: showMath ? "rotate(180deg)" : "rotate(0)" }}>
            <svg className="w-3.5 h-3.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
              <polyline points="6 9 12 15 18 9" />
            </svg>
          </span>
        </button>

        {showMath && (
          <div className="border-t border-[var(--color-line)] p-5 space-y-2">
            <MathRow label="Baseline cost (premium model at full price)" value={formatMicroCents(scenario.baselineCostMc)} />
            <MathRow label="Actual provider cost" value={`− ${formatMicroCents(scenario.actualCostMc)}`} />
            <div className="border-t border-[var(--color-line)] pt-2">
              <MathRow label="Gross savings" value={formatMicroCents(scenario.savingsMc)} emphasis />
            </div>
            <MathRow label="Routing reason" value={scenario.routingReason} />
            <MathRow label="Cache status" value={scenario.cacheStatus} />
            <MathRow label="Aegis overhead" value={scenario.overhead} />
            <div className="border-t border-[var(--color-line)] pt-2">
              <MathRow label="Total savings" value={scenario.savingsPercent} emphasis accent />
            </div>
          </div>
        )}
      </div>

      {/* Code Export */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] overflow-hidden">
        <div className="flex items-center justify-between border-b border-[var(--color-line)] px-4 py-2">
          <div className="flex gap-1">
            {(["curl", "python", "typescript"] as const).map((tab) => (
              <button
                key={tab}
                type="button"
                onClick={() => setActiveCodeTab(tab)}
                className={`rounded-lg px-3 py-1 text-xs font-bold transition-all ${
                  activeCodeTab === tab
                    ? "bg-[var(--color-accent)] text-[var(--color-surface)] border border-[var(--color-accent-dark)]"
                    : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                }`}
              >
                {tab === "curl" ? "cURL" : tab === "python" ? "Python" : "TypeScript"}
              </button>
            ))}
          </div>
          <button
            type="button"
            onClick={handleCopy}
            className="rounded-lg px-3 py-1 text-xs font-bold border border-[var(--color-ink)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:bg-[var(--color-line)] transition-colors"
          >
            {copied ? (
              <span className="inline-flex items-center gap-1 text-[var(--color-positive)]">
                <svg className="w-3 h-3 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
                Copied
              </span>
            ) : (
              "Copy"
            )}
          </button>
        </div>
        <pre className="p-4 overflow-x-auto text-xs font-mono text-[var(--color-ink)] leading-relaxed">
          {activeCodeTab === "curl" && generateCurl(scenario)}
          {activeCodeTab === "python" && generatePython(scenario)}
          {activeCodeTab === "typescript" && generateTypescript(scenario)}
        </pre>
      </div>
    </div>
  );
}

function MathRow({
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
    <div className="flex items-baseline justify-between gap-4">
      <span className={`text-sm ${emphasis ? "text-[var(--color-ink)] font-bold" : "text-[var(--color-muted-light)]"}`}>
        {label}
      </span>
      <span
        className={`tabular text-sm shrink-0 ${
          accent ? "text-[var(--color-accent)] font-bold" : emphasis ? "text-[var(--color-ink)] font-bold" : "text-[var(--color-muted)] font-mono"
        }`}
      >
        {value}
      </span>
    </div>
  );
}
