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
    // A same-origin non-redirect response (404, in practice - no connection for this
    // domain) is followed normally by fetch; an actual redirect comes back opaque.
    if (response.type === "opaqueredirect" || response.status === 0) {
      return `${getApiUrl()}/api/auth/sso/start?domain=${encodeURIComponent(domain)}`;
    }
    return null;
  } catch {
    return null;
  }
}

interface DemoProfile {
  id: string;
  tier: "enterprise" | "team" | "pro" | "free" | "staff";
  roleName: string;
  roleBadge: string;
  email: string;
  pass: string;
  description: string;
  capabilities: string;
  tone: "accent" | "warn" | "success" | "neutral" | "info";
}

const DEMO_PROFILES: DemoProfile[] = [
  // Enterprise
  {
    id: "ent-owner",
    tier: "enterprise",
    roleName: "VP & Org Owner",
    roleBadge: "Owner",
    email: "owner-enterprise@aegis.local",
    pass: "password123456",
    description: "Acme Enterprise Corp",
    capabilities: "Full Admin · SSO · Audit Logs · Security",
    tone: "accent",
  },
  {
    id: "ent-admin",
    tier: "enterprise",
    roleName: "SecOps Admin",
    roleBadge: "Admin",
    email: "admin-enterprise@aegis.local",
    pass: "password123456",
    description: "Acme Enterprise Corp",
    capabilities: "Security · Policies · SCIM Tokens · Budgets",
    tone: "accent",
  },
  {
    id: "ent-member",
    tier: "enterprise",
    roleName: "AI Engineer",
    roleBadge: "Member",
    email: "member-enterprise@aegis.local",
    pass: "password123456",
    description: "Acme Enterprise Corp",
    capabilities: "API Keys · Inference Traffic · Read Metrics",
    tone: "accent",
  },
  {
    id: "ent-viewer",
    tier: "enterprise",
    roleName: "Compliance Auditor",
    roleBadge: "Viewer",
    email: "viewer-enterprise@aegis.local",
    pass: "password123456",
    description: "Acme Enterprise Corp",
    capabilities: "Read-Only · Audit Logs · Spend Reports",
    tone: "accent",
  },
  // Team
  {
    id: "team-owner",
    tier: "team",
    roleName: "Team Owner",
    roleBadge: "Owner",
    email: "owner-team@aegis.local",
    pass: "password123456",
    description: "Acme Team Org",
    capabilities: "Full Admin · Billing · Budgets · Member Invites",
    tone: "warn",
  },
  {
    id: "team-admin",
    tier: "team",
    roleName: "Team Admin",
    roleBadge: "Admin",
    email: "admin-team@aegis.local",
    pass: "password123456",
    description: "Acme Team Org",
    capabilities: "Policies · Budgets · Keys · Providers",
    tone: "warn",
  },
  {
    id: "team-member",
    tier: "team",
    roleName: "Team Engineer",
    roleBadge: "Member",
    email: "member-team@aegis.local",
    pass: "password123456",
    description: "Acme Team Org",
    capabilities: "API Keys · Model Access · Usage Logs",
    tone: "warn",
  },
  {
    id: "team-viewer",
    tier: "team",
    roleName: "Stakeholder",
    roleBadge: "Viewer",
    email: "viewer-team@aegis.local",
    pass: "password123456",
    description: "Acme Team Org",
    capabilities: "Read-Only Dashboard · Spend Analytics",
    tone: "warn",
  },
  // Pro
  {
    id: "pro-dev",
    tier: "pro",
    roleName: "Solo Pro Developer",
    roleBadge: "Owner",
    email: "dev-pro@aegis.local",
    pass: "password123456",
    description: "Developer Pro Space",
    capabilities: "BYOK · Policies · Advanced Compression",
    tone: "success",
  },
  // Free
  {
    id: "free-dev",
    tier: "free",
    roleName: "Solo Free Developer",
    roleBadge: "Owner",
    email: "dev-free@aegis.local",
    pass: "password123456",
    description: "Developer Free Space",
    capabilities: "Core Routing · Baseline Metrics",
    tone: "neutral",
  },
  // Staff
  {
    id: "staff-admin",
    tier: "staff",
    roleName: "Platform SuperAdmin",
    roleBadge: "Staff",
    email: "dev@aegis.local",
    pass: "aegis-development-password",
    description: "Aegis Internal Staff",
    capabilities: "Tenants · Platform Audit Trail · Metrics",
    tone: "info",
  },
];

