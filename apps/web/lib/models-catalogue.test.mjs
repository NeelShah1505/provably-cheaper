/**
 * The Models page's static fallback catalogue (lib/models-catalogue.ts) must agree with the
 * official price sheet the gateway bills from (docs/pricing/official-prices-2026-10-25.json).
 * The page shows these prices whenever /api/models has no row for a model — the gateway is
 * unreachable or still loading — and the integration review (release 2) found o3 listed at
 * $10 / $40 against an official and billed $2 / $8.
 *
 * Plain `node:test`: `npm test`.
 */

import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

const source = readFileSync(new URL("./models-catalogue.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const { STATIC_CATALOG } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

const candidates = [
  new URL("../../../docs/pricing/official-prices-2026-10-25.json", import.meta.url),
  new URL("/docs/pricing/official-prices-2026-10-25.json", import.meta.url),
  new URL("./official-prices-2026-10-25.json", import.meta.url),
];
const resolvedUrl = candidates.find((u) => {
  try {
    return existsSync(u);
  } catch {
    return false;
  }
});
if (!resolvedUrl) {
  throw new Error("Could not find official-prices-2026-10-25.json in any expected location");
}
const sheet = JSON.parse(readFileSync(resolvedUrl, "utf8"));
const official = new Map(sheet.models.map((model) => [model.id, model]));

test("every static entry for a model on the official sheet carries the sheet's price", () => {
  const checked = [];
  for (const entry of STATIC_CATALOG) {
    const row = official.get(entry.model_id);
    if (!row) continue;
    checked.push(entry.model_id);
    assert.equal(entry.input_per_mtok_mc, row.input, `${entry.model_id} input`);
    assert.equal(entry.output_per_mtok_mc, row.output, `${entry.model_id} output`);
  }
  assert.ok(checked.includes("openai/o3"), "o3 is on the sheet and in the static catalogue");
  assert.ok(checked.length >= 5, `only ${checked.length} static entries matched the sheet`);
});

test("every static entry's blended price is the gateway's (3 x input + output) / 4", () => {
  for (const entry of STATIC_CATALOG) {
    assert.equal(
      entry.blended_per_mtok_mc,
      Math.floor((entry.input_per_mtok_mc * 3 + entry.output_per_mtok_mc) / 4),
      `${entry.model_id} blended`,
    );
  }
});
