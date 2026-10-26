#!/usr/bin/env node
/**
 * Print the WCAG contrast of every sanctioned token pair (lib/contrast.mjs) and exit 1 if
 * any is below AA. `npm test` enforces the same thing; this is the human-readable table.
 *
 *   node scripts/check-contrast.mjs
 */

import { readFileSync } from "node:fs";
import { checkContrast, readColorTokens } from "../lib/contrast.mjs";

const css = readFileSync(new URL("../app/globals.css", import.meta.url), "utf8");
const tokens = readColorTokens(css);
const results = checkContrast(tokens);

const label = (result) => `${result.text} on ${result.on}${result.over ? ` (over ${result.over})` : ""}`;
const width = Math.max(...results.map((result) => label(result).length));
console.log(`${"pair".padEnd(width)}  ratio   need  kind`);
for (const result of results) {
  console.log(
    `${label(result).padEnd(width)}  ${result.ratio.toFixed(2).padStart(5)}  ${String(result.required).padStart(4)}  ${result.kind}${result.pass ? "" : "  FAIL"}`,
  );
}
const failures = results.filter((result) => !result.pass);
console.log(`\n${results.length} pairs, ${failures.length} below WCAG AA.`);
if (failures.length > 0) process.exit(1);
