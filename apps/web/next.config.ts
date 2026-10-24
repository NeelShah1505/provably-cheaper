import type { NextConfig } from "next";
import { strictTransportSecurity } from "./lib/security-headers";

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
