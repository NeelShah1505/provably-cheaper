"use client";

import {
  formatCount,
  formatPercent,
  formatTokens,
  formatUsd,
} from "@/lib/format";
import { DisclosureMeter } from "@/components/ui";

export interface UsageMatrixData {
  title?: string;
  subtitle?: string;
  totalRequests: number;
  cacheHits: number;
  passthroughRequests: number;
  policyRequests: number;
  inputTokens: number;
  outputTokens: number;
  totalTokens?: number;
  budgetAllocatedMc?: number | null;
  budgetConsumedMc?: number;
  remainingBudgetMc?: number | null;
  creditsBalanceMc?: number | null;
  creditsUsedMc?: number | null;
}

export function UsageMatrix({ data }: { data: UsageMatrixData }) {
  const total = Math.max(0, data.totalRequests);
  const cacheCount = Math.max(0, data.cacheHits);
  const passCount = Math.max(0, data.passthroughRequests);
  const policyCount = Math.max(0, data.policyRequests);

  const cachePct = total > 0 ? (cacheCount / total) * 100 : 0;
  const passPct = total > 0 ? (passCount / total) * 100 : 0;
  const policyPct = total > 0 ? (policyCount / total) * 100 : 0;

  const totalTokens =
    data.totalTokens !== undefined
      ? data.totalTokens
      : data.inputTokens + data.outputTokens;

  const budgetAllocated = data.budgetAllocatedMc;
  const budgetConsumed = data.budgetConsumedMc ?? 0;
  const hasBudget =
    budgetAllocated !== null &&
    budgetAllocated !== undefined &&
    budgetAllocated > 0 &&
    budgetAllocated < Number.MAX_SAFE_INTEGER;

  const remaining =
    data.remainingBudgetMc !== undefined && data.remainingBudgetMc !== null
      ? data.remainingBudgetMc
      : hasBudget
        ? Math.max(0, budgetAllocated - budgetConsumed)
        : null;

  const budgetPct =
    hasBudget && budgetAllocated > 0
      ? Math.min(100, (budgetConsumed / budgetAllocated) * 100)
      : null;

  return (
    <div className="rounded-[14px] border border-[var(--color-line-dark)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_0_var(--color-ink)]">
      {(data.title || data.subtitle) && (
        <div className="mb-4 border-b border-[var(--color-line)] pb-3">
          {data.title && (
            <h3 className="font-serif text-base font-bold text-[var(--color-ink)]">
              {data.title}
            </h3>
          )}
          {data.subtitle && (
            <p className="mt-0.5 text-xs text-[var(--color-muted-light)]">
              {data.subtitle}
            </p>
          )}
        </div>
      )}

      {/* 3 Main Columns: Routing, Tokens, Financial & Budget */}
      <div className="grid gap-4 lg:grid-cols-3">
        {/* Pillar 1: Routing & Execution Methods */}
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-mono font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
              Request Routing
            </span>
            <span className="font-mono text-sm font-bold text-[var(--color-ink)]">
              {formatCount(total)} total
            </span>
          </div>

          <div className="mt-3 space-y-2.5">
            {/* Cache Hits */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-positive)]/30 bg-[var(--color-positive-bg)]/50 px-3 py-1.5 text-xs">
              <div className="flex items-center gap-1.5 text-[var(--color-positive)] font-medium">
                <svg className="w-3.5 h-3.5 shrink-0 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M13 10V3L4 14h7v7l9-11h-7z" />
                </svg>
                <span>Cache Handled</span>
              </div>
              <div className="font-mono text-right">
                <span className="font-bold text-[var(--color-positive)]">{formatCount(cacheCount)}</span>
                <span className="ml-1.5 text-[11px] text-[var(--color-positive)]">
                  ({formatPercent(cachePct)})
                </span>
              </div>
            </div>

            {/* Pass-through */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
              <div className="flex items-center gap-1.5 text-[var(--color-muted)] font-medium">
                <svg className="w-3.5 h-3.5 shrink-0 text-[var(--color-muted)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M13 5l7 7-7 7M5 5l7 7-7 7" />
                </svg>
                <span>Pass-through</span>
              </div>
              <div className="font-mono text-right">
                <span className="font-bold text-[var(--color-ink)]">{formatCount(passCount)}</span>
                <span className="ml-1.5 text-[11px] text-[var(--color-muted-light)]">
                  ({formatPercent(passPct)})
                </span>
              </div>
            </div>

            {/* Policy Governed */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-accent)]/30 bg-[var(--color-accent-bg)] px-3 py-1.5 text-xs">
              <div className="flex items-center gap-1.5 text-[var(--color-accent)] font-medium">
                <svg className="w-3.5 h-3.5 shrink-0 text-[var(--color-accent)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
                </svg>
                <span>Policy Governed</span>
              </div>
              <div className="font-mono text-right">
                <span className="font-bold text-[var(--color-accent)]">{formatCount(policyCount)}</span>
                <span className="ml-1.5 text-[11px] text-[var(--color-accent)]/80">
                  ({formatPercent(policyPct)})
                </span>
              </div>
            </div>
          </div>
        </div>

        {/* Pillar 2: Token Volume Dynamics */}
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-mono font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
              Token Volume
            </span>
            <span className="font-mono text-sm font-bold text-[var(--color-ink)]">
              {formatTokens(totalTokens)} total
            </span>
          </div>

          <div className="mt-3 space-y-2.5">
            {/* Input Tokens */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
              <span className="text-[var(--color-muted)] font-medium">Input Tokens Used</span>
              <span className="font-mono font-bold text-[var(--color-ink)]">
                {formatTokens(data.inputTokens)}
              </span>
            </div>

            {/* Output Tokens */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
              <span className="text-[var(--color-muted)] font-medium">Output Tokens Used</span>
              <span className="font-mono font-bold text-[var(--color-ink)]">
                {formatTokens(data.outputTokens)}
              </span>
            </div>

            {/* Total Tokens & Ratio */}
            <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
              <span className="text-[var(--color-muted)] font-medium">Total Tokens</span>
              <span className="font-mono font-bold text-[var(--color-accent)]">
                {formatTokens(totalTokens)}
              </span>
            </div>
          </div>
        </div>

        {/* Pillar 3: Financial & Budget Allocation */}
        <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-mono font-bold uppercase tracking-wider text-[var(--color-muted-light)]">
              Budget & Allocation
            </span>
            {hasBudget && budgetPct !== null && (
              <span className="font-mono text-xs font-bold text-[var(--color-muted)]">
                {budgetPct.toFixed(0)}% consumed
              </span>
            )}
          </div>

          <div className="mt-3 space-y-2.5">
            {/* Budget Allocated & Consumed */}
            <div className="grid grid-cols-2 gap-2 text-xs">
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-2">
                <span className="block text-[10px] uppercase font-mono text-[var(--color-muted-light)]">
                  Allocated
                </span>
                <span className="mt-0.5 block font-mono font-bold text-[var(--color-ink)]">
                  {hasBudget ? formatUsd(budgetAllocated) : "Uncapped"}
                </span>
              </div>
              <div className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-2">
                <span className="block text-[10px] uppercase font-mono text-[var(--color-muted-light)]">
                  Consumed
                </span>
                <span className="mt-0.5 block font-mono font-bold text-[var(--color-ink)]">
                  {formatUsd(budgetConsumed)}
                </span>
              </div>
            </div>

            {/* Remaining Budget Runway */}
            {hasBudget && remaining !== null ? (
              <div>
                <DisclosureMeter
                  label={`Remaining: ${formatUsd(remaining)}`}
                  committedPct={budgetPct ?? 0}
                  tone={(budgetPct ?? 0) >= 90 ? "pending" : "verdict"}
                />
              </div>
            ) : (
              <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
                <span className="text-[var(--color-muted)] font-medium">Budget Status</span>
                <span className="font-mono font-bold text-[var(--color-positive)]">Healthy (No Cap)</span>
              </div>
            )}

            {/* Credits Info */}
            {/* Credits are a balance, not an event: the same neutral row as Budget Status
                above it, rather than the purple it used to borrow from outside the palette. */}
            {(data.creditsBalanceMc !== undefined && data.creditsBalanceMc !== null) && (
              <div className="flex items-center justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs">
                <span className="text-[var(--color-muted)] font-medium flex items-center gap-1.5">
                  <svg aria-hidden="true" className="w-3.5 h-3.5 shrink-0 text-[var(--color-muted)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M12 8v13m0-13V6a2 2 0 112 2h-2zm0 0V6a2 2 0 10-2 2h2zm2-2H8m12 5H4v11a2 2 0 002 2h12a2 2 0 002-2V11z" />
                  </svg>
                  <span>Available Credits</span>
                </span>
                <span className="font-mono font-bold text-[var(--color-ink)]">
                  {formatUsd(data.creditsBalanceMc)}
                </span>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
