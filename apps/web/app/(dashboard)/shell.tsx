"use client";

import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  type Organization,
  type PlanFeature,
  type User,
} from "@/lib/api";
import { AegisLogo } from "@/components/ui";
import { AuthProvider, canManageKeysForRole, canWriteForRole } from "@/lib/auth-context";
import { describeLoadFailure } from "@/lib/load-failure";
import { OnboardingTour } from "@/components/onboarding-tour";

interface NavItem {
  href: string;
  label: string;
  icon: string;
  /** Omitted for a page every plan includes (Free through Enterprise). Present names the
   *  `PlanFeature` that must be included, per `GET /api/billing/plan` - the mapping lives
   *  once on the gateway (`billing::features`), never duplicated here. */
  feature?: PlanFeature;
  /** Staff only - `users.is_admin`, unrelated to plan. Every `/api/admin/*` call 404s for
   *  anyone else regardless of what this hides, so this is UX, not the real gate. */
  adminOnly?: boolean;
  /** Org owner/admin only - hidden for plain members and viewers. */
  orgAdminOnly?: boolean;
}

/**
 * Grouped so the sidebar reads as three jobs rather than one flat list of ten links:
 * what happened (analyse), what it may do (control), and who we are (account).
 */
const NAV: { section: string; items: NavItem[] }[] = [
  {
    section: "Analyse",
    items: [
      { href: "/dashboard", label: "Overview", icon: "M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6" },
      { href: "/savings", label: "Savings & ROI", icon: "M12 8c-1.657 0-3 .895-3 2s1.343 2 3 2 3 .895 3 2-1.343 2-3 2m0-8c1.11 0 2.08.402 2.599 1M12 8V7m0 1v8m0 0v1m0-1c-1.11 0-2.08-.402-2.599-1M21 12a9 9 0 11-18 0 9 9 0 0118 0z", feature: "savings" },
      { href: "/usage", label: "Usage & Tokens", icon: "M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z" },
      { href: "/analytics", label: "Analytics", icon: "M7 12l3-3 3 3 4-4M8 21l4-4 4 4M3 4h18M4 4h16v12a1 1 0 01-1 1H5a1 1 0 01-1-1V4z" },
      { href: "/requests", label: "Request Logs", icon: "M4 6h16M4 10h16M4 14h16M4 18h16" },
      { href: "/audit", label: "Audit Logs", icon: "M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z", feature: "enterprise", orgAdminOnly: true },
    ],
  },
  {
    section: "Control",
    items: [
      { href: "/keys", label: "API Keys", icon: "M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z" },
      { href: "/providers", label: "Providers", icon: "M19 11H5m14 0a2 2 0 012 2v6a2 2 0 01-2 2H5a2 2 0 01-2-2v-6a2 2 0 012-2m14 0V9a2 2 0 00-2-2M5 11V9a2 2 0 012-2m0 0V5a2 2 0 012-2h6a2 2 0 012 2v2M7 7h10", feature: "byok" },
      { href: "/models", label: "Models", icon: "M4 7v10c0 2 1 3 3 3h10c2 0 3-1 3-3V7c0-2-1-3-3-3H7C5 4 4 5 4 7zM4 10h16M10 4v16" },
      { href: "/policies", label: "Policies", icon: "M9 12l2 2 4-4M7.835 4.697a3.42 3.42 0 001.946-.806 3.42 3.42 0 014.438 0 3.42 3.42 0 001.946.806 3.42 3.42 0 013.138 3.138 3.42 3.42 0 00.806 1.946 3.42 3.42 0 010 4.438 3.42 3.42 0 00-.806 1.946 3.42 3.42 0 01-3.138 3.138 3.42 3.42 0 00-1.946.806 3.42 3.42 0 01-4.438 0 3.42 3.42 0 00-1.946-.806 3.42 3.42 0 01-3.138-3.138 3.42 3.42 0 00-.806-1.946 3.42 3.42 0 010-4.438 3.42 3.42 0 00.806-1.946 3.42 3.42 0 013.138-3.138z", feature: "policies" },
      { href: "/budgets", label: "Budgets", icon: "M3 6a2 2 0 012-2h14a2 2 0 012 2v2H3V6zm0 4h18v8a2 2 0 01-2 2H5a2 2 0 01-2-2v-8zm12 4h3", feature: "budgets" },
      { href: "/security", label: "Security & Compliance", icon: "M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v2h8z", feature: "enterprise" },
    ],
  },
  {
    section: "Account",
    items: [
      { href: "/team", label: "Projects & People", icon: "M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z", feature: "team_management" },
      { href: "/billing", label: "Billing", icon: "M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z" },
      { href: "/settings", label: "Settings", icon: "M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z" },
    ],
  },
  {
    section: "Admin",
    items: [
      { href: "/admin/orgs", label: "Tenants", icon: "M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5", adminOnly: true },
      { href: "/admin/audit", label: "Audit Trail", icon: "M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z", adminOnly: true },
      { href: "/admin/metrics", label: "System", icon: "M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z", adminOnly: true },
    ],
  },
];

