"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { useState, type ReactNode } from "react";
import { copyToClipboard } from "@/lib/clipboard";
import type { LoadFailure } from "@/lib/load-failure";

// ---------------------------------------------------------------------------
// Aegis Bespoke Sentinel Prism Logo
// Handcrafted editorial vector emblem: dual-faceted architectural shield,
// interlocking routing prism keystone, and precision gold/terracotta core.
// ---------------------------------------------------------------------------

export function AegisLogo({
  className = "w-6 h-6",
}: {
  className?: string;
}) {
  return (
    <svg
      viewBox="0 0 32 32"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      className={className}
      aria-hidden="true"
    >
      <defs>
        {/* Editorial Linear Gradients tailored to the Aegis Deskwork Palette */}
        <linearGradient
          id="aegis-facet-left"
          x1="6"
          y1="5"
          x2="16"
          y2="28"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0%" stopColor="var(--color-accent)" />
          <stop offset="100%" stopColor="var(--color-accent-dark)" />
        </linearGradient>
        <linearGradient
          id="aegis-facet-right"
          x1="26"
          y1="5"
          x2="16"
          y2="28"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0%" stopColor="var(--color-ink)" />
          <stop offset="100%" stopColor="var(--color-muted)" />
        </linearGradient>
        <linearGradient
          id="aegis-core-glow"
          x1="16"
          y1="8"
          x2="16"
          y2="24"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0%" stopColor="var(--color-ochre)" />
          <stop offset="100%" stopColor="var(--color-accent)" />
        </linearGradient>
      </defs>

      {/* Outer Faceted Shield Frame */}
      <path
        d="M16 2.5L5 6.5V14C5 21.2 9.7 27.8 16 30C22.3 27.8 27 21.2 27 14V6.5L16 2.5Z"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />

      {/* Left Facet Wing - Architectural Terracotta Plane */}
      <path
        d="M16 4.8L7.2 8.2V13.8C7.2 19.6 10.9 24.8 16 26.8V16L16 4.8Z"
        fill="url(#aegis-facet-left)"
        fillOpacity="0.88"
      />

      {/* Right Facet Wing - Architectural Ink/Ochre Plane */}
      <path
        d="M16 4.8L24.8 8.2V13.8C24.8 19.6 21.1 24.8 16 26.8V16L16 4.8Z"
        fill="url(#aegis-facet-right)"
        fillOpacity="0.82"
      />

      {/* The Central Geometric Nexus Prism (The Routing Diamond) */}
      <path
        d="M16 8.5L20.8 14.8L16 23.2L11.2 14.8L16 8.5Z"
        fill="var(--color-surface)"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinejoin="round"
      />

      {/* The Core Intelligent Pulse Spark (The Sentinel Nexus) */}
      <path
        d="M16 11.2L18.8 15L16 19.8L13.2 15L16 11.2Z"
        fill="url(#aegis-core-glow)"
      />

      {/* Center Keystone Focus */}
      <circle cx="16" cy="15" r="1.25" fill="var(--color-surface)" />
    </svg>
  );
}

// ---------------------------------------------------------------------------
// Layout & Panels
// ---------------------------------------------------------------------------

export function Card({
  children,
  className = "",
  variant = "default",
}: {
  children: ReactNode;
  className?: string;
  variant?: "default" | "warm" | "subtle";
}) {
  const variantClass =
    variant === "warm"
      ? "bg-[var(--color-surface2)] border-[var(--color-ink)] text-[var(--color-ink)]"
      : variant === "subtle"
        ? "bg-[var(--color-desk-raised)] border-[var(--color-desk-line)] text-[var(--color-paper-on-desk)]"
        : "bg-[var(--color-surface)] border-[var(--color-ink)] text-[var(--color-ink)]";

  return (
    <div
      className={`rounded-2xl border-[1.5px] ${variantClass} shadow-[3px_3px_0_var(--shadow-color)] transition-transform duration-150 hover:-translate-x-px hover:-translate-y-px ${className}`}
    >
      {children}
    </div>
  );
}

/**
 * The page title, and the page's only `<h1>`: screen-reader users jump between pages by
 * heading, and the live dashboard (2026-10-25) had no `<h1>` on any page because this was
 * an `<h2>`. Render it exactly once per page, in every state (loading, failed, gated) -
 * a page that is still loading is still that page. Sections inside a page use `h2` (and
 * a card's own sub-sections `h3`), with the visual size set by class: jumping straight
 * from `h1` to `h3` skips a level (axe heading-order), and screen-reader users who move
 * by level miss every section.
 *
 * Always used bare, directly on the dashboard's desk - never inside a paper card. Its
 * text colors are therefore the `*-on-desk` trio, not `--color-ink`. If this ever gets
 * used inside a `Card`, it will need a `variant` prop instead.
 */
