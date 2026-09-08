"use client";

import { Card } from "@/components/ui";

/**
 * A request's routing decision, in its own words — one numbered step per entry in the
 * persisted `explanation` array (migration 0014; `routes::openai_compat`'s pipeline builds
 * this on every request, previously visible only on the `x-aegis-routing-explanation`
 * response header of the one live call that produced it).
 *
 * Aegis's explanation strings aren't pre-labeled by pipeline stage the way some reference
 * products tag theirs (`auth` / `entitlement` / `controls` / ...) — each stored string is
 * shown as its own step verbatim. Stage-labeling the pipeline's own explanation-building
 * code is a clean follow-up, not required to make this real.
 */
export function DecisionTrace({ steps }: { steps: string[] }) {
  if (steps.length === 0) {
    return (
      <p className="text-xs font-medium text-[var(--color-muted-light)]">
        No decision trace was recorded for this request.
      </p>
    );
  }

  return (
    <ol className="space-y-2">
      {steps.map((step, index) => (
        <li key={index} className="rail-agent flex gap-3 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-4 py-2.5">
          <span className="tabular mt-px shrink-0 font-mono text-[11px] font-bold text-[var(--color-accent)]">
            {index + 1}
          </span>
          <span className="text-xs leading-relaxed text-[var(--color-ink)]">{step}</span>
        </li>
      ))}
    </ol>
  );
}

/** The same trace, wrapped in its own titled `Card` — for a standalone panel rather than
 *  embedding inside a request's existing detail view. */
export function DecisionTraceCard({ steps }: { steps: string[] }) {
  return (
    <Card className="p-5">
      <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">Decision trace</h3>
      <DecisionTrace steps={steps} />
    </Card>
  );
}
