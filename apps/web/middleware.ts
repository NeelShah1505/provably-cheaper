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
  });

  const requestHeaders = new Headers(request.headers);
  // For a server component that renders a third-party <Script nonce={...}>; none does today.
  requestHeaders.set("x-nonce", nonce);
  requestHeaders.set("Content-Security-Policy", policy);

  const response = NextResponse.next({ request: { headers: requestHeaders } });
  response.headers.set("Content-Security-Policy", policy);
  return response;
}

export const config = {
  matcher: [
    {
      // Every path except build assets and the static files in public/, which are not
      // documents. Unlike the guide's matcher this does not skip /api: the dashboard has no
      // route handlers, so anything under /api that reaches it is a page (its 404), and
      // that should carry the policy too.
      source: "/((?!_next/static|_next/image|favicon.ico|favicon.svg|robots.txt|sitemap.xml).*)",
      // Router prefetches fetch RSC payloads, not HTML, so they need no nonce.
      missing: [
        { type: "header", key: "next-router-prefetch" },
        { type: "header", key: "purpose", value: "prefetch" },
      ],
    },
  ],
};
