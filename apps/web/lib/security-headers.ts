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
  /** `NEXT_PUBLIC_AEGIS_API_URL`: the gateway origin every `lib/api.ts` call goes to. */
  apiUrl?: string;
  /**
   * `NEXT_PUBLIC_AEGIS_GATEWAY_URL`. Only the `/compress` demo reads it, and it falls back
   * to `http://localhost:8080` when unset.
   */
  compressDemoUrl?: string;
  /**
   * The request's `Host` header: the host the browser asked for. Used only when `apiUrl`
   * is unset, to allow the same-host fallback `getApiUrl()` computes from
   * `window.location.hostname`. Pass the raw header, not `request.nextUrl.hostname`:
   * Next.js builds that from the address the server listens on (`localhost` by default),
   * not from the browser's view.
   */
  requestHost?: string;
}

/** The hostname in a `Host` header value, or `null` if it is absent or unsafe. */
function hostnameOf(hostHeader: string | undefined): string | null {
  if (!hostHeader) return null;
  let hostname: string;
  try {
    hostname = new URL(`http://${hostHeader}`).hostname;
  } catch {
    return null;
  }
  return SAFE_HOSTNAME.test(hostname) ? hostname : null;
}

/**
 * Every origin the browser is allowed to `fetch`, beyond the dashboard's own.
 *
 * The app talks to exactly one server: the gateway (see `lib/api.ts`). Nothing else is
 * fetched. Stripe Checkout and SSO are top-level navigations, which `connect-src` does
 * not govern.
 */
function connectSources(options: ContentSecurityPolicyOptions): string[] {
  const sources: string[] = [];

  const gateway = originSource(options.apiUrl);
  if (gateway) {
    sources.push(gateway);
  } else if (!options.apiUrl) {
    // getApiUrl() falls back to `${protocol}//${hostname}:8080` on the dashboard's own
    // host. A host-source without a scheme matches the page's own scheme, which is the
    // protocol that fallback uses. The Host header is client-supplied, so it is checked
    // before it goes into the header. A forged one only changes the policy on the
    // forger's own response, which is never cached.
    const hostname = hostnameOf(options.requestHost);
    if (hostname) {
      sources.push(`${hostname}:${FALLBACK_GATEWAY_PORT}`);
    }
  }

  // The /compress demo reads its own variable and otherwise calls localhost:8080. That
  // fallback can only work on a developer's machine, so it is allowed only in `next dev`.
  const demo = originSource(options.compressDemoUrl);
  if (demo) {
    sources.push(demo);
  } else if (options.isDev) {
    sources.push(`http://localhost:${FALLBACK_GATEWAY_PORT}`);
  }

  return [...new Set(sources)];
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
