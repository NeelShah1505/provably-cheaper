"use client";

export const dynamic = "force-dynamic";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  UNREACHABLE_LABELS,
  type ModelPrice,
  type ProviderCredential,
  type ProviderHealthResponse,
} from "@/lib/api";
import {
  getCatalogModelsForProvider,
  getAllCatalogModels,
} from "@/lib/models-catalogue";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Field,
  LoadFailureState,
  LoadingState,
  SectionHeader,
  UpgradeRequired,
  focusField,
} from "@/components/ui";
import { formatRelative } from "@/lib/format";
import { copyToClipboard as universalCopy } from "@/lib/clipboard";
import { useAuth } from "@/lib/auth-context";
import { describeLoadFailure, type LoadFailure } from "@/lib/load-failure";
import { SmartRoutingGuideModal } from "@/components/smart-routing-guide";
import { ModelModalityBadge } from "@/components/model-modality-badge";

const PROVIDERS = [
  "openai",
  "anthropic",
  "google",
  "vertex",
  "bedrock",
  "nvidia",
  "grok",
  "qwen",
  "zai",
  "minimax",
  "openrouter",
  "deepseek",
  "mistral",
  "groq",
  "moonshot",
  "custom",
] as const;

const PROVIDER_LABELS: Record<string, string> = {
  openai: "OpenAI",
  anthropic: "Anthropic",
  google: "Google Gemini",
  vertex: "Google Vertex AI",
  bedrock: "AWS Bedrock",
  nvidia: "NVIDIA NIM",
  grok: "xAI Grok",
  qwen: "Alibaba Qwen (DashScope)",
  zai: "Zhipu AI (GLM / Z.ai)",
  minimax: "MiniMax",
  openrouter: "OpenRouter",
  deepseek: "DeepSeek",
  mistral: "Mistral AI",
  groq: "Groq",
  moonshot: "Moonshot (Kimi)",
  custom: "Custom (OpenAI-compatible)",
};

function tierTone(tier: string): "accent" | "success" | "warn" | "neutral" {
  switch (tier) {
    case "frontier":
      return "accent";
    case "premium":
      return "warn";
    case "mid":
      return "neutral";
    default:
      return "success";
  }
}

function formatContext(ctx: number): string {
  if (ctx >= 1_000_000) return `${(ctx / 1_000_000).toFixed(0)}M`;
  return `${Math.round(ctx / 1_000)}k`;
}

function formatMc(mc: number): string {
  const usd = mc / 100_000_000;
  if (usd < 0.01) return `$${usd.toFixed(3)}`;
  return `$${usd.toFixed(2)}`;
}

/**
 * BYOK credential management and Reachable Models explorer.
 *
 * Stored keys are never shown again - the API returns only a four-character hint, because
 * the ciphertext is marked non-serialisable on the server. The Test button exists because
 * customers mistype keys constantly, and discovering that during a production request is
 * considerably worse than discovering it here.
 */