export function SectionHeader({
  title,
  description,
  action,
  eyebrow,
}: {
  title: string;
  description?: string;
  action?: ReactNode;
  eyebrow?: string;
}) {
  return (
    <div className="flex flex-col sm:flex-row sm:items-start justify-between gap-4 mb-6">
      <div>
        {eyebrow && (
          <div className="font-mono text-[11px] uppercase tracking-[0.2em] font-bold text-[var(--color-muted-on-desk)] mb-1">
            {eyebrow}
          </div>
        )}
        <h1 className="font-serif text-2xl sm:text-3xl font-semibold tracking-tight text-[var(--color-paper-on-desk)]">
          {title}
        </h1>
        {description && (
          <p className="mt-1 text-sm text-[var(--color-muted-on-desk)] max-w-2xl font-medium leading-relaxed font-sans">
            {description}
          </p>
        )}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  );
}

/**
 * The project switcher used on every page that reports "per project" - Requests,
 * Analytics, Usage & Tokens. One implementation so picking a project reads and behaves
 * identically everywhere, and so the shift from a plain `<select>` doesn't have to be
 * made three times.
 *
 * "All projects" is always the first, unmissable option - organisation-wide is the
 * default view - followed by each project as its own pill. A horizontally scrolling row
 * of real buttons rather than a `<select multiple>`-style dropdown: every project is
 * visible at a glance instead of hidden behind a click, which is the whole point of
 * making projects the primary axis rather than a filter bolted onto an org-wide table.
 */
export function ProjectTabs({
  teams,
  value,
  onChange,
  allLabel = "All projects",
}: {
  teams: { id: string; name: string }[];
  value: string;
  onChange: (teamId: string) => void;
  allLabel?: string;
}) {
  if (teams.length === 0) return null;

  const tabs = [{ id: "", name: allLabel }, ...teams];

  return (
    <div
      role="tablist"
      aria-label="Project"
      className="flex flex-wrap gap-1.5 sm:flex-nowrap sm:overflow-x-auto sm:pb-1"
    >
      {tabs.map((tab) => {
        const active = tab.id === value;
        return (
          <button
            key={tab.id || "all"}
            type="button"
            role="tab"
            aria-selected={active}
            onClick={() => onChange(tab.id)}
            className={`shrink-0 whitespace-nowrap rounded-full border-[1.5px] px-3.5 py-1.5 text-xs font-bold transition-all ${
              active
                ? "border-[var(--color-ink)] bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)]"
                : "border-[var(--color-line)] bg-[var(--color-surface)] text-[var(--color-muted)] hover:border-[var(--color-accent)] hover:text-[var(--color-ink)]"
            }`}
          >
            {tab.name}
          </button>
        );
      })}
    </div>
  );
}

/**
 * The three-lever savings proportion bar - first built for the Savings page, reused
 * wherever a savings breakdown appears (Analytics) so the same figures render the same
 * way rather than growing a second implementation. Compression and caching are each
 * priced directly; routing absorbs whatever of the total those two don't explain, so the
 * three segments always sum to `total` exactly.
 */
