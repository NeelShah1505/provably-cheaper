import { NextResponse, type NextRequest } from "next/server";
import { buildContentSecurityPolicy, generateNonce } from "@/lib/security-headers";

/**
 * Attach a per-request, nonce-based Content-Security-Policy to every page (audit A-035).
 *
 * The policy itself, and why it is nonce-based rather than static, is in
 * `lib/security-headers.ts`. This file only generates the nonce and puts the policy on
 * both sides of the request:
 *
 * - on the *request*, because Next.js reads the nonce from the request's
 *   `Content-Security-Policy` header while rendering and stamps it on every script and
 *   style it emits;
 * - on the *response*, because that is the copy the browser enforces.
 *
 * The `NEXT_PUBLIC_*` values are inlined at build time, exactly as they are in the
 * client bundle, so the policy always allows the gateway that the bundle calls.
 */
export function middleware(request: NextRequest) {
  const nonce = generateNonce();
  const policy = buildContentSecurityPolicy({
    nonce,
    isDev: process.env.NODE_ENV === "development",
    siteUrl: process.env.NEXT_PUBLIC_SITE_URL,
    apiUrl: process.env.NEXT_PUBLIC_AEGIS_API_URL,
    compressDemoUrl: process.env.NEXT_PUBLIC_AEGIS_GATEWAY_URL,
    requestHost: request.headers.get("host") ?? undefined,
    forwardedHost: request.headers.get("x-forwarded-host") ?? undefined,
  });

  const requestHeaders = new Headers(request.headers);
  // For a server component that renders a third-party <Script nonce={...}>; none does today.
  requestHeaders.set("x-nonce", nonce);
  requestHeaders.set("Content-Security-Policy", policy);

  const response = NextResponse.next({ request: { headers: requestHeaders } });
  response.headers.set("Content-Security-Policy", policy);
  return response;
}

/**
 * Which requests get the policy: every path except the few that can never be a document.
 *
 * - `_next/static/` is the build output. A file that is missing there gets a plain-text
 *   404 from Next.js, never the HTML 404 page.
 * - `_next/image` is the image optimizer endpoint; it answers with an image or a
 *   plain-text error.
 * - `favicon.svg` and `robots.txt` are the files in `public/`, and `sitemap.xml` is the
 *   `app/sitemap.ts` metadata route.
 *
 * Unlike the guide's matcher this does not skip /api: the dashboard has no route
 * handlers, so anything under /api that reaches it is a page (its 404), and that should
 * carry the policy too.
 *
 * Every exclusion is anchored (ST11 review). An unanchored prefix skipped any path that
 * merely started the same way, and an unescaped dot matched any character, so
 * `/_next/static-missing`, `/robots.txt.bak` and `/faviconXsvg` were rendered as the HTML
 * 404 page with no policy at all. A file is listed only while it exists: `/favicon.ico`
 * used to be skipped although there is no such file, so it was the 404 page, unprotected.
 * `_next/image` is matched exactly for the same reason: `/_next/image/x` is the 404 page.
 *
 * There is no `missing`/`has` condition: whether a response carries the policy depends on
 * its path, never on a request header (ST11 review). The Next.js guide skips requests
 * carrying `Purpose: prefetch`, a header any client can send and browsers have sent for
 * `<link rel=prefetch>`, and the page a browser prefetches is the page it then shows; with
 * that condition such a request got the full HTML page with no policy. The guide's other
 * condition, `Next-Router-Prefetch`, is gone too: the router sends it only together with
 * `RSC: 1`, for an RSC payload where the policy costs one nonce and is unused, while a
 * request with the header alone gets an HTML document (an error page, in Next.js 15.5),
 * which skipping left with no policy.
 *
 * `lib/security-headers.test.mjs` checks every case above against the matcher as Next.js
 * compiles it, and `scripts/check-security-headers.mjs` probes the paths and the prefetch
 * headers against a real build.
 */
export const config = {
  matcher: ["/((?!_next/static/|_next/image$|(?:favicon\\.svg|robots\\.txt|sitemap\\.xml)$).*)"],
};
