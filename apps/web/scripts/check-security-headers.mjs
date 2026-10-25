#!/usr/bin/env node
/**
 * Check the security headers a built dashboard actually sends (audit A-035).
 *
 * # Why this check exists
 *
 * A nonce-based CSP fails in ways that no type check, lint or build notices. If Next.js
 * prerenders a page at build time, that page ships scripts with no nonce, the browser
 * refuses to run them, and the page never hydrates. `tsc`, `eslint` and `next build` all
 * pass while it happens. A misconfigured `connect-src` fails the same quiet way: every
 * call to the gateway is refused in the browser and nothing on the server notices. So
 * does a middleware matcher that skips a path or a request header it should not: that
 * page is served with no policy at all.
 *
 * So this boots the production build (`next start` on a free port), fetches real pages
 * and asserts that:
 *
 * - no HTML page is prerendered (`.next/prerender-manifest.json`);
 * - every page carries a Content-Security-Policy with a nonce that is fresh per
 *   response, the required directives, and exactly the gateway in `connect-src`;
 * - every `<script>` and `<style>` in the HTML carries that response's nonce;
 * - HSTS and `upgrade-insecure-requests` appear exactly when the site URL is https;
 * - the policy does not depend on prefetch headers, near misses of the matcher's
 *   exclusions are covered, and what the matcher does skip is never HTML (ST11 review);
 * - with no API URL configured, the same-host fallback follows `X-Forwarded-Host`.
 *
 * Run it after a build, with the same NEXT_PUBLIC_* values the build used:
 *
 *   npm run build && npm run check:headers
 *
 * or against a server that is already running (the manifest check is then skipped):
 *
 *   AEGIS_WEB_URL=http://127.0.0.1:3000 npm run check:headers
 */

import { spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { join } from "node:path";

const ROOT = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const require = createRequire(import.meta.url);

/** Pages checked on every run: marketing, auth, dashboard, and a 404. */
const PAGES = [
  ["/", 200],
  ["/pricing", 200],
  ["/compress", 200],
  ["/login", 200],
  ["/signup", 200],
  ["/dashboard", 200],
  ["/settings", 200],
  ["/policies", 200],
  ["/check-security-headers-missing-page", 404],
];

/**
 * Request headers that must not decide whether a page gets the policy (ST11 review). The
 * matcher used to skip requests carrying `Purpose: prefetch`, and they got the whole HTML
 * page with no policy. (It skipped `Next-Router-Prefetch` too. A request with that header
 * and no `RSC` makes Next.js 15.5 log a render error while it answers with an error page,
 * so that case is pinned by the matcher unit test in lib/security-headers.test.mjs rather
 * than probed here, where the log line would look like a real failure.)
 */
const HEADER_VARIANTS = [
  [{ purpose: "prefetch" }, 200],
  [{ "sec-purpose": "prefetch" }, 200],
];

/**
 * Near misses of the matcher's exclusions (ST11 review). The unanchored, unescaped pattern
 * skipped every one of them, and each is the HTML 404 page, so each must carry the policy.
 * `/favicon.ico` was skipped too, although `public/` has no such file.
 */
const NEAR_MISSES = [
  "/_next/static-missing",
  "/_next/staticfoo",
  "/_next/image/check-security-headers",
  "/favicon.ico",
  "/faviconXsvg",
  "/robots.txt.bak",
  "/sitemapXxml",
];

/**
 * What the matcher does skip. Each must be served as something other than HTML: a
 * skipped path that renders a page has no policy at all.
 */
const SKIPPED = [
  ["/favicon.svg", 200],
  ["/robots.txt", 200],
  ["/sitemap.xml", 200],
  ["/_next/static/check-security-headers-missing.js", 404],
];

/** Directives whose sources must be exactly these, on every page. */
const EXACT = {
  "default-src": ["'self'"],
  "object-src": ["'none'"],
  "base-uri": ["'self'"],
  "form-action": ["'self'"],
  "frame-ancestors": ["'none'"],
  "font-src": ["'self'"],
};

const failures = [];
const fail = (message) => failures.push(message);
let responsesChecked = 0;

function siteIsHttps() {
  try {
    return new URL(process.env.NEXT_PUBLIC_SITE_URL ?? "").protocol === "https:";
  } catch {
    return false;
  }
}

/** The connect-src source the gateway must appear as, for a server reached at `base`. */
function expectedGatewaySource(base) {
  const configured = process.env.NEXT_PUBLIC_AEGIS_API_URL;
  if (configured) return new URL(configured).origin;
  // lib/api.ts falls back to port 8080 on the dashboard's own host.
  return `${new URL(base).hostname}:8080`;
}

function parsePolicy(header) {
  const directives = new Map();
  for (const part of header.split(";")) {
    const [name, ...sources] = part.trim().split(/\s+/);
    if (name) directives.set(name, sources);
  }
  return directives;
}

function describe(path, headers) {
  const sent = Object.entries(headers).map(([name, value]) => `${name}: ${value}`);
  return sent.length > 0 ? `GET ${path} [${sent.join(", ")}]` : `GET ${path}`;
}

/** Pages must be rendered per request, or their scripts cannot carry the nonce. */
function checkNothingPrerendered() {
  const path = join(ROOT, ".next", "prerender-manifest.json");
  if (!existsSync(path)) {
    fail(`${path} not found: run \`npm run build\` first`);
    return;
  }
  const { routes } = JSON.parse(readFileSync(path, "utf8"));
  // Metadata routes such as /sitemap.xml are not documents and may stay static.
  const pages = Object.keys(routes).filter((route) => !/\.(xml|txt|ico|png|svg|webmanifest)$/.test(route));
  for (const page of pages) {
    fail(`${page} is prerendered at build time, so its scripts carry no CSP nonce`);
  }
}

/**
 * Fetch a page and check everything the policy promises. `gateway` is the one source
 * connect-src must add to 'self'.
 */
async function checkPage(base, path, { status = 200, headers = {}, gateway = expectedGatewaySource(base) } = {}) {
  const response = await fetch(new URL(path, base), {
    headers: { accept: "text/html", ...headers },
    redirect: "manual",
  });
  responsesChecked += 1;
  const where = describe(path, headers);
  if (response.status !== status) fail(`${where}: status ${response.status}, expected ${status}`);
  const type = response.headers.get("content-type") ?? "";
  if (!type.startsWith("text/html")) fail(`${where}: expected an HTML page, got "${type}"`);
  checkHsts(where, response);
  if (response.headers.get("x-frame-options") !== "DENY") fail(`${where}: X-Frame-Options is not DENY`);
  const html = await response.text();

  const header = response.headers.get("content-security-policy");
  if (!header) {
    fail(`${where}: no Content-Security-Policy header`);
    return { nonce: null, html, header: null };
  }
  const policy = parsePolicy(header);
  const scriptSrc = policy.get("script-src") ?? [];
  const nonce = scriptSrc.map((source) => /^'nonce-(.+)'$/.exec(source)?.[1]).find(Boolean);
  if (!nonce) fail(`${where}: script-src has no nonce (${header})`);
  if (!scriptSrc.includes("'strict-dynamic'")) fail(`${where}: script-src lacks 'strict-dynamic'`);
  for (const [name, sources] of policy) {
    if (sources.includes("'unsafe-eval'")) fail(`${where}: ${name} allows 'unsafe-eval'`);
    if (name !== "style-src-attr" && sources.includes("'unsafe-inline'")) {
      fail(`${where}: ${name} allows 'unsafe-inline'`);
    }
  }
  for (const [name, sources] of Object.entries(EXACT)) {
    const actual = policy.get(name)?.join(" ");
    if (actual !== sources.join(" ")) fail(`${where}: ${name} is "${actual}", expected "${sources.join(" ")}"`);
  }
  // Exactly the dashboard and the gateway: an extra source is a place a script could post to.
  const connect = (policy.get("connect-src") ?? []).join(" ");
  if (connect !== `'self' ${gateway}`) {
    fail(`${where}: connect-src is "${connect}", expected "'self' ${gateway}"`);
  }
  if (siteIsHttps() !== policy.has("upgrade-insecure-requests")) {
    fail(`${where}: upgrade-insecure-requests ${siteIsHttps() ? "missing on" : "sent by"} this site`);
  }

  for (const tag of html.match(/<(script|style)\b[^>]*>/g) ?? []) {
    if (!tag.includes(`nonce="${nonce}"`)) fail(`${where}: ${tag.slice(0, 80)}… lacks the nonce`);
  }
  return { nonce, html, header };
}

/**
 * A path the middleware matcher skips: it gets no policy, so it must never be HTML. The
 * headers from next.config.ts still apply to it, nosniff included, which keeps a browser
 * from reading it as HTML anyway.
 */
async function checkNotADocument(base, path, status) {
  const response = await fetch(new URL(path, base), {
    headers: { accept: "text/html" },
    redirect: "manual",
  });
  responsesChecked += 1;
  const where = `GET ${path}`;
  if (response.status !== status) fail(`${where}: status ${response.status}, expected ${status}`);
  const type = response.headers.get("content-type") ?? "";
  if (type.startsWith("text/html")) {
    fail(`${where}: skipped by the middleware matcher but served as HTML, so it has no policy`);
  }
  if (response.headers.get("x-content-type-options") !== "nosniff") fail(`${where}: X-Content-Type-Options is not nosniff`);
  checkHsts(where, response);
  await response.arrayBuffer();
}

/**
 * The router's own prefetch (RSC payload) passes through the middleware now that the
 * matcher has no header conditions; it must still get its payload, or client-side
 * navigation breaks.
 */
async function checkRouterPrefetch(base) {
  const headers = { rsc: "1", "next-router-prefetch": "1" };
  const response = await fetch(new URL("/login", base), { headers, redirect: "manual" });
  responsesChecked += 1;
  const where = describe("/login", headers);
  const type = response.headers.get("content-type") ?? "";
  if (response.status !== 200 || !type.startsWith("text/x-component")) {
    fail(`${where}: status ${response.status} "${type}", expected 200 text/x-component (the RSC payload)`);
  }
  await response.arrayBuffer();
}

function checkHsts(where, response) {
  const hsts = response.headers.get("strict-transport-security");
  if (siteIsHttps()) {
    if (hsts !== "max-age=63072000; includeSubDomains") fail(`${where}: HSTS is "${hsts}"`);
  } else if (hsts) {
    fail(`${where}: HSTS sent although NEXT_PUBLIC_SITE_URL is not https`);
  }
}

async function freePort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

async function startServer() {
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  const child = spawn(
    process.execPath,
    [require.resolve("next/dist/bin/next"), "start", "-p", String(port), "-H", "127.0.0.1"],
    { cwd: ROOT, env: { ...process.env, NEXT_TELEMETRY_DISABLED: "1" }, stdio: ["ignore", "ignore", "inherit"] },
  );
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`next start exited with ${child.exitCode}`);
    try {
      await fetch(base);
      return { base, stop: () => child.kill() };
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
  }
  child.kill();
  throw new Error("next start did not answer within 60 s");
}

