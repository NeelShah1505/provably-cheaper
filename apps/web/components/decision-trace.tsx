"use client";

import { Card, Stamp } from "@/components/ui";

const KNOWN_FACTORS: Record<
  string,
  { label: string; impact: string; weight: string; type: "add" | "sub" | "floor" }
> = {
  "tool calling requested": {
    label: "Tool Calling Active",
    impact: "Floor set to 0.75 (Frontier Tier required)",
    weight: "floor 0.75",
    type: "floor",
  },
  "asks for analysis or reasoning": {
    label: "Complex Reasoning Detected",
    impact: "+0.48 added to complexity score",
    weight: "+0.48",
    type: "add",
  },
  "asks for code to be written or changed": {
    label: "Code Generation / Refactor Intent",
    impact: "+0.22 added to complexity score",
    weight: "+0.22",
    type: "add",
  },
  "contains a code block": {
    label: "Fenced Code Block Present",
    impact: "+0.20 added to complexity score",
    weight: "+0.20",
    type: "add",
  },
  "asks for explanation or comparison": {
    label: "Explanatory / Comparison Query",
    impact: "+0.28 added to complexity score",
    weight: "+0.28",
    type: "add",
  },
  "several tasks chained in one request": {
    label: "Chained Multi-Step Instructions",
    impact: "+0.20 added to complexity score",
    weight: "+0.20",
    type: "add",
  },
  "long input context": {
    label: "Extensive Input Context (>1.5k tokens)",
    impact: "up to +0.30 added to score",
    weight: "+0.30",
    type: "add",
  },
  "deep conversation history": {
    label: "Deep Conversation History (>8 turns)",
    impact: "up to +0.12 added to score",
    weight: "+0.12",
    type: "add",
  },
  "short single question": {
    label: "Single Short Query",
    impact: "-0.16 dampener applied",
    weight: "-0.16",
    type: "sub",
  },
  "mechanical task vocabulary": {
    label: "Mechanical / Low-Complexity Vocabulary",
    impact: "up to -0.18 dampener applied",
    weight: "-0.18",
    type: "sub",
  },
};

