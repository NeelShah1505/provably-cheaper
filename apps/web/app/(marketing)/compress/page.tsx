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

/**
 * The conversation the box starts with.
 *
 * Chosen to exercise the stages that can run on a short paste: the system prompt carries a
 * timestamp (the cache-busting scan finds it), and the tool result carries terminal colour
 * codes, a redrawn progress bar and a pretty-printed JSON payload — the three things the
 * lossless pass removes. A four-line chat, which is what used to be here, now honestly
 * reports almost nothing, because compaction only runs on a conversation that will not fit.
 */
const EXAMPLE_MESSAGES = [
  {
    role: "system",
    content:
      "You are a deployment assistant for Northwind Logistics. Current time: 2026-10-27T04:12:09Z. Request id: 7f3c1a90-2b4e-4d81-9c55-ab1e3f77c201. Always cite the service name.",
  },
  { role: "user", content: "The checkout service looks unhealthy. Pull the deploy status." },
  {
    role: "assistant",
    content: null,
    tool_calls: [
      {
        id: "call_1",
        type: "function",
        function: { name: "get_deploy_status", arguments: '{"service":"checkout"}' },
      },
    ],
  },
  {
    role: "tool",
    tool_call_id: "call_1",
    content:
      "\u001b[1;32m==>\u001b[0m fetching rollout for \u001b[36mcheckout\u001b[0m\n[#     ] 10%\r[##    ] 25%\r[####  ] 60%\r[######] 100%\n{\n    \"service\": \"checkout\",\n    \"revision\": \"checkout-7f9c2d1\",\n    \"replicas\": {\n        \"desired\": 6,\n        \"ready\": 4,\n        \"crashlooping\": 2\n    },\n    \"last_event\": \"readiness probe failed: HTTP 503 on /healthz\",\n    \"since\": \"2026-10-27T03:58:11Z\"\n}",
  },
  { role: "user", content: "Why are two replicas crashlooping?" },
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
  // The smallest window in the list, and the only one a pasteable conversation can overflow.
  // Compaction runs only when the conversation does not fit, and the others start at 128k
  // tokens — roughly half a megabyte of text, more than this form will carry. Described
  // relatively rather than by its token count, so the label cannot go stale the way this
  // page's hard-coded model lists did before.
  ["qwen/qwen-max", "Qwen Max (smallest window)"],
] as const;

/**
 * What the gateway's `POST /api/compression/preview` answers.
 *
 * The two stages arrive apart on purpose. Lossless runs on every request Aegis serves;
 * compaction runs only when the conversation does not fit the model's window. A page that
 * reported one number could not say which happened, and the honest answer for a conversation
 * that fits is "nothing was compacted" — see `compression_preview_body` in the gateway.
 */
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
  /** The model's context window; null when the pricing table has no row for it. */
  context_window?: number | null;
  /** Input tokens this model can take once the output allowance and margin are set aside. */
  input_budget_tokens?: number | null;
  /** True when the conversation fitted without compaction, so only lossless ran. */
  fits_window: boolean;
  stages: {
    lossless: { applied: boolean; tokens_saved: number; tool_outputs_cleaned: number };
    compaction: {
      applied: boolean;
      tokens_saved: number;
      turns_compacted: number;
      state_lines: number;
      /** Even the minimal request does not fit: compaction refused rather than mangle it. */
      does_not_fit: boolean;
    };
  };
  prompt_before: string;
  prompt_after: string;
  /** `kinds` has one entry per hit: `timestamp` or `uuid` (engine/cache_bust.rs). */
  cache_bust: { detected: boolean; occurrences: number; kinds?: string[] };
}

/** Shown when the request never got an answer: the gateway is down, or unreachable. */
const UNREACHABLE = "Could not reach the Aegis gateway. Try again in a moment.";
/** Shown when the gateway answered 2xx with something that is not a preview. */
const UNREADABLE =
  "The gateway answered with something this page could not read. Try again in a moment.";
/**
 * Shown when a web application firewall ate the request.
 *
 * The WAF in front of the gateway refuses a body over roughly half a megabyte, and it does
 * so with an HTML page under HTTP **200** — so neither `res.ok` nor the status tells us
 * anything, and the generic "could not read" message sent a visitor looking for a fault that
 * is not theirs. Detected by the HTML, since that is the only signal it gives us.
 */
