"use client";

import { Card, Stamp } from "@/components/ui";
import { complexityBand } from "@/lib/format";

// The signals the classifier reports in its explanation (`Features::reasons`,
// apps/gateway/src/engine/classifier.rs). Direction only, not weights: the deployed scorer
// may be the linear v2 model with learned weights, so the v1 constants this table used to
// print ("+0.48", and a "0.75 frontier floor" for tools where the engine's floor is 0.40)
// claimed a precision the trace does not have.
const KNOWN_FACTORS: Record<
  string,
  { label: string; impact: string; weight: string; type: "add" | "sub" | "floor" }
> = {
  "tool calling requested": {
    label: "Tool Calling Active",
    // The floor makes a tool request Medium, never Simple. It does not keep it off the
    // cheap tier: economy maps Medium to Cheap (`RoutingHint::target_tier`, types.rs), and
    // the v2 planner may pick a tool-capable cheap model.
    impact: "Score floor of 0.40 (Medium): a tool request is never treated as Simple",
    weight: "floor 0.40",
    type: "floor",
  },
  "asks for analysis or reasoning": {
    label: "Complex Reasoning Detected",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "asks for code to be written or changed": {
    label: "Code Generation / Refactor Intent",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "contains a code block": {
    label: "Fenced Code Block Present",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "asks for explanation or comparison": {
    label: "Explanatory / Comparison Query",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "several tasks chained in one request": {
    label: "Chained Multi-Step Instructions",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "long input context": {
    label: "Extensive Input Context (>1.5k tokens)",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "deep conversation history": {
    label: "Deep Conversation History (>8 turns)",
    impact: "Raises the complexity score",
    weight: "raises",
    type: "add",
  },
  "short single question": {
    label: "Single Short Query",
    impact: "Lowers the complexity score",
    weight: "lowers",
    type: "sub",
  },
  "mechanical task vocabulary": {
    label: "Mechanical / Low-Complexity Vocabulary",
    impact: "Lowers the complexity score",
    weight: "lowers",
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
  const tier = numericScore != null ? complexityBand(numericScore) : null;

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

  // A concrete model id was named (provider/model) and served unchanged: routing was
  // deliberately skipped. Naming a model opts out of substitution (A-020 — a named model is
  // never silently served by something measurably worse), which is why a pricey named model
  // is not routed to a cheaper one even on an easy prompt. `auto` is what enables routing.
  const isNamedPassthrough =
    (routingReason === "passthrough" || routingReason == null) &&
    !!requestedModel &&
    requestedModel.includes("/") &&
    (!servedModel || servedModel === requestedModel);

  return (
    <div className="space-y-4">
      {/* Failover / Fallback Alert Banner */}
      {isFallback && (
        <div className="rounded-xl border border-[var(--color-amber)]/40 bg-[var(--color-amber-bg)] p-3.5 text-xs text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)]">
          <div className="flex items-center gap-2 font-bold text-[var(--color-amber)] font-mono uppercase tracking-wider text-[11px]">
            <span className="inline-block h-2 w-2 rounded-full bg-[var(--color-amber)] motion-safe:animate-pulse" />
            Fallback
          </div>
          <p className="mt-1.5 text-xs leading-relaxed text-[var(--color-ink)]">
            The requested model <strong className="font-mono text-[var(--color-ink)]">{requestedModel}</strong> could not answer (its provider failed or was unavailable), so <strong className="font-mono text-[var(--color-accent)]">{servedModel}</strong> answered instead.
          </p>
        </div>
      )}

      {/* Passthrough: a named model was honoured as-is. The demo's most-asked question —
          "why wasn't my pricey model routed?" — answered where the trace is read. */}
      {isNamedPassthrough && (
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3.5 text-xs text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)]">
          <div className="flex items-center gap-2 font-bold font-mono uppercase tracking-wider text-[11px] text-[var(--color-muted)]">
            <span className="inline-block h-2 w-2 rounded-full bg-[var(--color-muted-light)]" />
            Passthrough
          </div>
          <p className="mt-1.5 text-xs leading-relaxed text-[var(--color-ink)]">
            You asked for <strong className="font-mono text-[var(--color-ink)]">{requestedModel}</strong> by name, so Aegis served exactly that and did not substitute. Naming a specific model opts out of routing — a named model is never silently replaced by a cheaper one. To let Aegis pick the cheapest model that still clears the quality bar, request <strong className="font-mono text-[var(--color-accent)]">auto</strong> (or set your tool&apos;s Model ID to <strong className="font-mono text-[var(--color-accent)]">auto</strong>).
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
                  Complexity score
                </span>
                <Stamp tone={tier === "Complex" ? "agent" : tier === "Medium" ? "other" : "verdict"}>
                  {tier} ({numericScore.toFixed(2)})
                </Stamp>
              </div>
              <p className="mt-1 text-xs text-[var(--color-muted)]">
                {isFallback
                  ? `Scored ${numericScore.toFixed(2)} (${tier}). It was meant for ${requestedModel ?? "the requested model"}, but that provider was unavailable, so another model answered.`
                  : "How demanding the classifier judged this request, which decides the cheapest tier the router may use for it."}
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
                {/* The engine's bands (Complexity::from_score): <0.35, 0.35-0.70, >0.70. */}
                <div className="w-[35%] bg-[var(--color-positive-bg)] opacity-60" title="Simple (below 0.35)" />
                <div className="w-[35%] bg-[var(--color-amber-bg)] opacity-60" title="Medium (0.35 - 0.70)" />
                <div className="w-[30%] bg-[var(--color-accent-bg)] opacity-60" title="Complex (above 0.70)" />
              </div>
              {/* Score Fill Marker */}
              <div
                className="relative h-full bg-[var(--color-accent)] transition-all"
                style={{ width: `${Math.min(Math.max(numericScore * 100, 2), 100)}%` }}
              />
            </div>

            <div className="mt-1 flex justify-between text-[10px] font-mono text-[var(--color-muted-light)]">
              <span>0.00 Simple</span>
              <span>0.35 Medium</span>
              <span>0.70 Complex</span>
              <span>1.00</span>
            </div>
          </div>

          {/* Key Contributing Factor Chips */}
          {detectedFactors.length > 0 && (
            <div className="mt-3.5 pt-3 border-t border-[var(--color-line)]">
              <span className="text-[11px] font-bold text-[var(--color-ink)]">
                Signals the classifier found:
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
                Routing
              </span>
              <Stamp tone={isFallback ? "other" : routingReason === "policy" ? "verdict" : "muted"}>
                {routingReason ? routingReason.toUpperCase() : "DIRECT"}
              </Stamp>
            </div>
            <span className="text-xs font-mono text-[var(--color-muted-light)]">No complexity score</span>
          </div>
          <p className="mt-2 text-xs text-[var(--color-muted)] leading-relaxed">
            {routingReason === "policy"
              ? "An organisation or project policy decided the model for this request, so it was not scored for complexity."
              : isFallback
                ? "The first-choice model's provider failed or was unavailable, so a fallback model answered."
                : "Served by the model that was requested, without substitution."}
          </p>
        </div>
      )}

      {/* Numbered Pipeline Trace Steps */}
      <div>
        <div className="mb-2 text-[11px] font-bold uppercase tracking-wider text-[var(--color-muted)] font-mono">
          Decision steps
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
      <h2 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Decision trace</h2>
      <DecisionTrace steps={steps} score={score} routingReason={routingReason} />
    </Card>
  );
}
