"use client";

import Link from "next/link";
import { useState } from "react";
import { ErrorState, Stamp } from "@/components/ui";
import { getApiUrl } from "@/lib/api";

/**
 * Public compression preview: paste a conversation, see what the real compressor saves.
 *
 * The preview is fetched from the same gateway as every other page, through `getApiUrl()`
 * (audit A-058). The page used to read a variable of its own, `NEXT_PUBLIC_AEGIS_GATEWAY_URL`,
 * that nothing set, and so called `http://localhost:8080` wherever it was deployed; the
 * Content-Security-Policy refuses that origin everywhere but a developer's machine, so the
 * demo could not work in production at all.
 *
 * Colours are the design tokens of `app/globals.css` only (docs/design.md): the hero sits
 * bare on the desk, the tool is one sheet of paper, red is kept for the one action, amber
 * for the cache-busting warning (something to attend to), positive for the saving (a
 * settled outcome) and ochre for the provider's model (a third party).
 */

const EXAMPLE_MESSAGES = [
  {
    role: "system",
    content:
      "You are a helpful assistant. You help users with coding questions. You are a helpful assistant. You help users with coding questions.",
  },
  {
    role: "user",
    content: "Can you help me optimize this Python function?",
  },
  {
    role: "assistant",
    content:
      "Of course! Please share the function and I'll help you optimize it.",
  },
  {
    role: "user",
    content:
      "def process_data(data):\n    result = []\n    for item in data:\n        if item > 0:\n            result.append(item * 2)\n    return result",
  },
];

const MODELS = [
  ["openai/gpt-4o", "GPT-4o"],
  ["openai/gpt-4o-mini", "GPT-4o mini"],
  ["anthropic/claude-3-5-sonnet", "Claude 3.5 Sonnet"],
  ["google/gemini-1.5-pro", "Gemini 1.5 Pro"],
] as const;

/** What the gateway's `POST /api/compression/preview` answers. */
interface CompressionPreview {
  tokens_before: number;
  tokens_after: number;
  tokens_saved: number;
  savings_percent: number;
  cost_saved_mc: number;
  cost_saved_usd: string;
  model: string;
  prompt_before: string;
  prompt_after: string;
  techniques: Record<string, number>;
  cache_bust: { detected: boolean; occurrences: number };
}

