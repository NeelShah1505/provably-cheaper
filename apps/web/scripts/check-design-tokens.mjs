#!/usr/bin/env node
/**
 * Fail the build when a component bypasses the design tokens (run by `npm run lint`).
 *
 * Two rules, both mechanical because neither failure is visible to tsc, eslint or
 * `next build`:
 *
 * 1. **Every `var(--color-*)` resolves.** CSS custom properties fail silently:
 *    `color: var(--color-does-not-exist)` does not error, does not warn, and the text
 *    simply inherits. This repository shipped a palette rename that left nine dashboard
 *    tokens dangling, and nothing caught it. The fallback form `var(--color-x, red)` is
 *    checked too - it used to slip past and render the fallback.
 *
 * 2. **No raw colours in `app/` or `components/`** (`.ts`/`.tsx`; `globals.css`, where
 *    the tokens are declared, is the one place a literal belongs). A Tailwind palette class
 *    (`text-red-600`, `bg-black/50`), a hex literal, an `rgb()`/`rgba()`/`hsl()` literal
 *    or a `dark:` variant each bypass the semantic palette and the contrast check in
 *    `lib/contrast.mjs`. The detector lives in `lib/design-tokens.mjs`, with tests.
 *
 * Exceptions are explicit, one entry per file with the reason, in ALLOWLIST below. An
 * entry with `only` allows just those literal values in that file; one with `fallbacks`
 * allows a literal only as the fallback of a `var(--color-x, …)` whose declared value it
 * equals (checked here, so the two cannot drift); without either the whole file is exempt.
 */

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { readColorTokens } from "../lib/contrast.mjs";
import {
  declaredTokens,
  fallbackTokenFor,
  findRawColors,
  findTokenReferences,
} from "../lib/design-tokens.mjs";

const ALLOWLIST = [
  {
    file: "app/(marketing)/compress/page.tsx",
    reason: "migrated by another track — lead removes after merge",
  },
  {
    file: "app/(dashboard)/policies/page.tsx",
    reason: "migrated by another track — lead removes after merge",
  },
  {
    file: "app/(dashboard)/keys/page.tsx",
    reason: "migrated by another track — lead removes after merge",
  },
  {
    file: "app/(dashboard)/settings/page.tsx",
    reason: "migrated by another track — lead removes after merge",
  },
  {
    file: "app/layout.tsx",
    only: ["#EAE3D3"],
    reason:
      "viewport themeColor is a <meta> value read by the browser chrome, where CSS variables " +
      "do not resolve; it must equal --color-bg, which this script asserts",
  },
  {
    file: "app/global-error.tsx",
    fallbacks: true,
    reason:
      "renders in place of the root layout, so the stylesheet may never arrive; every colour " +
      "is var(--color-x, #literal) and this script asserts each literal equals its token",
  },
];

const ROOT = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const GLOBALS = join(ROOT, "app", "globals.css");
const SOURCE_DIRS = [join(ROOT, "app"), join(ROOT, "components")];

function* walk(dir) {
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) {
      if (entry === "node_modules" || entry === ".next") continue;
      yield* walk(path);
    } else if (/\.(tsx|ts|css)$/.test(path) && path !== GLOBALS) {
      yield path;
    }
  }
}

const css = readFileSync(GLOBALS, "utf8");
const declared = declaredTokens(css);
const tokenValues = readColorTokens(css);
const allowlist = new Map(ALLOWLIST.map((entry) => [entry.file, entry]));
const allowlistHits = new Map(ALLOWLIST.map((entry) => [entry.file, 0]));
const dangling = [];
const raw = [];
const drift = [];

/** Whether the allowlist entry lets this file carry this literal. */
function allowed(entry, source, finding, rel) {
  if (!entry) return false;
  if (entry.only) return entry.only.includes(finding.match);
  if (entry.fallbacks) {
    const token = fallbackTokenFor(source, finding);
    if (!token) return false;
    const value = tokenValues.get(token);
    if (value === undefined || value.toLowerCase() !== finding.match.toLowerCase()) {
      drift.push(
        `${rel}:${finding.line} fallback ${finding.match} for ${token} no longer matches its ` +
          `declared value ${value ?? "(undeclared)"}`,
      );
    }
    return true;
  }
  return true;
}

for (const dir of SOURCE_DIRS) {
  for (const file of walk(dir)) {
    const source = readFileSync(file, "utf8");
    const rel = relative(ROOT, file).split(sep).join("/");

    for (const reference of findTokenReferences(source)) {
      if (!declared.has(reference.token)) {
        dangling.push(`${rel}:${reference.line}  ${reference.token}`);
      }
    }

    if (!/\.(tsx|ts)$/.test(file)) continue;
    const exception = allowlist.get(rel);
    for (const finding of findRawColors(source)) {
      if (allowed(exception, source, finding, rel)) {
        allowlistHits.set(rel, allowlistHits.get(rel) + 1);
        continue;
      }
      raw.push(`${rel}:${finding.line}:${finding.column}  ${finding.kind}  ${finding.match}`);
    }
  }
}

// The one sanctioned bare literal must not drift from the token it copies.
const desk = tokenValues.get("--color-bg");
const layout = readFileSync(join(ROOT, "app", "layout.tsx"), "utf8");
const themeColor = /themeColor:\s*"([^"]+)"/.exec(layout)?.[1];
if (themeColor && desk && themeColor.toLowerCase() !== desk.toLowerCase()) {
  drift.push(`app/layout.tsx themeColor ${themeColor} no longer matches --color-bg ${desk}`);
}

let failed = false;
if (dangling.length > 0) {
  failed = true;
  console.error(
    `\n${dangling.length} reference(s) to design tokens that are not declared in app/globals.css:\n`,
  );
  for (const entry of dangling) console.error(`  ${entry}`);
  console.error(
    "\nThese render as no colour at all. Either declare the token or use an existing one.\n",
  );
}
if (raw.length > 0) {
  failed = true;
  console.error(`\n${raw.length} raw colour(s) outside the design tokens:\n`);
  for (const entry of raw) console.error(`  ${entry}`);
  console.error(
    "\nUse the semantic token that matches the meaning (docs/design.md lists them), e.g.\n" +
      "text-[var(--color-accent)] rather than text-red-600. Declare a new token in\n" +
      "app/globals.css only if none fits, and add it to lib/contrast.mjs's pairs.\n",
  );
}
if (drift.length > 0) {
  failed = true;
  console.error(`\n${drift.length} literal(s) that no longer match the token they copy:\n`);
  for (const entry of drift) console.error(`  ${entry}`);
  console.error("\nUpdate the literal to the token's value in app/globals.css.\n");
}
if (failed) process.exit(1);

for (const [file, hits] of allowlistHits) {
  if (hits === 0) {
    console.warn(`note: ALLOWLIST entry ${file} has no raw colours left - remove it.`);
  }
}
console.log(
  `Design tokens OK — ${declared.size} declared, all references resolve, no raw colours ` +
    `outside ${ALLOWLIST.length} allowlisted file(s).`,
);
