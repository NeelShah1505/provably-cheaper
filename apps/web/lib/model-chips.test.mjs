/**
 * Tests for the overview's copy-a-model chips (lib/model-chips.ts; live QA 2026-10-25:
 * the chips offered dated snapshots like gpt-4o-2024-05-13 first).
 *
 * Plain `node:test`: `npm test`.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

const source = readFileSync(new URL("./model-chips.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const { chipModels, isDatedSnapshot } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

function model(model_id, overrides = {}) {
  return {
    model_id,
    tier: "mid",
    is_active: true,
    is_reachable: true,
    supports_chat: true,
    ...overrides,
  };
}

test("dated snapshots in every provider's format are recognised", () => {
  for (const id of [
    "openai/gpt-4o-2024-05-13",
    "openai/gpt-4o-search-preview-2025-03-11",
    "anthropic/claude-sonnet-4-5-20250929",
    "google/gemini-2.5-flash-preview-09-2025",
    "openai/gpt-4-0613",
    "openai/gpt-3.5-turbo-1106",
    "mistral/mistral-large-2411",
  ]) {
    assert.equal(isDatedSnapshot(id), true, id);
  }
});

test("current aliases are not mistaken for snapshots", () => {
  for (const id of [
    "openai/gpt-4o",
    "openai/gpt-4.1",
    "openai/gpt-4o-search-preview",
    "anthropic/claude-sonnet-4-5",
    "google/gemini-pro-latest",
    "google/gemini-2.0-flash-001",
    "meta/llama-3.1-405b",
    "openai/gpt-5",
  ]) {
    assert.equal(isDatedSnapshot(id), false, id);
  }
});

test("the live overview's chip list loses its dated snapshots and keeps the aliases", () => {
  const live = [
    "google/gemini-3.1-pro-preview",
    "openai/gpt-4o-search-preview-2025-03-11",
    "openai/gpt-4.1",
    "openai/gpt-4o-2024-05-13",
    "openai/gpt-4.1-2025-04-14",
    "openai/gpt-4o-2024-11-20",
    "openai/gpt-4o",
    "openai/gpt-4o-search-preview",
    "anthropic/claude-sonnet-4-5-20250929",
    "anthropic/claude-sonnet-4-5",
  ].map((id) => model(id));
  const ids = chipModels(live).map((m) => m.model_id);
  assert.deepEqual(ids, [
    "anthropic/claude-sonnet-4-5",
    "openai/gpt-4.1",
    "openai/gpt-4o",
    "google/gemini-3.1-pro-preview",
    "openai/gpt-4o-search-preview",
  ]);
});

test("retired, unreachable and non-chat models are never offered", () => {
  const ids = chipModels([
    model("openai/gpt-4o"),
    model("google/gemini-2.5-pro", { is_active: false }),
    model("deepseek/deepseek-chat", { is_reachable: false }),
    model("openai/text-embedding-3-large", { supports_chat: false }),
    model("openai/gpt-audio-mini"),
    model("openai/gpt-realtime"),
    model("google/gemini-3.5-transcribe"),
  ]).map((m) => m.model_id);
  assert.deepEqual(ids, ["openai/gpt-4o"]);
});

test("models above the plan's tier ceiling are not offered, because the gateway would substitute them", () => {
  // A Free-plan owner: frontier and premium ids are reachable with shared keys but
  // capped by the plan, so copying one would be served by a cheap model instead.
  const ids = chipModels([
    model("openai/gpt-5", { tier: "frontier", within_plan_tier: false }),
    model("anthropic/claude-opus-4-5", { tier: "premium", within_plan_tier: false }),
    model("openai/gpt-4o-mini", { tier: "cheap", within_plan_tier: true }),
    model("google/gemini-2.5-flash", { tier: "cheap" }),
  ]).map((m) => m.model_id);
  assert.deepEqual(ids, ["google/gemini-2.5-flash", "openai/gpt-4o-mini"]);
});

test("stable releases come before previews, then the strongest tier first", () => {
  const ids = chipModels([
    model("a/cheap-model", { tier: "cheap" }),
    model("a/flagship-preview", { tier: "frontier" }),
    model("a/flagship", { tier: "frontier" }),
    model("a/premium-model", { tier: "premium" }),
  ]).map((m) => m.model_id);
  assert.deepEqual(ids, ["a/flagship", "a/premium-model", "a/cheap-model", "a/flagship-preview"]);
});
