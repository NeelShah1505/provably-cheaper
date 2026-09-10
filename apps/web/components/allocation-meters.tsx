"use client";

import { type TeamMember } from "@/lib/api";
import { DisclosureMeter } from "@/components/ui";
import { formatUsd } from "@/lib/format";

/**
 * Used/limit as a percentage for an allocation meter. A zero limit is "spend anything and
 * you're at the cap", not a division by zero.
 */
export function meterPct(used: number, limit: number): number {
  if (limit <= 0) return used > 0 ? 100 : 0;
  return (used / limit) * 100;
}

/**
 * The meters under one roster row — or the quiet line that says there is no allocation.
 *
 * The token and money sides are independent: a token-only allocation carries the
 * `UNCAPPED_MC` sentinel on the money side, a number larger than `MAX_SAFE_INTEGER`, which
 * is how "no money cap" is told from a real one without a second boolean. Amber at 90%+ so
 * a near-exhausted allocation reads as a warning, not a coincidence.
 *
 * Lives here rather than inside a page because the project page and the projects list both
 * render it — one implementation, so a change to what a meter means cannot land in one
 * place and not the other.
 */
export function AllocationMeters({ member }: { member: TeamMember }) {
  const tokenPct =
    member.allocation_tokens === null
      ? null
      : meterPct(member.used_tokens, member.allocation_tokens);
  const moneyCapped =
    member.allocation_mc !== null && member.allocation_mc < Number.MAX_SAFE_INTEGER;
  const moneyPct = moneyCapped ? meterPct(member.used_mc, member.allocation_mc ?? 0) : null;

  if (tokenPct === null && moneyPct === null) {
    return (
      <p className="text-[11px] font-medium text-[var(--color-muted-light)]">
        No allocation set — bounded by this project&rsquo;s budget and the organisation
        ceiling.
      </p>
    );
  }

  const suffix = member.hard_limit ? "" : " · alert only";
  return (
    <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:gap-6">
      {tokenPct !== null && (
        <div className="min-w-0 flex-1">
          <DisclosureMeter
            label={`${member.used_tokens.toLocaleString()} / ${member.allocation_tokens?.toLocaleString()} tokens${suffix}`}
            committedPct={tokenPct}
            tone={tokenPct >= 90 ? "pending" : "verdict"}
          />
        </div>
      )}
      {moneyPct !== null && (
        <div className="min-w-0 flex-1">
          <DisclosureMeter
            label={`${formatUsd(member.used_mc)} / ${formatUsd(member.allocation_mc ?? 0)}${suffix}`}
            committedPct={moneyPct}
            tone={moneyPct >= 90 ? "pending" : "verdict"}
          />
        </div>
      )}
    </div>
  );
}