const BLOCKED_TOO_LARGE =
  "That conversation is too large to send to the preview — a firewall in front of the " +
  "gateway caps the request at about half a megabyte. Paste a shorter conversation, or pick " +
  "the smallest-window model so a smaller paste still overflows it.";

/** True when a 2xx body is an HTML error page from something in front of the gateway. */
function looksLikeHtml(body: string): boolean {
  const head = body.slice(0, 200).toLowerCase();
  return head.includes("<html") || head.includes("<!doctype html");
}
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
    typeof preview.fits_window === "boolean" &&
    typeof preview.stages?.lossless?.tokens_saved === "number" &&
    typeof preview.stages?.compaction?.tokens_saved === "number" &&
    typeof preview.stages.compaction.applied === "boolean" &&
    typeof preview.cache_bust?.detected === "boolean" &&
    typeof preview.cache_bust.occurrences === "number"
  );
}

/**
 * What Aegis actually does to a prompt, in the order it does it.
 *
 * These are the engine's own stages (`engine::compression` and its `lossless` and `state`
 * modules), not a marketing list: each row names the pass, says what it removes and what it
 * is forbidden from touching. `stage` ties a row to the live result, so the same list doubles
 * as the report — a technique that did nothing on your conversation says so.
 */
const TECHNIQUES: {
  id: string;
  stage: "lossless" | "compaction" | "detect";
  title: string;
  what: string;
  safety: string;
}[] = [
  {
    id: "ansi",
    stage: "lossless",
    title: "Terminal escape codes",
    what:
      "Colour, bold and cursor-movement sequences in tool output. They cost tokens and carry nothing a model can read.",
    safety: "Byte-for-byte reversible in meaning; prose, code and indentation are untouched.",
  },
  {
    id: "progress",
    stage: "lossless",
    title: "Carriage-return progress bars",
    what:
      "A build or download that redraws one line keeps only the segment a terminal would actually show, instead of every frame of it.",
    safety: "Only the frames a terminal already discarded are dropped.",
  },
  {
    id: "json",
    stage: "lossless",
    title: "Insignificant JSON whitespace",
    what:
      "Pretty-printed API responses and config files in tool results are minified — whitespace between tokens only.",
    safety:
      "Works on bytes, so keys keep their order and numbers their exact spelling. Strings are copied as they are.",
  },
  {
    id: "turns",
    stage: "compaction",
    title: "The oldest middle turns",
    what:
      "When the conversation will not fit, the oldest turns in the middle are the first to go — never the task, never the recent past.",
    safety:
      "System prompts, the first user turn and the latest turn are pinned. A tool call and its results move together, so the request stays one a provider accepts.",
  },
  {
    id: "state",
    stage: "compaction",
    title: "A verbatim state block",
    what:
      "What the removed turns contained does not vanish: their constraints, decisions, identifiers and figures are quoted into a block that takes their place.",
    safety:
      "Extractive, never generated. Every line can be found in your original, so nothing can be invented and no constraint softened. It is added as a user message, never a system one.",
  },
  {
    id: "stride",
    stage: "compaction",
    title: "Cache-aligned cuts",
    what:
      "How much is removed moves in strides, so the compacted prefix is identical from one turn to the next until the next stride.",
    safety:
      "Keeps the provider's own prompt cache matching on compacted conversations, instead of forfeiting the discount every turn.",
  },
  {
    id: "refuse",
    stage: "compaction",
    title: "Refuse rather than mangle",
    what:
      "If even the task, the state block and the latest turn will not fit, compaction stops and reports it.",
    safety:
      "Aegis routes to a model with a larger window instead of silently dropping what matters.",
  },
  {
    id: "cache-bust",
    stage: "detect",
    title: "Cache-busting patterns",
    what:
      "A timestamp, UUID or nonce in your system prompt is found and reported — it changes every request, so the provider's prefix cache never matches it.",
    safety: "Detect only. Aegis never edits your system prompt to fix this; it tells you.",
  },
];

