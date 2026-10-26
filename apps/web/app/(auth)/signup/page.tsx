"use client";

import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Suspense, useState } from "react";
import { api, ApiError } from "@/lib/api";
import { Button, Card, ErrorState, Field } from "@/components/ui";

const MIN_PASSWORD_LENGTH = 12;

type PlanTier = "free" | "pro" | "team" | "enterprise";

interface TierOption {
  id: PlanTier;
  name: string;
  badge: string;
  seats: string;
  description: string;
  features: string;
  tone: "accent" | "warn" | "neutral" | "info";
  infoBullets: string[];
}

const TIERS: TierOption[] = [
  {
    id: "enterprise",
    name: "Enterprise",
    badge: "Full RBAC",
    seats: "Unlimited Seats",
    description: "Custom enterprise organization with full RBAC, SSO, SCIM, and budget governance.",
    features: "Owner, Admin, Member, Viewer roles · SSO & SCIM · Team Budgets · Custom Policies",
    tone: "accent",
    infoBullets: [
      "Full RBAC with Owner, Admin, Member, & Viewer roles",
      "Unlimited seats & multi-project scope governance",
      "Shared & Personal API keys with per-member budgets",
      "Enterprise SSO, SAML 2.0, & SCIM directory sync",
      "Hardware-grade AES-256-GCM BYOK key encryption",
    ],
  },
  {
    id: "team",
    name: "Team",
    badge: "Multi-Seat",
    seats: "Up to 10 Seats",
    description: "Collaborative team space with shared keys, member management, and budget caps.",
    features: "Multi-user RBAC · Shared & Personal Keys · Project Scopes · Spend Tracking",
    tone: "warn",
    infoBullets: [
      "Collaborative workspace for up to 10 team members",
      "Invite members directly via secure activation links",
      "Shared provider keys (OpenAI, Anthropic, Gemini)",
      "Team & project budget caps with overage alerts",
      "Dynamic multi-model fallback & semantic cache",
    ],
  },
  {
    id: "pro",
    name: "Pro",
    badge: "Solo Advanced",
    seats: "1 Developer",
    description: "High-throughput individual workspace with semantic caching and priority limits.",
    features: "Semantic Cache · Higher Concurrency · Extended Analytics · Priority Routing",
    tone: "info",
    infoBullets: [
      "Dedicated high-throughput single developer workspace",
      "Semantic prompt caching to reduce token spend",
      "Higher concurrency & priority routing queues",
      "Real-time usage telemetry & model cost breakdown",
      "Self-serve API key creation & management",
    ],
  },
  {
    id: "free",
    name: "Free",
    badge: "Community",
    seats: "1 Developer",
    description: "Standard developer space to test dynamic routing and prompt compression.",
    features: "10k Requests/mo · Standard Routing · Exact Cache · Community Support",
    tone: "neutral",
    infoBullets: [
      "1 Developer community workspace",
      "10,000 monthly requests included",
      "Exact prompt caching & standard multi-provider routing",
      "Basic spend tracking & error fallback",
      "Community support & self-hosted setup",
    ],
  },
];

