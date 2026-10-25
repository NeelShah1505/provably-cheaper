/**
 * Tests for chart dollar labels (lib/chart-format.ts; live QA 2026-10-25: the Savings
 * chart's y-axis read "$0.00" on every tick).
 *
 * Plain `node:test`: `npm test`.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

// Same loader as load-failure.test.mjs: transpile with the project's own compiler, since
// CI's cached Node may predate default type stripping. The module has no imports.
const source = readFileSync(new URL("./chart-format.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const { formatUsdTick, usdTickFormatter, formatUsdTooltip } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

/** The ticks Recharts draws for [0, max] with five ticks. */
function ticks(max) {
  return [0, max / 4, max / 2, (3 * max) / 4, max];
}

test("ticks at the $0.0001 scale are readable and all different (the live $0.00 bug)", () => {
  const format = usdTickFormatter(0.0002);
  const labels = ticks(0.0002).map(format);
  assert.deepEqual(labels, ["$0", "$0.00005", "$0.0001", "$0.00015", "$0.0002"]);
  assert.equal(new Set(labels).size, labels.length);
  assert.ok(labels.every((label) => label !== "$0.00"));
});

test("ticks at the live savings chart's scale (about a third of a cent) are distinct", () => {
  const labels = [0, 0.001, 0.002, 0.003, 0.004].map(usdTickFormatter(0.0037));
  assert.deepEqual(labels, ["$0", "$0.001", "$0.002", "$0.003", "$0.004"]);
});

test("ticks at the $1,000 scale carry no wasted decimals", () => {
  assert.deepEqual(ticks(1000).map(usdTickFormatter(1000)), [
    "$0",
    "$250",
    "$500",
    "$750",
    "$1,000",
  ]);
});

test("large axes switch to k and M", () => {
  assert.equal(formatUsdTick(25_000, 40_000), "$25k");
  assert.equal(formatUsdTick(12_500, 40_000), "$12.5k");
  assert.equal(formatUsdTick(1_500_000, 2_000_000), "$1.5M");
});

test("a dollar-scale axis keeps cents, and a sub-dollar axis keeps at least two decimals", () => {
  assert.equal(formatUsdTick(2.5, 5), "$2.50");
  assert.equal(formatUsdTick(0.25, 0.5), "$0.25");
  assert.equal(formatUsdTick(0.5, 0.5), "$0.50");
});

test("zero, negatives and non-numbers are handled", () => {
  assert.equal(formatUsdTick(0, 0), "$0");
  assert.equal(formatUsdTick(-0.0001, 0.0002), "-$0.0001");
  assert.equal(formatUsdTick(Number.NaN, 1), "");
  // An all-zero series still labels a stray value sensibly.
  assert.equal(formatUsdTick(0.00003, 0), "$0.00003");
});

test("tooltips keep sub-cent precision like formatUsd", () => {
  assert.equal(formatUsdTooltip(0.000169), "$0.000169");
  assert.equal(formatUsdTooltip(0.25), "$0.2500");
  assert.equal(formatUsdTooltip(1234.5), "$1,234.50");
  assert.equal(formatUsdTooltip(0), "$0.00");
  assert.equal(formatUsdTooltip(undefined), "-");
});
