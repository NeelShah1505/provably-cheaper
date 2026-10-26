/**
 * Tests for how a failed page load is described (lib/load-failure.ts, page states PP1).
 *
 * Plain `node:test`: `npm test`.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

// Same loader as security-headers.test.mjs: transpile with the project's own compiler,
// since CI's cached Node may predate default type stripping. The module has no imports.
const source = readFileSync(new URL("./load-failure.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const { describeLoadFailure } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

/** The shape `ApiError` has at runtime: an Error with a status and a stable type. */
function apiError(status, type, message) {
  return Object.assign(new Error(message), { name: "ApiError", status, type });
}

const FALLBACK = "Could not load budgets.";

test("a 403 plan_restricted is a plan gate, with the gateway's own sentence", () => {
  const failure = describeLoadFailure(
    apiError(403, "plan_restricted", "budgets requires the team plan or higher. Upgrade to unlock it."),
    FALLBACK,
  );
  assert.equal(failure.kind, "plan");
  assert.match(failure.message, /requires the team plan/);
});

test("a 402 is also a plan/billing gate", () => {
  assert.equal(describeLoadFailure(apiError(402, "budget_exceeded", "Budget exceeded."), FALLBACK).kind, "plan");
});

test("any other 403 is a role notice in plain words, never the raw 'insufficient permissions'", () => {
  const failure = describeLoadFailure(apiError(403, "forbidden", "insufficient permissions"), FALLBACK);
  assert.equal(failure.kind, "forbidden");
  assert.doesNotMatch(failure.message, /insufficient permissions/);
  assert.match(failure.message, /owner or admin/);
});

test("a 401 asks the person to sign in again", () => {
  assert.equal(describeLoadFailure(apiError(401, "unauthorized", "not signed in"), FALLBACK).kind, "signed_out");
});

test("an unreachable gateway (fetch TypeError) is retryable and says so plainly", () => {
  const failure = describeLoadFailure(new TypeError("Failed to fetch"), FALLBACK);
  assert.equal(failure.kind, "unreachable");
  assert.match(failure.message, /^Could not load budgets\. Aegis could not be reached/);
  assert.doesNotMatch(failure.message, /Failed to fetch/);
});

test("a 4xx gateway message is client-safe and specific, so it is shown as is", () => {
  const failure = describeLoadFailure(
    apiError(400, "invalid_request", "start must be before end"),
    FALLBACK,
  );
  assert.deepEqual(failure, { kind: "error", message: "start must be before end" });
});

test("a 5xx names the page that failed instead of the gateway's generic sentence", () => {
  const failure = describeLoadFailure(
    apiError(500, "internal_error", "An internal error occurred. If this persists, contact support with the request id."),
    FALLBACK,
  );
  assert.equal(failure.kind, "error");
  assert.equal(failure.message, "Could not load budgets. The service had a problem - try again in a moment.");
});

test("a status-only placeholder (non-JSON proxy error) becomes the page's own sentence", () => {
  const failure = describeLoadFailure(apiError(502, "unknown_error", "Request failed with status 502"), FALLBACK);
  assert.equal(failure.kind, "error");
  assert.doesNotMatch(failure.message, /status 502/);
  assert.match(failure.message, /^Could not load budgets\. The service had a problem/);
});

test("anything else falls back to the page's sentence, never the thrown text", () => {
  assert.deepEqual(describeLoadFailure(new Error("Cannot read properties of undefined"), FALLBACK), {
    kind: "error",
    message: FALLBACK,
  });
  assert.deepEqual(describeLoadFailure("boom", FALLBACK), { kind: "error", message: FALLBACK });
});
