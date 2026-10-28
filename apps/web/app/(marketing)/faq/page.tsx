import type { Metadata } from "next";
import Link from "next/link";
import {
  CompetitorComparison,
  COMPARISON_VERIFIED,
  comparisonProductCount,
} from "@/components/competitor-comparison";

export const metadata: Metadata = {
  title: "FAQ & Comparison - Aegis Gateway",
  description:
    "How Aegis compares to gateways, routers, and observability tools. Transparent answers on pricing, zero-retention privacy, and verified savings.",
};

const FAQS = [
  {
    q: "How is Aegis different from gateways, routers, and observability tools?",
    a: "Point tools give you one slice - a way to call many models, or a passive spend report. Aegis sits under your entire AI stack: it lowers the bill through quality-aware routing, exact and semantic caching, and context compression; it enforces budgets before a provider is ever called; and every request carries a receipt saying what it cost, what the model you asked for would have cost, and why that model was chosen.",
  },
  {
    q: "I already use Cursor / Claude Code / OpenAI SDK - where does Aegis fit?",
    a: "You don't change your code or workflow. You point your tool's API base URL at your Aegis gateway (the exact URL is on the API Keys page in your dashboard) and keep using your existing SDK. Aegis handles classification, cache lookups, compression and failover behind the scenes, in the same request and response shapes.",
  },
  {
    q: "Can Aegis automatically use a more cost-effective model when a task is simple?",
    a: "Yes. A heuristic classifier - no extra model call, so no added cost or round trip - estimates the task type and how hard the request is. Aegis then predicts how each reachable model would do on it and picks the cheapest one that clears the quality bar your routing mode sets. The explanation on every response names the bar, the candidates considered and the model chosen.",
  },
  {
    q: "Will my conversation stay consistent - or could the model change mid-thread?",
    a: "You retain control. Send X-Aegis-Routing-Hint: passthrough and you get the model you named or an error, never a substitute; a policy can pin a model for a whole team. Left to route, Aegis will move a request to a cheaper model when it predicts that model clears the quality bar your mode sets - including some coding and reasoning work. Two limits bound that: a substitute can never fall more than a set margin below the named model's ability on the task, and requests carrying medical, legal, financial, security or incident language are planned as hard and never get a cheap first attempt.",
  },
  {
    q: "Do I pay twice for the same question?",
    a: "No. A byte-identical prompt returns from cache at $0.00. A differently-worded version of a question already answered is matched on meaning and also returns at $0.00 - the similarity bar is tighter for code than for prose, because one changed variable changes a program. A time-sensitive question is never answered from cache at all, and cache-control: no-store always forces a fresh call.",
  },
  {
    q: "Are my prompts and data private?",
    a: "Prompt and response text is never written to your request log - that holds metadata only: model, tokens, cost, latency, cache status. Cached answers are the exception, because a cache has to store what it replays: they are encrypted with AES-256-GCM under a key derived for your organisation alone, and every cache key is scoped by organisation, so one tenant cannot read another's. Turn on zero-retention and nothing is cached or stored at all; savings then come from routing alone. VPC and on-premises deployment are available.",
  },
  {
    q: "How does the savings share pricing work?",
    a: "You pay a transparent base plan fee plus a verified percentage of savings generated. For every request, we record what it would have cost on the requested model vs what it actually cost on the routed model. If we generate zero savings in a month, you pay $0 in share fees.",
  },
  {
    q: "Can I bring my own API keys (BYOK)?",
    a: "Yes. On Pro, Team, and Enterprise plans, you can bring your own Anthropic, OpenAI, or Google keys. You pay your providers directly with zero token markup.",
  },
];

export default function FaqPage() {
  return (
    <div className="mx-auto max-w-5xl space-y-16 pb-16 pt-4 text-[var(--color-ink)]">
      {/* Comparison Section matching tokenator.ai/faq layout */}
      <section className="space-y-6">
        <header className="mx-auto max-w-2xl text-center">
          <div className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted-light)]">
            How Aegis compares
          </div>
          <h1 className="mt-2 text-2xl sm:text-4xl font-bold tracking-tight text-[var(--color-ink)]">
            One control layer, not another point tool
          </h1>
          <p className="mt-3 text-xs sm:text-sm leading-relaxed text-[var(--color-muted)] font-medium">
            You don&apos;t run Aegis <i>instead</i> of your favorite tools - you run it <i>underneath</i> them. Aegis manages the whole bill - <b className="text-[var(--color-ink)]">cutting cost, protecting quality, and showing you the savings.</b>
          </p>
          <p className="mt-3 font-mono text-[11px] font-bold uppercase tracking-[0.14em] text-[var(--color-muted-light)]">
            Six you&apos;ve shortlisted here · {comparisonProductCount()} in full below · read from their own docs · {COMPARISON_VERIFIED}
          </p>
        </header>

        <CompetitorComparison />
      </section>

      {/* FAQ Grid */}
      <section className="border-t border-[var(--color-ink)] pt-12">
        <header className="mx-auto max-w-2xl text-center mb-8">
          <div className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted-light)]">
            FAQ
          </div>
          <h2 className="mt-2 text-3xl font-bold tracking-tight text-[var(--color-ink)]">
            Frequently asked questions
          </h2>
          <p className="mt-2 text-xs sm:text-sm text-[var(--color-muted)] font-semibold">
            How intelligence, caching, and savings share billing operate.
          </p>
        </header>

        <div className="grid gap-3 sm:grid-cols-2">
          {FAQS.map((faq, idx) => (
            <details
              key={idx}
              className="group rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] p-5 shadow-[3px_3px_0_var(--shadow-color)] transition-all hover:border-[var(--color-accent)]"
            >
              <summary className="flex cursor-pointer list-none items-center justify-between font-bold text-[var(--color-ink)] text-sm marker:hidden">
                <span>{faq.q}</span>
                <span className="text-[var(--color-ink)] font-bold text-lg transition-transform group-open:rotate-45">
                  +
                </span>
              </summary>
              <p className="mt-3 text-xs text-[var(--color-muted)] font-medium leading-relaxed border-t border-[var(--color-ink)] pt-3">
                {faq.a}
              </p>
            </details>
          ))}
        </div>
      </section>

      {/* Help Banner */}
      <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface2)] p-8 text-center shadow-[3px_3px_0_var(--shadow-color)]">
        <h3 className="text-xl font-bold text-[var(--color-ink)]">Ready to cut your inference bill?</h3>
        <p className="mt-2 text-xs sm:text-sm text-[var(--color-muted)] font-semibold">
          Get started in under 5 minutes with zero code changes.
        </p>
        <div className="mt-5 flex justify-center gap-3">
          <Link
            href="/signup"
            className="rounded-lg bg-[var(--color-accent)] px-6 py-2.5 text-xs font-bold text-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] hover:bg-[var(--color-accent-dark)] border border-[var(--color-accent-dark)]"
          >
            Request access →
          </Link>
          <Link
            href="/connect"
            className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface)] px-5 py-2.5 text-xs font-bold text-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)] hover:bg-[var(--color-surface2)]"
          >
            Integration Guide
          </Link>
        </div>
      </div>
    </div>
  );
}
