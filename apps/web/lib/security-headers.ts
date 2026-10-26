/**
 * Security headers for the dashboard (audit A-035): the Content-Security-Policy that
 * `middleware.ts` sends with every page, and the HSTS header `next.config.ts` adds to
 * every response.
 *
 * This module has no Next.js imports, so the policy can be unit tested on its own
 * (`lib/security-headers.test.mjs`) and checked against a running server
 * (`scripts/check-security-headers.mjs`).
 *
 * # Why a per-request nonce rather than a static policy
 *
 * The App Router streams its RSC payload as inline `<script>` tags. A static policy can
 * only let those run with `script-src 'unsafe-inline'`, and then every injected script
 * runs too, which leaves the policy close to worthless against XSS. A fresh nonce on each
 * request lets exactly the scripts Next.js rendered run, and with `'strict-dynamic'` the
 * chunks they load. This is the approach the Next.js 15 guide documents:
 * https://nextjs.org/docs/15/app/guides/content-security-policy
 *
 * The cost is that every page is rendered per request (`app/layout.tsx` awaits
 * `connection()`). A prerendered page has no nonce in its HTML, so the browser would
 * refuse its scripts and it would never hydrate. That cost is acceptable here: dashboard
 * pages fetch their data in the browser and render only a light shell on the server,
 * nothing is served from a CDN or an ISR cache, and the marketing pages are a handful of
 * static sections.
 */

/**
 * Two years, the max-age hstspreload.org recommends. No `preload`: the preload list
 * ships inside browsers, and getting a domain off it takes months.
 */
export const HSTS_HEADER_VALUE = "max-age=63072000; includeSubDomains";

/**
 * Port the browser falls back to for the gateway when `NEXT_PUBLIC_AEGIS_API_URL` is
 * unset. Mirrors `getApiUrl()` in `lib/api.ts`; change both together.
 */
const FALLBACK_GATEWAY_PORT = 8080;

/**
 * A CSP host-source is letters, digits, dots and hyphens. `new URL()` accepts more than
 * that in a hostname (`http://a;b.example` parses, and the `;` would end the directive),
 * so every origin is checked against this before it goes into the header. IPv6 literals
 * cannot be written in a CSP at all, so they are left out too.
 */