export function SavingsBreakdownBar({
  breakdown,
  total,
}: {
  breakdown: { routing: number; compression: number; cache: number };
  total: number;
}) {
  const denominator = total || 1;
  const segments = [
    { label: "Routing", mc: breakdown.routing, color: "var(--color-accent)" },
    { label: "Compression", mc: breakdown.compression, color: "var(--color-ochre)" },
    { label: "Caching", mc: breakdown.cache, color: "var(--color-positive)" },
  ];
  return (
    <div>
      <div className="flex h-2.5 w-full overflow-hidden rounded-full border border-[var(--color-ink)]">
        {segments.map((segment) => (
          <div
            key={segment.label}
            style={{
              width: `${Math.max(0, (segment.mc / denominator) * 100)}%`,
              backgroundColor: segment.color,
            }}
            title={`${segment.label}: ${((segment.mc / denominator) * 100).toFixed(1)}%`}
          />
        ))}
      </div>
      <div className="mt-2 flex flex-wrap gap-x-5 gap-y-1">
        {segments.map((segment) => (
          <span
            key={segment.label}
            className="flex items-center gap-1.5 text-[11px] font-medium text-[var(--color-muted)]"
          >
            <span className="h-2 w-2 rounded-full" style={{ backgroundColor: segment.color }} />
            {segment.label} - {((segment.mc / denominator) * 100).toFixed(1)}%
          </span>
        ))}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Data Display
// ---------------------------------------------------------------------------

export function Stat({
  label,
  value,
  sublabel,
  accent = false,
  trend,
}: {
  label: string;
  value: string;
  sublabel?: string;
  accent?: boolean;
  trend?: string;
}) {
  return (
    <div className="rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)] relative overflow-hidden">
      <div className="flex items-center justify-between">
        <div className="eyebrow-accent">{label}</div>
        {trend && (
          <span className="inline-flex items-center gap-1 text-[11px] font-mono font-bold text-[var(--color-ink)] bg-[var(--color-surface2)] px-2 py-0.5 rounded-full border border-[var(--color-ink)]">
            {trend}
          </span>
        )}
      </div>
      <div
        className={`tabular mt-2 text-2xl sm:text-3xl font-semibold tracking-tight font-serif ${
          accent ? "text-[var(--color-accent)]" : "text-[var(--color-ink)]"
        }`}
      >
        {value}
      </div>
      {sublabel && (
        <div className="mt-1 text-xs text-[var(--color-muted-light)] font-medium">{sublabel}</div>
      )}
    </div>
  );
}

export type BadgeTone =
  | "neutral"
  | "accent"
  | "warm"
  | "warn"
  | "danger"
  | "success"
  | "info";

const BADGE_TONES: Record<BadgeTone, string> = {
  neutral: "bg-[var(--color-surface2)] text-[var(--color-ink)] border-[var(--color-ink)] font-semibold",
  accent: "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent-dark)] font-bold",
  warm: "bg-[var(--color-surface2)] text-[var(--color-ink)] border-[var(--color-ink)] font-semibold",
  warn: "bg-[var(--color-amber-bg)] text-[var(--color-amber)] border-[var(--color-amber)] font-bold",
  danger: "bg-[var(--color-accent-bg)] text-[var(--color-accent)] border-[var(--color-accent)] font-bold",
  success: "bg-[var(--color-positive-bg)] text-[var(--color-positive)] border-[var(--color-positive)] font-bold",
  // ochre-dark, not ochre: the fill colour reads at 3.7:1 as text (lib/contrast.mjs).
  info: "bg-[var(--color-ochre-bg)] text-[var(--color-ochre-dark)] border-[var(--color-ochre-dark)] font-bold",
};

export function Badge({
  children,
  tone = "neutral",
  size = "md",
  className = "",
}: {
  children: ReactNode;
  tone?: BadgeTone;
  size?: "sm" | "md";
  className?: string;
}) {
  const sizeClasses = size === "sm" ? "px-2 py-0.5 text-[10px]" : "px-3 py-1 text-xs";
  return (
    <span
      className={`inline-flex items-center gap-1.5 font-bold rounded-full border ${BADGE_TONES[tone]} ${sizeClasses} ${className}`}
    >
      {children}
    </span>
  );
}

/**
 * Stamp - a rotated, bordered one-word chip for a routing reason, a cache
 * outcome, a plan tier. The border always matches the text color (see
 * `.stamp` in globals.css), so a single `tone` sets the whole chip.
 */
export type StampTone = "agent" | "pending" | "verdict" | "muted" | "other";

const STAMP_TONES: Record<StampTone, string> = {
  agent: "text-[var(--color-accent)]",
  pending: "text-[var(--color-amber)]",
  verdict: "text-[var(--color-positive)]",
  muted: "text-[var(--color-muted-light)]",
  other: "text-[var(--color-ochre-dark)]",
};

export function Stamp({
  children,
  tone = "muted",
  className = "",
}: {
  children: ReactNode;
  tone?: StampTone;
  className?: string;
}) {
  // nowrap: a two-word stamp ("cache · exact") broke onto two lines inside its own border
  // in the narrow Routing column of Request Logs.
  return (
    <span className={`stamp whitespace-nowrap ${STAMP_TONES[tone]} ${className}`}>{children}</span>
  );
}

/**
 * AttributionChip - who is responsible for this value: the caller (YOU),
 * the routing engine (AEGIS), or an upstream party (a provider name). This
 * is the on-brand home for the requested-vs-served model pair.
 */
export type AttributionActor = "you" | "agent" | "other";

const ATTRIBUTION_STYLES: Record<AttributionActor, string> = {
  you: "bg-[var(--color-ink)] text-[var(--color-surface)]",
  agent: "bg-[var(--color-accent)] text-[var(--color-surface)]",
  // Ink on the ochre fill measured 4.3:1 - under AA for 10px text. Paper on ochre-dark
  // matches the other two chips (paper on a solid fill) and measures 5.8:1.
  other: "bg-[var(--color-ochre-dark)] text-[var(--color-surface)]",
};

export function AttributionChip({
  actor,
  label,
  className = "",
}: {
  actor: AttributionActor;
  label: string;
  className?: string;
}) {
  // A block-level box, not inline-flex: `truncate` only draws its ellipsis on a block
  // container. As a centred flex row a long id overflowed both edges and was clipped to
  // "EMINI-FLASH-LATES" with no ellipsis (Request Logs, live QA 2026-10-25).
  return (
    <span
      className={`inline-block max-w-[120px] truncate rounded-full px-2.5 py-0.5 align-middle text-left text-[10px] font-mono font-bold uppercase tracking-wider ${ATTRIBUTION_STYLES[actor]} ${className}`}
      title={label}
    >
      {label}
    </span>
  );
}

/**
 * DecisionCard - narrates one thing the routing engine did: who/what acted,
 * what it did, when, the exact value, and why. The left rail color is the
 * outcome at a glance; everything else is read left-to-right like a log
 * line that happens to be legible.
 */
export type DecisionOutcome = "agent" | "pending" | "verdict" | "muted" | "other";

const DECISION_RAIL: Record<DecisionOutcome, string> = {
  agent: "rail-agent",
  pending: "rail-pending",
  verdict: "rail-verdict",
  muted: "rail-muted",
  other: "rail-other",
};

export function DecisionCard({
  actor,
  action,
  timestamp,
  value,
  reason,
  outcome = "muted",
}: {
  actor: string;
  action: string;
  timestamp: string;
  value?: string;
  reason?: string;
  outcome?: DecisionOutcome;
}) {
  return (
    <div
      className={`${DECISION_RAIL[outcome]} bg-[var(--color-surface)] border border-[var(--color-line)] rounded-lg px-4 py-3`}
    >
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 text-xs">
          <span className="font-bold text-[var(--color-ink)]">{actor}</span>
          <span className="text-[var(--color-muted-light)]">{action}</span>
        </div>
        <span className="tabular font-mono text-[10px] text-[var(--color-muted-light)] shrink-0">
          {timestamp}
        </span>
      </div>
      {value && (
        <div className="tabular mt-1 font-mono text-sm font-bold text-[var(--color-ink)]">{value}</div>
      )}
      {reason && (
        <div className="mt-1 text-xs text-[var(--color-muted)] leading-relaxed">{reason}</div>
      )}
    </div>
  );
}

/**
 * DisclosureMeter - a spend/usage bar where the solid fill is committed
 * spend and a diagonal hatch is reserved-but-not-final (an atomic budget
 * hold, a projection). Reading the hatch as "not settled yet" is the whole
 * point - don't replace it with a second solid color.
 */
export function DisclosureMeter({
  label,
  committedPct,
  reservedPct = 0,
  tone = "verdict",
}: {
  label?: string;
  committedPct: number;
  reservedPct?: number;
  tone?: "verdict" | "pending" | "agent";
}) {
  const fillColor =
    tone === "pending"
      ? "var(--color-amber)"
      : tone === "agent"
        ? "var(--color-accent)"
        : "var(--color-positive)";
  const committed = Math.max(0, Math.min(100, committedPct));
  const reserved = Math.max(0, Math.min(100 - committed, reservedPct));

  return (
    <div>
      {label && (
        <div className="mb-1.5 flex items-center justify-between text-[11px] font-mono uppercase tracking-wider text-[var(--color-muted-light)]">
          <span>{label}</span>
          <span className="tabular">{Math.round(committed + reserved)}%</span>
        </div>
      )}
      <div className="flex h-2.5 w-full overflow-hidden rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)]">
        <div style={{ width: `${committed}%`, backgroundColor: fillColor }} />
        <div
          style={{
            width: `${reserved}%`,
            backgroundImage: `repeating-linear-gradient(45deg, ${fillColor} 0, ${fillColor} 2px, transparent 2px, transparent 6px)`,
          }}
        />
      </div>
    </div>
  );
}

const STATE_ICONS = {
  search: "M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z",
  lock: "M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v2h8z",
} as const;

/**
 * Nothing to show yet - and, via `action`, what to do about it. Every data page passes an
 * action (a link, or a button that focuses the form that creates the first item): an
 * empty state with no next step leaves someone staring at a blank table.
 */
export function EmptyState({
  title,
  description,
  action,
  icon = "search",
}: {
  title: string;
  description: string;
  action?: ReactNode;
  icon?: keyof typeof STATE_ICONS;
}) {
  return (
    <div
      role="status"
      className="border-pending rounded-2xl border-[1.5px] bg-[var(--color-surface)] px-6 py-14 text-center"
    >
      <div className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)] text-[var(--color-muted-light)]">
        <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
          <path strokeLinecap="round" strokeLinejoin="round" d={STATE_ICONS[icon]} />
        </svg>
      </div>
      <p className="font-serif text-sm font-semibold text-[var(--color-ink)]">{title}</p>
      <p className="mx-auto mt-1 max-w-md text-xs text-[var(--color-muted)] font-medium">
        {description}
      </p>
      {action && <div className="mt-5">{action}</div>}
    </div>
  );
}

