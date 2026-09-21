"use client";

import { useState, useEffect, useRef, useCallback } from "react";

// ---------------------------------------------------------------------------
// Station 2: "The Arena" - Side-by-Side Cost Battle
// Split-screen comparison with animated ticking counters. A draggable volume
// slider controls the simulated request flow, and a running "money saved"
// counter accumulates with satisfying spring animations.
// ---------------------------------------------------------------------------

interface WorkloadProfile {
  id: string;
  name: string;
  savingsRate: number;
  avgBaselineMc: number; // average cost per request in micro-cents without Aegis
  avgActualMc: number;   // average cost per request in micro-cents with Aegis
  tag: string;
}

const WORKLOADS: WorkloadProfile[] = [
  {
    id: "classification",
    name: "Classification & Triage",
    savingsRate: 0.94,
    avgBaselineMc: 7500,
    avgActualMc: 450,
    tag: "94% savings",
  },
  {
    id: "rag",
    name: "RAG / Knowledge Base",
    savingsRate: 0.72,
    avgBaselineMc: 12000,
    avgActualMc: 3360,
    tag: "72% savings",
  },
  {
    id: "codegen",
    name: "Code Generation & Agents",
    savingsRate: 0.24,
    avgBaselineMc: 24000,
    avgActualMc: 18240,
    tag: "24% savings",
  },
  {
    id: "mixed",
    name: "Mixed Enterprise Traffic",
    savingsRate: 0.55,
    avgBaselineMc: 10000,
    avgActualMc: 4500,
    tag: "55% savings",
  },
];

const VOLUME_PRESETS = [
  { value: 1000, label: "1K" },
  { value: 10000, label: "10K" },
  { value: 100000, label: "100K" },
  { value: 500000, label: "500K" },
  { value: 1000000, label: "1M" },
];

function formatUsdCompact(mc: number): string {
  const usd = mc / 1_000_000;
  if (usd >= 1000) return `$${(usd / 1000).toFixed(1)}K`;
  if (usd >= 1) return `$${usd.toFixed(0)}`;
  return `$${usd.toFixed(2)}`;
}

function formatUsdPrecise(mc: number): string {
  const usd = mc / 1_000_000;
  if (usd >= 100000) return `$${(usd / 1000).toFixed(0)}K`;
  if (usd >= 10000) return `$${(usd / 1000).toFixed(1)}K`;
  if (usd >= 1000) return `$${(usd / 1000).toFixed(2)}K`;
  return `$${usd.toFixed(2)}`;
}

/** Hook that smoothly animates a number from its previous value to a target. */
function useAnimatedNumber(target: number, duration: number = 600): number {
  const [display, setDisplay] = useState(target);
  const startRef = useRef(target);
  const startTimeRef = useRef<number | null>(null);
  const rafRef = useRef<number | null>(null);

  useEffect(() => {
    startRef.current = display;
    startTimeRef.current = null;

    function animate(timestamp: number) {
      if (startTimeRef.current === null) startTimeRef.current = timestamp;
      const elapsed = timestamp - startTimeRef.current;
      const progress = Math.min(elapsed / duration, 1);
      // Ease-out cubic
      const eased = 1 - Math.pow(1 - progress, 3);
      const current = startRef.current + (target - startRef.current) * eased;
      setDisplay(Math.round(current));
      if (progress < 1) {
        rafRef.current = requestAnimationFrame(animate);
      }
    }

    rafRef.current = requestAnimationFrame(animate);
    return () => {
      if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
    };
    // Intentionally only re-run when target changes, not display
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target, duration]);

  return display;
}

