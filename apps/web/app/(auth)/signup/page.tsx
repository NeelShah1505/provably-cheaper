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
  },
  {
    id: "team",
    name: "Team",
    badge: "Multi-Seat",
    seats: "Up to 10 Seats",
    description: "Collaborative team space with shared keys, member management, and budget caps.",
    features: "Multi-user RBAC · Shared & Personal Keys · Project Scopes · Spend Tracking",
    tone: "warn",
  },
  {
    id: "pro",
    name: "Pro",
    badge: "Solo Advanced",
    seats: "1 Developer",
    description: "High-throughput individual workspace with semantic caching and priority limits.",
    features: "Semantic Cache · Higher Concurrency · Extended Analytics · Priority Routing",
    tone: "info",
  },
  {
    id: "free",
    name: "Free",
    badge: "Community",
    seats: "1 Developer",
    description: "Standard developer space to test dynamic routing and prompt compression.",
    features: "10k Requests/mo · Standard Routing · Exact Cache · Community Support",
    tone: "neutral",
  },
];

function SignupContent() {
  const router = useRouter();
  const searchParams = useSearchParams();
  const initialTier = (searchParams.get("plan") as PlanTier) || "enterprise";

  const [selectedPlan, setSelectedPlan] = useState<PlanTier>(
    ["free", "pro", "team", "enterprise"].includes(initialTier) ? initialTier : "enterprise",
  );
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
      await api.signup(
        email,
        password,
        name || undefined,
        selectedPlan,
        orgName || undefined,
      );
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

  return (
    <Card className="p-7 max-w-xl mx-auto">
      <div className="flex items-center justify-between pb-4 border-b border-[var(--color-desk-line)]">
        <div>
          <h1 className="font-serif text-xl font-semibold tracking-tight text-[var(--color-ink)]">
            Create your account &amp; organization
          </h1>
          <p className="mt-1 text-xs text-[var(--color-muted)] font-medium">
            Deploy with full role-based access control. No credit card required.
          </p>
        </div>
        <span className="text-[10px] font-mono font-semibold px-2.5 py-1 rounded-full bg-[var(--color-surface2)] text-[var(--color-accent)] border border-[var(--color-accent)]">
          Stage 1: Provisioning
        </span>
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
              return (
                <div
                  key={tier.id}
                  onClick={() => setSelectedPlan(tier.id)}
                  className={`cursor-pointer rounded-xl border p-3 transition-all flex flex-col justify-between ${
                    isSelected
                      ? "border-[var(--color-accent)] bg-[var(--color-surface2)] shadow-[2px_2px_0_var(--color-accent)]"
                      : "border-[var(--color-line-dark)] bg-[var(--color-surface)] hover:border-[var(--color-ink)] hover:bg-[var(--color-surface2)]"
                  }`}
                >
                  <div>
                    <div className="flex items-center justify-between gap-1">
                      <span className="font-bold text-xs text-[var(--color-ink)]">
                        {tier.name}
                      </span>
                      <span
                        className={`text-[9px] font-mono font-bold px-1.5 py-0.5 rounded border ${
                          isSelected
                            ? "bg-[var(--color-accent)] text-white border-[var(--color-accent)]"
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

        <Button type="submit" disabled={submitting} className="w-full mt-2">
          {submitting
            ? "Provisioning Organization…"
            : `Create ${selectedPlan.charAt(0).toUpperCase() + selectedPlan.slice(1)} Organization & Sign in`}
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