/**
 * The next step from an empty state when the thing that creates the first item is a form
 * on the same page: put the person in its first field rather than making them find it.
 * `focus()` scrolls the field into view on its own.
 */
export function focusField(id: string) {
  document.getElementById(id)?.focus();
}

/**
 * Shown in place of a page's real content when the org's plan doesn't include the
 * feature - defense in depth for a direct URL visit, since the sidebar already hides the
 * nav entry that would normally lead here. `feature`/`requiredPlan` should read as plain
 * English ("Budgets" / "Team"), not the machine-readable `PlanFeature` key. Without them
 * (a 403 `plan_restricted` the page did not anticipate) the gateway's own sentence is
 * shown instead.
 */
export function UpgradeRequired({
  feature,
  requiredPlan,
  message,
}: {
  feature?: string;
  requiredPlan?: string;
  message?: string;
}) {
  const router = useRouter();
  const named = Boolean(feature && requiredPlan);
  return (
    <div
      role="status"
      className="border-pending rounded-2xl border-[1.5px] bg-[var(--color-surface)] px-6 py-14 text-center"
    >
      <div className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)] text-[var(--color-muted-light)]">
        <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
          <path strokeLinecap="round" strokeLinejoin="round" d={STATE_ICONS.lock} />
        </svg>
      </div>
      <p className="font-serif text-sm font-semibold text-[var(--color-ink)]">
        {named ? `${feature} needs the ${requiredPlan} plan` : "This needs a higher plan"}
      </p>
      <p className="mx-auto mt-1 max-w-md text-xs text-[var(--color-muted)] font-medium">
        {!named && message
          ? message
          : "Nothing about your current usage or data changes until you upgrade - this is the only thing that does."}
      </p>
      <div className="mt-5">
        <Button variant="accent" onClick={() => router.push("/billing")}>
          View plans
        </Button>
      </div>
    </div>
  );
}

