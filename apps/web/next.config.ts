import type { NextConfig } from "next";
import { gatewayUrlProblem, strictTransportSecurity } from "./lib/security-headers";

// A gateway URL the Content-Security-Policy cannot express is a build error, not a
// warning (ST11 review). middleware.ts would otherwise send `connect-src 'self'`, the
// browser would refuse every call to the gateway, and the build, the server and its logs
// would all look healthy. This file is read by `next build`, `next dev` and `next start`,
// so a bad value fails all three. The message never echoes the value.
const gatewayProblem = gatewayUrlProblem(process.env.NEXT_PUBLIC_AEGIS_API_URL);
if (gatewayProblem) {
  throw new Error(
    `NEXT_PUBLIC_AEGIS_API_URL cannot be the dashboard's gateway: ${gatewayProblem}. ` +
      "See apps/web/.env.example.",
  );
}

// HSTS only when the dashboard's configured URL is https (audit A-035). Read at build
// time, like every other NEXT_PUBLIC_* value. The Content-Security-Policy is not set
// here: it carries a per-request nonce, so middleware.ts sets it.
const hsts = strictTransportSecurity(process.env.NEXT_PUBLIC_SITE_URL);

const config: NextConfig = {
  reactStrictMode: true,
  poweredByHeader: false,
  allowedDevOrigins: ["192.168.120.28", "localhost"],


  // Emit a self-contained server plus only the node_modules actually reached at run
  // time. The self-hosted image copies `.next/standalone` rather than the whole tree,
  // which is roughly a tenth of the size and contains no build tooling.
  output: process.env.STANDALONE === "true" ? "standalone" : undefined,

  async headers() {
    return [
      {
        source: "/:path*",
        headers: [
          { key: "X-Content-Type-Options", value: "nosniff" },
          { key: "X-Frame-Options", value: "DENY" },
          { key: "Referrer-Policy", value: "strict-origin-when-cross-origin" },
          {
            key: "Permissions-Policy",
            value: "geolocation=(), microphone=(), camera=()",
          },
          ...(hsts ? [{ key: "Strict-Transport-Security", value: hsts }] : []),
        ],
      },
    ];
  },
};

export default config;