const STAGE_LABEL: Record<string, string> = {
  lossless: "Always runs",
  compaction: "Only to fit the window",
  detect: "Detect only",
};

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
      // Read as text first: a 2xx that is not a preview may be a proxy's or a firewall's
      // own HTML page, and that distinction is the difference between a useful message and
      // a shrug.
      const text = await res.text().catch(() => "");
      let body: unknown = null;
      try {
        body = JSON.parse(text) as unknown;
      } catch {
        // Not JSON: handled below.
      }
      if (!isPreview(body)) {
        setError(looksLikeHtml(text) ? BLOCKED_TOO_LARGE : UNREADABLE);
        return;
      }
      setResult(body);
    } finally {
      setLoading(false);
    }
  }

  // The gateway prices an unknown model at 0, which would read as "$0.000000 saved" next
  // to a real token saving. Absent (an older gateway) counts as priced.
  const priced = result?.input_rate_per_mtok_mc !== 0;
  // Which stages actually did something here. Named, not counted: "2 techniques applied"
  // told a visitor nothing, while "lossless only, your conversation fits" is the answer.
  const stagesRun = result
    ? [
        result.stages.lossless.applied ? "lossless" : null,
        result.stages.compaction.applied ? "compaction" : null,
      ].filter((s): s is string => s !== null)
    : [];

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
                {/* "Priced as" undersold it: since the preview runs the real engine, the
                    model decides the context window too, and the window is what decides
                    whether compaction runs at all. */}
                <label
                  className="flex items-center gap-2 text-[11px] font-bold text-[var(--color-muted)]"
                  title="The model sets both the context window compaction is measured against and the input rate the saving is priced at."
                >
                  <span>Model</span>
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

                  {/* Which stage did the work. This is the part the old page could not say:
                      it ran a compressor that rewrote everything unconditionally, so a
                      conversation that already fitted still reported a large saving. */}
                  <div className="rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] p-4">
                    <p className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted)]">
                      Where it came from
                    </p>
                    <dl className="mt-3 space-y-2.5">
                      <Stage
                        label="Lossless"
                        note="runs on every request"
                        tokens={result.stages.lossless.tokens_saved}
                        detail={
                          result.stages.lossless.tool_outputs_cleaned > 0
                            ? `${result.stages.lossless.tool_outputs_cleaned} tool output${
                                result.stages.lossless.tool_outputs_cleaned === 1 ? "" : "s"
                              } cleaned`
                            : "nothing to clean in this conversation"
                        }
                      />
                      <Stage
                        label="Compaction"
                        note="only when it will not fit"
                        tokens={result.stages.compaction.tokens_saved}
                        detail={
                          result.stages.compaction.does_not_fit
                            ? "could not be made to fit — Aegis would route to a larger window instead"
                            : result.stages.compaction.applied
                              ? `${result.stages.compaction.turns_compacted} turn${
                                  result.stages.compaction.turns_compacted === 1 ? "" : "s"
                                } replaced by ${result.stages.compaction.state_lines} quoted line${
                                  result.stages.compaction.state_lines === 1 ? "" : "s"
                                }`
                            : "not needed: this conversation fits"
                        }
                      />
                    </dl>
                    {/* The honest case, and the common one. Said plainly, because a visitor
                        who pastes a short conversation and sees a small number deserves to
                        know that is the right answer rather than a broken one. */}
                    {result.fits_window && (
                      <p className="mt-3 border-t border-[var(--color-line)] pt-3 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                        This conversation fits {result.model}
                        {/* Only with a window on file: an unpriced model has none, and the
                            stand-in the gateway uses would print a 20-digit number. */}
                        {typeof result.context_window === "number" &&
                        typeof result.input_budget_tokens === "number"
                          ? `: ${result.tokens_after.toLocaleString()} of ${result.input_budget_tokens.toLocaleString()} usable input tokens`
                          : ""}
                        , so Aegis compacted nothing. For traffic that fits, the cheapest thing
                        available is the provider&apos;s own prompt cache, and the best thing a
                        compressor can do is stay out of its way. Paste a longer conversation —
                        past{" "}
                        {typeof result.context_window === "number" &&
                        typeof result.input_budget_tokens === "number"
                          ? result.input_budget_tokens.toLocaleString()
                          : "the window"}{" "}
                        tokens — to see compaction run.
                      </p>
                    )}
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
                        {stagesRun.length === 0
                          ? "nothing to compress"
                          : `${stagesRun.join(" + ")} applied`}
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

      {/* What we compress: the engine's own stages, in the order it runs them. Its own
          sheet of paper, so it reads as reference rather than as marketing copy beside
          the tool. */}
      <section className="mx-auto max-w-5xl">
        <div className="rounded-3xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface)] p-5 text-[var(--color-ink)] shadow-[4px_4px_0_var(--shadow-color)] sm:p-8">
          <h2 className="font-serif text-2xl font-bold tracking-tight text-[var(--color-ink)]">
            What Aegis compresses
          </h2>
          <p className="mt-2 max-w-3xl text-sm font-medium leading-relaxed text-[var(--color-muted)]">
            Two stages, in this order. The first is lossless and runs on every request. The
            second runs <em>only</em> when the conversation will not fit the model&apos;s
            context window — most traffic fits, and for that traffic the best thing a
            compressor can do is nothing at all, because rewriting a prompt forfeits the
            provider&apos;s own prefix-cache discount.
          </p>

          <dl className="mt-6 space-y-3">
            {TECHNIQUES.map((technique) => {
              const applied = result
                ? technique.stage === "detect"
                  ? result.cache_bust.detected
                  : technique.stage === "lossless"
                    ? result.stages.lossless.applied
                    : result.stages.compaction.applied
                : null;
              return (
                <div
                  key={technique.id}
                  className="rounded-xl border-[1.5px] border-[var(--color-ink)] bg-[var(--color-surface2)] p-4"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <dt className="font-bold text-[var(--color-ink)]">{technique.title}</dt>
                    <span className="rounded-sm border border-[var(--color-line-dark)] bg-[var(--color-surface)] px-1.5 py-0.5 font-mono text-[10px] font-bold uppercase tracking-wider text-[var(--color-muted)]">
                      {STAGE_LABEL[technique.stage]}
                    </span>
                    {/* Once a preview has run, each row says whether it fired on *your*
                        conversation — the list and the report are the same list. */}
                    {applied !== null && (
                      <span
                        className={`rounded-sm px-1.5 py-0.5 font-mono text-[10px] font-bold uppercase tracking-wider ${
                          applied
                            ? "border border-[var(--color-positive)] bg-[var(--color-positive-bg)] text-[var(--color-ink)]"
                            : "border border-[var(--color-line-dark)] text-[var(--color-muted-light)]"
                        }`}
                      >
                        {applied ? "applied here" : "not needed here"}
                      </span>
                    )}
                  </div>
                  <dd className="mt-1.5 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                    {technique.what}
                  </dd>
                  <dd className="mt-1.5 text-xs font-medium leading-relaxed text-[var(--color-ink)]">
                    <span className="font-bold">Guarantee: </span>
                    {technique.safety}
                  </dd>
                </div>
              );
            })}
          </dl>

          {/* The measured result, with the number that matters to a buyer: not how much was
              removed, but how much was kept. */}
          <div className="mt-6 rounded-xl border-[1.5px] border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-4">
            <p className="text-sm font-bold text-[var(--color-ink)]">
              Measured: 93.8% of facts kept
            </p>
            <p className="mt-1.5 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
              On our offline eval set, compaction keeps 93.8% of planted facts and every one
              marked critical. The compressor this replaced kept 34.7%. On a live 161,705-token
              support conversation compacted to 74,317 tokens — a 54% reduction — every planted
              ticket number survived into the answer. We publish the method and the history,
              not just the headline.
            </p>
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

/**
 * One stage's contribution: what it saved, and what it did to earn it.
 *
 * A stage that saved nothing is still shown, greyed, because its absence is information —
 * "compaction: not needed, this conversation fits" is the answer for most traffic.
 */
function Stage({
  label,
  note,
  tokens,
  detail,
}: {
  label: string;
  note: string;
  tokens: number;
  detail: string;
}) {
  const ran = tokens > 0;
  return (
    <div className="flex items-baseline justify-between gap-3">
      <dt className="min-w-0">
        <span
          className={`text-xs font-bold ${
            ran ? "text-[var(--color-ink)]" : "text-[var(--color-muted)]"
          }`}
        >
          {label}
        </span>
        <span className="ml-1.5 text-[11px] font-medium text-[var(--color-muted)]">{note}</span>
        <p className="mt-0.5 text-[11px] font-medium leading-relaxed text-[var(--color-muted)]">
          {detail}
        </p>
      </dt>
      <dd
        className={`tabular shrink-0 font-mono text-sm font-bold ${
          ran ? "text-[var(--color-positive)]" : "text-[var(--color-muted-light)]"
        }`}
      >
        {ran ? `-${tokens.toLocaleString()}` : "—"}
      </dd>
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