async function main() {
  const external = process.env.AEGIS_WEB_URL;
  if (!external) checkNothingPrerendered();
  const server = external ? { base: external, stop: () => {} } : await startServer();
  try {
    const nonces = [];
    const record = (page) => {
      if (page.nonce) nonces.push(page.nonce);
      return page;
    };
    let home = "";
    for (const [path, status] of PAGES) {
      const page = record(await checkPage(server.base, path, { status }));
      if (path === "/") home = page.html;
    }
    record(await checkPage(server.base, "/login"));

    for (const [headers, status] of HEADER_VARIANTS) {
      record(await checkPage(server.base, "/login", { status, headers }));
    }
    await checkRouterPrefetch(server.base);
    for (const path of NEAR_MISSES) {
      record(await checkPage(server.base, path, { status: 404 }));
    }
    for (const [path, status] of SKIPPED) {
      await checkNotADocument(server.base, path, status);
    }

    if (!process.env.NEXT_PUBLIC_AEGIS_API_URL) {
      // Behind a proxy that rewrites Host, the browser's host arrives in X-Forwarded-Host
      // and getApiUrl() calls :8080 on it, so the policy must follow that header...
      const forwardedHost = "dashboard.example.net";
      record(
        await checkPage(server.base, "/login", {
          headers: { "x-forwarded-host": forwardedHost },
          gateway: `${forwardedHost}:8080`,
        }),
      );
      // ...but a malformed one is ignored (the Host header decides) and adds nothing.
      record(
        await checkPage(server.base, "/login", {
          headers: { "x-forwarded-host": "evil.example; script-src *" },
        }),
      );
    }

    if (new Set(nonces).size !== nonces.length) fail("a nonce was reused across responses");

    // Static assets skip the middleware but must still get HSTS from next.config.ts.
    const stylesheet = home.match(/href="(\/_next\/static\/[^"]+\.css)"/)?.[1];
    if (stylesheet) {
      checkHsts(`GET ${stylesheet}`, await fetch(new URL(stylesheet, server.base)));
      responsesChecked += 1;
    } else {
      fail("no /_next/static stylesheet found on / to check HSTS on static assets");
    }
  } finally {
    server.stop();
  }

  if (failures.length > 0) {
    console.error(`\n${failures.length} security header problem(s):\n`);
    for (const failure of failures) console.error(`  ${failure}`);
    console.error("");
    process.exit(1);
  }
  console.log(
    `Security headers OK — ${responsesChecked} responses checked, HSTS ${siteIsHttps() ? "on" : "off"} (site is ${siteIsHttps() ? "https" : "not https"}), gateway ${expectedGatewaySource(server.base)}.`,
  );
}

await main();