/**
 * The person's role doesn't include this page or section (the API answered 403, or the
 * page already knows from the role). Nothing broke, so it is a status rather than an
 * alert, and it names the only next step there is: asking someone who can grant it.
 */
export function AccessNotice({
  title = "You don't have access to this",
  message = "Your role in this organisation doesn't include it. An owner or admin can change your role on Projects & People.",
  action,
}: {
  title?: string;
  message?: string;
  action?: ReactNode;
}) {
  return <EmptyState icon="lock" title={title} description={message} action={action} />;
}

/**
 * An error the user needs to act on. `role="alert"` makes screen readers announce it the
 * moment it appears — a silent error is only visible to the people who can see it. A
 * failed *load* passes `onRetry`: the page re-requests instead of making someone reload
 * the whole dashboard. Form errors leave it out (resubmitting is the retry).
 */
export function ErrorState({
  message,
  onRetry,
  retryLabel = "Try again",
  action,
}: {
  message: string;
  onRetry?: () => void;
  retryLabel?: string;
  action?: ReactNode;
}) {
  return (
    <div
      role="alert"
      className="rail-agent flex items-start gap-3 rounded-xl border border-[var(--color-line)] bg-[var(--color-accent-bg)] p-4"
    >
      <svg aria-hidden="true" className="w-4 h-4 text-[var(--color-accent)] shrink-0 mt-0.5" viewBox="0 0 20 20" fill="currentColor">
        <path fillRule="evenodd" d="M18 10a8 8 0 11-16 0 8 8 0 0116 0zm-7 4a1 1 0 11-2 0 1 1 0 012 0zm-1-9a1 1 0 00-1 1v4a1 1 0 102 0V6a1 1 0 00-1-1z" clipRule="evenodd" />
      </svg>
      <div className="min-w-0 flex-1">
        <p className="text-xs font-bold text-[var(--color-accent)]">{message}</p>
        {(onRetry || action) && (
          <div className="mt-3 flex flex-wrap items-center gap-2">
            {onRetry && (
              <Button variant="secondary" onClick={onRetry}>
                {retryLabel}
              </Button>
            )}
            {action}
          </div>
        )}
      </div>
    </div>
  );
}

