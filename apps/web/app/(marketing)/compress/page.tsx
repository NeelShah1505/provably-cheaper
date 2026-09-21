"use client";

import { useState } from "react";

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


export default function CompressPage() {
  const [input, setInput] = useState(
    JSON.stringify(EXAMPLE_MESSAGES, null, 2)
  );
  const [result, setResult] = useState<null | {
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
  }>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [model, setModel] = useState("openai/gpt-4o");

  async function runPreview() {
    setLoading(true);
    setError(null);
    setResult(null);

    let messages;
    try {
      messages = JSON.parse(input);
      if (!Array.isArray(messages)) throw new Error("Must be an array");
    } catch {
      setError("Invalid JSON - paste a messages array like the example.");
      setLoading(false);
      return;
    }

    try {
      const baseUrl =
        process.env.NEXT_PUBLIC_AEGIS_GATEWAY_URL ?? "http://localhost:8080";
      const res = await fetch(`${baseUrl}/api/compression/preview`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ messages, model }),
      });
      if (!res.ok) {
        const text = await res.text();
        throw new Error(text || `HTTP ${res.status}`);
      }
      const data = await res.json();
      setResult(data);
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Request failed");
    } finally {
      setLoading(false);
    }
  }

  return (
    <main className="min-h-screen bg-[#0a0a0f] text-white font-sans">
      {/* Hero */}
      <section className="max-w-4xl mx-auto px-6 pt-20 pb-10 text-center">
        <div className="inline-flex items-center gap-2 rounded-full border border-violet-500/30 bg-violet-500/10 px-4 py-1.5 text-sm text-violet-300 mb-6">
          <span className="h-1.5 w-1.5 rounded-full bg-violet-400 animate-pulse" />
          No account required
        </div>
        <h1 className="text-4xl sm:text-5xl font-bold tracking-tight mb-4 bg-gradient-to-br from-white via-violet-100 to-violet-400 bg-clip-text text-transparent">
          See your real token savings
        </h1>
        <p className="text-lg text-gray-400 max-w-2xl mx-auto">
          Paste any OpenAI-format conversation. Aegis runs its actual compression
          pipeline and shows you exactly how many tokens - and dollars - it
          would save, live.
        </p>
      </section>

      {/* Tool */}
      <section className="max-w-4xl mx-auto px-6 pb-20">
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
          {/* Input */}
          <div className="flex flex-col gap-4">
            <div className="flex items-center justify-between">
              <label className="text-sm font-medium text-gray-300">
                Messages (JSON array)
              </label>
              <select
                value={model}
                onChange={(e) => setModel(e.target.value)}
                className="text-xs bg-white/5 border border-white/10 rounded-lg px-3 py-1.5 text-gray-300 focus:outline-none focus:ring-2 focus:ring-violet-500"
              >
                <option value="openai/gpt-4o">GPT-4o</option>
                <option value="openai/gpt-4o-mini">GPT-4o mini</option>
                <option value="anthropic/claude-3-5-sonnet">Claude 3.5 Sonnet</option>
                <option value="google/gemini-1.5-pro">Gemini 1.5 Pro</option>
              </select>
            </div>
            <textarea
              value={input}
              onChange={(e) => setInput(e.target.value)}
              rows={18}
              spellCheck={false}
              className="w-full rounded-xl border border-white/10 bg-white/5 px-4 py-3 text-sm font-mono text-gray-200 placeholder-gray-600 focus:outline-none focus:ring-2 focus:ring-violet-500 resize-none"
              placeholder='[{"role": "user", "content": "..."}]'
            />
            <button
              onClick={runPreview}
              disabled={loading}
              className="w-full rounded-xl bg-violet-600 hover:bg-violet-500 disabled:opacity-50 disabled:cursor-not-allowed text-white font-semibold py-3 text-sm transition-all duration-200 shadow-lg shadow-violet-500/20"
            >
              {loading ? "Running compressor…" : "Preview compression →"}
            </button>
            {error && (
              <p className="text-sm text-red-400 bg-red-500/10 border border-red-500/20 rounded-lg px-4 py-3">
                {error}
              </p>
            )}
          </div>

          {/* Results */}
          <div className="flex flex-col gap-4">
            {!result && (
              <div className="flex-1 rounded-xl border border-white/10 bg-white/5 flex items-center justify-center min-h-[400px]">
                <p className="text-sm text-gray-500 text-center px-8">
                  Results will appear here after you run the compressor
                </p>
              </div>
            )}
            {result && (
              <>
                {/* Stats bar */}
                <div className="grid grid-cols-3 gap-3">
                  {[
                    {
                      label: "Tokens saved",
                      value: result.tokens_saved.toLocaleString(),
                      sub: `${result.savings_percent.toFixed(1)}%`,
                      accent: "violet",
                    },
                    {
                      label: "Before",
                      value: result.tokens_before.toLocaleString(),
                      sub: "tokens",
                      accent: "gray",
                    },
                    {
                      label: "After",
                      value: result.tokens_after.toLocaleString(),
                      sub: "tokens",
                      accent: "emerald",
                    },
                  ].map(({ label, value, sub, accent }) => (
                    <div
                      key={label}
                      className={`rounded-xl border p-4 text-center ${
                        accent === "violet"
                          ? "border-violet-500/30 bg-violet-500/10"
                          : accent === "emerald"
                          ? "border-emerald-500/30 bg-emerald-500/10"
                          : "border-white/10 bg-white/5"
                      }`}
                    >
                      <p className="text-xs text-gray-400 mb-1">{label}</p>
                      <p className="text-xl font-bold">{value}</p>
                      <p className="text-xs text-gray-500">{sub}</p>
                    </div>
                  ))}
                </div>

                {/* Cost saved */}
                <div className="rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-4 text-center">
                  <p className="text-xs text-gray-400 mb-1">
                    Cost saved at {result.model} rates
                  </p>
                  <p className="text-3xl font-bold text-emerald-400">
                    ${result.cost_saved_usd}
                  </p>
                  <p className="text-xs text-gray-500 mt-1">
                    per request ·{" "}
                    {Object.values(result.techniques).filter((v) => v > 0).length} compression
                    technique{Object.values(result.techniques).filter((v) => v > 0).length !== 1 ? "s" : ""} applied
                  </p>
                </div>

                {/* Cache bust warning */}
                {result.cache_bust.detected && (
                  <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 p-4 text-sm">
                    <p className="font-semibold text-amber-300 mb-1 flex items-center gap-1.5">
                      <svg className="w-4 h-4 text-amber-400 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                        <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z" />
                      </svg>
                      <span>Cache-busting pattern detected</span>
                    </p>
                    <p className="text-gray-400">
                      Your system prompt contains{" "}
                      {result.cache_bust.occurrences} dynamic value
                      {result.cache_bust.occurrences !== 1 ? "s" : ""}{" "}
                      (timestamp, UUID, etc.) that invalidate the provider&apos;s
                      prefix cache on every request - costing you cached-token
                      discounts.
                    </p>
                  </div>
                )}

                {/* Prompt diff */}
                <div className="rounded-xl border border-white/10 bg-white/5 p-4 overflow-auto max-h-64">
                  <p className="text-xs font-medium text-gray-400 mb-2">
                    Compressed output
                  </p>
                  <pre className="text-xs text-gray-300 whitespace-pre-wrap font-mono">
                    {result.prompt_after || "(no change)"}
                  </pre>
                </div>
              </>
            )}
          </div>
        </div>

        {/* CTA */}
        <div className="mt-12 text-center">
          <p className="text-gray-400 mb-4">
            Ready to apply this to all your production traffic automatically?
          </p>
          <a
            href="/signup"
            className="inline-flex items-center gap-2 rounded-xl bg-violet-600 hover:bg-violet-500 text-white font-semibold px-8 py-3 text-sm transition-all duration-200 shadow-lg shadow-violet-500/20"
          >
            Get started free →
          </a>
        </div>
      </section>
    </main>
  );
}