export default function DashboardShell({
  children,
}: {
  children: React.ReactNode;
}) {
  const router = useRouter();
  const pathname = usePathname();
  const [org, setOrg] = useState<Organization | null>(null);
  const [user, setUser] = useState<User | null>(null);
  const [role, setRole] = useState<string | null>(null);
  const [isAdmin, setIsAdmin] = useState(false);
  const [planFeatures, setPlanFeatures] = useState<Partial<Record<PlanFeature, boolean>>>({});
  const [state, setState] = useState<"loading" | "ready" | "error">("loading");
  const [message, setMessage] = useState<string | null>(null);
  const [showTour, setShowTour] = useState(false);
  // Bumped by "Try again" on the error card: re-asks for the session without a reload.
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let cancelled = false;

    // Both requests need a session, and the nav must not flash gated items before
    // billingPlan() resolves - so both are awaited before the shell ever renders, same as
    // me() alone did before this plan-gating existed.
    Promise.all([api.me(), api.billingPlan().catch(() => null)])
      .then(([response, plan]) => {
        if (cancelled) return;
        setOrg(response.organization);
        setUser(response.user);
        setRole(response.role);
        setIsAdmin(response.is_admin);
        setPlanFeatures(plan?.features ?? {});
        setState("ready");

        // The tour walks through Team/Enterprise features, so it follows the plan those
        // features are evaluated at (a self-hosted plan floor included), not the billed one.
        const featurePlan = plan?.effective_plan ?? plan?.plan;
        const isTeamOrEnterprise = featurePlan === "team" || featurePlan === "enterprise";
        const isOwnerOrAdmin = response.role === "owner" || response.role === "admin";
        if (isTeamOrEnterprise && isOwnerOrAdmin && !response.user?.onboarding_completed_at) {
          setShowTour(true);
        }
      })
      .catch((caught: unknown) => {
        if (cancelled) return;
        if (caught instanceof ApiError && caught.isUnauthorized) {
          router.replace("/login");
          return;
        }
        setMessage(describeLoadFailure(caught, "Your session could not be checked.").message);
        setState("error");
      });

    return () => {
      cancelled = true;
    };
  }, [router, attempt]);

  const isOrgAdmin = role === "owner" || role === "admin";
  const visibleNav = NAV.map((group) => ({
    ...group,
    items: group.items.filter(
      (item) =>
        (!item.feature || planFeatures[item.feature]) &&
        (!item.adminOnly || isAdmin) &&
        (!item.orgAdminOnly || isOrgAdmin),
    ),
  })).filter((group) => group.items.length > 0);
  const visibleFlatNav = visibleNav.flatMap((group) => group.items);

  async function handleTourFinished() {
    setShowTour(false);
    try {
      await api.completeOnboarding();
    } catch {
      // Best-effort: the tour still closes for this session even if the write fails: a
      // failed "mark seen" call must not trap someone behind a walkthrough they already
      // finished.
    }
  }

  async function handleSignOut() {
    try {
      await api.logout();
    } finally {
      router.push("/login");
    }
  }

  if (state === "loading") {
    return (
      <div className="flex min-h-screen items-center justify-center bg-[var(--color-bg)]">
        <div
          role="status"
          aria-live="polite"
          className="flex items-center gap-2 text-xs font-bold text-[var(--color-paper-on-desk)]"
        >
          <span
            aria-hidden="true"
            className="flex h-2 w-2 rounded-full bg-[var(--color-accent)] motion-safe:animate-pulse"
          />
          Loading your dashboard…
        </div>
      </div>
    );
  }

  // Nothing below can render without the session, so this is the whole page. It used to
  // print "API Connection Notice" and a `cargo run` command to every customer whenever the
  // gateway was down - a developer hint on the production dashboard. The command is now a
  // development-only aside; everyone gets a plain sentence and a retry that re-asks
  // without reloading the page.
  if (state === "error") {
    return (
      <main className="flex min-h-screen items-center justify-center bg-[var(--color-bg)] px-4">
        <div
          role="alert"
          className="w-full max-w-md rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-6 shadow-[4px_4px_0_var(--shadow-color)]"
        >
          <div className="mb-2 flex items-center gap-2">
            <AegisLogo className="h-5 w-5 shrink-0 text-[var(--color-accent)]" />
            <h1 className="font-serif text-base font-semibold text-[var(--color-ink)]">
              Your dashboard didn&rsquo;t load
            </h1>
          </div>
          <p className="text-xs font-medium leading-relaxed text-[var(--color-muted)]">{message}</p>
          {process.env.NODE_ENV === "development" && (
            <p className="mt-3 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px] text-[var(--color-ink)]">
              Local development: start the gateway with cd apps/gateway &amp;&amp; cargo run
            </p>
          )}
          <div className="mt-4 flex flex-wrap justify-end gap-2">
            <Link
              href="/login"
              className="inline-flex items-center justify-center rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-4 py-2 text-xs font-bold text-[var(--color-ink)] hover:bg-[var(--color-surface2)]"
            >
              Sign in again
            </Link>
            <button
              type="button"
              onClick={() => {
                setState("loading");
                setAttempt((n) => n + 1);
              }}
              className="inline-flex items-center justify-center rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-ink)] px-4 py-2 text-xs font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)]"
            >
              Try again
            </button>
          </div>
        </div>
      </main>
    );
  }

  return (
    <AuthProvider
      value={{
        user,
        organization: org,
        role,
        isAdmin,
        canWrite: canWriteForRole(role),
        canManageKeys: canManageKeysForRole(role),
        planFeatures,
      }}
    >
    <div className="flex min-h-screen bg-[var(--color-bg)] text-[var(--color-paper-on-desk)]">
      {/* Sidebar - a raised desk panel; the active page is a paper tab set into it */}
      <aside className="hidden w-60 shrink-0 border-r border-[var(--color-desk-line)] bg-[var(--color-desk-raised)] md:block">
        <div className="sticky top-0 flex h-screen flex-col p-4">
          <Link href="/dashboard" className="flex items-center gap-2.5 px-2 py-2 group">
            <div className="flex h-8 w-8 items-center justify-center rounded-xl bg-[var(--color-surface2)] border-[1.5px] border-[var(--color-ink)] text-[var(--color-ink)]">
              <AegisLogo className="w-5 h-5 text-[var(--color-accent)]" />
            </div>
            <span className="font-serif text-sm font-semibold tracking-tight text-[var(--color-paper-on-desk)]">
              Aegis Dashboard
            </span>
          </Link>

          <nav className="mt-6 flex-1 space-y-5 overflow-y-auto" aria-label="Dashboard">
            {visibleNav.map((group) => (
              <div key={group.section}>
                <div className="px-3 pb-1.5 font-mono text-[10px] font-bold uppercase tracking-[0.18em] text-[var(--color-faint-on-desk)]">
                  {group.section}
                </div>
                <div className="space-y-0.5">
                  {group.items.map((item) => {
                    const active = pathname === item.href;
                    return (
                      <Link
                        key={item.href}
                        href={item.href}
                        aria-current={active ? "page" : undefined}
                        className={`flex items-center gap-2.5 rounded-xl px-3 py-2 text-xs font-bold transition-all ${
                          active
                            ? "bg-[var(--color-surface)] text-[var(--color-ink)] border-[1.5px] border-[var(--color-ink)] shadow-[2px_2px_0_var(--color-desk-line)]"
                            : "text-[var(--color-muted-on-desk)] hover:bg-[var(--color-bg)] hover:text-[var(--color-paper-on-desk)]"
                        }`}
                      >
                        <svg className="w-4 h-4 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d={item.icon} />
                        </svg>
                        <span>{item.label}</span>
                      </Link>
                    );
                  })}
                </div>
              </div>
            ))}
          </nav>

          <div className="border-t border-[var(--color-desk-line)] pt-3">
            {org && (
              <div className="rounded-xl bg-[var(--color-surface)] p-2.5 mb-2 border-[1.5px] border-[var(--color-ink)] shadow-[2px_2px_0_var(--shadow-color)]">
                <div className="flex items-center justify-between gap-1.5">
                  <div className="truncate text-xs font-bold text-[var(--color-ink)]" title={org.name}>
                    {org.name}
                  </div>
                  <span
                    className={`shrink-0 font-mono text-[9px] font-bold uppercase tracking-wider px-2 py-0.5 rounded-full border ${
                      org.plan === "enterprise"
                        ? "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)]"
                        : org.plan === "team"
                          ? "bg-[var(--color-amber-bg)] text-[var(--color-amber)] border-[var(--color-amber)]"
                          : org.plan === "pro"
                            ? "bg-[var(--color-positive-bg)] text-[var(--color-positive)] border-[var(--color-positive)]"
                            : "bg-[var(--color-surface2)] text-[var(--color-ink)] border-[var(--color-ink)]"
                    }`}
                  >
                    {org.plan}
                  </span>
                </div>

                {user && (
                  <div className="mt-2 border-t border-[var(--color-desk-line)] pt-2 space-y-1">
                    <div className="flex items-center gap-1.5">
                      <svg className="w-3.5 h-3.5 shrink-0 text-[var(--color-muted-light)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                        <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M16 7a4 4 0 11-8 0 4 4 0 018 0zM12 14a7 7 0 00-7 7h14a7 7 0 00-7-7z" />
                      </svg>
                      <div className="truncate text-[11px] font-bold text-[var(--color-ink)]" title={user.name ?? user.email}>
                        {user.name ?? user.email}
                      </div>
                    </div>

                    <div className="flex items-center justify-between gap-1 pt-0.5">
                      <span className="font-mono text-[9px] font-bold uppercase tracking-wide px-1.5 py-0.5 rounded bg-[var(--color-surface2)] text-[var(--color-ink)] border border-[var(--color-line-dark)]">
                        {isAdmin ? "Staff" : role ?? "Member"}
                      </span>
                      <span className="truncate text-[9px] font-medium text-[var(--color-muted)]">
                        {isAdmin
                          ? "SuperAdmin"
                          : role === "owner"
                            ? "Full Admin"
                            : role === "admin"
                              ? "Org & Policies"
                              : role === "member"
                                ? "Key & Inference"
                                : "Read-Only"}
                      </span>
                    </div>
                  </div>
                )}
              </div>
            )}
            <button
              type="button"
              onClick={handleSignOut}
              className="w-full rounded-xl px-2.5 py-1.5 text-left text-xs font-bold text-[var(--color-muted-on-desk)] transition-colors hover:bg-[var(--color-bg)] hover:text-[var(--color-paper-on-desk)]"
            >
              Sign out
            </button>
          </div>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="min-w-0 flex-1">
        {/* Mobile Header Nav */}
        <nav
          className="flex gap-1 overflow-x-auto border-b border-[var(--color-desk-line)] bg-[var(--color-desk-raised)] px-4 py-2.5 md:hidden"
          aria-label="Dashboard"
        >
          {visibleFlatNav.map((item) => (
            <Link
              key={item.href}
              href={item.href}
              aria-current={pathname === item.href ? "page" : undefined}
              className={`whitespace-nowrap rounded-xl px-3 py-1.5 text-xs font-bold ${
                pathname === item.href
                  ? "bg-[var(--color-surface)] text-[var(--color-ink)] border-[1.5px] border-[var(--color-ink)]"
                  : "text-[var(--color-muted-on-desk)] hover:bg-[var(--color-bg)] hover:text-[var(--color-paper-on-desk)]"
              }`}
            >
              {item.label}
            </Link>
          ))}
        </nav>

        <main className="px-4 py-8 sm:px-8">
          <div className="mx-auto max-w-5xl">{children}</div>
        </main>
      </div>
    </div>
    {showTour && <OnboardingTour onFinish={handleTourFinished} />}
    </AuthProvider>
  );
}
