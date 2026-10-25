"use client";

import Link from "next/link";
import { useState } from "react";
import { ErrorState } from "@/components/ui";
import { getApiUrl, type ApiErrorBody } from "@/lib/api";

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
 * settled outcome) and ochre for the provider's model (a third party). Small text on a
 * tinted box is ink or muted, never muted-light: muted-light on the positive tint is
 * 3.2:1, below WCAG AA's 4.5:1, while muted is 6.8:1.
 *
 * Since A-058 the page really reaches the production gateway, so its failures are public
 * too: they are told in plain words, never as the raw response body (a proxy's HTML error
 * page, or the deserialiser's own text).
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

/**
 * Models the saving can be priced as: current ids the gateway's pricing table carries
 * with a dated, verified price (metering/pricing.rs; migration 0027 for Gemini). The page
 * used to offer Gemini 1.5 Pro, retired and priced UNVERIFIED, and `claude-3-5-sonnet`, a
 * bare alias of Claude Sonnet 4.5 that put the old id on the result. The price itself
 * always comes from the gateway, never from here, so a price correction there reaches the
 * page with no change to it.
 */
const MODELS = [
  ["openai/gpt-4o", "GPT-4o"],
  ["openai/gpt-4o-mini", "GPT-4o mini"],
  ["anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5"],
  ["google/gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview"],
] as const;

/** What the gateway's `POST /api/compression/preview` answers. */
interface CompressionPreview {
  tokens_before: number;
  tokens_after: number;
  tokens_saved: number;
  savings_percent: number;
  /** The model's input price; 0 when the pricing table has no price for it. */
  input_rate_per_mtok_mc?: number;
  cost_saved_mc: number;
  cost_saved_usd: string;
  model: string;
  prompt_before: string;
  prompt_after: string;
  techniques: Record<string, number>;
  /** `kinds` has one entry per hit: `timestamp` or `uuid` (engine/cache_bust.rs). */
  cache_bust: { detected: boolean; occurrences: number; kinds?: string[] };
}

/** Shown when the request never got an answer: the gateway is down, or unreachable. */
const UNREACHABLE = "Could not reach the Aegis gateway. Try again in a moment.";
/** Shown when the gateway answered 2xx with something that is not a preview. */
const UNREADABLE =
  "The gateway answered with something this page could not read. Try again in a moment.";
/** Longest gateway message shown as is; the envelope's messages are one sentence. */
const MAX_MESSAGE_LENGTH = 200;

/**
 * What the visitor reads when the preview fails with HTTP `status`.
 *
 * The gateway's error envelope (`ApiErrorBody`, lib/api.ts) is written for people, so its
 * message is used, capped. Anything else is a fixed sentence for the status. The raw body
 * is never shown: in front of the gateway a reverse proxy answers some failures itself
 * (nginx's HTML 413 page, with its server banner), and the preview's JSON extractor
 * rejects malformed messages in its own plain-text wording.
 */
function failureMessage(status: number, body: string): string {
  try {
    const message = (JSON.parse(body) as Partial<ApiErrorBody>)?.error?.message;
    if (typeof message === "string" && message.trim()) {
      const text = message.trim();
      return text.length > MAX_MESSAGE_LENGTH ? `${text.slice(0, MAX_MESSAGE_LENGTH - 1)}…` : text;
    }
  } catch {
    // Not JSON: fall through to the status.
  }
  switch (status) {
    case 400:
    case 422:
      return `The compressor could not read these messages (HTTP ${status}). Each one needs a role and a content, like the example.`;
    case 413:
      return "That conversation is too large for the preview (HTTP 413). Try a shorter one.";
    case 429:
      return "Too many previews in a short time (HTTP 429). Wait a moment and try again.";
    default:
      return `The preview failed (HTTP ${status}). Try again in a moment.`;
  }
}

/** True when `body` has the fields this page renders, so a stray 2xx cannot crash it. */
function isPreview(body: unknown): body is CompressionPreview {
  if (typeof body !== "object" || body === null) return false;
  const preview = body as Partial<CompressionPreview>;
  return (
    typeof preview.tokens_before === "number" &&
    typeof preview.tokens_after === "number" &&
    typeof preview.tokens_saved === "number" &&
    typeof preview.savings_percent === "number" &&
    typeof preview.cost_saved_usd === "string" &&
    typeof preview.model === "string" &&
    typeof preview.techniques === "object" &&
    preview.techniques !== null &&
    typeof preview.cache_bust?.detected === "boolean" &&
    typeof preview.cache_bust.occurrences === "number"
  );
}

const CACHE_BUST_KINDS: Record<string, [one: string, many: string]> = {
  timestamp: ["a timestamp", "timestamps"],
  uuid: ["a UUID", "UUIDs"],
};

/**
 * What the cache-busting scan found, in words: "a timestamp", "2 timestamps and a UUID".
 * Counted from `kinds`, so it names only what was found; without `kinds` (an older
 * gateway) it says "dynamic values" and gives the two kinds the scan looks for as examples.
 */
function describeCacheBust({ occurrences, kinds }: CompressionPreview["cache_bust"]): string {
  if (!kinds?.length) {
    return occurrences === 1
      ? "a dynamic value (such as a timestamp or a UUID)"
      : `${occurrences} dynamic values (such as timestamps or UUIDs)`;
  }
  const counts = new Map<string, number>();
  for (const kind of kinds) counts.set(kind, (counts.get(kind) ?? 0) + 1);
  const parts = Array.from(counts, ([kind, count]) => {
    const [one, many] = CACHE_BUST_KINDS[kind] ?? ["a dynamic value", "dynamic values"];
    return count === 1 ? one : `${count} ${many}`;
  });
  const last = parts.pop();
  return parts.length === 0 ? `${last}` : `${parts.join(", ")} and ${last}`;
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
      let res: Response;
      try {
        res = await fetch(`${getApiUrl()}/api/compression/preview`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ messages, model }),
        });
      } catch {
        // fetch rejects only when no answer came back at all: the browser's own wording
        // ("Failed to fetch", "Load failed") tells a visitor nothing.
        setError(UNREACHABLE);
        return;
      }
      if (!res.ok) {
        setError(failureMessage(res.status, await res.text().catch(() => "")));
        return;
      }
      const body: unknown = await res.json().catch(() => null);
      if (!isPreview(body)) {
        setError(UNREADABLE);
        return;
      }
      setResult(body);
    } finally {
      setLoading(false);
    }
  }

  const techniquesApplied = result
    ? Object.values(result.techniques).filter((count) => count > 0).length
    : 0;
  // The gateway prices an unknown model at 0, which would read as "$0.000000 saved" next
  // to a real token saving. Absent (an older gateway) counts as priced.
  const priced = result?.input_rate_per_mtok_mc !== 0;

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
          {/* grid-cols-1 is minmax(0, 1fr), not an auto track: without it an unbroken run
              in the output (a URL, a minified JSON line) widened the card past a phone's
              screen. min-w-0 lets each column shrink below its content too. */}
          <div className="grid grid-cols-1 gap-6 lg:grid-cols-2">
            {/* Input */}
            <div className="flex min-w-0 flex-col gap-4">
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
                className="w-full resize-none rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-3 font-mono text-xs leading-relaxed text-[var(--color-ink)] placeholder:text-[var(--color-muted)] focus:border-[var(--color-accent)] focus:outline-none"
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
              {error && (
                <div className="[overflow-wrap:anywhere]">
                  <ErrorState message={error} />
                </div>
              )}
            </div>

            {/* Results */}
            <div className="flex min-w-0 flex-col gap-4">
              {/* One live region that exists before the results do, so screen readers
                  hear that they arrived; a region inserted with its content is often
                  not announced. Errors announce themselves (ErrorState is an alert). */}
              <p className="sr-only" aria-live="polite">
                {loading
                  ? "Running the compressor."
                  : result
                    ? `Preview ready: ${result.tokens_saved.toLocaleString()} tokens saved, ${result.savings_percent.toFixed(1)}%.`
                    : ""}
              </p>
              {!result && (
                <div className="flex min-h-[400px] flex-1 items-center justify-center rounded-xl border-[1.5px] border-dashed border-[var(--color-muted-light)] bg-[var(--color-surface2)] p-8 text-center text-sm font-semibold text-[var(--color-muted)]">
                  Results will appear here after you run the compressor
                </div>
              )}
              {result && (
                <>
                  {/* The saving is the verdict; before and after are plain figures. On a
                      phone the verdict takes its own row: three tiles in a row leave a
                      seven-digit count no room. */}
                  <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
                    <Figure
                      label="Tokens saved"
                      value={result.tokens_saved.toLocaleString()}
                      sub={`${result.savings_percent.toFixed(1)}%`}
                      verdict
                      className="col-span-2 sm:col-span-1"
                    />
                    <Figure label="Before" value={result.tokens_before.toLocaleString()} sub="tokens" />
                    <Figure label="After" value={result.tokens_after.toLocaleString()} sub="tokens" />
                  </div>

                  {/* Cost saved: a settled outcome, hence the positive token. With no price on
                      file there is no outcome to state, so the box stays plain paper. */}
                  <div
                    className={`rounded-xl border-[1.5px] p-4 text-center shadow-[2px_2px_0_var(--shadow-color)] ${
                      priced
                        ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]"
                        : "border-[var(--color-ink)] bg-[var(--color-surface2)]"
                    }`}
                  >
                    <p className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted)]">
                      Cost saved per request
                    </p>
                    {priced ? (
                      <p className="tabular mt-1 font-serif text-3xl font-bold text-[var(--color-positive)] [overflow-wrap:anywhere]">
                        ${result.cost_saved_usd}
                      </p>
                    ) : (
                      <p className="mt-1 text-sm font-bold text-[var(--color-ink)]">
                        No price on file for this model
                      </p>
                    )}
                    <p className="mt-2 flex flex-wrap items-center justify-center gap-2 text-xs font-medium text-[var(--color-muted)]">
                      <span>{priced ? "at" : "for"}</span>
                      {/* The provider's model: ochre marks the third party, as on the
                          stamps, while the id itself is ink (the ochre stamp text is
                          3.7:1 on paper, below AA for 10 px type). */}
                      <span className="max-w-full rounded-sm border-[1.5px] border-[var(--color-ochre)] bg-[var(--color-surface)] px-2 py-0.5 font-mono text-[11px] font-bold text-[var(--color-ink)] [overflow-wrap:anywhere]">
                        {result.model}
                      </span>
                      <span>
                        {priced ? "rates · " : ""}
                        {techniquesApplied} compression technique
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
                      {/* Amber marks it (border, icon); the words stay ink, since amber
                          text on the amber tint is 4.0:1. */}
                      <p className="flex items-center gap-1.5 font-bold text-[var(--color-ink)]">
                        <svg
                          aria-hidden="true"
                          className="h-4 w-4 shrink-0 text-[var(--color-amber)]"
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
                        Your system prompt contains {describeCacheBust(result.cache_bust)}, which{" "}
                        {result.cache_bust.occurrences === 1 ? "changes" : "change"} on every
                        request. The provider&apos;s prefix cache never matches it, so you pay
                        full price for tokens that could have been cached.
                      </p>
                    </div>
                  )}

                  {/* Compressed output */}
                  <div className="max-h-64 overflow-auto rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] p-4">
                    <p className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted)]">
                      Compressed output
                    </p>
                    {/* Breaks anywhere: the compressor minifies JSON into one long line,
                        and a URL or a token has no space to wrap at either. */}
                    <pre className="mt-2 whitespace-pre-wrap font-mono text-xs leading-relaxed text-[var(--color-ink)] [overflow-wrap:anywhere]">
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
  className = "",
}: {
  label: string;
  value: string;
  sub: string;
  /** The saving itself, in the positive token; the other figures stay in ink. */
  verdict?: boolean;
  className?: string;
}) {
  return (
    <div
      className={`min-w-0 rounded-xl border-[1.5px] p-3 text-center shadow-[2px_2px_0_var(--shadow-color)] sm:p-4 ${
        verdict
          ? "border-[var(--color-positive)] bg-[var(--color-positive-bg)]"
          : "border-[var(--color-ink)] bg-[var(--color-surface2)]"
      } ${className}`}
    >
      {/* Muted, not muted-light: 10 px on these tints needs AA's 4.5:1. */}
      <p className="font-mono text-[10px] font-bold uppercase tracking-[0.14em] text-[var(--color-muted)]">
        {label}
      </p>
      <p
        className={`tabular mt-1 font-serif text-xl font-bold [overflow-wrap:anywhere] ${
          verdict ? "text-[var(--color-positive)]" : "text-[var(--color-ink)]"
        }`}
      >
        {value}
      </p>
      <p className="text-xs font-medium text-[var(--color-muted)]">{sub}</p>
    </div>
  );
}
