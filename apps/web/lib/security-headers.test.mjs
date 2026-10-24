/**
 * Unit tests for the dashboard's security headers (audit A-035).
 *
 * Plain `node:test`, so they need no test framework: `npm test`.
 *
 * `scripts/check-security-headers.mjs` covers the other half: that a built server
 * actually sends these headers and that every script in its HTML carries the nonce.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
// The parser Next.js itself uses to find the nonce while rendering. Testing against it,
// rather than a copy, catches a policy shape that Next.js would silently ignore.
import { getScriptNonceFromHeader } from "next/dist/server/app-render/get-script-nonce-from-header.js";
import ts from "typescript";

// Node only strips TypeScript types by default from 22.18, and CI's cached node:22-alpine
// image may be older, so transpile with the project's own compiler. The module has no
// imports of its own, which is what lets it load from a data: URL.
const source = readFileSync(new URL("./security-headers.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const {
  HSTS_HEADER_VALUE,
  buildContentSecurityPolicy,
  generateNonce,
  originSource,
  strictTransportSecurity,
} = await import(`data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`);

const NONCE = "MDEyMzQ1Njc4OWFiY2RlZg==";

/** Parse a policy into `{ directive: [sources] }`, failing on a repeated directive. */
function parse(policy) {
  const directives = {};
  for (const part of policy.split(";")) {
    const [name, ...sources] = part.trim().split(/\s+/);
    if (!name) continue;
    assert.equal(directives[name], undefined, `directive ${name} appears twice`);
    directives[name] = sources;
  }
  return directives;
}

function productionPolicy(overrides = {}) {
  return parse(
    buildContentSecurityPolicy({
      nonce: NONCE,
      isDev: false,
      siteUrl: "https://aegis.example.com",
      apiUrl: "https://api.aegis.example.com",
      requestHost: "aegis.example.com",
      ...overrides,
    }),
  );
}

test("a035 production scripts run only with the nonce: no unsafe-inline, no unsafe-eval", () => {
  const policy = productionPolicy();
  assert.deepEqual(policy["script-src"], ["'self'", `'nonce-${NONCE}'`, "'strict-dynamic'"]);
  for (const sources of Object.values(policy)) {
    assert.ok(!sources.includes("'unsafe-eval'"), "unsafe-eval in a production policy");
  }
  assert.ok(!policy["script-src"].includes("'unsafe-inline'"));
});

test("a035 Next.js finds the nonce in the policy it is handed", () => {
  const header = buildContentSecurityPolicy({ nonce: NONCE, isDev: false });
  assert.equal(getScriptNonceFromHeader(header), NONCE);
  const fresh = generateNonce();
  assert.equal(
    getScriptNonceFromHeader(buildContentSecurityPolicy({ nonce: fresh, isDev: true })),
    fresh,
  );
});

test("a035 styles need the nonce; only style attributes are allowed inline", () => {
  const policy = productionPolicy();
  assert.deepEqual(policy["style-src"], ["'self'", `'nonce-${NONCE}'`]);
  assert.deepEqual(policy["style-src-attr"], ["'unsafe-inline'"]);
});

test("a035 policy blocks plugins, base-tag hijack, framing and off-site form posts", () => {
  const policy = productionPolicy();
  assert.deepEqual(policy["default-src"], ["'self'"]);
  assert.deepEqual(policy["object-src"], ["'none'"]);
  assert.deepEqual(policy["base-uri"], ["'self'"]);
  assert.deepEqual(policy["frame-ancestors"], ["'none'"]);
  assert.deepEqual(policy["form-action"], ["'self'"]);
  assert.deepEqual(policy["font-src"], ["'self'"]);
  assert.deepEqual(policy["img-src"], ["'self'", "blob:", "data:"]);
});

test("a035 connect-src allows the dashboard and the gateway origin, nothing else", () => {
  const policy = productionPolicy({ apiUrl: "https://api.aegis.example.com/some/prefix" });
  assert.deepEqual(policy["connect-src"], ["'self'", "https://api.aegis.example.com"]);
});

test("a035 connect-src keeps a non-default gateway port", () => {
  const policy = productionPolicy({ apiUrl: "http://10.0.0.5:7006" });
  assert.deepEqual(policy["connect-src"], ["'self'", "http://10.0.0.5:7006"]);
});

