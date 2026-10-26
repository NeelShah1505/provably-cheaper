/**
 * Unit tests for the dashboard's security headers (audit A-035).
 *
 * Plain `node:test`, so they need no test framework: `npm test`.
 *
 * `scripts/check-security-headers.mjs` covers the other half: that a built server
 * actually sends these headers and that every script in its HTML carries the nonce.
 */

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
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
  gatewayUrlProblem,
  generateNonce,
  originSource,
  strictTransportSecurity,
} = await import(`data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`);

// The middleware matcher, read and compiled by the same Next.js code `next build` uses:
// the config is extracted statically (Next.js ignores a matcher it cannot evaluate at
// build time) and the pattern goes through Next.js's own path-to-regexp wrapper, which
// adds its own prefix and suffix. Testing that compiled form, not the source string,
// catches a pattern that reads right and compiles to something else.
const require = createRequire(import.meta.url);
const { parseModule } = require("next/dist/build/analysis/parse-module.js");
const { extractExportedConstValue } = require("next/dist/build/analysis/extract-const-value.js");
const { getMiddlewareMatchers } = require("next/dist/build/analysis/get-page-static-info.js");
const { getMiddlewareRouteMatcher } = require("next/dist/shared/lib/router/utils/middleware-route-matcher.js");

const MIDDLEWARE = fileURLToPath(new URL("../middleware.ts", import.meta.url));
const { matcher } = extractExportedConstValue(
  await parseModule(MIDDLEWARE, readFileSync(MIDDLEWARE, "utf8")),
  "config",
);
const compiledMatchers = getMiddlewareMatchers(matcher, {});
const middlewareRuns = getMiddlewareRouteMatcher(compiledMatchers);
/** Whether Next.js would run the middleware for `path`, sent with these request headers. */
const runsFor = (path, headers = {}) => middlewareRuns(path, { headers }, {});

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

test("a035 behind a proxy that rewrites Host, X-Forwarded-Host decides the same-host fallback", () => {
  // nginx's default: Host is the upstream address, the browser's host is forwarded.
  const proxied = productionPolicy({
    apiUrl: undefined,
    requestHost: "127.0.0.1:3000",
    forwardedHost: "Aegis.Example.com",
  });
  assert.deepEqual(proxied["connect-src"], ["'self'", "aegis.example.com:8080"]);
  // The forwarded port is the proxy's; getApiUrl() always calls :8080.
  const withPort = productionPolicy({ apiUrl: undefined, forwardedHost: "aegis.lan:8443" });
  assert.deepEqual(withPort["connect-src"], ["'self'", "aegis.lan:8080"]);
  // A proxy chain sends a list; the first entry is the host the browser asked for.
  const chain = productionPolicy({
    apiUrl: undefined,
    requestHost: "127.0.0.1:3000",
    forwardedHost: "aegis.example.com, edge-proxy.internal:8080",
  });
  assert.deepEqual(chain["connect-src"], ["'self'", "aegis.example.com:8080"]);
});

test("a035 a malformed X-Forwarded-Host falls back to Host and cannot add sources", () => {
  for (const forwardedHost of [
    "evil.example; script-src *",
    "evil.example/path",
    "user@evil.example",
    "[::1]:3000",
    "",
    " , aegis.example.com",
  ]) {
    const header = buildContentSecurityPolicy({
      nonce: NONCE,
      isDev: false,
      requestHost: "dashboard.example.com:3000",
      forwardedHost,
    });
    assert.ok(!header.includes("evil"), header);
    assert.deepEqual(parse(header)["connect-src"], ["'self'", "dashboard.example.com:8080"], forwardedHost);
    assert.equal(parse(header)["script-src"].length, 3, forwardedHost);
  }
});

test("a035 X-Forwarded-Host is ignored when the API URL is configured", () => {
  const policy = productionPolicy({ forwardedHost: "elsewhere.example" });
  assert.deepEqual(policy["connect-src"], ["'self'", "https://api.aegis.example.com"]);
});

test("a035 a gateway URL the policy cannot express is a build error that says why", () => {
  for (const ok of [
    undefined,
    "",
    "https://api.aegis.example.com",
    "http://10.0.0.5:7006",
    "http://localhost:8080",
    "https://aegis.example.com/some/prefix",
    // getApiUrl() drops a trailing slash, so neither of these sends calls to `//api/...`.
    "https://api.aegis.example.com/",
    "https://aegis.example.com/some/prefix/",
  ]) {
    assert.equal(gatewayUrlProblem(ok), null, String(ok));
  }
  const problems = {
    // new URL() would trim these and the policy would look right, while fetch gets the raw
    // value and throws on every call (ST11 review).
    "https://api.aegis.example.com ": /whitespace/,
    " https://api.aegis.example.com": /whitespace/,
    "https://api.aegis.example.com\n": /whitespace/,
    "https://api.aegis\t.example.com": /whitespace/,
    "https://api.aegis.example.com?region=eu": /query string or a fragment/,
    "https://api.aegis.example.com#gateway": /query string or a fragment/,
    "https://api.aegis.example.com/?": /query string or a fragment/,
    "http://[::1]:8080": /IPv6 literal/,
    "https://[2001:db8::5]": /IPv6 literal/,
    "api.aegis.example.com": /not an absolute URL/,
    "not a url": /not an absolute URL/,
    "ftp://files.example.com": /ftp:/,
    "http://a;b.example:8080": /cannot express/,
    "https://user:secret@api.example.com": /username or password/,
  };
  for (const [url, reason] of Object.entries(problems)) {
    const problem = gatewayUrlProblem(url);
    assert.match(problem ?? "", reason, url);
    // The reason goes into a build log, so it never repeats the value (which may hold a
    // password).
    assert.ok(!problem.includes("secret") && !problem.includes(url), problem);
  }
});

