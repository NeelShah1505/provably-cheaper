"use client";

import { useEffect, useMemo, useState } from "react";
import { api, ApiError, type Policy, type PolicyRule } from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Field,
  SectionHeader,
  Stamp,
  UpgradeRequired,
} from "@/components/ui";
import { formatRelative } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";

/**
 * Routing policy presets that map to valid gateway RoutingPolicy DSL shapes.
 */
const PRESETS: Array<{
  id: string;
  label: string;
  badge: string;
  description: string;
  condition: {
    complexity?: string;
    model_requested?: string;
    requires_tools?: boolean;
  };
  action: {
    passthrough?: boolean;
    model_tier?: string;
    pin_model?: string;
    deny?: boolean;
    redact_pii?: boolean;
  };
}> = [
  {
    id: "pii-shield",
    label: "Enterprise PII & Privacy Shield",
    badge: "DLP Guard",
    description:
      "Automatically sanitizes personal identity numbers (Aadhaar, PAN, Passports), phone numbers, payment cards, and credentials from prompts before hitting AI models.",
    condition: {},
    action: { redact_pii: true },
  },
  {
    id: "pin-complex",
    label: "Never downgrade complex work",
    badge: "Quality Guard",
    description:
      "Requests classified as complex always go directly to the model asked for. Simple and medium requests still route for cost.",
    condition: { complexity: "complex" },
    action: { passthrough: true },
  },
  {
    id: "force-economy",
    label: "Send simple requests to economy models",
    badge: "Max Savings",
    description:
      "Anything classified as simple is served by the cheapest model in the economy tier (e.g. GPT-4o-mini, Gemini Flash).",
    condition: { complexity: "simple" },
    action: { model_tier: "cheap" },
  },
  {
    id: "pin-model",
    label: "Pin everything to one model",
    badge: "Fixed Routing",
    description:
      "Every request, regardless of what was asked for, is served by this exact model (e.g. GPT-4o Mini or Claude 3.5 Haiku).",
    condition: {},
    action: { pin_model: "openai/gpt-4o-mini" },
  },
  {
    id: "deny-model",
    label: "Block a specific retired model",
    badge: "Exclusion",
    description:
      "Requests asking for a retired or banned model are rejected with 403 rather than silently substituted.",
    condition: { model_requested: "gpt-3.5-turbo" },
    action: { deny: true },
  },
];

