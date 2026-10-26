/**
 * An unset build ARG is an empty string, not `undefined`.
 *
 * `infra/docker-compose.self-hosted.yml` passes NEXT_PUBLIC_SITE_URL and
 * NEXT_PUBLIC_AEGIS_API_URL to the web image as build arguments. A deploy that leaves one
 * out still defines it, as `""`. Code that defaulted with `??` therefore kept the empty
 * string: `new URL("")` throws, and the production image build died on
 * "Failed to collect page data for /admin/audit" while every local build passed, because
 * locally the variable is absent rather than empty (2026-10-27, release 2b).
 *
 * These tests read the sources rather than importing them: the modules are Next server
 * components, and the mistake is in the operator, which is visible in the text.
 *
 * Plain `node:test`: `npm test`.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

/** Every place a NEXT_PUBLIC_* value is given a default, with the file it lives in. */
const DEFAULTED = [
  ["app/layout.tsx", "NEXT_PUBLIC_SITE_URL"],
  ["app/sitemap.ts", "NEXT_PUBLIC_SITE_URL"],
  ["app/(dashboard)/billing/page.tsx", "NEXT_PUBLIC_SALES_EMAIL"],
];

test("a NEXT_PUBLIC_* default treats an empty build argument as unset", () => {
  for (const [file, name] of DEFAULTED) {
    const source = readFileSync(new URL(`../${file}`, import.meta.url), "utf8");
    const nullish = new RegExp(`process\\.env\\.${name}\\s*\\?\\?`);
    assert.ok(
      !nullish.test(source),
      `${file} defaults ${name} with ?? , which keeps the empty string a build ARG arrives as; use ||`,
    );
    assert.ok(
      new RegExp(`process\\.env\\.${name}\\s*\\|\\|`).test(source),
      `${file} should default ${name} with ||`,
    );
  }
});

test("new URL rejects the empty string, which is why the operator matters", () => {
  assert.throws(() => new URL(""), { code: "ERR_INVALID_URL" });
  assert.equal(new URL("" || "https://aegis.dev").origin, "https://aegis.dev");
});
