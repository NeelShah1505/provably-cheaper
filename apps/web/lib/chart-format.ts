/**
 * Dollar labels for chart axes and tooltips.
 *
 * Every dollar axis used `$${value.toFixed(2)}`, so on the live Savings page (QA
 * 2026-10-25) "Savings by served model" read "$0.00" on every tick: per-request spend is
 * fractions of a cent, and a fixed two decimals rounds the whole axis to zero. Usage &
 * Tokens and Analytics had the same formatter. These charts span from a first day's
 * $0.0001 to a busy month's thousands of dollars, so the precision follows the largest
 * value on the axis: enough decimals that neighbouring ticks never print the same label,
 * and none wasted at the large end.
 *
 * Plain dollars rather than a µ$ or ¢ unit, so the axis reads in the same unit as the
 * figures printed beside it ("$0.000169").
 *
 * No imports, so `lib/chart-format.test.mjs` can load it directly.
 */

/** Drop trailing zeros past the cents, so `0.000050` reads `0.00005` and `0.50` stays. */
function trimDecimals(fixed: string): string {
  const [whole = "", fraction = ""] = fixed.split(".");
  if (!fraction) return whole;
  let end = fraction.length;
  while (end > 2 && fraction[end - 1] === "0") end -= 1;
  return `${whole}.${fraction.slice(0, end)}`;
}

/**
 * One tick label on an axis whose largest value is `maxUsd` (dollars, not micro-cents:
 * the charts plot dollars).
 */
export function formatUsdTick(value: number, maxUsd: number): string {
  if (!Number.isFinite(value)) return "";
  if (value === 0) return "$0";
  const sign = value < 0 ? "-" : "";
  const magnitude = Math.abs(value);
  const scale = Math.max(Math.abs(Number.isFinite(maxUsd) ? maxUsd : 0), magnitude);

  // "$25k", not "$25.0k"; "$12.5k" keeps its one decimal.
  if (scale >= 1_000_000) return `${sign}$${(magnitude / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  if (scale >= 10_000) return `${sign}$${(magnitude / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  if (scale >= 10) return `${sign}$${Math.round(magnitude).toLocaleString("en-US")}`;
  if (scale >= 1) return `${sign}$${magnitude.toFixed(2)}`;
  // Below a dollar: two significant places past the scale's leading digit, which keeps
  // quarter-steps distinct (0.00005 vs 0.0001 at a $0.0002 scale).
  const decimals = Math.min(10, Math.ceil(-Math.log10(scale)) + 2);
  return `${sign}$${trimDecimals(magnitude.toFixed(decimals))}`;
}

/** A Recharts `tickFormatter` for an axis whose largest plotted value is `maxUsd`. */
export function usdTickFormatter(maxUsd: number): (value: number) => string {
  return (value: number) => formatUsdTick(Number(value), maxUsd);
}

/**
 * A tooltip value in dollars, with the same magnitude-aware precision as the rest of the
 * dashboard's money (`formatUsd`): sub-cent values keep six decimals.
 */
export function formatUsdTooltip(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "-";
  const magnitude = Math.abs(value);
  if (magnitude === 0) return "$0.00";
  if (magnitude < 0.01) return `$${value.toFixed(6)}`;
  if (magnitude < 1) return `$${value.toFixed(4)}`;
  return `$${value.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}
