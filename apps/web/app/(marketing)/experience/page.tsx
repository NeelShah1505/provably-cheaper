import { PipelineVisualizer } from "@/components/pipeline-visualizer";
import { CostArena } from "@/components/cost-arena";
import { XrayAudit } from "@/components/xray-audit";
import Link from "next/link";

/**
 * /experience — Aegis Live Experience Page
 *
 * Three immersive interactive stations that let visitors *feel* the gateway
 * working, not just read about it. Each station is a self-contained demo
 * that visitors can control, powered entirely by client-side logic with
 * Aegis's actual pricing models and algorithms.
 *
 * Design: Deskwork system — ink borders, hard offset shadows, Spectral
 * for headlines, JetBrains Mono for data, red as the sole event color.
 */

export const metadata = {
  title: "Experience Aegis — Live Interactive Demonstration",
  description:
    "Watch Aegis route, cache, and compress AI requests in real-time. Interactive pipeline visualizer, cost battle arena, and X-Ray audit trail.",
};

export default function ExperiencePage() {
  return (
    <div className="-mt-4 space-y-20 pb-10 text-[var(--color-paper-on-desk)]">
      {/* Page Hero */}
      <section className="relative overflow-hidden rounded-3xl border border-[var(--color-ink)] bg-[var(--color-surface)] px-6 py-12 text-[var(--color-ink)] sm:px-10 shadow-[3px_3px_0_var(--shadow-color)]">
        <div
          className="pointer-events-none absolute inset-0"
          style={{
            background:
              "radial-gradient(680px 300px at 82% -10%, rgba(168,52,30,.22), transparent 60%), radial-gradient(520px 280px at -8% 120%, rgba(60,51,36,.35), transparent 60%)",
          }}
        />
        <div className="relative mx-auto max-w-3xl text-center">
          <div className="font-mono text-[11px] font-bold uppercase tracking-[0.2em] text-[var(--color-muted-light)]">
            Live Interactive Experience
          </div>
          <h1 className="mt-3 text-balance text-3xl font-bold leading-tight tracking-tight sm:text-5xl text-[var(--color-ink)]">
            Watch every dollar saved — in real time
          </h1>
          <p className="mx-auto mt-4 max-w-xl text-[var(--color-muted)] text-sm sm:text-base font-semibold leading-relaxed">
            Three interactive stations that show exactly how Aegis classifies, routes, caches, and compresses
            every AI request. No backend required — this is the live logic running in your browser.
          </p>
          <div className="mt-6 flex flex-wrap justify-center gap-3 text-xs font-bold font-mono uppercase tracking-wider text-[var(--color-muted-light)]">
            <a href="#pipeline" className="rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-2 hover:bg-[var(--color-line)] transition-colors">
              ① Pipeline
            </a>
            <a href="#arena" className="rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-2 hover:bg-[var(--color-line)] transition-colors">
              ② Arena
            </a>
            <a href="#xray" className="rounded-full border border-[var(--color-ink)] bg-[var(--color-surface2)] px-4 py-2 hover:bg-[var(--color-line)] transition-colors">
              ③ X-Ray
            </a>
          </div>
        </div>
      </section>

      {/* Station 1: The Request Journey */}
      <section id="pipeline" className="scroll-mt-8 space-y-4">
        <div className="text-center">
          <div className="font-mono text-[11px] uppercase tracking-[0.16em] text-[var(--color-muted-on-desk)] font-bold">
            Station 1
          </div>
          <h2 className="mx-auto mt-2 max-w-2xl text-2xl sm:text-3xl font-bold tracking-tight text-[var(--color-paper-on-desk)]">
            The Request Journey
          </h2>
          <p className="mx-auto mt-1 max-w-xl text-xs sm:text-sm text-[var(--color-muted-on-desk)] font-semibold">
            Watch a request travel through Aegis&apos;s 5-stage pipeline. Click any stage to see the decision logic inside.
          </p>
        </div>
        <div className="mt-4">
          <PipelineVisualizer />
        </div>
      </section>

      {/* Station 2: The Arena */}
      <section id="arena" className="scroll-mt-8 space-y-4">
        <div className="text-center">
          <div className="font-mono text-[11px] uppercase tracking-[0.16em] text-[var(--color-muted-on-desk)] font-bold">
            Station 2
          </div>
          <h2 className="mx-auto mt-2 max-w-2xl text-2xl sm:text-3xl font-bold tracking-tight text-[var(--color-paper-on-desk)]">
            The Cost Arena
          </h2>
          <p className="mx-auto mt-1 max-w-xl text-xs sm:text-sm text-[var(--color-muted-on-desk)] font-semibold">
            Side-by-side cost battle. Drag the volume slider and watch the savings accumulate in real time.
          </p>
        </div>
        <div className="mt-4">
          <CostArena />
        </div>
      </section>

      {/* Station 3: X-Ray Mode */}
      <section id="xray" className="scroll-mt-8 space-y-4">
        <div className="text-center">
          <div className="font-mono text-[11px] uppercase tracking-[0.16em] text-[var(--color-muted-on-desk)] font-bold">
            Station 3
          </div>
          <h2 className="mx-auto mt-2 max-w-2xl text-2xl sm:text-3xl font-bold tracking-tight text-[var(--color-paper-on-desk)]">
            X-Ray Audit Trail
          </h2>
          <p className="mx-auto mt-1 max-w-xl text-xs sm:text-sm text-[var(--color-muted-on-desk)] font-semibold">
            Every response includes auditable headers. Watch them appear, verify the math, and export the code.
          </p>
        </div>
        <div className="mt-4">
          <XrayAudit />
        </div>
      </section>

      {/* Final CTA */}
      <section className="rounded-3xl border border-[var(--color-ink)] bg-[var(--color-surface)] px-6 py-12 text-[var(--color-ink)] sm:px-10 shadow-[3px_3px_0_var(--shadow-color)]">
        <div className="mx-auto max-w-2xl text-center">
          <h2 className="text-2xl sm:text-3xl font-bold tracking-tight text-[var(--color-ink)]">
            See it on your own traffic
          </h2>
          <p className="mt-3 text-sm text-[var(--color-muted)] font-semibold">
            Everything you just saw runs on every request through Aegis — automatically. No code changes, no SDK, no rebuild.
            Point your tools at Aegis and watch the savings appear in minutes.
          </p>
          <div className="mt-6 flex flex-wrap items-center justify-center gap-3">
            <Link
              href="/signup"
              className="rounded-lg bg-[var(--color-accent)] px-7 py-3 font-bold text-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)] transition-all hover:bg-[var(--color-accent-dark)] active:scale-95 border border-[var(--color-accent-dark)]"
            >
              Request access →
            </Link>
            <Link
              href="/"
              className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface)] px-6 py-3 font-bold text-[var(--color-ink)] shadow-[3px_3px_0_var(--shadow-color)] transition-colors hover:border-[var(--color-accent)]"
            >
              ← Back to homepage
            </Link>
          </div>
        </div>
      </section>
    </div>
  );
}
