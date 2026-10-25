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
 * `x` with at least `min` decimals, and more (up to `max`) while rounding at fewer would
 * change the value. The scale sets the starting precision, but a tick can be finer than
 * the scale: on a $10 axis the 7.5 tick printed "$8", and on a $1M axis 250k printed
 * "$0.3M" (PP1 review). The labels stayed distinct, so only an exactness check catches it.
 */
function fixedExact(x: number, min: number, max: number): string {
  for (let decimals = min; decimals < max; decimals += 1) {
    const fixed = x.toFixed(decimals);
    if (Math.abs(Number(fixed) - x) <= Math.abs(x) * 1e-9) return fixed;
  }
  return x.toFixed(max);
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

  // "$25k", not "$25.0k"; "$12.5k" and "$0.25M" keep the decimals they need. Recharts'
  // steps are multiples of 0.05 of a power of ten, so two decimals of the unit is exact.
  if (scale >= 1_000_000) return `${sign}$${fixedExact(magnitude / 1_000_000, 0, 2)}M`;
  if (scale >= 10_000) return `${sign}$${fixedExact(magnitude / 1_000, 0, 2)}k`;
  if (scale >= 10) {
    // Whole dollars when the tick is whole; cents otherwise ("$7.50", never "$7.5").
    const cents = fixedExact(magnitude, 0, 2).includes(".") ? 2 : 0;
    return `${sign}$${magnitude.toLocaleString("en-US", { minimumFractionDigits: cents, maximumFractionDigits: cents })}`;
  }
  if (scale >= 1) return `${sign}$${fixedExact(magnitude, 2, 4)}`;
  // Below a dollar: two significant places past the scale's leading digit, which keeps
  // quarter-steps distinct (0.00005 vs 0.0001 at a $0.0002 scale), and more if the tick
  // itself is finer.
  const decimals = Math.min(10, Math.ceil(-Math.log10(scale)) + 2);
  return `${sign}$${trimDecimals(fixedExact(magnitude, decimals, Math.min(12, decimals + 2)))}`;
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