const TIER_TABS = [
  { id: "enterprise" as const, label: "Enterprise", iconPath: "M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5" },
  { id: "team" as const, label: "Team", iconPath: "M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z" },
  { id: "pro" as const, label: "Pro", iconPath: "M13 10V3L4 14h7v7l9-11h-7z" },
  { id: "free" as const, label: "Free", iconPath: "M20 7l-8-4-8 4m16 0l-8 4m8-4v10l-8 4m0-10L4 7m8 4v10M4 7v10l8 4" },
  { id: "staff" as const, label: "Staff", iconPath: "M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" },
];

export default function LoginPage() {
  const router = useRouter();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [checkingSso, setCheckingSso] = useState(false);
  const [ssoUnavailable, setSsoUnavailable] = useState(false);
  const [activeTab, setActiveTab] = useState<"enterprise" | "team" | "pro" | "free" | "staff">("enterprise");
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [showDemoProfiles, setShowDemoProfiles] = useState(false);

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

  function handleSelectProfile(profile: DemoProfile, instantLogin = false) {
    setEmail(profile.email);
    setPassword(profile.pass);
    setSelectedProfileId(profile.id);
    setError(null);
    if (instantLogin) {
      void performLogin(profile.email, profile.pass);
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

  const currentTabProfiles = DEMO_PROFILES.filter((p) => p.tier === activeTab);

  return (
    <div className="space-y-6 max-w-lg mx-auto">
      {/* Primary Sign-in Card */}
      <Card className="p-7">
        <div className="flex items-center justify-between pb-3 border-b border-[var(--color-desk-line)] mb-5">
          <div>
            <h1 className="font-serif text-xl font-semibold tracking-tight text-[var(--color-ink)]">
              Sign in to Aegis
            </h1>
            <p className="mt-1 text-xs text-[var(--color-muted)] font-medium">
              Access your AI gateway organization and role workspace.
            </p>
          </div>
        </div>

        <form onSubmit={handleSubmit} className="space-y-4">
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
              No single sign-on is configured for that email domain - sign in with your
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
          {checkingSso ? "Checking…" : "Sign in with Single Sign-On (SSO)"}
        </button>

        <div className="mt-6 pt-5 border-t border-[var(--color-line)] text-center">
          <p className="text-xs text-[var(--color-muted)] font-medium">
            New to Aegis or setting up an organization?
          </p>
          <Link
            href="/signup?plan=enterprise"
            className="mt-2.5 inline-flex items-center justify-center gap-1.5 w-full rounded-xl bg-[var(--color-surface2)] px-4 py-2.5 text-xs font-bold text-[var(--color-ink)] border border-[var(--color-ink)] shadow-[2px_2px_0_var(--shadow-color)] hover:bg-[var(--color-accent)] hover:text-white transition-all"
          >
            <span>Create New Organization &amp; Choose Plan Tier</span>
            <span aria-hidden="true">&rarr;</span>
          </Link>
        </div>
      </Card>

      {/* Demo Profiles Toggle Header */}
      <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface)] p-3 text-center">
        <div className="flex items-center justify-between">
          <span className="text-xs font-mono text-[var(--color-muted)]">
            Sandbox &amp; Role Templates
          </span>
          <button
            type="button"
            onClick={() => setShowDemoProfiles(!showDemoProfiles)}
            className="text-xs font-bold text-[var(--color-accent)] hover:underline inline-flex items-center gap-1"
          >
            <span>{showDemoProfiles ? "Hide Demo Profiles" : "Show 1-Click Demo Profiles"}</span>
            <svg
              className={`w-3.5 h-3.5 transition-transform ${showDemoProfiles ? "rotate-180" : ""}`}
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
            >
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M19 9l-7 7-7-7" />
            </svg>
          </button>
        </div>

        {/* Collapsible 1-Click Role & Tier Demo Switcher */}
        {showDemoProfiles && (
          <div className="mt-4 pt-4 border-t border-[var(--color-desk-line)] text-left">
            <div className="flex items-center justify-between pb-2">
              <span className="text-[11px] font-mono text-[var(--color-muted)]">
                Click any profile to test specific RBAC permissions:
              </span>
              <span className="text-[9px] font-mono font-semibold px-2 py-0.5 rounded-full bg-[var(--color-surface2)] text-[var(--color-muted)] border border-[var(--color-line-dark)]">
                password123456
              </span>
            </div>

            {/* Tier Tabs */}
            <div className="mt-2 flex gap-1.5 overflow-x-auto pb-1">
              {TIER_TABS.map((tab) => {
                const isActive = activeTab === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setActiveTab(tab.id)}
                    className={`flex items-center gap-1.5 rounded-xl px-2.5 py-1 text-xs font-bold transition-all ${
                      isActive
                        ? "bg-[var(--color-surface2)] text-[var(--color-ink)] border-[1.5px] border-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)]"
                        : "text-[var(--color-muted)] hover:bg-[var(--color-surface2)] hover:text-[var(--color-ink)] border border-transparent"
                    }`}
                  >
                    <svg className="w-3.5 h-3.5 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d={tab.iconPath} />
                    </svg>
                    <span>{tab.label}</span>
                  </button>
                );
              })}
            </div>

            {/* Profiles Grid for Active Tier */}
            <div className="mt-3 grid gap-2 sm:grid-cols-2">
              {currentTabProfiles.map((p) => {
                const isSelected = selectedProfileId === p.id || email === p.email;
                return (
                  <div
                    key={p.id}
                    onClick={() => handleSelectProfile(p, false)}
                    className={`group relative flex flex-col justify-between rounded-xl border p-2.5 cursor-pointer transition-all ${
                      isSelected
                        ? "border-[var(--color-accent)] bg-[var(--color-surface2)] shadow-[2px_2px_0_var(--color-accent)]"
                        : "border-[var(--color-line-dark)] bg-[var(--color-surface)] hover:border-[var(--color-ink)] hover:bg-[var(--color-surface2)]"
                    }`}
                  >
                    <div>
                      <div className="flex items-center justify-between gap-1">
                        <span className="font-bold text-xs text-[var(--color-ink)] group-hover:text-[var(--color-accent)]">
                          {p.roleName}
                        </span>
                        <span
                          className={`font-mono text-[9px] font-bold px-1.5 py-0.5 rounded-full border ${
                            p.tone === "accent"
                              ? "bg-[var(--color-accent-bg)] text-[var(--color-accent)] border-[var(--color-accent)]"
                              : p.tone === "warn"
                                ? "bg-[var(--color-amber-bg)] text-[var(--color-amber)] border-[var(--color-amber)]"
                                : p.tone === "success"
                                  ? "bg-[var(--color-positive-bg)] text-[var(--color-positive)] border-[var(--color-positive)]"
                                  : p.tone === "info"
                                    ? "bg-[var(--color-ochre-bg)] text-[var(--color-ochre)] border-[var(--color-ochre)]"
                                    : "bg-[var(--color-surface2)] text-[var(--color-ink)] border-[var(--color-ink)]"
                          }`}
                        >
                          {p.roleBadge}
                        </span>
                      </div>
                      <div className="mt-1 text-[10px] font-mono text-[var(--color-muted-light)] truncate">
                        {p.email}
                      </div>
                      <div className="mt-1 text-[9px] text-[var(--color-muted)] font-medium leading-tight">
                        {p.capabilities}
                      </div>
                    </div>

                    <div className="mt-2 pt-2 border-t border-[var(--color-desk-line)] flex items-center justify-between">
                      <span className="text-[9px] font-bold text-[var(--color-muted)] truncate max-w-[120px]">
                        {p.description}
                      </span>
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          handleSelectProfile(p, true);
                        }}
                        className="inline-flex items-center gap-1 rounded-md bg-[var(--color-surface)] px-2 py-0.5 text-[9px] font-bold text-[var(--color-ink)] border border-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)] hover:bg-[var(--color-accent)] hover:text-white transition-colors"
                      >
                        <span>Sign in</span>
                        <svg className="w-2.5 h-2.5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M14 5l7 7m0 0l-7 7m7-7H3" />
                        </svg>
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