export default function CompressPage() {
  const [input, setInput] = useState(JSON.stringify(EXAMPLE_MESSAGES, null, 2));
  const [result, setResult] = useState<CompressionPreview | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [model, setModel] = useState<string>(MODELS[0][0]);

  async function runPreview() {
    setLoading(true);
    setError(null);
    setResult(null);

    let messages: unknown;
    try {
      messages = JSON.parse(input);
      if (!Array.isArray(messages)) throw new Error("Must be an array");
    } catch {
      setError("Invalid JSON - paste a messages array like the example.");
      setLoading(false);
      return;
    }

    try {
      const res = await fetch(`${getApiUrl()}/api/compression/preview`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ messages, model }),
      });
      if (!res.ok) {
        const text = await res.text();
        throw new Error(text || `HTTP ${res.status}`);
      }
      setResult((await res.json()) as CompressionPreview);
    } catch (caught: unknown) {
      setError(caught instanceof Error ? caught.message : "Request failed");
    } finally {
      setLoading(false);
    }
  }

  const techniquesApplied = result
    ? Object.values(result.techniques).filter((count) => count > 0).length
    : 0;

  return (
    <div className="space-y-10 pb-10 text-[var(--color-paper-on-desk)]">
      {/* Hero: bare on the desk, so the -on-desk text trio (docs/design.md) */}
      <section className="mx-auto max-w-3xl pt-4 text-center sm:pt-8">
        <span className="inline-flex items-center rounded-full border border-[var(--color-desk-line)] bg-[var(--color-desk-raised)] px-3.5 py-1 font-mono text-[11px] font-bold uppercase tracking-[0.16em] text-[var(--color-muted-on-desk)]">
          No account required
        </span>
        <h1 className="mt-5 text-balance text-3xl font-bold tracking-tight text-[var(--color-paper-on-desk)] sm:text-5xl">
          See your real token savings
        </h1>
        <p className="mx-auto mt-4 max-w-2xl text-base font-semibold leading-relaxed text-[var(--color-muted-on-desk)] sm:text-lg">
          Paste any OpenAI-format conversation. Aegis runs its actual compression pipeline
          and shows you exactly how many tokens, and dollars, it would save.
        </p>
      </section>

      {/* The tool: one sheet of paper on the desk */}
      <section className="mx-auto max-w-5xl">
        <div className="rounded-3xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-5 text-[var(--color-ink)] shadow-[4px_4px_0_var(--shadow-color)] sm:p-8">
          <div className="grid gap-6 lg:grid-cols-2">
            {/* Input */}
            <div className="flex flex-col gap-4">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <label
                  htmlFor="compress-messages"
                  className="text-xs font-bold uppercase tracking-wider text-[var(--color-ink)]"
                >
                  Messages (JSON array)
                </label>
                <label className="flex items-center gap-2 text-[11px] font-bold text-[var(--color-muted)]">
                  <span>Priced as</span>
                  <select
                    value={model}
                    onChange={(event) => setModel(event.target.value)}
                    className="rounded-md border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] px-2.5 py-1.5 text-xs font-bold text-[var(--color-ink)] focus:border-[var(--color-accent)] focus:outline-none"
                  >
                    {MODELS.map(([id, label]) => (
                      <option key={id} value={id}>
                        {label}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              <textarea
                id="compress-messages"
                value={input}
                onChange={(event) => setInput(event.target.value)}
                rows={18}
                spellCheck={false}
                className="w-full resize-none rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-3 font-mono text-xs leading-relaxed text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)] focus:border-[var(--color-accent)] focus:outline-none"
                placeholder='[{"role": "user", "content": "..."}]'
              />
              <button
                type="button"
                onClick={runPreview}
                disabled={loading}
                className="btn-accent w-full text-sm disabled:cursor-not-allowed disabled:opacity-50"
              >
                {loading ? "Running compressor…" : "Preview compression →"}
              </button>
              {error && <ErrorState message={error} />}
            </div>

            {/* Results */}
            <div className="flex flex-col gap-4">
              {!result && (
                <div className="flex min-h-[400px] flex-1 items-center justify-center rounded-xl border-[1.5px] border-dashed border-[var(--color-muted-light)] bg-[var(--color-surface2)] p-8 text-center text-sm font-semibold text-[var(--color-muted)]">
                  Results will appear here after you run the compressor
                </div>
              )}
              {result && (
                <>
                  {/* The saving is the verdict; before and after are plain figures */}
                  <div className="grid grid-cols-3 gap-3">
                    <Figure
                      label="Tokens saved"
                      value={result.tokens_saved.toLocaleString()}
                      sub={`${result.savings_percent.toFixed(1)}%`}
                      verdict
                    />
                    <Figure label="Before" value={result.tokens_before.toLocaleString()} sub="tokens" />
                    <Figure label="After" value={result.tokens_after.toLocaleString()} sub="tokens" />
                  </div>

                  {/* Cost saved: a settled outcome, hence the positive token */}
                  <div className="rounded-xl border-[1.5px] border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-4 text-center shadow-[2px_2px_0_var(--shadow-color)]">
                    <p className="eyebrow-accent">Cost saved per request</p>
                    <p className="tabular mt-1 font-serif text-3xl font-bold text-[var(--color-positive)]">
                      ${result.cost_saved_usd}
                    </p>
                    <p className="mt-2 flex flex-wrap items-center justify-center gap-2 text-xs font-medium text-[var(--color-muted)]">
                      <span>at</span>
                      <Stamp tone="other">{result.model}</Stamp>
                      <span>
                        rates · {techniquesApplied} compression technique
                        {techniquesApplied !== 1 ? "s" : ""} applied
                      </span>
                    </p>
                  </div>

                  {/* Cache-busting: something to attend to, hence amber */}
                  {result.cache_bust.detected && (
                    <div
                      role="status"
                      className="rounded-xl border-[1.5px] border-[var(--color-amber)] bg-[var(--color-amber-bg)] p-4 text-sm"
                    >
                      <p className="flex items-center gap-1.5 font-bold text-[var(--color-amber)]">
                        <svg
                          aria-hidden="true"
                          className="h-4 w-4 shrink-0"
                          fill="none"
                          viewBox="0 0 24 24"
                          stroke="currentColor"
                        >
                          <path
                            strokeLinecap="round"
                            strokeLinejoin="round"
                            strokeWidth="2"
                            d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                          />
                        </svg>
                        <span>Cache-busting pattern detected</span>
                      </p>
                      <p className="mt-1 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                        Your system prompt contains {result.cache_bust.occurrences} dynamic value
                        {result.cache_bust.occurrences !== 1 ? "s" : ""} (a timestamp, a UUID) that
                        invalidate the provider&apos;s prefix cache on every request, so you pay full
                        price for tokens that could have been cached.
                      </p>
                    </div>
                  )}

                  {/* Compressed output */}
                  <div className="max-h-64 overflow-auto rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] p-4">
                    <p className="eyebrow-accent">Compressed output</p>
                    <pre className="mt-2 whitespace-pre-wrap font-mono text-xs leading-relaxed text-[var(--color-ink)]">
                      {result.prompt_after || "(no change)"}
                    </pre>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>
      </section>

      {/* Call to action, bare on the desk */}
      <section className="text-center">
        <p className="text-sm font-semibold text-[var(--color-muted-on-desk)]">
          Ready to apply this to all your production traffic automatically?
        </p>
        <Link
          href="/signup"
          className="mt-4 inline-flex items-center gap-2 rounded-lg border border-[var(--color-accent-dark)] bg-[var(--color-accent)] px-7 py-3 text-sm font-bold text-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] transition-all hover:bg-[var(--color-accent-dark)] active:scale-95"
        >
          Get started free →
        </Link>
      </section>
    </div>
  );
}

/** One figure of the result: a mono eyebrow, a serif number and its unit. */
function Figure({
  label,
  value,
  sub,
  verdict = false,
}: {
  label: string;
  value: string;
  sub: string;
  /** The saving itself, in the positive token; the other figures stay in ink. */
  verdict?: boolean;
}) {
  return (
    <div
      className={`rounded-xl border-[1.5px] p-4 text-center shadow-[2px_2px_0_var(--shadow-color)] ${
        verdict
          ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]"
          : "border-[var(--color-ink)] bg-[var(--color-surface2)]"
      }`}
    >
      <p className="font-mono text-[10px] font-bold uppercase tracking-[0.14em] text-[var(--color-muted-light)]">
        {label}
      </p>
      <p
        className={`tabular mt-1 font-serif text-xl font-bold ${
          verdict ? "text-[var(--color-positive)]" : "text-[var(--color-ink)]"
        }`}
      >
        {value}
      </p>
      <p className="text-xs font-medium text-[var(--color-muted)]">{sub}</p>
    </div>
  );
}
