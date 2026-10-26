"use client";

import { useEffect } from "react";
import "./globals.css";

/**
 * The last resort - only reached when the root layout itself throws, which `error.tsx`
 * cannot catch (it renders *inside* the layout it's meant to protect). Next.js requires
 * this file to render its own complete `<html>`/`<body>`, replacing the root layout
 * entirely, so nothing the layout provides exists here: not next/font's variables, not
 * `globals.css` (the build manifest lists the stylesheet under `/layout` and nothing under
 * `/global-error`), not a shared component.
 *
 * So the stylesheet is imported here as well, which makes this page a client of the same
 * design tokens as every other one - and every token is written as `var(--color-x, #hex)`,
 * with the literal pinned to the token's declared value by `scripts/check-design-tokens.mjs`
 * (it fails `npm run lint` if the two drift apart). If the stylesheet loads, the token
 * wins; if it does not - a stale CSS chunk after a deploy is exactly the kind of failure
 * that lands people here - the fallback paints the same colours. The one job this page has
 * is to never itself become the reason the page is blank.
 *
 * Same palette as `app/error.tsx`, one level in: the desk, ink, and the accent eyebrow,
 * so a failure looks like the same product rather than a different, darker one.
 */
export default function GlobalError({
  error,
  reset,
}: {
  error: Error & { digest?: string };
  reset: () => void;
}) {
  useEffect(() => {
    console.error(error);
  }, [error]);

  return (
    <html lang="en">
      <body
        style={{
          margin: 0,
          minHeight: "100vh",
          display: "flex",
          flexDirection: "column",
          alignItems: "center",
          justifyContent: "center",
          padding: "4rem 1.5rem",
          textAlign: "center",
          backgroundColor: "var(--color-bg, #EAE3D3)",
          color: "var(--color-paper-on-desk, #211C14)",
          fontFamily:
            "var(--font-sans, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif)",
        }}
      >
        <div role="alert">
          <p
            style={{
              margin: 0,
              fontSize: "11px",
              fontWeight: 700,
              letterSpacing: "0.2em",
              textTransform: "uppercase",
              color: "var(--color-accent, #A8341E)",
            }}
          >
            Something went wrong
          </p>
          <h1
            style={{
              margin: "12px 0 0",
              fontSize: "28px",
              fontWeight: 600,
              fontFamily: "var(--font-serif, Georgia, 'Times New Roman', serif)",
              color: "var(--color-paper-on-desk, #211C14)",
            }}
          >
            Aegis hit a snag loading this page.
          </h1>
          <p
            style={{
              margin: "16px auto 0",
              maxWidth: "28rem",
              fontSize: "14px",
              color: "var(--color-muted-on-desk, #55492F)",
            }}
          >
            Nothing you did caused this. Try again - if it keeps happening, our team can look
            it up{error.digest ? " from the reference below" : ""}.
          </p>
          {error.digest && (
            <p
              style={{
                margin: "12px 0 0",
                fontSize: "11px",
                fontFamily: "var(--font-mono, ui-monospace, Menlo, Consolas, monospace)",
                color: "var(--color-muted-on-desk, #55492F)",
              }}
            >
              Reference: {error.digest}
            </p>
          )}
        </div>
        <button
          type="button"
          onClick={reset}
          style={{
            marginTop: "28px",
            padding: "10px 20px",
            borderRadius: "10px",
            border: "1.5px solid var(--color-ink, #211C14)",
            background: "var(--color-ink, #211C14)",
            color: "var(--color-surface, #FBF8F1)",
            fontSize: "13px",
            fontWeight: 700,
            cursor: "pointer",
            boxShadow: "3px 3px 0 var(--color-ink, #211C14)",
          }}
        >
          Try again
        </button>
      </body>
    </html>
  );
}