export function CostArena() {
  const [workloadId, setWorkloadId] = useState("mixed");
  const [monthlyVolume, setMonthlyVolume] = useState(100000);
  const [isFlowing, setIsFlowing] = useState(false);
  const flowIntervalRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const [flowedRequests, setFlowedRequests] = useState(0);

  const workload = WORKLOADS.find((w) => w.id === workloadId) ?? WORKLOADS[3]!;

  // Cost calculations
  const withoutAegisMc = monthlyVolume * workload.avgBaselineMc;
  const withAegisMc = monthlyVolume * workload.avgActualMc;
  const savedMc = withoutAegisMc - withAegisMc;

  // Animated display values
  const animatedWithout = useAnimatedNumber(withoutAegisMc);
  const animatedWith = useAnimatedNumber(withAegisMc);
  const animatedSaved = useAnimatedNumber(savedMc);

  // Flow simulation - animates the "requests flowing" counter
  const startFlow = useCallback(() => {
    if (isFlowing) return;
    setIsFlowing(true);
    setFlowedRequests(0);

    const totalTicks = 40;
    const tickInterval = 50;
    let tick = 0;

    flowIntervalRef.current = setInterval(() => {
      tick++;
      setFlowedRequests(Math.round((tick / totalTicks) * monthlyVolume));
      if (tick >= totalTicks) {
        if (flowIntervalRef.current) clearInterval(flowIntervalRef.current);
        setIsFlowing(false);
      }
    }, tickInterval);
  }, [isFlowing, monthlyVolume]);

  useEffect(() => {
    return () => {
      if (flowIntervalRef.current) clearInterval(flowIntervalRef.current);
    };
  }, []);

  const barWidthWithout = 100;
  const barWidthWith = withoutAegisMc > 0 ? Math.max(2, (withAegisMc / withoutAegisMc) * 100) : 100;

  return (
    <div className="space-y-6">
      {/* Controls Row */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
        {/* Workload Selector */}
        <div className="mb-4">
          <div className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-muted-light)] mb-2">
            Workload Profile
          </div>
          <div className="flex flex-wrap gap-2">
            {WORKLOADS.map((w) => (
              <button
                key={w.id}
                type="button"
                onClick={() => setWorkloadId(w.id)}
                className={`rounded-lg px-3 py-1.5 text-xs font-bold transition-all border ${
                  w.id === workloadId
                    ? "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)] shadow-[2px_2px_0_var(--shadow-color)]"
                    : "bg-[var(--color-surface2)] text-[var(--color-muted)] border-[var(--color-ink)] hover:bg-[var(--color-line)]"
                }`}
              >
                {w.name}
              </button>
            ))}
          </div>
        </div>

        {/* Volume Slider */}
        <div>
          <div className="flex items-center justify-between mb-2">
            <span className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-muted-light)]">
              Monthly Request Volume
            </span>
            <span className="font-mono text-sm font-bold text-[var(--color-ink)]">
              {monthlyVolume.toLocaleString()} req/mo
            </span>
          </div>
          <input
            type="range"
            min={1000}
            max={1000000}
            step={1000}
            value={monthlyVolume}
            onChange={(e) => setMonthlyVolume(Number(e.target.value))}
            className="w-full h-2 rounded-full appearance-none cursor-pointer"
            style={{
              background: `linear-gradient(to right, var(--color-accent) 0%, var(--color-accent) ${((monthlyVolume - 1000) / 999000) * 100}%, var(--color-surface2) ${((monthlyVolume - 1000) / 999000) * 100}%, var(--color-surface2) 100%)`,
            }}
          />
          <div className="flex justify-between mt-1">
            {VOLUME_PRESETS.map((p) => (
              <button
                key={p.value}
                type="button"
                onClick={() => setMonthlyVolume(p.value)}
                className={`text-[10px] font-bold font-mono transition-colors ${
                  monthlyVolume === p.value ? "text-[var(--color-accent)]" : "text-[var(--color-muted-light)] hover:text-[var(--color-ink)]"
                }`}
              >
                {p.label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {/* The Arena - Split Screen */}
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
        {/* WITHOUT Aegis */}
        <div className="rounded-2xl border border-[var(--color-accent)] bg-[var(--color-accent-bg)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
          <div className="flex items-center gap-2 mb-3">
            <span className="w-2.5 h-2.5 rounded-full bg-[var(--color-accent)]" />
            <span className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-accent)]">
              Without Aegis
            </span>
          </div>
          <div className="text-3xl sm:text-4xl font-bold font-mono text-[var(--color-accent)] tracking-tight">
            {formatUsdPrecise(animatedWithout)}
          </div>
          <div className="text-xs text-[var(--color-muted)] font-medium mt-1">
            per month - premium models at full price
          </div>
          {/* Cost bar */}
          <div className="mt-4 h-4 rounded-full bg-[var(--color-surface)] border border-[var(--color-line)] overflow-hidden">
            <div
              className="h-full rounded-full bg-[var(--color-accent)] transition-all duration-500"
              style={{ width: `${barWidthWithout}%` }}
            />
          </div>
          <div className="mt-2 text-[10px] font-mono text-[var(--color-muted-light)]">
            Avg {formatUsdCompact(workload.avgBaselineMc)} per request
          </div>
        </div>

        {/* WITH Aegis */}
        <div className="rounded-2xl border border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
          <div className="flex items-center gap-2 mb-3">
            <span className="w-2.5 h-2.5 rounded-full bg-[var(--color-positive)]" />
            <span className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-positive)]">
              With Aegis
            </span>
          </div>
          <div className="text-3xl sm:text-4xl font-bold font-mono text-[var(--color-positive)] tracking-tight">
            {formatUsdPrecise(animatedWith)}
          </div>
          <div className="text-xs text-[var(--color-muted)] font-medium mt-1">
            per month - smart routing, caching, compression
          </div>
          {/* Cost bar */}
          <div className="mt-4 h-4 rounded-full bg-[var(--color-surface)] border border-[var(--color-line)] overflow-hidden">
            <div
              className="h-full rounded-full bg-[var(--color-positive)] transition-all duration-500"
              style={{ width: `${barWidthWith}%` }}
            />
          </div>
          <div className="mt-2 text-[10px] font-mono text-[var(--color-muted-light)]">
            Avg {formatUsdCompact(workload.avgActualMc)} per request
          </div>
        </div>
      </div>

      {/* Savings Accumulator */}
      <div className="rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[4px_4px_0_var(--shadow-color)]">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <div>
            <div className="text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-muted-light)]">
              Monthly Net Savings
            </div>
            <div className="text-3xl sm:text-5xl font-bold font-mono text-[var(--color-accent)] tracking-tight mt-1">
              {formatUsdPrecise(animatedSaved)}
            </div>
            <div className="text-xs text-[var(--color-muted)] font-medium mt-1">
              {workload.tag} on {workload.name.toLowerCase()} workloads ·{" "}
              <strong className="text-[var(--color-ink)]">{formatUsdPrecise(savedMc * 12)}/year</strong>
            </div>
          </div>

          <button
            type="button"
            onClick={startFlow}
            disabled={isFlowing}
            className={`rounded-lg px-5 py-3 text-sm font-bold transition-all border ${
              isFlowing
                ? "bg-[var(--color-surface2)] text-[var(--color-muted)] border-[var(--color-line)] cursor-not-allowed scan-bar"
                : "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)] shadow-[3px_3px_0_var(--shadow-color)] hover:shadow-[4px_4px_0_var(--shadow-color)] hover:translate-x-[-1px] hover:translate-y-[-1px] active:translate-x-[1px] active:translate-y-[1px] active:shadow-[1px_1px_0_var(--shadow-color)]"
            }`}
          >
            {isFlowing ? (
              `Flowing ${flowedRequests.toLocaleString()} requests...`
            ) : (
              <span className="inline-flex items-center gap-2">
                <svg className="w-3.5 h-3.5 fill-current shrink-0" viewBox="0 0 24 24">
                  <path d="M8 5v14l11-7z" />
                </svg>
                <span>Simulate request flow</span>
              </span>
            )}
          </button>
        </div>

        {/* Flow progress bar */}
        {isFlowing && (
          <div className="mt-4 h-2 rounded-full bg-[var(--color-surface2)] border border-[var(--color-line)] overflow-hidden">
            <div
              className="h-full rounded-full bg-[var(--color-accent)] transition-all"
              style={{
                width: `${(flowedRequests / monthlyVolume) * 100}%`,
                transitionDuration: "50ms",
              }}
            />
          </div>
        )}
      </div>
    </div>
  );
}
