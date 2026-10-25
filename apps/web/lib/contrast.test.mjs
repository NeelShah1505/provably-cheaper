/**
 * Every sanctioned text/surface pair in the design tokens meets WCAG AA.
 *
 * Plain `node:test`: `npm test`. `node scripts/check-contrast.mjs` prints the same
 * measurements as a table.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import {
  PAIRS,
  checkContrast,
  composite,
  contrastRatio,
  parseColor,
  readColorTokens,
} from "./contrast.mjs";

const css = readFileSync(new URL("../app/globals.css", import.meta.url), "utf8");
const tokens = readColorTokens(css);

test("contrast maths matches the WCAG reference values", () => {
  assert.equal(contrastRatio(parseColor("#000"), parseColor("#fff")), 21);
  assert.equal(contrastRatio(parseColor("#211C14"), parseColor("#211C14")), 1);
  // #767676 is the canonical lightest grey that passes 4.5:1 on white.
  assert.ok(contrastRatio(parseColor("#767676"), parseColor("#ffffff")) >= 4.5);
  assert.ok(contrastRatio(parseColor("#777777"), parseColor("#ffffff")) < 4.5);
});

test("colours parse from hex and rgb forms; translucent ones composite over a base", () => {
  assert.deepEqual(parseColor("#abc"), { r: 170, g: 187, b: 204, a: 1 });
  assert.deepEqual(parseColor("rgba(168, 52, 30, 0.14)"), { r: 168, g: 52, b: 30, a: 0.14 });
  assert.deepEqual(parseColor("rgb(0 0 0 / 50%)"), { r: 0, g: 0, b: 0, a: 0.5 });
  const mixed = composite(parseColor("rgba(0, 0, 0, 0.5)"), parseColor("#ffffff"));
  assert.deepEqual(mixed, { r: 127.5, g: 127.5, b: 127.5, a: 1 });
});

test("token references resolve through var()", () => {
  const resolved = readColorTokens("--color-a: #111111;\n--color-b: var(--color-a);\n");
  assert.equal(resolved.get("--color-b"), "#111111");
  assert.throws(() => readColorTokens("--color-b: var(--color-missing);\n"), /undeclared/);
});

test("every sanctioned pair in app/globals.css meets WCAG AA", () => {
  const failures = checkContrast(tokens).filter((result) => !result.pass);
  assert.deepEqual(
    failures.map((f) => `${f.text} on ${f.on}: ${f.ratio.toFixed(2)} < ${f.required}`),
    [],
  );
});

test("the pairs cover every text role on paper, desk, tints and the terminal", () => {
  const texts = new Set(PAIRS.filter((pair) => pair.kind === "text").map((pair) => pair.text));
  for (const role of [
    "ink",
    "muted",
    "muted-light",
    "accent",
    "amber",
    "positive",
    "ochre-dark",
    "paper-on-desk",
    "muted-on-desk",
    "faint-on-desk",
    "ink-on-terminal",
    "muted-on-terminal",
    "accent-on-terminal",
  ]) {
    assert.ok(texts.has(role), `no contrast pair for --color-${role}`);
  }
});

test("a pair naming an undeclared token is an error, not a silent pass", () => {
  assert.throws(
    () => checkContrast(tokens, [{ text: "nope", on: "surface", kind: "text" }]),
    /undeclared token --color-nope/,
  );
});