const SKELETON_WIDTHS = ["w-11/12", "w-3/4", "w-7/12", "w-5/6", "w-2/3"];

/**
 * A page or section that is still loading. `role="status"` with an accessible name, so a
 * screen reader hears what is loading instead of silence; the skeleton bars are
 * decoration. Motion only under `motion-safe` - a pulsing page is the last thing someone
 * with a vestibular disorder needs while they wait.
 */
export function LoadingState({
  label = "Loading…",
  rows = 3,
  bare = false,
}: {
  label?: string;
  rows?: number;
  /** Inside a Card or table that already draws its own border. */
  bare?: boolean;
}) {
  return (
    <div
      role="status"
      aria-live="polite"
      aria-busy="true"
      aria-label={label}
      className={
        bare
          ? "px-6 py-8"
          : "rounded-2xl border-[1.5px] border-[var(--color-line)] bg-[var(--color-surface)] px-6 py-8"
      }
    >
      <div className="flex items-center gap-2 text-xs font-bold text-[var(--color-muted)]">
        <span
          aria-hidden="true"
          className="h-3.5 w-3.5 shrink-0 rounded-full border-2 border-[var(--color-line)] border-t-[var(--color-accent)] motion-safe:animate-spin"
        />
        {label}
      </div>
      <div aria-hidden="true" className="mt-4 space-y-2.5">
        {Array.from({ length: rows }, (_, index) => (
          <div
            key={index}
            className={`h-3 rounded-full bg-[var(--color-surface2)] motion-safe:animate-pulse ${SKELETON_WIDTHS[index % SKELETON_WIDTHS.length]}`}
          />
        ))}
      </div>
    </div>
  );
}

/**
 * The right state for a failed load (see `lib/load-failure.ts`): an upgrade card for a
 * plan gate, an access notice for a role gate, a sign-in link for an ended session, and
 * otherwise the error with a retry.
 */
