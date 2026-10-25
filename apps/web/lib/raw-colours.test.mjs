/**
 * The `/compress` demo (audit A-058) and the routing-policies page use declared design
 * tokens only: no Tailwind palette class, no `dark:` variant, no colour literal.
 *
 * # Why these two files, and why a test
 *
 * `scripts/check-design-tokens.mjs` proves every `var(--color-*)` a component uses is
 * declared in `app/globals.css`. It cannot see a colour that bypasses the tokens
 * altogether: `text-red-600`, `bg-white/5`, `bg-[#0a0a0f]`. Those render, so nothing
 * fails, but they ignore the palette (docs/design.md), and a `dark:` variant changes the
 * page when the OS is in dark mode although the design system is light-only
 * (`color-scheme: light`), so one chip turned dark green on a light card. These two files
 * were migrated together with the ST11 CSP follow-ups; the rest of the dashboard is
 * migrated separately, with a lint rule of its own, and this test can fold into that rule.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const PALETTES =
  "slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose";
const COLOUR_UTILITIES =
  "bg|text|border(?:-[xytrblse])?|ring(?:-offset)?|outline|shadow|inset-shadow|inset-ring|drop-shadow|from|via|to|fill|stroke|decoration|divide|placeholder|caret|accent";
/** CSS colour keywords worth catching inside an arbitrary value such as `shadow-[1px_1px_0_red]`. */
const NAMED_COLOURS = new Set(
  "red green blue white black gray grey orange yellow purple pink brown cyan magenta lime navy teal maroon olive silver gold violet indigo crimson coral salmon tomato".split(
    " ",
  ),
);

const RULES = [
  ["palette class", new RegExp(`(?<![\\w-])(?:${COLOUR_UTILITIES})-(?:${PALETTES})-(?:50|[1-9]00|950)(?:/\\d{1,3})?(?![\\w-])`, "g")],
  ["white/black class", new RegExp(`(?<![\\w-])(?:${COLOUR_UTILITIES})-(?:white|black)(?:/\\d{1,3})?(?![\\w-])`, "g")],
  ["dark: variant", /(?<![\w-])dark:/g],
  ["hex literal", /#[0-9a-fA-F]{3,8}(?![\w-])/g],
  ["colour function", /(?<![\w-])(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/g],
];

/** Every raw colour in `source`, as `line: match (rule)`. */
function findRawColours(source) {
  const found = [];
  const lineOf = (index) => source.slice(0, index).split("\n").length;
  for (const [rule, pattern] of RULES) {
    for (const match of source.matchAll(pattern)) {
      found.push(`${lineOf(match.index)}: ${match[0]} (${rule})`);
    }
  }
  // Arbitrary values: a colour keyword as one of the underscore-separated parts.
  for (const match of source.matchAll(/(?<![\w-])[a-z-]+-\[([^\]\s]+)\]/g)) {
    const parts = match[1].split(/[_,()/]+/);
    if (parts.some((part) => NAMED_COLOURS.has(part.toLowerCase()))) {
      found.push(`${lineOf(match.index)}: ${match[0]} (named colour)`);
    }
  }
  return found;
}

test("the raw-colour scan catches each kind of colour that bypasses the tokens", () => {
  const sample = [
    'className="text-red-600 bg-white/5 border-violet-500/30 hover:bg-violet-500"',
    'className="shadow-lg shadow-violet-500/20 dark:bg-emerald-950 bg-[#0a0a0f]"',
    'className="shadow-[1px_1px_0_0_red] from-white"',
    'style={{ color: "rgba(0, 0, 0, 0.5)" }}',
  ].join("\n");
  const found = findRawColours(sample).join("\n");
  for (const raw of [
    "text-red-600",
    "bg-white/5",
    "border-violet-500/30",
    "bg-violet-500",
    "shadow-violet-500/20",
    "dark:",
    "bg-emerald-950",
    "#0a0a0f",
    "shadow-[1px_1px_0_0_red]",
    "from-white",
    "rgba(",
  ]) {
    assert.ok(found.includes(raw), `missed ${raw}:\n${found}`);
  }
  // Tokens, and ordinary words that merely look like colours, are not raw colours.
  const clean = [
    'className="text-[var(--color-accent)] bg-[var(--color-surface2)] shadow-[3px_3px_0_var(--shadow-color)]"',
    'className="border-[var(--color-ink)] text-red-team-notes" stroke="currentColor" href="#pricing"',
  ].join("\n");
  assert.deepEqual(findRawColours(clean), []);
});

for (const [label, path] of [
  ["a058 the /compress demo", "../app/(marketing)/compress/page.tsx"],
  ["the routing-policies page", "../app/(dashboard)/policies/page.tsx"],
]) {
  test(`${label} uses declared design tokens only`, () => {
    const found = findRawColours(readFileSync(new URL(path, import.meta.url), "utf8"));
    assert.deepEqual(found, [], `raw colours in ${path}:\n  ${found.join("\n  ")}`);
  });
}