function SignupContent() {
  const router = useRouter();
  const searchParams = useSearchParams();
  const initialTier = (searchParams.get("plan") as PlanTier) || "free";

  // Every account starts free; a paid choice is carried to checkout after signup, never
  // granted by the signup itself.
  const [selectedPlan, setSelectedPlan] = useState<PlanTier>(
    ["free", "pro", "team", "enterprise"].includes(initialTier) ? initialTier : "free",
  );
  const [hoveredInfo, setHoveredInfo] = useState<PlanTier | null>(null);
  const [orgName, setOrgName] = useState("");
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const passwordTooShort = password.length > 0 && password.length < MIN_PASSWORD_LENGTH;

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    setError(null);

    if (password.length < MIN_PASSWORD_LENGTH) {
      setError(`Password must be at least ${MIN_PASSWORD_LENGTH} characters.`);
      return;
    }

    setSubmitting(true);
    try {
      const result = await api.signup(
        email,
        password,
        name || undefined,
        selectedPlan,
        orgName || undefined,
      );
      router.push(
        result.intended_plan
          ? `/billing?upgrade=${encodeURIComponent(result.intended_plan)}`
          : "/dashboard",
      );
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? caught.message
          : "Could not reach the server. Check your connection and try again.",
      );
      setSubmitting(false);
    }
  }

  return (
    <Card className="p-7 max-w-xl mx-auto">
      <div className="pb-4 border-b border-[var(--color-desk-line)]">
        <h1 className="font-serif text-xl font-semibold tracking-tight text-[var(--color-ink)]">
          Create your account &amp; organization
        </h1>
        <p className="mt-1 text-xs text-[var(--color-muted)] font-medium">
          Deploy with full role-based access control. No credit card required.
        </p>
      </div>

      <form onSubmit={handleSubmit} className="mt-6 space-y-5">
        {/* Tier Selector */}
        <div>
          <label className="block text-xs font-bold uppercase tracking-wider text-[var(--color-ink)] font-mono mb-2">
            Select Organization Plan Tier
          </label>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            {TIERS.map((tier) => {
              const isSelected = selectedPlan === tier.id;
              const isInfoOpen = hoveredInfo === tier.id;
              return (
                <div
                  key={tier.id}
                  onClick={() => setSelectedPlan(tier.id)}
                  className={`cursor-pointer rounded-xl border p-3 transition-all flex flex-col justify-between relative ${
                    isInfoOpen ? "z-30" : "z-10"
                  } ${
                    isSelected
                      ? "border-[var(--color-accent)] bg-[var(--color-surface2)] shadow-[2px_2px_0_var(--color-accent)]"
                      : "border-[var(--color-line-dark)] bg-[var(--color-surface)] hover:border-[var(--color-ink)] hover:bg-[var(--color-surface2)]"
                  }`}
                >
                  <div>
                    <div className="flex items-center justify-between gap-1">
                      <div className="flex items-center gap-1.5">
                        <span className="font-bold text-xs text-[var(--color-ink)]">
                          {tier.name}
                        </span>
                        {/* Info (i) Icon with Detailed Hover Popover */}
                        <div
                          className="relative inline-flex items-center"
                          onMouseEnter={() => setHoveredInfo(tier.id)}
                          onMouseLeave={() => setHoveredInfo(null)}
                          onClick={(e) => {
                            e.stopPropagation();
                            setHoveredInfo(isInfoOpen ? null : tier.id);
                          }}
                        >
                          <button
                            type="button"
                            aria-label={`${tier.name} tier info`}
                            className="w-3.5 h-3.5 rounded-full flex items-center justify-center text-[9px] font-mono font-bold border border-[var(--color-line-dark)] text-[var(--color-muted)] hover:text-[var(--color-accent)] hover:border-[var(--color-accent)] hover:bg-[var(--color-surface2)] transition-colors focus:outline-none"
                          >
                            i
                          </button>

                          {isInfoOpen && (
                            <div
                              role="tooltip"
                              className="absolute z-50 left-0 top-full mt-1.5 w-64 sm:w-72 p-3 rounded-xl bg-[var(--color-surface)] border border-[var(--color-line-dark)] shadow-2xl text-left pointer-events-auto"
                              onClick={(e) => e.stopPropagation()}
                            >
                              <div className="flex items-center justify-between pb-1.5 mb-2 border-b border-[var(--color-desk-line)]">
                                <span className="font-mono text-[10px] font-bold uppercase tracking-wider text-[var(--color-ink)]">
                                  {tier.name} Plan Details
                                </span>
                                <span className="text-[9px] font-mono font-bold px-1.5 py-0.5 rounded bg-[var(--color-surface2)] text-[var(--color-accent)] border border-[var(--color-line-dark)]">
                                  {tier.badge}
                                </span>
                              </div>
                              <ul className="space-y-1.5 text-[10px] text-[var(--color-muted)]">
                                {tier.infoBullets.map((bullet, idx) => (
                                  <li key={idx} className="flex items-start gap-1.5 leading-snug">
                                    <svg className="w-3 h-3 text-[var(--color-accent)] mt-0.5 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                                      <polyline points="20 6 9 17 4 12" />
                                    </svg>
                                    <span>{bullet}</span>
                                  </li>
                                ))}
                              </ul>
                            </div>
                          )}
                        </div>
                      </div>

                      <span
                        className={`text-[9px] font-mono font-bold px-1.5 py-0.5 rounded border ${
                          isSelected
                            ? "bg-[var(--color-accent)] text-[var(--color-surface)] border-[var(--color-accent)]"
                            : "bg-[var(--color-surface2)] text-[var(--color-muted)] border-[var(--color-line-dark)]"
                        }`}
                      >
                        {tier.badge}
                      </span>
                    </div>
                    <div className="mt-1 text-[10px] text-[var(--color-muted)] leading-tight">
                      {tier.description}
                    </div>
                  </div>
                  <div className="mt-2 pt-2 border-t border-[var(--color-desk-line)] text-[9px] font-mono text-[var(--color-muted-light)] flex items-center justify-between">
                    <span>{tier.seats}</span>
                    <span className="font-bold text-[var(--color-ink)]">
                      {isSelected ? "Selected" : "Select"}
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        </div>

        {/* Form Fields */}
        <div className="space-y-4 pt-2">
          <Field
            label="Organization / Company Name"
            id="orgName"
            value={orgName}
            onChange={setOrgName}
            placeholder={selectedPlan === "enterprise" ? "Acme Enterprise Corp" : "Acme Team"}
            hint="You will be the Owner of this organization."
          />

          <Field
            label="Your Full Name"
            id="name"
            value={name}
            onChange={setName}
            autoComplete="name"
            placeholder="Jane Doe"
          />

          <Field
            label="Work Email"
            id="email"
            type="email"
            value={email}
            onChange={setEmail}
            autoComplete="email"
            placeholder="manager@company.com"
            required
          />

          <Field
            label="Password"
            id="password"
            type="password"
            value={password}
            onChange={setPassword}
            autoComplete="new-password"
            required
            hint={
              passwordTooShort
                ? `${MIN_PASSWORD_LENGTH - password.length} more characters needed`
                : `Minimum ${MIN_PASSWORD_LENGTH} characters.`
            }
          />
        </div>

        {error && <ErrorState message={error} />}

        {selectedPlan !== "free" && (
          <p className="text-xs font-medium leading-relaxed text-[var(--color-muted)]">
            Your organisation starts on Free. Next you&apos;ll{" "}
            {selectedPlan === "enterprise"
              ? "be able to contact sales for Enterprise"
              : `check out to activate ${selectedPlan.charAt(0).toUpperCase() + selectedPlan.slice(1)}`}
            ; nothing is charged until you do.
          </p>
        )}

        <Button type="submit" disabled={submitting} className="w-full mt-2">
          {submitting
            ? "Creating your organisation…"
            : selectedPlan === "free"
              ? "Create organisation and sign in"
              : `Create organisation and continue to ${selectedPlan.charAt(0).toUpperCase() + selectedPlan.slice(1)}`}
        </Button>
      </form>

      <p className="mt-6 text-center text-xs text-[var(--color-muted)] font-medium">
        Already have an account?{" "}
        <Link href="/login" className="font-bold text-[var(--color-ink)] underline hover:text-[var(--color-accent)]">
          Sign in
        </Link>
      </p>
    </Card>
  );
}

export default function SignupPage() {
  return (
    <Suspense fallback={<Card className="p-7 max-w-xl mx-auto"><div className="text-center py-8 text-sm text-[var(--color-muted)]">Loading signup...</div></Card>}>
      <SignupContent />
    </Suspense>
  );
}