export function LoadFailureState({
  failure,
  onRetry,
  feature,
  requiredPlan,
}: {
  failure: LoadFailure;
  onRetry?: () => void;
  feature?: string;
  requiredPlan?: string;
}) {
  switch (failure.kind) {
    case "plan":
      return <UpgradeRequired feature={feature} requiredPlan={requiredPlan} message={failure.message} />;
    case "forbidden":
      return <AccessNotice message={failure.message} />;
    case "signed_out":
      return (
        <ErrorState
          message={failure.message}
          action={<LinkButton href="/login">Sign in again</LinkButton>}
        />
      );
    default:
      return <ErrorState message={failure.message} onRetry={onRetry} />;
  }
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

export function TableShell({
  children,
  className = "",
  tableClassName = "",
}: {
  children: ReactNode;
  className?: string;
  tableClassName?: string;
}) {
  return (
    // `relative` on both boxes: a `sr-only` header cell ("Actions") is absolutely
    // positioned, and without a positioned ancestor its containing block is the page, so
    // `overflow` here never clipped it - it sat at the table's far right edge and made the
    // whole page scroll sideways at phone width (/budgets 70px, /team 7px in the live QA).
    // The scrollbar stays visible: hiding it left no sign that a wide table scrolls.
    <div
      className={`relative w-full overflow-hidden rounded-2xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] ${className}`}
    >
      <div className="relative w-full overflow-x-auto">
        <table className={`w-full border-collapse text-xs sm:text-sm ${tableClassName}`}>
          {children}
        </table>
      </div>
    </div>
  );
}

export function Th({
  children,
  align = "left",
  compact = false,
  className = "",
}: {
  children: ReactNode;
  align?: "left" | "right";
  compact?: boolean;
  className?: string;
}) {
  const pad = compact
    ? "px-1.5 sm:px-2 py-1.5 sm:py-2 text-[10px] sm:text-[11px]"
    : "px-2.5 sm:px-3.5 py-2.5 sm:py-3 text-[11px] sm:text-xs";
  return (
    <th
      className={`border-b-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] font-mono font-bold uppercase tracking-wider text-[var(--color-ink)] leading-tight ${pad} ${
        align === "right" ? "text-right" : "text-left"
      } ${className}`}
    >
      {children}
    </th>
  );
}

export function Td({
  children,
  align = "left",
  mono = false,
  muted = false,
  compact = false,
  className = "",
}: {
  children: ReactNode;
  align?: "left" | "right";
  mono?: boolean;
  muted?: boolean;
  compact?: boolean;
  className?: string;
}) {
  const pad = compact
    ? "px-1.5 sm:px-2 py-1 sm:py-1.5 text-[11px] sm:text-xs"
    : "px-2.5 sm:px-3.5 py-2 sm:py-2.5 text-xs";
  return (
    <td
      className={`border-b border-[var(--color-line)] leading-normal ${pad} ${
        align === "right" ? "text-right" : "text-left"
      } ${mono ? "tabular font-mono font-bold" : ""} ${
        muted ? "text-[var(--color-muted-light)]" : "text-[var(--color-ink)] font-medium"
      } ${className}`}
    >
      {children}
    </td>
  );
}

// ---------------------------------------------------------------------------
// Forms & Buttons
// ---------------------------------------------------------------------------

type ButtonVariant = "primary" | "secondary" | "accent" | "ghost" | "danger";

const BUTTON_VARIANTS: Record<ButtonVariant, string> = {
  primary:
    "bg-[var(--color-ink)] text-[var(--color-surface)] border-[1.5px] border-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)] hover:-translate-x-px hover:-translate-y-px hover:shadow-[4px_4px_0_var(--shadow-color)] active:translate-x-px active:translate-y-px active:shadow-[1px_1px_0_var(--shadow-color)] font-bold",
  accent: "btn-accent !px-5 !py-2.5 !rounded-xl",
  secondary:
    "bg-[var(--color-surface)] text-[var(--color-ink)] border-[1.5px] border-[var(--color-ink)] hover:bg-[var(--color-surface2)] font-bold",
  ghost:
    "text-[var(--color-muted)] hover:text-[var(--color-ink)] hover:bg-[var(--color-surface2)] font-bold",
  danger:
    "bg-transparent text-[var(--color-accent)] border-[1.5px] border-[var(--color-accent)] hover:bg-[var(--color-accent-bg)] font-bold",
};

export function Button({
  children,
  variant = "primary",
  type = "button",
  disabled = false,
  onClick,
  className = "",
}: {
  children: ReactNode;
  variant?: ButtonVariant;
  type?: "button" | "submit";
  disabled?: boolean;
  onClick?: () => void;
  className?: string;
}) {
  return (
    <button
      type={type}
      disabled={disabled}
      onClick={onClick}
      className={`inline-flex items-center justify-center gap-2 rounded-xl px-5 py-2.5 text-xs transition-all duration-150 disabled:cursor-not-allowed disabled:opacity-50 ${BUTTON_VARIANTS[variant]} ${className}`}
    >
      {children}
    </button>
  );
}

/**
 * A navigation that looks like a `Button` - the next action from an empty state ("Create
 * an API key") is a link to another page, and should be a real link (middle-click, open
 * in new tab, announced as a link) rather than a button that calls `router.push`.
 */
export function LinkButton({
  href,
  children,
  variant = "primary",
  className = "",
}: {
  href: string;
  children: ReactNode;
  variant?: ButtonVariant;
  className?: string;
}) {
  return (
    <Link
      href={href}
      className={`inline-flex items-center justify-center gap-2 rounded-xl px-5 py-2.5 text-xs transition-all duration-150 ${BUTTON_VARIANTS[variant]} ${className}`}
    >
      {children}
    </Link>
  );
}

export function Field({
  label,
  id,
  type = "text",
  value,
  onChange,
  placeholder,
  hint,
  required = false,
  autoComplete,
  disabled = false,
}: {
  label: string;
  id: string;
  type?: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  hint?: string;
  required?: boolean;
  autoComplete?: string;
  disabled?: boolean;
}) {
  return (
    <div>
      <label
        htmlFor={id}
        className="block text-xs font-bold text-[var(--color-ink)]"
      >
        {label}
        {required && <span className="ml-1 text-[var(--color-accent)]">*</span>}
      </label>
      <input
        id={id}
        name={id}
        type={type}
        value={value}
        disabled={disabled}
        required={required}
        autoComplete={autoComplete}
        placeholder={placeholder}
        onChange={(event) => onChange(event.target.value)}
        className="mt-1.5 w-full rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-3.5 py-2.5 text-xs text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)] focus:border-[var(--color-accent)] focus:ring-1 focus:ring-[var(--color-accent)] focus:outline-none transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
      />
      {hint && <p className="mt-1 text-[11px] text-[var(--color-muted-light)] font-medium">{hint}</p>}
    </div>
  );
}

/**
 * The three window dots on a terminal panel (CodeBlock, the routing simulator's receipt,
 * the X-Ray audit). Decoration - they close nothing - so they are hidden from assistive
 * tech rather than titled like buttons.
 */
export function TerminalDots({ size = "sm" }: { size?: "sm" | "md" }) {
  const dot = `${size === "md" ? "h-3 w-3" : "h-2.5 w-2.5"} rounded-full border`;
  return (
    <span aria-hidden="true" className="flex items-center gap-1.5">
      <span className={`${dot} border-[var(--color-accent-dark)] bg-[var(--color-accent)]`} />
      <span className={`${dot} border-[var(--color-amber)] bg-[var(--color-amber-on-terminal)]`} />
      <span className={`${dot} border-[var(--color-positive)] bg-[var(--color-positive-on-terminal)]`} />
    </span>
  );
}

/**
 * Terminal CodeBlock with window dots and syntax colours from the `*-on-terminal` tokens.
 */
export function CodeBlock({
  code,
  caption,
  language = "bash",
}: {
  code: string;
  caption?: string;
  language?: string;
}) {
  const [copied, setCopied] = useState(false);

  function handleCopy() {
    void copyToClipboard(code);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }

  function formatHighlightedCode(rawCode: string) {
    const lines = rawCode.split("\n");
    return lines.map((line, idx) => {
      // Comments
      if (line.trim().startsWith("#")) {
        return (
          <span key={idx} className="block text-[var(--color-amber-on-terminal)] font-medium">
            {line}
          </span>
        );
      }

      const commentIndex = line.indexOf("#");
      if (commentIndex !== -1) {
        const codePart = line.slice(0, commentIndex);
        const commentPart = line.slice(commentIndex);
        return (
          <span key={idx} className="block">
            <span className="text-[var(--color-ink-on-terminal)]">{codePart}</span>
            <span className="text-[var(--color-amber-on-terminal)] font-bold">{commentPart}</span>
          </span>
        );
      }

      return (
        <span key={idx} className="block text-[var(--color-ink-on-terminal)]">
          {line}
        </span>
      );
    });
  }

  return (
    <div className="relative group rounded-2xl border-[1.5px] border-[var(--color-terminal-line)] bg-[var(--color-terminal)] text-[var(--color-ink-on-terminal)] overflow-hidden shadow-[4px_4px_0_var(--shadow-color)]">
      {/* Terminal Window Header */}
      <div className="flex items-center justify-between px-4 py-2.5 bg-[var(--color-terminal-bar)] border-b border-[var(--color-terminal-line)] text-xs">
        <div className="flex items-center gap-3">
          <TerminalDots size="md" />
          {caption && <span className="ml-1 font-bold text-[var(--color-ink-on-terminal)]">{caption}</span>}
        </div>
        <div className="flex items-center gap-2">
          <span className="text-[10px] font-mono uppercase tracking-wider text-[var(--color-muted-on-terminal)] font-bold">
            {language}
          </span>
          <button
            type="button"
            onClick={handleCopy}
            className="flex items-center gap-1 rounded bg-[var(--color-terminal-raised)] px-2 py-1 text-[10px] font-bold text-[var(--color-ink-on-terminal)] hover:bg-[var(--color-terminal-line-strong)] transition-colors"
            aria-label={copied ? "Copied" : "Copy code"}
          >
            {/* Ink, not amber, once copied: amber-on-terminal drops under AA on the
                hover fill. The word itself carries the change. */}
            <span aria-live="polite">{copied ? "Copied" : "Copy"}</span>
          </button>
        </div>
      </div>
      <pre className="overflow-x-auto p-4 text-xs leading-relaxed font-mono">
        <code>{formatHighlightedCode(code)}</code>
      </pre>
    </div>
  );
}