export function DecisionTrace({
  steps,
  score,
  routingReason,
  servedModel,
  requestedModel,
}: {
  steps: string[];
  score?: number | null;
  routingReason?: string;
  servedModel?: string;
  requestedModel?: string;
}) {
  const numericScore = score != null ? (score > 1 ? score / 1000 : score) : null;
  const tier =
    numericScore != null
      ? numericScore < 0.3
        ? "Simple"
        : numericScore < 0.7
          ? "Moderate"
          : "Complex"
      : null;

  // Extract detected factors from steps
  const detectedFactors = steps.flatMap((step) => {
    const lowered = step.toLowerCase();
    const matches = [];
    for (const [key, factor] of Object.entries(KNOWN_FACTORS)) {
      if (lowered.includes(key)) {
        matches.push(factor);
      }
    }
    return matches;
  });

  const isFallback = routingReason === "fallback" || routingReason === "provider_unavailable";

  return (
    <div className="space-y-4">
      {/* Failover / Fallback Alert Banner */}
      {isFallback && (
        <div className="rounded-xl border border-[var(--color-amber)]/40 bg-[var(--color-amber-bg)] p-3.5 text-xs text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)]">
          <div className="flex items-center gap-2 font-bold text-[var(--color-amber)] font-mono uppercase tracking-wider text-[11px]">
            <span className="inline-block h-2 w-2 rounded-full bg-[var(--color-amber)] motion-safe:animate-pulse" />
            Failover Circuit Engaged (Model Fallback)
          </div>
          <p className="mt-1.5 text-xs leading-relaxed text-[var(--color-ink)]">
            Requested model <strong className="font-mono text-[var(--color-ink)]">{requestedModel}</strong> was unreachable or had unconfigured provider credentials. Aegis failover circuit automatically routed to <strong className="font-mono text-[var(--color-accent)]">{servedModel}</strong> to prevent request failure.
          </p>
        </div>
      )}

      {/* Score Diagnostics Section */}
      {numericScore != null ? (
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_0_var(--color-ink)]">
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[var(--color-line)] pb-3">
            <div>
              <div className="flex items-center gap-2">
                <span className="text-xs font-bold uppercase tracking-wider text-[var(--color-muted-light)] font-mono">
                  Complexity Score Diagnostics
                </span>
                <Stamp tone={tier === "Complex" ? "agent" : tier === "Moderate" ? "other" : "verdict"}>
                  {tier} Tier ({numericScore.toFixed(2)})
                </Stamp>
              </div>
              <p className="mt-1 text-xs text-[var(--color-muted)]">
                {isFallback
                  ? `Request scored at ${numericScore.toFixed(2)} (${tier} Tier). Selected for direct execution on ${requestedModel ?? "requested model"}, but failover-served due to provider unavailability.`
                  : "Classifier evaluated this request to determine if an economy model can safely answer without quality loss."}
                {requestedModel && servedModel && requestedModel !== servedModel && (
                  <span className="block mt-1 font-mono text-[11px] text-[var(--color-ink)]">
                    Requested: <span className="text-[var(--color-muted)]">{requestedModel}</span> &rarr; Served: <span className="font-semibold text-[var(--color-accent)]">{servedModel}</span> ({isFallback ? "fallback" : routingReason ?? "optimized"})
                  </span>
                )}
              </p>
            </div>

            <div className="text-right font-mono">
              <span className="text-2xl font-bold text-[var(--color-ink)]">
                {numericScore.toFixed(2)}
              </span>
              <span className="text-xs text-[var(--color-muted-light)]"> / 1.00</span>
            </div>
          </div>

          {/* Visual Spectrum Bar */}
          <div className="mt-3">
            <div className="relative h-2.5 w-full overflow-hidden rounded-full bg-[var(--color-surface2)] border border-[var(--color-line)]">
              {/* Tiers background */}
              <div className="absolute inset-0 flex">
                <div className="w-[30%] bg-[var(--color-positive-bg)] opacity-60" title="Simple Tier (0.00 - 0.29)" />
                <div className="w-[40%] bg-[var(--color-amber-bg)] opacity-60" title="Moderate Tier (0.30 - 0.69)" />
                <div className="w-[30%] bg-[var(--color-accent-bg)] opacity-60" title="Complex Tier (0.70 - 1.00)" />
              </div>
              {/* Score Fill Marker */}
              <div
                className="relative h-full bg-[var(--color-accent)] transition-all"
                style={{ width: `${Math.min(Math.max(numericScore * 100, 2), 100)}%` }}
              />
            </div>

            <div className="mt-1 flex justify-between text-[10px] font-mono text-[var(--color-muted-light)]">
              <span>0.00 (Economy / Cheap)</span>
              <span>0.30 (Balanced / Mid)</span>
              <span>0.70 (Frontier / Quality)</span>
              <span>1.00</span>
            </div>
          </div>

          {/* Key Contributing Factor Chips */}
          {detectedFactors.length > 0 && (
            <div className="mt-3.5 pt-3 border-t border-[var(--color-line)]">
              <span className="text-[11px] font-bold text-[var(--color-ink)]">
                Key Scoring Signals Detected:
              </span>
              <div className="mt-2 flex flex-wrap gap-2">
                {detectedFactors.map((factor, idx) => (
                  <div
                    key={idx}
                    className="flex items-center gap-1.5 rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs"
                    title={factor.impact}
                  >
                    <span
                      className={`font-mono font-bold text-[11px] ${
                        // The score bar above reads positive = simple, amber = moderate,
                        // accent = complex; a dampener pushes toward simple, so it wears
                        // the same colour. The signed weight carries the meaning on its own.
                        factor.type === "sub"
                          ? "text-[var(--color-positive)]"
                          : factor.type === "floor"
                            ? "text-[var(--color-amber)]"
                            : "text-[var(--color-accent)]"
                      }`}
                    >
                      {factor.weight}
                    </span>
                    <span className="font-medium text-[var(--color-ink)]">{factor.label}</span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      ) : (
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface)] p-4 shadow-[2px_2px_0_0_var(--color-ink)]">
          <div className="flex items-center justify-between gap-2 border-b border-[var(--color-line)] pb-2.5">
            <div className="flex items-center gap-2">
              <span className="text-xs font-bold uppercase tracking-wider text-[var(--color-muted-light)] font-mono">
                Routing & Complexity Status
              </span>
              <Stamp tone={isFallback ? "other" : routingReason === "policy" ? "verdict" : "muted"}>
                {routingReason ? routingReason.toUpperCase() : "DIRECT"}
              </Stamp>
            </div>
            <span className="text-xs font-mono text-[var(--color-muted-light)]">Deterministic Rule</span>
          </div>
          <p className="mt-2 text-xs text-[var(--color-muted)] leading-relaxed">
            {routingReason === "policy"
              ? "This request was deterministically governed by an active Project or Organisation Policy (pinned model rule), which takes priority over algorithmic complexity scoring."
              : isFallback
                ? "This request engaged the Failover Resilience Circuit because the primary candidate or credentials were unreachable. The failover target was served directly."
                : "This request was passed through directly without AI model substitution or complexity downgrading."}
          </p>
        </div>
      )}

      {/* Numbered Pipeline Trace Steps */}
      <div>
        <div className="mb-2 text-[11px] font-bold uppercase tracking-wider text-[var(--color-muted)] font-mono">
          Pipeline Decision Steps
        </div>
        {steps.length === 0 ? (
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            No decision trace recorded for this request.
          </p>
        ) : (
          <ol className="space-y-2">
            {steps.map((step, index) => (
              <li
                key={index}
                className="flex gap-3 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-4 py-2.5 shadow-[1px_1px_0_0_var(--color-ink)]"
              >
                <span className="tabular mt-px shrink-0 font-mono text-[11px] font-bold text-[var(--color-accent)]">
                  {index + 1}
                </span>
                <span className="text-xs leading-relaxed text-[var(--color-ink)]">{step}</span>
              </li>
            ))}
          </ol>
        )}
      </div>
    </div>
  );
}

export function DecisionTraceCard({
  steps,
  score,
  routingReason,
}: {
  steps: string[];
  score?: number | null;
  routingReason?: string;
}) {
  return (
    <Card className="p-5">
      <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Decision trace</h3>
      <DecisionTrace steps={steps} score={score} routingReason={routingReason} />
    </Card>
  );
}
