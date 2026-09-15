"use client";

import { useEffect, useState } from "react";
import {
  api,
  ApiError,
  type ProviderCredential,
  type ProviderHealthResponse,
} from "@/lib/api";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Field,
  SectionHeader,
  UpgradeRequired,
} from "@/components/ui";
import { formatRelative } from "@/lib/format";
import { useAuth } from "@/lib/auth-context";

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

/**
 * BYOK credential management.
 *
 * Stored keys are never shown again — the API returns only a four-character hint, because
 * the ciphertext is marked non-serialisable on the server. The Test button exists because
 * customers mistype keys constantly, and discovering that during a production request is
 * considerably worse than discovering it here.
 */
export default function ProvidersPage() {
  const { canWrite, planFeatures } = useAuth();
  const hasByok = planFeatures.byok === true;
  const [credentials, setCredentials] = useState<ProviderCredential[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [testing, setTesting] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<Record<string, string>>({});
  const [health, setHealth] = useState<ProviderHealthResponse | null>(null);

  const [provider, setProvider] = useState<string>("openai");
  const [apiKey, setApiKey] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [label, setLabel] = useState("");
  const [saving, setSaving] = useState(false);

  async function load() {
    try {
      const response = await api.listProviders();
      setCredentials(response.providers);
      // Best-effort: the health sweep is a nicety on top of the list, so a failure here
      // must not take the page down with it.
      api.providerHealth().then(setHealth).catch(() => setHealth(null));
      setError(null);
    } catch (caught) {
      setError(
        caught instanceof ApiError ? caught.message : "Could not load provider keys.",
      );
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    // A direct URL visit from an under-plan session shouldn't even fetch — the write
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
        [credential.id]: result.ok ? "Working" : (result.error ?? "Failed"),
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
          description="Bring your own keys and settle directly with each provider — we never mark up their pricing."
        />
        <UpgradeRequired feature="Provider keys (BYOK)" requiredPlan="Pro" />
      </>
    );
  }

  return (
    <>
      <SectionHeader
        title="Provider keys"
        description="Bring your own keys and settle directly with each provider — we never mark up their pricing. Keys are encrypted with AES-256-GCM and never returned to the browser."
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
              placeholder="Optional — e.g. production"
            />
          </div>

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
                account — not an API key. Region defaults to <code>us-central1</code>; add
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
            Only an owner or admin can add, test, or remove provider keys — these are live
            credentials billed directly by the provider. Ask one of them to make changes.
          </p>
        </Card>
      )}

      <Card>
        {loading ? (
          <p className="px-6 py-10 text-center text-sm text-[var(--color-muted-light)]">
            Loading…
          </p>
        ) : credentials.length === 0 ? (
          <EmptyState
            title="No provider keys"
            description="Without your own keys, free-tier requests run on our shared models. Add a key to use the full model range and settle directly with the provider."
          />
        ) : (
          <ul className="divide-y divide-[var(--color-line)]">
            {credentials.map((credential) => (
              <li
                key={credential.id}
                className="flex flex-wrap items-center justify-between gap-4 px-5 py-4"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="text-sm text-[var(--color-ink)]">
                      {credential.provider}
                    </span>
                    {credential.is_default && <Badge tone="accent">default</Badge>}
                    {/* `success`, not `accent`: accent is the same terracotta family as
                        `danger`, so "verified" and "failing" read as near-identical chips
                        at a glance — the exact opposite of what a status badge is for. */}
                    {credential.last_test_ok === true && <Badge tone="success">verified</Badge>}
                    {credential.last_test_ok === false && (
                      <Badge tone="danger">failing</Badge>
                    )}
                  </div>
                  <div className="mt-1 text-xs text-[var(--color-muted-light)]">
                    <span className="tabular">{credential.key_hint ?? "••••"}</span>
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

                {canWrite && (
                  <div className="flex shrink-0 gap-2">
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
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </Card>
    </>
  );
}

/**
 * The system check: what the last background sweep found.
 *
 * Three states, kept deliberately distinct — reachable, unreachable, and *unchecked*.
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
        <h3 className="text-sm font-bold text-[var(--color-ink)]">System check</h3>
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
          quota. Routing skips it and falls back to another provider — which still works,
          but costs more than the key you configured. Use Test below for the exact error.
        </p>
      )}
    </Card>
  );
}
