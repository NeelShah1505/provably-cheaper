"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { useState } from "react";
import { api, ApiError, getApiUrl } from "@/lib/api";
import { Button, Card, ErrorState, Field } from "@/components/ui";

/**
 * Detect whether `email`'s domain has an active SSO connection, without ever completing
 * a login attempt or exposing anything a plain unauthenticated GET to `sso_start`
 * wouldn't already reveal (whether *some* org owns this domain — the same domain-based
 * discovery every real "sign in with SSO" flow depends on).
 *
 * `redirect: "manual"` is what makes this a check rather than a navigation: the fetch
 * intercepts the 302 `sso_start` would issue instead of following it, so the browser
 * never leaves this page just to find out a domain isn't configured.
 */
async function domainHasSso(email: string): Promise<string | null> {
  const domain = email.split("@")[1]?.trim().toLowerCase();
  if (!domain) return null;
  try {
    const response = await fetch(
      `${getApiUrl()}/api/auth/sso/start?domain=${encodeURIComponent(domain)}`,
      { redirect: "manual" },
    );
    // A same-origin non-redirect response (404, in practice — no connection for this
    // domain) is followed normally by fetch; an actual redirect comes back opaque.
    if (response.type === "opaqueredirect" || response.status === 0) {
      return `${getApiUrl()}/api/auth/sso/start?domain=${encodeURIComponent(domain)}`;
    }
    return null;
  } catch {
    return null;
  }
}

export default function LoginPage() {
  const router = useRouter();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [checkingSso, setCheckingSso] = useState(false);
  const [ssoUnavailable, setSsoUnavailable] = useState(false);

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    setError(null);
    setSubmitting(true);

    try {
      await api.login(email, password);
      router.push("/dashboard");
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? caught.message
          : "Could not reach the server. Check your connection and try again.",
      );
      setSubmitting(false);
    }
  }

  async function handleSso() {
    setError(null);
    setSsoUnavailable(false);
    if (!email.includes("@")) {
      setError("Enter your work email above first, so we know where to send you.");
      return;
    }
    setCheckingSso(true);
    const redirectUrl = await domainHasSso(email);
    setCheckingSso(false);
    if (redirectUrl) {
      window.location.href = redirectUrl;
    } else {
      setSsoUnavailable(true);
    }
  }

  return (
    <Card className="p-7">
      <h1 className="font-serif text-xl font-semibold tracking-tight text-[var(--color-ink)]">Sign in</h1>
      <p className="mt-1 text-xs text-[var(--color-muted)] font-medium">
        Welcome back to your Aegis dashboard.
      </p>

      <form onSubmit={handleSubmit} className="mt-6 space-y-4">
        <Field
          label="Work Email"
          id="email"
          type="email"
          value={email}
          onChange={setEmail}
          autoComplete="email"
          placeholder="name@company.com"
          required
        />
        <Field
          label="Password"
          id="password"
          type="password"
          value={password}
          onChange={setPassword}
          autoComplete="current-password"
          required
        />

        {error && <ErrorState message={error} />}
        {ssoUnavailable && (
          <p className="text-xs font-medium text-[var(--color-muted)]">
            No single sign-on is configured for that email domain — sign in with your
            password instead, or ask your Aegis admin to set it up under Security &amp;
            Compliance.
          </p>
        )}

        <Button type="submit" disabled={submitting} className="w-full mt-2">
          {submitting ? "Signing in…" : "Sign in to Dashboard"}
        </Button>
      </form>

      <div className="mt-4 flex items-center gap-3">
        <div className="h-px flex-1 bg-[var(--color-line)]" />
        <span className="text-[11px] font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
          or
        </span>
        <div className="h-px flex-1 bg-[var(--color-line)]" />
      </div>

      <button
        type="button"
        onClick={handleSso}
        disabled={checkingSso}
        className="mt-4 w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-4 py-2.5 text-sm font-bold text-[var(--color-ink)] transition-colors hover:border-[var(--color-accent)] disabled:opacity-60"
      >
        {checkingSso ? "Checking…" : "Sign in with single sign-on"}
      </button>
      <p className="mt-2 text-center text-[11px] text-[var(--color-muted-light)]">
        For Enterprise organisations with SSO configured.
      </p>

      <p className="mt-6 text-center text-xs text-[var(--color-muted)] font-medium">
        Don&apos;t have an account?{" "}
        <Link href="/signup" className="font-bold text-[var(--color-ink)] underline hover:text-[var(--color-accent)]">
          Create free account
        </Link>
      </p>
    </Card>
  );
}