export default function ProvidersPage() {
  const { canWrite, planFeatures } = useAuth();
  const hasByok = planFeatures.byok === true;
  const [credentials, setCredentials] = useState<ProviderCredential[]>([]);
  const [models, setModels] = useState<ModelPrice[]>([]);
  const [loading, setLoading] = useState(true);
  // A failed *load* replaces the page (`failure`); a failed *action* is a banner (`error`).
  const [failure, setFailure] = useState<LoadFailure | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [testing, setTesting] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<Record<string, string>>({});
  const [health, setHealth] = useState<ProviderHealthResponse | null>(null);

  const [provider, setProvider] = useState<string>("openai");
  const [apiKey, setApiKey] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [label, setLabel] = useState("");
  const [saving, setSaving] = useState(false);

  // Model inspection states
  const [expandedProvider, setExpandedProvider] = useState<string | null>(null);
  const [showAddFormModels, setShowAddFormModels] = useState<boolean>(false);
  const [catalogFilter, setCatalogFilter] = useState<string>("all");
  const [catalogSearch, setCatalogSearch] = useState<string>("");
  const [drawerTier, setDrawerTier] = useState<string>("all");
  const [drawerSearch, setDrawerSearch] = useState<string>("");
  const [copiedModelId, setCopiedModelId] = useState<string | null>(null);
  const [showRoutingGuide, setShowRoutingGuide] = useState(false);

  function copyToClipboard(text: string) {
    void universalCopy(text);
    setCopiedModelId(text);
    setTimeout(() => setCopiedModelId(null), 2000);
  }

  async function load() {
    setFailure(null);
    try {
      const [response, modelsRes] = await Promise.all([
        api.listProviders(),
        api.models().catch(() => null),
      ]);
      setCredentials(response.providers);
      if (modelsRes?.models) {
        setModels(modelsRes.models);
      }
      // Best-effort: the health sweep is a nicety on top of the list, so a failure here
      // must not take the page down with it.
      api.providerHealth().then(setHealth).catch(() => setHealth(null));
    } catch (caught) {
      setFailure(describeLoadFailure(caught, "Could not load provider keys."));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    // A direct URL visit from an under-plan session shouldn't even fetch - the write
    // this page exists for is refused server-side anyway, and there's nothing to show.
    if (!hasByok) {
      setLoading(false);
      return;
    }
    void load();
  }, [hasByok]);

  async function handleAdd(event: React.FormEvent) {
    event.preventDefault();
    if (!apiKey.trim()) return;

    setSaving(true);
    try {
      await api.createProvider({
        provider,
        api_key: apiKey.trim(),
        base_url: baseUrl.trim() || undefined,
        label: label.trim() || undefined,
      });
      // Clear the key from component state immediately. It has been sent and encrypted;
      // there is no reason for it to linger in the browser.
      setApiKey("");
      setBaseUrl("");
      setLabel("");
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not save the key.");
    } finally {
      setSaving(false);
    }
  }

  async function handleTest(credential: ProviderCredential) {
    setTesting(credential.id);
    try {
      const result = await api.testProvider(credential.id);
      setTestResult((previous) => ({
        ...previous,
        [credential.id]: result.ok
          ? `Verified — the provider lists ${result.model_count ?? 0} models for this key`
          : (result.error ?? "Failed"),
      }));
      await load();
    } catch (caught) {
      setTestResult((previous) => ({
        ...previous,
        [credential.id]:
          caught instanceof ApiError ? caught.message : "Test failed",
      }));
    } finally {
      setTesting(null);
    }
  }

  async function handleDelete(credential: ProviderCredential) {
    const confirmed = window.confirm(
      `Remove the ${credential.provider} key? Requests will fall back to shared models or fail if none are available.`,
    );
    if (!confirmed) return;

    try {
      await api.deleteProvider(credential.id);
      await load();
    } catch (caught) {
      setError(caught instanceof ApiError ? caught.message : "Could not remove the key.");
    }
  }

  if (!hasByok) {
    return (
      <>
        <SectionHeader
          title="Provider keys"
          description="Bring your own keys and settle directly with each provider - we never mark up their pricing."
        />
        <UpgradeRequired feature="Provider keys (BYOK)" requiredPlan="Pro" />
      </>
    );
  }

  if (failure) {
    return (
      <>
        <SectionHeader
          title="Provider keys"
          description="Bring your own keys and settle directly with each provider - we never mark up their pricing."
        />
        <LoadFailureState
          failure={failure}
          onRetry={() => {
            setLoading(true);
            void load();
          }}
          feature="Provider keys (BYOK)"
          requiredPlan="Pro"
        />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        title="Provider keys"
        description="Bring your own keys and settle directly with each provider - we never mark up their pricing. Keys are encrypted with AES-256-GCM and never returned to the browser."
        action={
          <button
            type="button"
            onClick={() => setShowRoutingGuide(true)}
            className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-[2px_2px_0_0_var(--color-ink)] hover:bg-[var(--color-surface2)] transition-all cursor-pointer"
          >
            <svg className="w-3.5 h-3.5 text-[var(--color-accent)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
              <circle cx="12" cy="12" r="10" />
              <path d="M12 16v-4M12 8h.01" />
            </svg>
            How routing works
          </button>
        }
      />

      {error && (
        <div className="mb-6">
          <ErrorState message={error} />
        </div>
      )}

      <ProviderHealthPanel health={health} />

      {canWrite ? (
      <Card className="mb-6 p-5">
        <form onSubmit={handleAdd} className="space-y-4">
          <div className="grid gap-4 sm:grid-cols-2">
            <div>
              <label
                htmlFor="provider"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Provider
              </label>
              <select
                id="provider"
                value={provider}
                onChange={(event) => setProvider(event.target.value)}
                className="mt-1.5 w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-2 text-sm text-[var(--color-ink)]"
              >
                {PROVIDERS.map((id) => (
                  <option key={id} value={id}>
                    {PROVIDER_LABELS[id] || id}
                  </option>
                ))}
              </select>
            </div>

            <Field
              label="Label"
              id="label"
              value={label}
              onChange={setLabel}
              placeholder="Optional (e.g. production)"
            />
          </div>

          {/* Live Reachable Models Preview for the Selected Provider */}
          {(() => {
            const selectedProviderModels = getCatalogModelsForProvider(provider, models);
            const isProviderConfigured = credentials.some((c) => c.provider === provider);
            // The gateway's verdict, not "a key exists": a key reaches only what its
            // provider lists for it and still answers (reachability review, round 2).
            const reachableCount = selectedProviderModels.filter((m) => m.is_reachable).length;
            if (selectedProviderModels.length === 0) return null;
            return (
              <div className="rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4 shadow-[1px_1px_0_var(--shadow-color)]">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--color-line)] pb-3">
                  <div className="flex items-center gap-2.5">
                    <span
                      className={`flex h-2.5 w-2.5 rounded-full ${
                        isProviderConfigured
                          ? "bg-[var(--color-positive)] animate-pulse"
                          : "bg-[var(--color-accent)]"
                      }`}
                    />
                    <div>
                      <span className="text-xs font-bold text-[var(--color-ink)]">
                        {selectedProviderModels.length} Models Available on {PROVIDER_LABELS[provider] || provider}
                      </span>
                      <div className="text-[11px] text-[var(--color-muted)] font-mono">
                        {isProviderConfigured ? (
                          <span className="inline-flex items-center gap-1 text-[var(--color-positive)] font-semibold">
                            <svg className="w-3 h-3 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                              <polyline points="20 6 9 17 4 12" />
                            </svg>
                            Key active - {reachableCount} of {selectedProviderModels.length} models reachable for your key
                          </span>
                        ) : (
                          <span>
                            Enter your key below to make these {selectedProviderModels.length} models reachable
                          </span>
                        )}
                      </div>
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => setShowAddFormModels(!showAddFormModels)}
                    className="font-mono text-xs font-bold text-[var(--color-accent)] hover:underline flex items-center gap-1"
                  >
                    {showAddFormModels ? (
                      <span className="inline-flex items-center gap-1">
                        Hide Model Table
                        <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                          <polyline points="18 15 12 9 6 15" />
                        </svg>
                      </span>
                    ) : (
                      <span className="inline-flex items-center gap-1">
                        Inspect All Models
                        <svg className="w-3 h-3" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                          <polyline points="6 9 12 15 18 9" />
                        </svg>
                      </span>
                    )}
                  </button>
                </div>

                {/* Model ID preview chips with 1-click copy */}
                <div className="mt-3 flex flex-wrap gap-1.5">
                  {selectedProviderModels.slice(0, showAddFormModels ? undefined : 8).map((m) => {
                    const isCopied = copiedModelId === m.model_id;
                    return (
                      <button
                        key={m.model_id}
                        type="button"
                        onClick={() => copyToClipboard(m.model_id)}
                        title="Click to copy model ID"
                        className="inline-flex items-center gap-1.5 rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2.5 py-1 font-mono text-[11px] text-[var(--color-ink)] shadow-[1px_1px_0_var(--shadow-color)] hover:border-[var(--color-ink)] transition-colors cursor-pointer"
                      >
                        <span className="font-bold">{m.model_id}</span>
                        <span className="text-[10px] text-[var(--color-muted)]">
                          · {formatMc(m.blended_per_mtok_mc)}/M
                        </span>
                        {isCopied ? (
                          <svg className="w-3 h-3 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                            <polyline points="20 6 9 17 4 12" />
                          </svg>
                        ) : (
                          <svg className="w-3 h-3 text-[var(--color-muted-light)]" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z" />
                          </svg>
                        )}
                      </button>
                    );
                  })}
                  {!showAddFormModels && selectedProviderModels.length > 8 && (
                    <button
                      type="button"
                      onClick={() => setShowAddFormModels(true)}
                      className="inline-flex items-center rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2 py-1 font-mono text-[11px] font-bold text-[var(--color-accent)] hover:underline"
                    >
                      +{selectedProviderModels.length - 8} more models…
                    </button>
                  )}
                </div>

                {showAddFormModels && (
                  <div className="mt-3.5 overflow-x-auto scrollbar-none rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)]">
                    <table className="w-full text-left font-mono text-xs">
                      <thead className="border-b border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)]">
                        <tr>
                          <th className="px-2.5 sm:px-3 py-2 font-medium">Model ID</th>
                          <th className="px-2.5 sm:px-3 py-2 font-medium">Tier</th>
                          <th className="px-2.5 sm:px-3 py-2 font-medium">Context</th>
                          <th className="px-2.5 sm:px-3 py-2 font-medium">Blended Price</th>
                          <th className="px-2.5 sm:px-3 py-2 font-medium">Capabilities</th>
                          <th className="px-2.5 sm:px-3 py-2 font-medium text-right">Copy Model ID</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[var(--color-line)] text-[var(--color-ink)]">
                        {selectedProviderModels.map((m) => (
                          <tr key={m.model_id} className="hover:bg-[var(--color-surface2)]/60">
                            <td className="px-2.5 sm:px-3 py-2 font-bold">
                              <div>{m.model_id}</div>
                              {m.description && (
                                <div className="text-[10px] font-normal text-[var(--color-muted)]">
                                  {m.description}
                                </div>
                              )}
                            </td>
                            <td className="px-2.5 sm:px-3 py-2">
                              <Badge size="sm" tone={tierTone(m.tier)}>{m.tier}</Badge>
                            </td>
                            <td className="px-2.5 sm:px-3 py-2 text-[var(--color-muted)]">
                              {formatContext(m.context_window)}
                            </td>
                            <td className="px-2.5 sm:px-3 py-2">
                              {formatMc(m.blended_per_mtok_mc)} / Mtok
                            </td>
                            <td className="px-2.5 sm:px-3 py-2">
                              <ModelModalityBadge
                                modelId={m.model_id}
                                supportsVision={m.supports_vision}
                                supportsTools={m.supports_tools}
                                compact
                              />
                            </td>
                            <td className="px-3 py-2 text-right">
                              <button
                                type="button"
                                onClick={() => copyToClipboard(m.model_id)}
                                title="Copy model identifier for API calls"
                                className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-0.5 text-[10px] hover:border-[var(--color-ink)] transition-colors"
                              >
                                {copiedModelId === m.model_id ? "Copied ID!" : "Copy Model ID"}
                              </button>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            );
          })()}

          {provider === "vertex" ? (
            <div>
              <label
                htmlFor="api-key"
                className="block text-sm font-medium text-[var(--color-muted)]"
              >
                Service account JSON key
              </label>
              <textarea
                id="api-key"
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                required
                rows={8}
                spellCheck={false}
                placeholder={'{\n  "type": "service_account",\n  "project_id": "...",\n  "private_key": "-----BEGIN PRIVATE KEY-----...",\n  "client_email": "...@....iam.gserviceaccount.com"\n}'}
                className="mt-1.5 w-full rounded-[var(--radius)] border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-2 font-mono text-xs text-[var(--color-ink)]"
              />
              <p className="mt-1.5 text-xs text-[var(--color-muted)]">
                Paste the full contents of the key file downloaded from your GCP service
                account - not an API key. Region defaults to <code>us-central1</code>; add
                an <code>&quot;aegis_region&quot;</code> field to the JSON to use a
                different one. Encrypted at rest, never returned to the browser.
              </p>
            </div>
          ) : (
            <Field
              label="API key"
              id="api-key"
              type="password"
              value={apiKey}
              onChange={setApiKey}
              required
              hint="Encrypted at rest. Only the last four characters are ever displayed again."
            />
          )}

          {provider === "zai" && (
            <div className="space-y-1.5">
              <Field
                label="Base URL (Optional)"
                id="base-url"
                value={baseUrl}
                onChange={setBaseUrl}
                placeholder="https://api.z.ai/api/paas/v4"
                hint="Default is International (https://api.z.ai/api/paas/v4). If using a Mainland China account, select Mainland China below."
              />
              <div className="flex items-center gap-2 pt-1 text-xs">
                <span className="text-[var(--color-muted)]">Endpoint:</span>
                <button
                  type="button"
                  onClick={() => setBaseUrl("https://api.z.ai/api/paas/v4")}
                  className={`rounded px-2 py-0.5 font-mono text-[11px] border transition-colors ${
                    !baseUrl || baseUrl === "https://api.z.ai/api/paas/v4"
                      ? "border-[var(--color-ink)] bg-[var(--color-surface2)] font-bold text-[var(--color-ink)]"
                      : "border-[var(--color-line)] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  }`}
                >
                  International (z.ai)
                </button>
                <button
                  type="button"
                  onClick={() => setBaseUrl("https://open.bigmodel.cn/api/paas/v4")}
                  className={`rounded px-2 py-0.5 font-mono text-[11px] border transition-colors ${
                    baseUrl === "https://open.bigmodel.cn/api/paas/v4"
                      ? "border-[var(--color-ink)] bg-[var(--color-surface2)] font-bold text-[var(--color-ink)]"
                      : "border-[var(--color-line)] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                  }`}
                >
                  Mainland China (bigmodel.cn)
                </button>
              </div>
            </div>
          )}

          {provider === "custom" && (
            <Field
              label="Base URL"
              id="base-url"
              value={baseUrl}
              onChange={setBaseUrl}
              required
              placeholder="https://my-endpoint.example.com/v1"
              hint="Any OpenAI-compatible endpoint: vLLM, Together, Azure OpenAI, or your own proxy."
            />
          )}

          <Button type="submit" disabled={saving || !apiKey.trim()}>
            {saving ? "Saving…" : "Add key"}
          </Button>
        </form>
      </Card>
      ) : (
        <Card className="mb-6 p-5">
          <p className="text-xs font-medium text-[var(--color-muted-light)]">
            Only an owner or admin can add, test, or remove provider keys - these are live
            credentials billed directly by the provider. Ask one of them to make changes.
          </p>
        </Card>
      )}

      {/* Configured Keys Card */}
      <Card className="mb-8">
        <div className="border-b border-[var(--color-line)] px-5 py-4 flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-sm font-bold text-[var(--color-ink)]">Active Provider Keys</h2>
            <p className="text-xs text-[var(--color-muted-light)]">
              Keys stored in your organisation. Click &ldquo;Reachable Models&rdquo; on any key to inspect all models it unlocks.
            </p>
          </div>
          <span className="font-mono text-xs text-[var(--color-muted)]">
            {credentials.length} {credentials.length === 1 ? "provider configured" : "providers configured"}
          </span>
        </div>

        {loading ? (
          <LoadingState bare label="Loading provider keys…" />
        ) : credentials.length === 0 ? (
          <EmptyState
            title="No provider keys"
            description={
              canWrite
                ? "Without your own keys, free-tier requests run on our shared models. Add a key to use the full model range and settle directly with the provider."
                : "Without your own keys, free-tier requests run on our shared models. An owner or admin can add a key to use the full model range and settle directly with the provider."
            }
            action={
              canWrite ? (
                <Button onClick={() => focusField("api-key")}>Add a provider key</Button>
              ) : undefined
            }
          />
        ) : (
          <ul className="divide-y divide-[var(--color-line)]">
            {credentials.map((credential) => {
              const credentialModels = getCatalogModelsForProvider(credential.provider, models);
              const isExpanded = expandedProvider === credential.provider;
              // Counted from the gateway's `is_reachable`: every catalogue model of a
              // configured provider used to count as reachable, Gemini 2.5 for a Google
              // project that gets 404 for it included (reachability review, round 2).
              const reachableModels = credentialModels.filter((m) => m.is_reachable);
              const inTier = (list: typeof credentialModels, tier: "cheap" | "mid" | "frontier") =>
                list.filter((m) =>
                  tier === "frontier" ? m.tier === "frontier" || m.tier === "premium" : m.tier === tier,
                ).length;
              const t1 = inTier(reachableModels, "cheap");
              const t2 = inTier(reachableModels, "mid");
              const t3 = inTier(reachableModels, "frontier");

              return (
                <li key={credential.id} className="p-5">
                  <div className="flex flex-wrap items-center justify-between gap-4">
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-sm font-bold text-[var(--color-ink)]">
                          {PROVIDER_LABELS[credential.provider] || credential.provider}
                        </span>
                        <span className="font-mono text-xs text-[var(--color-muted-light)]">
                          ({credential.provider})
                        </span>
                        {credential.is_default && <Badge tone="accent">default</Badge>}
                        {credential.last_test_ok === true && <Badge tone="success">verified</Badge>}
                        {credential.last_test_ok === false && (
                          <Badge tone="danger">failing</Badge>
                        )}
                      </div>
                      <div className="mt-1 text-xs text-[var(--color-muted-light)]">
                        <span className="tabular font-mono">{credential.key_hint ?? "••••"}</span>
                        {credential.label && <> · {credential.label}</>}
                        {credential.base_url && <> · {credential.base_url}</>}
                        <> · added {formatRelative(credential.created_at)}</>
                      </div>
                      {testResult[credential.id] && (
                        <div className="mt-1.5 text-xs text-[var(--color-muted)]">
                          {testResult[credential.id]}
                        </div>
                      )}
                    </div>

                    {/* flex-wrap, not shrink-0: the models toggle plus Test and Remove are
                        about 450px wide, and at phone width they pushed the page 101px
                        sideways (caught by the 390px smoke check). */}
                    <div className="flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        aria-expanded={isExpanded}
                        onClick={() =>
                          setExpandedProvider(isExpanded ? null : credential.provider)
                        }
                        className="inline-flex items-center gap-2 rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs font-mono font-medium text-[var(--color-ink)] hover:border-[var(--color-ink)] hover:bg-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)] transition-all cursor-pointer"
                      >
                        <span className="flex h-2 w-2 rounded-full bg-[var(--color-positive)]" />
                        <span>Reachable ({reachableModels.length})</span>
                        <span className="text-[10px] text-[var(--color-muted)] border-l border-[var(--color-line-dark)] pl-1.5">
                          T1:{t1} · T2:{t2} · T3:{t3}
                        </span>
                        <span className="text-[10px] text-[var(--color-muted-light)] flex items-center">
                          {isExpanded ? (
                            <svg className="w-2.5 h-2.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                              <polyline points="18 15 12 9 6 15" />
                            </svg>
                          ) : (
                            <svg className="w-2.5 h-2.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2.5">
                              <polyline points="6 9 12 15 18 9" />
                            </svg>
                          )}
                        </span>
                      </button>

                      {canWrite && (
                        <>
                          <Button
                            variant="secondary"
                            onClick={() => handleTest(credential)}
                            disabled={testing === credential.id}
                          >
                            {testing === credential.id ? "Testing…" : "Test"}
                          </Button>
                          <Button variant="danger" onClick={() => handleDelete(credential)}>
                            Remove
                          </Button>
                        </>
                      )}
                    </div>
                  </div>

                  {/* Collapsible Reachable Models Drawer for this Credential */}
                  {isExpanded && (
                    <div className="mt-4 rounded-xl border border-[var(--color-line)] bg-[var(--color-surface2)] p-4 shadow-[1px_1px_0_var(--shadow-color)]">
                      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--color-line)] pb-3 mb-3">
                        <div>
                          <h3 className="text-xs font-bold text-[var(--color-ink)]">
                            Models via {PROVIDER_LABELS[credential.provider] || credential.provider}
                          </h3>
                          <p className="text-[11px] text-[var(--color-muted-light)]">
                            Grouped by the three price tiers routing chooses between. Each badge is the gateway&rsquo;s answer for this key: reachable, or why not; tier counts are reachable models.
                          </p>
                        </div>
                        <div className="flex items-center gap-1.5">
                          <span className="rounded bg-[var(--color-positive-bg)] text-[var(--color-positive)] border border-[var(--color-positive)]/30 px-2 py-0.5 font-mono text-[10px] font-bold">
                            Tier 1: {t1}
                          </span>
                          <span className="rounded bg-[var(--color-amber-bg)] text-[var(--color-amber)] border border-[var(--color-amber)]/30 px-2 py-0.5 font-mono text-[10px] font-bold">
                            Tier 2: {t2}
                          </span>
                          <span className="rounded bg-[var(--color-accent-bg)] text-[var(--color-accent)] border border-[var(--color-accent)]/30 px-2 py-0.5 font-mono text-[10px] font-bold">
                            Tier 3: {t3}
                          </span>
                          <Badge tone={reachableModels.length > 0 ? "success" : "neutral"}>
                            {reachableModels.length} {reachableModels.length === 1 ? "model ready" : "models ready"}
                          </Badge>
                        </div>
                      </div>

                      {/* Filter Bar inside Reachable Models Drawer */}
                      <div className="flex flex-wrap items-center justify-between gap-2.5 mb-3 bg-[var(--color-surface)] p-2.5 rounded-lg border border-[var(--color-line)]">
                        <div className="flex flex-wrap items-center gap-1">
                          <button
                            type="button"
                            onClick={() => setDrawerTier("all")}
                            className={`rounded-md px-2 py-1 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                              drawerTier === "all"
                                ? "bg-[var(--color-ink)] text-[var(--color-surface)]"
                                : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                            }`}
                          >
                            All ({credentialModels.length})
                          </button>
                          <button
                            type="button"
                            onClick={() => setDrawerTier("cheap")}
                            className={`rounded-md px-2 py-1 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                              drawerTier === "cheap"
                                ? "bg-[var(--color-positive)] text-[var(--color-surface)]"
                                : "text-[var(--color-positive)] hover:bg-[var(--color-positive-bg)]/50"
                            }`}
                          >
                            Tier 1 · Economy ({inTier(credentialModels, "cheap")})
                          </button>
                          <button
                            type="button"
                            onClick={() => setDrawerTier("mid")}
                            className={`rounded-md px-2 py-1 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                              drawerTier === "mid"
                                ? "bg-[var(--color-amber)] text-[var(--color-surface)]"
                                : "text-[var(--color-amber)] hover:bg-[var(--color-amber-bg)]/50"
                            }`}
                          >
                            Tier 2 · Balanced ({inTier(credentialModels, "mid")})
                          </button>
                          <button
                            type="button"
                            onClick={() => setDrawerTier("frontier")}
                            className={`rounded-md px-2 py-1 font-mono text-[10px] font-bold transition-colors cursor-pointer ${
                              drawerTier === "frontier"
                                ? "bg-[var(--color-accent)] text-[var(--color-surface)]"
                                : "text-[var(--color-accent)] hover:bg-[var(--color-accent-bg)]/50"
                            }`}
                          >
                            Tier 3 · Frontier ({inTier(credentialModels, "frontier")})
                          </button>
                        </div>

                        <div className="relative min-w-[160px] flex-1 max-w-xs">
                          <input
                            type="text"
                            placeholder="Filter models..."
                            value={drawerSearch}
                            onChange={(e) => setDrawerSearch(e.target.value)}
                            className="w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-1 text-xs text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                          />
                          {drawerSearch && (
                            <button
                              type="button"
                              onClick={() => setDrawerSearch("")}
                              className="absolute right-2 top-1/2 -translate-y-1/2 text-xs font-bold text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                            >
                              Clear
                            </button>
                          )}
                        </div>
                      </div>

                      {(() => {
                        const drawerFilteredModels = credentialModels.filter((m) => {
                          if (drawerTier === "cheap" && m.tier !== "cheap") return false;
                          if (drawerTier === "mid" && m.tier !== "mid") return false;
                          if (drawerTier === "frontier" && m.tier !== "frontier" && m.tier !== "premium") return false;
                          if (drawerSearch.trim() && !m.model_id.toLowerCase().includes(drawerSearch.toLowerCase().trim())) {
                            return false;
                          }
                          return true;
                        });

                        if (credentialModels.length === 0) {
                          return (
                            <p className="text-xs font-mono text-[var(--color-muted)] py-2">
                              No predefined model IDs catalogued for {credential.provider}. Custom endpoint models will pass through transparently.
                            </p>
                          );
                        }

                        if (drawerFilteredModels.length === 0) {
                          return (
                            <p className="text-xs font-mono text-[var(--color-muted)] py-4 text-center">
                              No models matched the selected tier or search filter.
                            </p>
                          );
                        }

                        return (
                          <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
                            {drawerFilteredModels.map((m) => (
                              <div
                                key={m.model_id}
                                className="flex flex-col justify-between rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-3 hover:border-[var(--color-ink)] transition-all shadow-[1px_1px_0_var(--shadow-color)]"
                              >
                                <div>
                                  <div className="flex items-start justify-between gap-1">
                                    <span className="font-mono text-xs font-bold text-[var(--color-ink)] break-all">
                                      {m.model_id}
                                    </span>
                                    <Badge size="sm" tone={tierTone(m.tier)}>{m.tier}</Badge>
                                  </div>
                                  <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[11px] font-mono text-[var(--color-muted)]">
                                    <span>{formatContext(m.context_window)} ctx</span>
                                    <span>·</span>
                                    <span className="font-bold text-[var(--color-ink)]">
                                      {formatMc(m.blended_per_mtok_mc)} / Mtok
                                    </span>
                                  </div>
                                  <div className="mt-2">
                                    <ModelModalityBadge
                                      modelId={m.model_id}
                                      supportsVision={m.supports_vision}
                                      supportsTools={m.supports_tools}
                                      compact
                                    />
                                  </div>
                                </div>

                              <div className="mt-3 pt-2 border-t border-[var(--color-line)] flex items-center justify-between">
                                {m.is_reachable ? (
                                  <span className="text-[10px] font-mono text-[var(--color-positive)] flex items-center gap-1">
                                    <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />
                                    Reachable
                                  </span>
                                ) : (
                                  <span className="text-[10px] font-mono text-[var(--color-muted)] flex items-center gap-1">
                                    <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-muted-light)]" />
                                    {m.unreachable_reason
                                      ? UNREACHABLE_LABELS[m.unreachable_reason]
                                      : "Not reachable"}
                                  </span>
                                )}
                                <button
                                  type="button"
                                  onClick={() => copyToClipboard(m.model_id)}
                                  title="Copy exact model ID to paste into your API requests or code"
                                  className="font-mono text-[11px] font-medium text-[var(--color-accent)] hover:underline"
                                >
                                  {copiedModelId === m.model_id ? (
                                    <span className="inline-flex items-center gap-1 text-[var(--color-positive)] font-bold">
                                      <svg className="w-2.5 h-2.5 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                                        <polyline points="20 6 9 17 4 12" />
                                      </svg>
                                      Copied Model ID
                                    </span>
                                  ) : (
                                    "Copy Model ID"
                                  )}
                                </button>
                              </div>
                            </div>
                          ))}
                        </div>
                      );
                    })()}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </Card>

      {/* Provider Catalog & Reachability Explorer */}
      <Card className="mb-6 p-5">
        <div className="flex flex-wrap items-baseline justify-between gap-2 border-b border-[var(--color-line)] pb-4">
          <div>
            <h2 className="text-sm font-bold text-[var(--color-ink)]">Provider Reachability & Model Catalogue</h2>
            <p className="text-xs text-[var(--color-muted-light)]">
              Browse models across all supported providers. Green badges indicate models ready to route with your BYOK keys.
            </p>
          </div>
          <div className="w-full sm:w-64">
            <input
              type="text"
              value={catalogSearch}
              onChange={(e) => setCatalogSearch(e.target.value)}
              placeholder="Search models (e.g. glm, nemotron, qwen)…"
              className="w-full rounded-lg border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-3 py-1.5 text-xs text-[var(--color-ink)] placeholder-[var(--color-muted-light)] font-mono focus:outline-none focus:border-[var(--color-ink)]"
            />
          </div>
        </div>

        {/* Provider filter chips */}
        {(() => {
          const allCatalogModels = getAllCatalogModels(models);
          const configuredModelsCount = allCatalogModels.filter((m) =>
            credentials.some((c) => c.provider === m.provider),
          ).length;

          return (
            <div className="mt-4 flex flex-wrap gap-1.5">
              <button
                type="button"
                onClick={() => setCatalogFilter("all")}
                className={`rounded-full px-3 py-1 font-mono text-[11px] font-bold transition-colors ${
                  catalogFilter === "all"
                    ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                    : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:bg-[var(--color-surface)]"
                }`}
              >
                All Providers ({allCatalogModels.length})
              </button>
              <button
                type="button"
                onClick={() => setCatalogFilter("configured")}
                className={`rounded-full px-3 py-1 font-mono text-[11px] font-bold transition-colors ${
                  catalogFilter === "configured"
                    ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                    : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:bg-[var(--color-surface)]"
                }`}
              >
                Configured Only ({configuredModelsCount})
              </button>
              {PROVIDERS.filter((p) => p !== "custom").map((p) => {
                const count = allCatalogModels.filter((m) => m.provider === p).length;
                if (count === 0) return null;
                const isConfigured = credentials.some((c) => c.provider === p);
                return (
                  <button
                    key={p}
                    type="button"
                    onClick={() => setCatalogFilter(p)}
                    className={`inline-flex items-center gap-1.5 rounded-full px-3 py-1 font-mono text-[11px] font-bold transition-colors ${
                      catalogFilter === p
                        ? "bg-[var(--color-ink)] text-[var(--color-surface)] shadow-[1px_1px_0_var(--shadow-color)]"
                        : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:bg-[var(--color-surface)]"
                    }`}
                  >
                    {isConfigured && <span className="h-1.5 w-1.5 rounded-full bg-[var(--color-positive)]" />}
                    <span>{PROVIDER_LABELS[p] || p}</span>
                    <span className="text-[10px] text-[var(--color-muted-light)]">({count})</span>
                  </button>
                );
              })}
            </div>
          );
        })()}

        {/* Filtered Models Table */}
        {(() => {
          const allCatalogModels = getAllCatalogModels(models);
          const filteredModels = allCatalogModels.filter((m) => {
            if (catalogFilter === "configured") {
              if (!credentials.some((c) => c.provider === m.provider)) return false;
            } else if (catalogFilter !== "all" && m.provider !== catalogFilter) {
              return false;
            }
            if (catalogSearch.trim()) {
              const query = catalogSearch.toLowerCase();
              return (
                m.model_id.toLowerCase().includes(query) ||
                m.display_name.toLowerCase().includes(query) ||
                m.provider.toLowerCase().includes(query) ||
                (PROVIDER_LABELS[m.provider] || "").toLowerCase().includes(query) ||
                (m.description && m.description.toLowerCase().includes(query))
              );
            }
            return true;
          });

          if (filteredModels.length === 0) {
            return (
              <div className="py-8 text-center text-xs font-mono text-[var(--color-muted)]">
                No models matched the search query or provider filter.
              </div>
            );
          }

          return (
            <div className="mt-4 overflow-x-auto scrollbar-none rounded-xl border border-[var(--color-line)] bg-[var(--color-surface)]">
              <table className="w-full text-left font-mono text-xs">
                <thead className="border-b border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)]">
                  <tr>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Model ID</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Provider</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Tier</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Context</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Pricing</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium">Reachability</th>
                    <th className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-medium text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-[var(--color-line)] text-[var(--color-ink)]">
                  {filteredModels.map((m) => {
                    const isConfigured = credentials.some((c) => c.provider === m.provider);
                    return (
                      <tr key={m.model_id} className="hover:bg-[var(--color-surface2)]/50 transition-colors">
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 font-bold">
                          <div className="flex items-center gap-2">
                            <span>{m.model_id}</span>
                            <ModelModalityBadge
                              modelId={m.model_id}
                              supportsChat={m.supports_chat}
                              supportsVision={m.supports_vision}
                              supportsTools={m.supports_tools}
                            />
                          </div>
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5">
                          <span className="capitalize">{m.provider}</span>
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5">
                          <Badge size="sm" tone={tierTone(m.tier)}>{m.tier}</Badge>
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 text-[var(--color-muted)]">
                          {formatContext(m.context_window)}
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5">
                          <div className="flex flex-col">
                            <span>{formatMc(m.blended_per_mtok_mc)}/Mtok</span>
                            <span className="text-[10px] text-[var(--color-muted)]">
                              in: {formatMc(m.input_per_mtok_mc)} | out: {formatMc(m.output_per_mtok_mc)}
                            </span>
                          </div>
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5">
                          {m.is_reachable ? (
                            <Badge tone="success" size="sm">Reachable</Badge>
                          ) : m.unreachable_reason ? (
                            <Badge tone="neutral" size="sm">
                              {UNREACHABLE_LABELS[m.unreachable_reason]}
                            </Badge>
                          ) : isConfigured ? (
                            <Badge tone="neutral" size="sm">Configured</Badge>
                          ) : (
                            <Badge tone="neutral" size="sm">Needs Key</Badge>
                          )}
                        </td>
                        <td className="px-2.5 sm:px-3.5 py-2 sm:py-2.5 text-right">
                          <div className="flex items-center justify-end gap-2">
                            <button
                              type="button"
                              onClick={() => copyToClipboard(m.model_id)}
                              className="font-mono text-xs font-medium text-[var(--color-accent)] hover:underline"
                            >
                              {copiedModelId === m.model_id ? (
                                <span className="inline-flex items-center gap-1 text-[var(--color-positive)] font-bold">
                                  <svg className="w-2.5 h-2.5 text-[var(--color-positive)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="3">
                                    <polyline points="20 6 9 17 4 12" />
                                  </svg>
                                  Copied
                                </span>
                              ) : (
                                "Copy"
                              )}
                            </button>
                            {!isConfigured && canWrite && (
                              <button
                                type="button"
                                onClick={() => {
                                  setProvider(m.provider);
                                  window.scrollTo({ top: 0, behavior: "smooth" });
                                }}
                                className="font-mono text-xs font-bold text-[var(--color-ink)] hover:underline"
                              >
                                + Add Key
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          );
        })()}
      </Card>
      {showRoutingGuide && (
        <SmartRoutingGuideModal
          onClose={() => setShowRoutingGuide(false)}
          models={models}
          configuredProviders={credentials.map((c) => c.provider)}
        />
      )}
    </>
  );
}

/**
 * The system check: what the last background sweep found.
 *
 * Three states, kept deliberately distinct - reachable, unreachable, and *unchecked*.
 * Collapsing "we have not looked" into "it failed" would put a red mark against a key that
 * may be perfectly fine, which is exactly the kind of false alarm that teaches people to
 * ignore a health display.
 */
function ProviderHealthPanel({ health }: { health: ProviderHealthResponse | null }) {
  if (!health || !health.totals || health.totals.credentials === 0) return null;

  const { totals, checked_at, interval_hours } = health;
  const allGood = totals.unreachable === 0 && totals.unchecked === 0;

  return (
    <Card className="mb-6 p-5">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-sm font-bold text-[var(--color-ink)]">System check</h2>
        <p className="font-mono text-[11px] text-[var(--color-muted-light)]">
          {checked_at
            ? `last checked ${formatRelative(checked_at)}`
            : "no check has run yet"}
          {interval_hours ? ` · every ${interval_hours}h` : null}
        </p>
      </div>

      <p className="mt-1 text-xs font-medium text-[var(--color-muted-light)]">
        {allGood
          ? `All ${totals.credentials} configured ${totals.credentials === 1 ? "key" : "keys"} were reachable at the last check.`
          : `${totals.reachable} of ${totals.credentials} configured keys reachable across ${totals.providers} ${totals.providers === 1 ? "provider" : "providers"}.`}
      </p>

      <div className="mt-4 flex flex-wrap gap-2">
        {health.providers.map((row) => {
          const tone =
            row.unreachable > 0 ? "danger" : row.unchecked > 0 ? "warn" : "success";
          const detail =
            row.unreachable > 0
              ? `${row.unreachable} unreachable`
              : row.unchecked > 0
                ? `${row.unchecked} unchecked`
                : `${row.reachable} reachable`;
          return (
            <span
              key={row.provider}
              className="inline-flex items-center gap-2 rounded-full border border-[var(--color-line)] bg-[var(--color-surface2)] px-3 py-1"
            >
              <span className="font-mono text-[11px] font-bold text-[var(--color-ink)]">
                {row.provider}
              </span>
              <Badge tone={tone} size="sm">
                {detail}
              </Badge>
            </span>
          );
        })}
      </div>

      {totals.unreachable > 0 && (
        <p className="mt-3 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
          An unreachable key is usually a typo, a rotated secret, or an account out of
          quota. Routing skips it and uses another provider where one can serve the
          request, which may cost more. Use Test below for the exact error.
        </p>
      )}
    </Card>
  );
}