test("a035 next.config.ts refuses to load with a gateway URL the policy cannot express", () => {
  // Next.js's own config loader, in a child process so the env var is read fresh.
  const script = `
    const loadConfig = require("next/dist/server/config.js").default;
    const { PHASE_PRODUCTION_BUILD } = require("next/dist/shared/lib/constants.js");
    loadConfig(PHASE_PRODUCTION_BUILD, process.cwd()).then(
      () => { console.log("LOADED"); },
      (error) => { console.log("REFUSED " + error.message); },
    );
  `;
  const run = (apiUrl) =>
    execFileSync(process.execPath, ["-e", script], {
      cwd: fileURLToPath(new URL("..", import.meta.url)),
      env: { ...process.env, NEXT_PUBLIC_AEGIS_API_URL: apiUrl, NEXT_TELEMETRY_DISABLED: "1" },
      encoding: "utf8",
    });
  assert.match(run("http://[2001:db8::5]:8080"), /REFUSED NEXT_PUBLIC_AEGIS_API_URL cannot be.*IPv6 literal/);
  // A CI variable pasted with a trailing space used to load, and ship a dashboard whose
  // every gateway call threw in the browser.
  assert.match(run("https://api.aegis.example.com "), /REFUSED NEXT_PUBLIC_AEGIS_API_URL cannot be.*whitespace/);
  assert.match(run("https://api.aegis.example.com"), /LOADED/);
});

test("a058 the /compress demo has no gateway of its own in the policy, in dev or production", () => {
  // It calls getApiUrl() like every other page, so the only gateway source is the one
  // NEXT_PUBLIC_AEGIS_API_URL or the same-host fallback gives.
  const dev = parse(buildContentSecurityPolicy({ nonce: NONCE, isDev: true }));
  assert.deepEqual(dev["connect-src"], ["'self'"]);
  const devOnLocalhost = parse(
    buildContentSecurityPolicy({ nonce: NONCE, isDev: true, requestHost: "localhost:3000" }),
  );
  assert.deepEqual(devOnLocalhost["connect-src"], ["'self'", "localhost:8080"]);
  assert.deepEqual(productionPolicy()["connect-src"], ["'self'", "https://api.aegis.example.com"]);
  // The page reads no environment of its own: its one fetch is built on getApiUrl().
  const page = readFileSync(new URL("../app/(marketing)/compress/page.tsx", import.meta.url), "utf8");
  assert.doesNotMatch(page, /process\.env\./, "the demo reads its own gateway variable");
  assert.match(page, /fetch\(`\$\{getApiUrl\(\)\}\/api\/compression\/preview`/);
});

test("a035 the middleware runs for a page whatever its request headers say", () => {
  // No has/missing condition at all: the policy depends on the path only.
  for (const compiled of compiledMatchers) {
    assert.equal(compiled.has, undefined);
    assert.equal(compiled.missing, undefined);
  }
  for (const headers of [
    {},
    { purpose: "prefetch" },
    { "sec-purpose": "prefetch" },
    { "next-router-prefetch": "1" },
    { rsc: "1", "next-router-prefetch": "1" },
  ]) {
    assert.ok(runsFor("/login", headers), JSON.stringify(headers));
  }
});

test("a035 only real static files skip the middleware; near misses get the policy", () => {
  // Never HTML: build assets, the image optimizer, the files in public/, the sitemap route.
  for (const path of [
    "/_next/static/chunks/main.js",
    "/_next/static/css/app.css",
    "/_next/static/",
    "/_next/image",
    "/favicon.svg",
    "/robots.txt",
    "/sitemap.xml",
  ]) {
    assert.ok(!runsFor(path), `${path} should skip the middleware`);
  }
  // Each of these renders a page (the 404) and must carry the policy.
  for (const path of [
    "/",
    "/login",
    "/api/anything",
    "/_next/static",
    "/_next/static-missing",
    "/_next/staticfoo",
    "/_next/image/x",
    "/_next/imagefoo",
    "/favicon.ico", // not in public/, so it is the 404 page
    "/favicon.svgX",
    "/faviconXsvg",
    "/favicon.svg.bak",
    "/robots.txt.bak",
    "/robotsXtxt",
    "/sitemap.xml.bak",
    "/sitemapXxml",
    "/robots.txt.rsc",
    "/login.rsc",
  ]) {
    assert.ok(runsFor(path), `${path} should get the policy`);
  }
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