const SAFE_HOSTNAME = /^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*$/;
const SAFE_ORIGIN = /^https?:\/\/[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*(:\d{1,5})?$/;

/**
 * A `Host` or `X-Forwarded-Host` value that is exactly `hostname[:port]`. Anything else is
 * either malformed (a path, userinfo, a `;`, whitespace) or a bracketed IPv6 literal that
 * a CSP source cannot express, so it is rejected before it is even parsed.
 */
const HOST_HEADER = /^[A-Za-z0-9.-]+(:\d{1,5})?$/;

/** True when `url` parses and uses https. An unset or unparseable URL counts as not https. */
export function isHttpsUrl(url: string | undefined): boolean {
  if (!url) return false;
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}

/**
 * The `Strict-Transport-Security` value for a site, or `null` when it must not be sent.
 *
 * HSTS is sent only when the configured site URL is https. On a plain-HTTP self-hosted
 * install it would be ignored over HTTP, but the moment that host was ever reached over
 * HTTPS (a test proxy, a later TLS rollout) browsers would refuse plain HTTP to it, and
 * to every subdomain, for two years.
 */
export function strictTransportSecurity(siteUrl: string | undefined): string | null {
  return isHttpsUrl(siteUrl) ? HSTS_HEADER_VALUE : null;
}

/**
 * A fresh nonce: 128 random bits, base64. Uses only Web Crypto and `btoa`, which exist both
 * in the Edge runtime (where middleware runs) and in Node (where the tests run).
 */
export function generateNonce(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return btoa(String.fromCharCode(...bytes));
}

/** `url`'s origin as a CSP source, or `null` if it is unset, unparseable or unsafe. */
export function originSource(url: string | undefined): string | null {
  if (!url) return null;
  let origin: string;
  try {
    origin = new URL(url).origin;
  } catch {
    return null;
  }
  return SAFE_ORIGIN.test(origin) ? origin : null;
}

/**
 * Why the dashboard cannot be built with `apiUrl` as its gateway, or `null` when it can
 * (an unset or empty value is fine: the same-host fallback applies).
 *
 * `next.config.ts` turns a non-null answer into a build failure (ST11 review). Without
 * that, a gateway URL the policy cannot express leaves `connect-src 'self'`, the browser
 * refuses every call to the gateway, and nothing on the server notices: the dashboard
 * just looks logged out. The message names the problem but never echoes the value, which
 * could carry credentials.
 *
 * IPv6 literals are refused rather than allowed through a scheme source (`https:`). CSP
 * has no syntax for an IPv6 host, so the only way to allow one is to let the page connect
 * to every host over that scheme, which throws away what `connect-src` is for (an injected
 * script could post data anywhere). Giving the gateway a DNS name, even one that exists
 * only in an internal resolver or `/etc/hosts`, keeps the policy exact.
 */
export function gatewayUrlProblem(apiUrl: string | undefined): string | null {
  if (!apiUrl) return null;
  let url: URL;
  try {
    url = new URL(apiUrl);
  } catch {
    return "it is not an absolute URL (expected something like https://api.example.com)";
  }
  // Checked on the raw string: `new URL()` strips leading and trailing spaces, and tabs
  // and newlines anywhere, so the policy would come out right while `getApiUrl()` hands
  // the raw value to fetch, which then throws on every call. A variable pasted with a
  // trailing space would ship exactly the silent failure this check exists to stop
  // (ST11 review).
  if (/\s/.test(apiUrl)) {
    return "it contains whitespace (a space, tab or newline, often from a pasted CI variable)";
  }
  // Every caller appends a path (`${getApiUrl()}/api/...`), which would land inside a
  // query string or fragment and never reach the gateway's routes. Also on the raw
  // string: a bare `?` or `#` parses to an empty `search` or `hash`.
  if (/[?#]/.test(apiUrl)) {
    return "it has a query string or a fragment, and every path the dashboard appends would land inside it";
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    return `it uses ${url.protocol}, and the dashboard reaches the gateway over http or https only`;
  }
  if (url.username || url.password) {
    return "it contains a username or password, which browsers refuse to fetch and which would be inlined into the public client bundle";
  }
  if (url.hostname.startsWith("[")) {
    return "its host is an IPv6 literal, which a Content-Security-Policy source cannot express; give the gateway a DNS name";
  }
  if (!originSource(apiUrl)) {
    return "its host has characters a Content-Security-Policy source cannot express (only letters, digits, dots and hyphens are allowed)";
  }
  return null;
}

export interface ContentSecurityPolicyOptions {
  /** This response's nonce, from {@link generateNonce}. Never reuse one across responses. */
  nonce: string;
  /**
   * `next dev`. React needs `eval` there for its debugging aids, and the dev server
   * injects styles without a nonce. Neither is needed in a production build.
   */
  isDev: boolean;
  /** `NEXT_PUBLIC_SITE_URL`. An https site also gets `upgrade-insecure-requests`. */
  siteUrl?: string;
  /**
   * `NEXT_PUBLIC_AEGIS_API_URL`: the gateway origin every call the dashboard makes goes
   * to, through `getApiUrl()` in `lib/api.ts` (the `/compress` demo included, audit A-058).
   */
  apiUrl?: string;
  /**
   * The request's `Host` header: the host the browser asked for, unless a reverse proxy
   * rewrote it. Used only when `apiUrl` is unset, to allow the same-host fallback
   * `getApiUrl()` computes from `window.location.hostname`. Pass the raw header, not
   * `request.nextUrl.hostname`: Next.js builds that from the address the server listens
   * on (`localhost` by default), not from the browser's view.
   */
  requestHost?: string;
  /**
   * The request's `X-Forwarded-Host` header. A reverse proxy that rewrites `Host` (nginx
   * sends its upstream's address unless told otherwise) passes the browser's host here, so
   * when it is present and well formed it wins over `requestHost`.
   */
  forwardedHost?: string;
}

/**
 * The hostname in a `Host` or `X-Forwarded-Host` value, or `null` if it is absent or not
 * exactly `hostname[:port]` with a hostname a CSP source can express.
 */
function hostnameOf(hostHeader: string | undefined): string | null {
  if (!hostHeader || !HOST_HEADER.test(hostHeader)) return null;
  let hostname: string;
  try {
    hostname = new URL(`http://${hostHeader}`).hostname;
  } catch {
    return null;
  }
  return SAFE_HOSTNAME.test(hostname) ? hostname : null;
}

/**
 * The hostname the browser used to reach the dashboard, as far as the request tells.
 *
 * `X-Forwarded-Host` first, when it is present and valid: behind a proxy that rewrites
 * `Host`, the `Host` header names the proxy's upstream (`127.0.0.1:3000`), while
 * `getApiUrl()` calls port 8080 on `window.location.hostname`, the public name, and every
 * call would be refused (ST11 review). A proxy chain may send a list; the first entry is
 * the host the browser asked for. When the header is absent or malformed, `Host` is used.
 *
 * Both headers are client-supplied, and neither needs a trusted-proxy list here: each is
 * validated before it goes into the header, and a forged value only changes the policy on
 * the forger's own response, which is never cached (pages are `private, no-store`).
 */
function browserHostname(options: ContentSecurityPolicyOptions): string | null {
  const forwarded = options.forwardedHost?.split(",")[0]?.trim();
  return hostnameOf(forwarded) ?? hostnameOf(options.requestHost?.trim());
}

/**
 * Every origin the browser is allowed to `fetch`, beyond the dashboard's own.
 *
 * The app talks to exactly one server: the gateway, always through `getApiUrl()` in
 * `lib/api.ts`. Nothing else is fetched. Stripe Checkout and SSO are top-level
 * navigations, which `connect-src` does not govern.
 */
function connectSources(options: ContentSecurityPolicyOptions): string[] {
  const gateway = originSource(options.apiUrl);
  if (gateway) return [gateway];
  // A configured URL the policy cannot express gets no source at all: `next.config.ts`
  // refuses to build with one (see gatewayUrlProblem), so this only guards the header.
  if (options.apiUrl) return [];

  // getApiUrl() falls back to `${protocol}//${hostname}:8080` on the dashboard's own
  // host. A host-source without a scheme matches the page's own scheme, which is the
  // protocol that fallback uses.
  const hostname = browserHostname(options);
  return hostname ? [`${hostname}:${FALLBACK_GATEWAY_PORT}`] : [];
}

/**
 * The Content-Security-Policy for one page response.
 *
 * Each directive, and why:
 *
 * - `script-src`: the nonce plus `'strict-dynamic'`, so only scripts Next.js rendered
 *   (and the chunks they load) run. There is no `'unsafe-inline'`. It must stay the first
 *   `script-src*` directive, because Next.js reads the nonce from it.
 * - `style-src`: same-origin stylesheets (Tailwind and next/font are compiled into
 *   `/_next/static/css`) and nonce'd `<style>` elements only, so injected `<style>`
 *   cannot restyle the page or exfiltrate through CSS selectors.
 * - `style-src-attr 'unsafe-inline'`: React server-renders `style={{...}}` as a `style`
 *   attribute (landing-page gradients, progress-bar widths, `global-error.tsx`). A nonce
 *   cannot be attached to an attribute, and blocking them breaks those pages. A style
 *   attribute cannot load anything or hold a selector, so this concession is small. Only
 *   browsers older than CSP3's `style-src-attr` (Firefox < 108, Safari < 15.4) drop
 *   those inline styles.
 * - `img-src`: same-origin images only in practice (the favicon). `data:` and `blob:`
 *   follow the Next.js guide; neither can send anything to another origin.
 * - `font-src 'self'`: next/font downloads the Google fonts at build time and serves
 *   them from `/_next/static/media`, so the browser never calls Google.
 * - `connect-src`: the dashboard plus the gateway; see {@link connectSources}.
 * - `object-src 'none'`, `base-uri 'self'`, `form-action 'self'`, `frame-ancestors
 *   'none'`: no plugins, no `<base>` hijack, forms post only here (every form submits
 *   through `fetch`), and no framing (with `X-Frame-Options: DENY` for old browsers).
 * - `upgrade-insecure-requests`: https sites only. On a plain-HTTP install it would
 *   rewrite the page's own `http://` requests to https and break them.
 */
export function buildContentSecurityPolicy(options: ContentSecurityPolicyOptions): string {
  const nonce = `'nonce-${options.nonce}'`;

  const directives: string[][] = [
    ["default-src", "'self'"],
    ["script-src", "'self'", nonce, "'strict-dynamic'", ...(options.isDev ? ["'unsafe-eval'"] : [])],
    ["style-src", "'self'", options.isDev ? "'unsafe-inline'" : nonce],
    ["style-src-attr", "'unsafe-inline'"],
    ["img-src", "'self'", "blob:", "data:"],
    ["font-src", "'self'"],
    ["connect-src", "'self'", ...connectSources(options)],
    ["object-src", "'none'"],
    ["base-uri", "'self'"],
    ["form-action", "'self'"],
    ["frame-ancestors", "'none'"],
  ];
  if (isHttpsUrl(options.siteUrl)) {
    directives.push(["upgrade-insecure-requests"]);
  }

  return directives.map((directive) => directive.join(" ")).join("; ");
}