test("a035 with no API URL, connect-src allows getApiUrl's same-host :8080 fallback", () => {
  // The Host header's port is the dashboard's; the fallback is always :8080.
  const policy = productionPolicy({ apiUrl: undefined, requestHost: "192.168.1.20:3000" });
  // No scheme: a host-source matches the page's own scheme, as the fallback does.
  assert.deepEqual(policy["connect-src"], ["'self'", "192.168.1.20:8080"]);
  const named = productionPolicy({ apiUrl: undefined, requestHost: "Aegis.LAN" });
  assert.deepEqual(named["connect-src"], ["'self'", "aegis.lan:8080"]);
});

test("a035 the Host header is ignored when the API URL is configured", () => {
  const policy = productionPolicy({ requestHost: "elsewhere.example:3000" });
  assert.deepEqual(policy["connect-src"], ["'self'", "https://api.aegis.example.com"]);
});

test("a035 a hostile Host header cannot add sources or directives", () => {
  for (const requestHost of ["evil.example; script-src *", "a;b.example:3000", "[::1]:3000", ""]) {
    const header = buildContentSecurityPolicy({ nonce: NONCE, isDev: false, requestHost });
    assert.ok(!header.includes("evil") && !header.includes("a;b"), header);
    assert.deepEqual(parse(header)["connect-src"], ["'self'"], requestHost);
    assert.equal(parse(header)["script-src"].length, 3, requestHost);
  }
});

test("a035 a configured URL that would break the header is left out", () => {
  // new URL() accepts this hostname, and the `;` would end the directive.
  assert.equal(originSource("http://a;b.example:8080"), null);
  assert.equal(originSource("not a url"), null);
  assert.equal(originSource("ftp://files.example.com"), null);
  assert.equal(originSource("http://[::1]:8080"), null);
  assert.equal(originSource("HTTPS://API.Example.com:443/v1"), "https://api.example.com");
  const policy = productionPolicy({ apiUrl: "http://a;b.example:8080" });
  assert.deepEqual(policy["connect-src"], ["'self'"]);
});

test("a035 the compress demo's gateway is allowed, and its localhost fallback only in dev", () => {
  const configured = productionPolicy({ compressDemoUrl: "https://demo-gw.example.com" });
  assert.deepEqual(configured["connect-src"], [
    "'self'",
    "https://api.aegis.example.com",
    "https://demo-gw.example.com",
  ]);
  assert.ok(!productionPolicy()["connect-src"].includes("http://localhost:8080"));
  const dev = parse(buildContentSecurityPolicy({ nonce: NONCE, isDev: true }));
  assert.ok(dev["connect-src"].includes("http://localhost:8080"));
});

test("a035 development adds unsafe-eval for React and lets the dev server inject styles", () => {
  const dev = parse(buildContentSecurityPolicy({ nonce: NONCE, isDev: true }));
  assert.deepEqual(dev["script-src"], [
    "'self'",
    `'nonce-${NONCE}'`,
    "'strict-dynamic'",
    "'unsafe-eval'",
  ]);
  assert.deepEqual(dev["style-src"], ["'self'", "'unsafe-inline'"]);
});

test("a035 upgrade-insecure-requests only for an https site", () => {
  assert.deepEqual(productionPolicy()["upgrade-insecure-requests"], []);
  for (const siteUrl of ["http://192.168.1.20:3000", "http://localhost:3000", undefined, ""]) {
    assert.equal(productionPolicy({ siteUrl })["upgrade-insecure-requests"], undefined, siteUrl);
  }
});

test("a035 HSTS is two years with includeSubDomains, never preload, and only for https", () => {
  assert.equal(HSTS_HEADER_VALUE, "max-age=63072000; includeSubDomains");
  assert.equal(strictTransportSecurity("https://aegis.example.com"), HSTS_HEADER_VALUE);
  for (const siteUrl of ["http://aegis.internal", "http://localhost:3000", undefined, "", "nope"]) {
    assert.equal(strictTransportSecurity(siteUrl), null, String(siteUrl));
  }
});

test("a035 every nonce is fresh and is 128 bits of base64", () => {
  const nonces = new Set(Array.from({ length: 50 }, () => generateNonce()));
  assert.equal(nonces.size, 50);
  for (const nonce of nonces) {
    assert.match(nonce, /^[A-Za-z0-9+/]{22}==$/);
    assert.equal(Buffer.from(nonce, "base64").length, 16);
  }
});
