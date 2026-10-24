"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { useState } from "react";
import { api, ApiError, getApiUrl } from "@/lib/api";
import { Button, Card, ErrorState, Field } from "@/components/ui";

/**
 * Detect whether `email`'s domain has an active SSO connection, without ever completing
 * a login attempt or exposing anything a plain unauthenticated GET to `sso_start`
 * wouldn't already reveal (whether *some* org owns this domain - the same domain-based
 * discovery every real "sign in with SSO" flow depends on).
 */
async function domainHasSso(email: string): Promise<string | null> {
  const domain = email.split("@")[1]?.trim().toLowerCase();
  if (!domain) return null;
  try {
    const response = await fetch(
      `${getApiUrl()}/api/auth/sso/start?domain=${encodeURIComponent(domain)}`,
      { redirect: "manual" },
    );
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

  async function performLogin(loginEmail: string, loginPass: string) {
    setError(null);
    setSubmitting(true);
    try {
      await api.login(loginEmail, loginPass);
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

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    await performLogin(email, password);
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
    <div className="max-w-md mx-auto">
      <Card className="p-7">
        <div className="pb-3 border-b border-[var(--color-desk-line)] mb-5">
          <h1 className="font-serif text-xl font-semibold tracking-tight text-[var(--color-ink)]">
            Sign in to Aegis
          </h1>
          <p className="mt-1 text-xs text-[var(--color-muted)] font-medium">
            Access your AI gateway organization and role workspace.
          </p>
        </div>

        <form onSubmit={handleSubmit} className="space-y-4">
          <Field
            label="Work Email"
            id="email"
            type="email"
            value={email}
            onChange={(val) => {
              setEmail(val);
              setSsoUnavailable(false);
            }}
            autoComplete="email"
            placeholder="you@company.com"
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
            <div className="rounded-[var(--radius)] border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 text-xs text-[var(--color-muted)]">
              No SSO connection configured for this email domain. Sign in with
              your password above, or ask your administrator to connect your
              identity provider in{" "}
              <span className="font-mono text-[11px] text-[var(--color-ink)]">
                Organization Settings
              </span>
              .
            </div>
          )}

          <Button type="submit" disabled={submitting} className="w-full mt-2">
            {submitting ? "Signing in…" : "Sign in"}
          </Button>
        </form>

        <div className="my-5 flex items-center gap-3">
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
          className="w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-4 py-2.5 text-xs font-bold text-[var(--color-ink)] transition-colors hover:border-[var(--color-accent)] disabled:opacity-60"
        >
          {checkingSso ? "Checking…" : "Sign in with Single Sign-On (SSO)"}
        </button>

        <div className="mt-6 pt-5 border-t border-[var(--color-line)] text-center">
          <p className="text-xs text-[var(--color-muted)] font-medium">
            New to Aegis or setting up an organization?
          </p>
          <Link
            href="/signup?plan=enterprise"
            className="mt-2.5 inline-flex items-center justify-center gap-1.5 w-full rounded-xl bg-[var(--color-surface2)] px-4 py-2.5 text-xs font-bold text-[var(--color-ink)] border border-[var(--color-ink)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent)] hover:text-[var(--color-surface)] transition-all"
          >
            <span>Create New Organization &amp; Choose Plan Tier</span>
            <span aria-hidden="true">&rarr;</span>
          </Link>
        </div>
      </Card>
    </div>
  );
}