export default function PoliciesPage() {
  const { canWrite, planFeatures } = useAuth();
  const hasPolicies = planFeatures.policies === true;
  const [policies, setPolicies] = useState<Policy[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // Form State
  const [name, setName] = useState("");
  const [activePreset, setActivePreset] = useState<string | null>("pin-complex");

  // Visual Condition (WHEN)
  const [condComplexity, setCondComplexity] = useState<string>("complex");
  const [condModel, setCondModel] = useState<string>("");
  const [condTools, setCondTools] = useState<string>("any");

  // Visual Action (THEN)
  const [actionType, setActionType] = useState<"passthrough" | "tier" | "pin" | "deny" | "redact_pii">("passthrough");
  const [actionTier, setActionTier] = useState<string>("cheap");
  const [actionPinModel, setActionPinModel] = useState<string>("openai/gpt-4o-mini");

  // Advanced Raw JSON DSL Toggle
  const [showAdvancedJson, setShowAdvancedJson] = useState(false);
  const [rawJson, setRawJson] = useState("");
  const [jsonError, setJsonError] = useState<string | null>(null);

  // The rule the visual form controls describe. Memoised on exactly the controls it reads
  // (audit A-040): it used to be a function the sync effect below called without listing
  // it as a dependency, which react-hooks/exhaustive-deps flags because nothing stops the
  // two lists drifting apart.
  const visualRule = useMemo((): PolicyRule => {
    const when: PolicyRule["when"] = {};
    if (condComplexity && condComplexity !== "any") {
      when.complexity = condComplexity;
    }
    if (condModel.trim()) {
      when.model_requested = condModel.trim();
    }
    if (condTools === "yes") {
      when.requires_tools = true;
    } else if (condTools === "no") {
      when.requires_tools = false;
    }

    const then: PolicyRule["then"] = {};
    if (actionType === "passthrough") {
      then.passthrough = true;
    } else if (actionType === "tier") {
      then.model_tier = actionTier;
    } else if (actionType === "pin") {
      then.pin_model = actionPinModel.trim() || "openai/gpt-4o-mini";
    } else if (actionType === "deny") {
      then.deny = true;
    } else if (actionType === "redact_pii") {
      then.redact_pii = true;
    }

    return { when, then };
  }, [condComplexity, condModel, condTools, actionType, actionTier, actionPinModel]);

  // Synchronize visual state to raw JSON when visual controls change
  useEffect(() => {
    if (!showAdvancedJson) {
      setRawJson(JSON.stringify([visualRule], null, 2));
      setJsonError(null);
    }
  }, [visualRule, showAdvancedJson]);

  async function load() {
    try {
      const response = await api.listPolicies();
      setPolicies(response.policies);
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not load policies.",
      );
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!hasPolicies) {
      setLoading(false);
      return;
    }
    void load();
  }, [hasPolicies]);

  function applyPreset(presetId: string) {
    const found = PRESETS.find((p) => p.id === presetId);
    if (!found) return;

    setActivePreset(presetId);
    if (!name.trim() || PRESETS.some((p) => p.label === name)) {
      setName(found.label);
    }

    // Apply conditions
    setCondComplexity(found.condition.complexity ?? "any");
    setCondModel(found.condition.model_requested ?? "");
    setCondTools(
      found.condition.requires_tools === true
        ? "yes"
        : found.condition.requires_tools === false
          ? "no"
          : "any",
    );

    // Apply action
    if (found.action.passthrough) {
      setActionType("passthrough");
    } else if (found.action.model_tier) {
      setActionType("tier");
      setActionTier(found.action.model_tier);
    } else if (found.action.pin_model) {
      setActionType("pin");
      setActionPinModel(found.action.pin_model);
    } else if (found.action.deny) {
      setActionType("deny");
    } else if (found.action.redact_pii) {
      setActionType("redact_pii");
    }
  }

  async function handleCreate(event: React.FormEvent) {
    event.preventDefault();
    if (!name.trim()) return;

    let rules: PolicyRule[];
    if (showAdvancedJson) {
      try {
        const parsed: unknown = JSON.parse(rawJson);
        if (!Array.isArray(parsed)) {
          setJsonError('Rules must be an array: [{"when": {...}, "then": {...}}]');
          return;
        }
        rules = parsed as PolicyRule[];
      } catch {
        setJsonError("Invalid JSON syntax. Please correct it before saving.");
        return;
      }
    } else {
      rules = [visualRule];
    }

    setSaving(true);
    setJsonError(null);
    try {
      await api.createPolicy(name.trim(), rules);
      setName("");
      applyPreset("pin-complex");
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not save the policy.",
      );
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete(policy: Policy) {
    const confirmed = window.confirm(
      `Delete the policy "${policy.name}"? Requests it was governing will fall back to default cost routing.`,
    );
    if (!confirmed) return;

    try {
      await api.deletePolicy(policy.id);
      await load();
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not delete the policy.",
      );
    }
  }

  // Human-readable summary for a single rule
  function describeRule(rule: PolicyRule): { conditionText: string; actionText: string } {
    const whenParts: string[] = [];
    if (rule.when.complexity) {
      whenParts.push(`Complexity is ${rule.when.complexity}`);
    }
    if (rule.when.model_requested) {
      whenParts.push(`Model requested is "${rule.when.model_requested}"`);
    }
    if (rule.when.requires_tools === true) {
      whenParts.push("Tool calling requested");
    } else if (rule.when.requires_tools === false) {
      whenParts.push("No tools requested");
    }
    if (whenParts.length === 0) {
      whenParts.push("All incoming requests");
    }

    let actionText = "Route normally";
    if (rule.then.passthrough) {
      actionText = "Passthrough (Preserve requested model)";
    } else if (rule.then.model_tier) {
      actionText = `Force ${String(rule.then.model_tier).toUpperCase()} capability tier`;
    } else if (rule.then.pin_model) {
      actionText = `Pin strictly to ${rule.then.pin_model}`;
    } else if (rule.then.deny) {
      actionText = "Block request outright (403)";
    } else if (rule.then.redact_pii) {
      actionText = "Sanitize PII & Credentials (DLP Shield)";
    }

    return {
      conditionText: whenParts.join(" AND "),
      actionText,
    };
  }

  const currentSummary = describeRule(visualRule);

  if (!hasPolicies) {
    return (
      <>
        <SectionHeader
          eyebrow="Governance"
          title="Routing policies"
          description="Rules that override the cost router automatically across the entire organisation."
        />
        <UpgradeRequired feature="Routing policies" requiredPlan="Team" />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        eyebrow="Governance"
        title="Routing policies"
        description="Rules that override the cost router. Evaluated before the complexity classifier, allowing you to enforce models, cap tiers, or block requests."
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      {canWrite && (
        <Card className="mb-8 p-6 shadow-[3px_3px_0_0_var(--color-ink)]">
          <form onSubmit={handleCreate} className="space-y-6">
            {/* Header & Presets */}
            <div>
              <div className="flex flex-wrap items-center justify-between gap-3">
                <h3 className="font-serif text-base font-bold text-[var(--color-ink)]">
                  Create Routing Policy
                </h3>
                <span className="text-xs text-[var(--color-muted-light)]">
                  Step 1: Pick a preset or customize conditions
                </span>
              </div>

              {/* Quick Presets Carousel / Grid */}
              <div className="mt-3 grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
                {PRESETS.map((preset) => {
                  const isSelected = activePreset === preset.id;
                  return (
                    <button
                      key={preset.id}
                      type="button"
                      onClick={() => applyPreset(preset.id)}
                      className={`flex flex-col items-start rounded-lg border p-3 text-left transition-all ${
                        isSelected
                          ? "border-[var(--color-ink)] bg-[var(--color-surface2)] shadow-[2px_2px_0_0_var(--color-ink)]"
                          : "border-[var(--color-line)] bg-[var(--color-surface)] hover:bg-[var(--color-surface2)]"
                      }`}
                    >
                      <div className="flex w-full items-center justify-between">
                        <span className="font-serif text-xs font-bold text-[var(--color-ink)]">
                          {preset.label}
                        </span>
                        <Stamp tone={isSelected ? "agent" : "muted"}>{preset.badge}</Stamp>
                      </div>
                      <p className="mt-1.5 text-[11px] leading-relaxed text-[var(--color-muted)]">
                        {preset.description}
                      </p>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Policy Name */}
            <div className="border-t border-[var(--color-line)] pt-4">
              <Field
                label="Policy Name"
                id="policy-name"
                value={name}
                onChange={(val) => {
                  setName(val);
                  setActivePreset(null);
                }}
                required
                placeholder="e.g. Protect Production Reasoning Models"
              />
            </div>

            {/* Visual Builder: IF (Condition) -> THEN (Action) */}
            <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4 shadow-[2px_2px_0_0_var(--color-ink)]">
              <div className="grid gap-6 md:grid-cols-2">
                {/* Left Column: WHEN (Condition) */}
                <div className="space-y-3">
                  <div className="flex items-center gap-2">
                    <span className="rounded bg-[var(--color-ink)] px-2 py-0.5 font-mono text-[11px] font-bold text-[var(--color-surface)]">
                      IF (WHEN)
                    </span>
                    <span className="text-xs font-bold text-[var(--color-muted)]">
                      Match incoming requests
                    </span>
                  </div>

                  {/* Complexity */}
                  <div>
                    <label className="block text-xs font-bold text-[var(--color-ink)]">
                      Complexity Classification
                    </label>
                    <select
                      value={condComplexity}
                      onChange={(e) => {
                        setCondComplexity(e.target.value);
                        setActivePreset(null);
                      }}
                      className="mt-1 w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 text-xs font-medium text-[var(--color-ink)] focus:border-[var(--color-ink)]"
                    >
                      <option value="any">Any Complexity (All Requests)</option>
                      <option value="simple">Simple (&lt; 0.30) — Conversational / Low difficulty</option>
                      <option value="medium">Moderate (0.30 – 0.69) — General code / Explanatory</option>
                      <option value="complex">Complex (&ge; 0.70) — Deep reasoning / Multi-step</option>
                    </select>
                  </div>

                  {/* Requested Model */}
                  <div>
                    <label className="block text-xs font-bold text-[var(--color-ink)]">
                      Requested Model (Optional)
                    </label>
                    <input
                      type="text"
                      value={condModel}
                      onChange={(e) => {
                        setCondModel(e.target.value);
                        setActivePreset(null);
                      }}
                      placeholder="e.g. gpt-3.5-turbo (leave empty for any)"
                      className="mt-1 w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 font-mono text-xs text-[var(--color-ink)] placeholder:font-sans placeholder:text-[var(--color-muted-light)]"
                    />
                  </div>

                  {/* Tools */}
                  <div>
                    <label className="block text-xs font-bold text-[var(--color-ink)]">
                      Requires Tool Calling?
                    </label>
                    <select
                      value={condTools}
                      onChange={(e) => {
                        setCondTools(e.target.value);
                        setActivePreset(null);
                      }}
                      className="mt-1 w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 text-xs font-medium text-[var(--color-ink)]"
                    >
                      <option value="any">Any (Don&apos;t check tools)</option>
                      <option value="yes">Yes (Only requests with tools / functions)</option>
                      <option value="no">No (Only requests without tools)</option>
                    </select>
                  </div>
                </div>

                {/* Right Column: THEN (Action) */}
                <div className="space-y-3">
                  <div className="flex items-center gap-2">
                    <span className="rounded bg-[var(--color-accent)] px-2 py-0.5 font-mono text-[11px] font-bold text-[var(--color-surface)]">
                      THEN (ACTION)
                    </span>
                    <span className="text-xs font-bold text-[var(--color-muted)]">
                      Enforce routing action
                    </span>
                  </div>

                  {/* Action Type Picker */}
                  <div>
                    <label className="block text-xs font-bold text-[var(--color-ink)]">
                      Action to Apply
                    </label>
                    <div className="mt-1 grid grid-cols-2 gap-2">
                      <button
                        type="button"
                        onClick={() => {
                          setActionType("passthrough");
                          setActivePreset(null);
                        }}
                        className={`rounded-md border p-2 text-left text-xs font-bold transition-all ${
                          actionType === "passthrough"
                            ? "border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[1px_1px_0_0_var(--color-ink)] text-[var(--color-ink)]"
                            : "border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:bg-[var(--color-surface)]"
                        }`}
                      >
                        <span className="flex items-center gap-1.5">
                          <svg className="w-3.5 h-3.5 text-[var(--color-accent)] shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M13 10V3L4 14h7v7l9-11h-7z" />
                          </svg>
                          <span>Passthrough</span>
                        </span>
                        <span className="block text-[10px] font-normal text-[var(--color-muted-light)] mt-0.5">
                          Preserve requested model
                        </span>
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          setActionType("tier");
                          setActivePreset(null);
                        }}
                        className={`rounded-md border p-2 text-left text-xs font-bold transition-all ${
                          actionType === "tier"
                            ? "border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[1px_1px_0_0_var(--color-ink)] text-[var(--color-ink)]"
                            : "border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:bg-[var(--color-surface)]"
                        }`}
                      >
                        <span className="flex items-center gap-1.5">
                          <svg className="w-3.5 h-3.5 text-[var(--color-ochre)] shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z" />
                          </svg>
                          <span>Force Tier</span>
                        </span>
                        <span className="block text-[10px] font-normal text-[var(--color-muted-light)] mt-0.5">
                          Direct to cheap/mid/quality
                        </span>
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          setActionType("pin");
                          setActivePreset(null);
                        }}
                        className={`rounded-md border p-2 text-left text-xs font-bold transition-all ${
                          actionType === "pin"
                            ? "border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[1px_1px_0_0_var(--color-ink)] text-[var(--color-ink)]"
                            : "border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:bg-[var(--color-surface)]"
                        }`}
                      >
                        <span className="flex items-center gap-1.5">
                          <svg className="w-3.5 h-3.5 text-[var(--color-positive)] shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M5 5a2 2 0 012-2h10a2 2 0 012 2v16l-7-3.5L5 21V5z" />
                          </svg>
                          <span>Pin Model</span>
                        </span>
                        <span className="block text-[10px] font-normal text-[var(--color-muted-light)] mt-0.5">
                          Always route to one model
                        </span>
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          setActionType("deny");
                          setActivePreset(null);
                        }}
                        className={`rounded-md border p-2 text-left text-xs font-bold transition-all ${
                          actionType === "deny"
                            ? "border-[var(--color-accent)] bg-[var(--color-accent-bg)] text-[var(--color-accent-dark)] shadow-[1px_1px_0_0_var(--color-accent)]"
                            : "border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:bg-[var(--color-surface)]"
                        }`}
                      >
                        <span className="flex items-center gap-1.5">
                          <svg className="w-3.5 h-3.5 text-[var(--color-accent)] shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M18.364 18.364A9 9 0 005.636 5.636m12.728 12.728A9 9 0 015.636 5.636m12.728 12.728L5.636 5.636" />
                          </svg>
                          <span>Block Request</span>
                        </span>
                        <span className="block text-[10px] font-normal text-[var(--color-muted-light)] mt-0.5">
                          Deny with 403 Forbidden
                        </span>
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          setActionType("redact_pii");
                          setActivePreset(null);
                        }}
                        className={`col-span-2 rounded-md border p-2 text-left text-xs font-bold transition-all ${
                          actionType === "redact_pii"
                            ? "border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[1px_1px_0_0_var(--color-ink)] text-[var(--color-ink)]"
                            : "border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:bg-[var(--color-surface)]"
                        }`}
                      >
                        <span className="flex items-center gap-1.5">
                          {/* Ink, not positive: positive is kept for a settled good outcome
                              (docs/design.md), and choosing an action is not one. */}
                          <svg className="w-3.5 h-3.5 text-[var(--color-ink)] shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
                          </svg>
                          <span>Redact PII (DLP Shield)</span>
                          {/* Tokens only, with no dark-mode variant: the design system is light-only
                              (color-scheme: light), and the old variant painted this chip dark green
                              on the light card whenever the OS was in dark mode. Neutral paper and
                              muted ink: a plan requirement is a fact, not an outcome, so it does
                              not take the positive "verdict" colour (docs/design.md). */}
                          <span className="ml-auto inline-flex items-center px-1.5 py-0.5 rounded border border-[var(--color-line)] text-[9px] font-mono font-semibold bg-[var(--color-surface)] text-[var(--color-muted)]">
                            Enterprise P2
                          </span>
                        </span>
                        <span className="block text-[10px] font-normal text-[var(--color-muted-light)] mt-0.5">
                          Sanitizes Aadhaar, PAN, Passports, SSN, Phone, Cards, and Secrets before forwarding
                        </span>
                      </button>
                    </div>
                  </div>

                  {/* Tier Sub-Option */}
                  {actionType === "tier" && (
                    <div className="pt-1">
                      <label className="block text-xs font-bold text-[var(--color-ink)]">
                        Select Capability Tier
                      </label>
                      <select
                        value={actionTier}
                        onChange={(e) => setActionTier(e.target.value)}
                        className="mt-1 w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 text-xs font-medium text-[var(--color-ink)]"
                      >
                        <option value="cheap">Cheap (Economy models — e.g. GPT-4o-mini, Gemini Flash)</option>
                        <option value="mid">Mid (Balanced models — e.g. DeepSeek-V3, Qwen-Plus)</option>
                        <option value="frontier">Frontier (Quality models — e.g. Claude 3.5 Sonnet, GPT-4o)</option>
                      </select>
                    </div>
                  )}

                  {/* Pin Model Sub-Option */}
                  {actionType === "pin" && (
                    <div className="pt-1">
                      <label className="block text-xs font-bold text-[var(--color-ink)]">
                        Model ID to Pin
                      </label>
                      <input
                        type="text"
                        value={actionPinModel}
                        onChange={(e) => setActionPinModel(e.target.value)}
                        placeholder="e.g. openai/gpt-4o-mini or anthropic/claude-3-5-haiku"
                        className="mt-1 w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-2 font-mono text-xs text-[var(--color-ink)]"
                      />
                    </div>
                  )}
                </div>
              </div>

              {/* Natural Language Live Preview */}
              <div className="mt-4 border-t border-[var(--color-line)] pt-3">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-bold uppercase tracking-wider text-[var(--color-muted-light)] font-mono">
                    Live Policy Summary
                  </span>
                </div>
                <div className="mt-1.5 flex flex-wrap items-center gap-2 text-xs font-medium text-[var(--color-ink)]">
                  <span>When</span>
                  <Stamp tone="other">{currentSummary.conditionText}</Stamp>
                  <span>&rarr;</span>
                  <Stamp tone={actionType === "deny" ? "agent" : "verdict"}>
                    {currentSummary.actionText}
                  </Stamp>
                </div>
              </div>
            </div>

            {/* Advanced Raw JSON DSL Accordion */}
            <div className="border-t border-[var(--color-line)] pt-3">
              <button
                type="button"
                onClick={() => setShowAdvancedJson((prev) => !prev)}
                className="flex items-center gap-2 text-xs font-bold text-[var(--color-muted)] hover:text-[var(--color-ink)]"
              >
                <svg
                  className={`w-3 h-3 transition-transform ${showAdvancedJson ? "rotate-90" : ""}`}
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                >
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M9 5l7 7-7 7" />
                </svg>
                <span>Advanced: Raw Policy JSON DSL</span>
              </button>

              {showAdvancedJson && (
                <div className="mt-2">
                  <textarea
                    id="rules"
                    value={rawJson}
                    onChange={(e) => {
                      setRawJson(e.target.value);
                      setJsonError(null);
                    }}
                    rows={6}
                    spellCheck={false}
                    className="w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-xs text-[var(--color-ink)] focus:border-[var(--color-ink)]"
                  />
                  {jsonError && (
                    <p role="alert" className="mt-1 text-xs font-bold text-[var(--color-accent)]">
                      {jsonError}
                    </p>
                  )}
                </div>
              )}
            </div>

            {/* Submit */}
            <div className="flex justify-end gap-3 pt-2">
              <Button type="submit" disabled={saving || !name.trim()}>
                {saving ? "Saving Policy…" : "Create Policy"}
              </Button>
            </div>
          </form>
        </Card>
      )}

      {/* Existing Policies List */}
      <div>
        <h3 className="mb-3 font-serif text-base font-bold text-[var(--color-ink)]">
          Active Policies ({policies.length})
        </h3>

        {loading ? (
          <Card className="p-10 text-center text-xs font-bold text-[var(--color-muted-light)]">
            Loading policies…
          </Card>
        ) : policies.length === 0 ? (
          <EmptyState
            title="No routing policies defined yet"
            description="Without a policy, every request is routed strictly on cost within its capability tier. Create a policy above to govern, pin, or exclude specific models."
          />
        ) : (
          <div className="space-y-4">
            {policies.map((policy) => (
              <Card
                key={policy.id}
                className="p-5 shadow-[2px_2px_0_0_var(--color-ink)] transition-all hover:bg-[var(--color-surface)]"
              >
                <div className="flex flex-wrap items-start justify-between gap-4">
                  <div>
                    <div className="flex items-center gap-2">
                      <h4 className="font-serif text-sm font-bold text-[var(--color-ink)]">
                        {policy.name}
                      </h4>
                      <Badge tone={policy.is_active ? "accent" : "neutral"} size="sm">
                        {policy.is_active ? "active" : "inactive"}
                      </Badge>
                    </div>
                    <p className="mt-0.5 text-[11px] font-medium text-[var(--color-muted-light)]">
                      Created {formatRelative(policy.created_at)}
                    </p>
                  </div>

                  {canWrite && (
                    <Button variant="danger" onClick={() => handleDelete(policy)} className="text-xs py-1 px-2.5">
                      Delete
                    </Button>
                  )}
                </div>

                {/* Human-Readable Rules Cards */}
                <div className="mt-4 space-y-2">
                  {policy.rules.map((rule, idx) => {
                    const desc = describeRule(rule);
                    return (
                      <div
                        key={idx}
                        className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3"
                      >
                        <div className="flex flex-wrap items-center gap-2 text-xs">
                          <span className="font-bold text-[var(--color-muted)]">IF:</span>
                          <Stamp tone="other">{desc.conditionText}</Stamp>
                          <span className="font-bold text-[var(--color-muted)]">&rarr; THEN:</span>
                          <Stamp tone={rule.then.deny ? "agent" : "verdict"}>
                            {desc.actionText}
                          </Stamp>
                        </div>
                      </div>
                    );
                  })}
                </div>

                {/* Inspect Raw DSL Accordion */}
                <details className="mt-3 text-xs text-[var(--color-muted-light)]">
                  <summary className="cursor-pointer font-mono text-[11px] hover:text-[var(--color-ink)]">
                    Inspect Raw JSON DSL
                  </summary>
                  <pre className="mt-2 overflow-x-auto rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] p-3 font-mono text-[11px] text-[var(--color-ink)]">
                    {JSON.stringify(policy.rules, null, 2)}
                  </pre>
                </details>
              </Card>
            ))}
          </div>
        )}
      </div>
    </>
  );
}
