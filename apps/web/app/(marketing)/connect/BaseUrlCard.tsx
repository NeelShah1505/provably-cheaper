"use client";

import { useEffect, useState } from "react";

export function BaseUrlCard() {
  const [copied, setCopied] = useState(false);
  const [baseUrl, setBaseUrl] = useState("http://129.121.135.39:8080/v1");

  useEffect(() => {
    if (typeof window !== "undefined") {
      const hostname = window.location.hostname;
      const protocol = window.location.protocol;
      setBaseUrl(`${protocol}//${hostname}:8080/v1`);
    }
  }, []);

  function handleCopy() {
    navigator.clipboard.writeText(baseUrl);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }

  return (
    <div className="rounded-2xl border-2 border-[var(--color-accent)] bg-[var(--color-surface2)] p-5 shadow-[3px_3px_0_var(--shadow-color)]">
      <div className="flex items-center justify-between">
        <div className="text-[11px] font-mono font-bold uppercase tracking-wide text-[var(--color-ink)]">
          Base URL
        </div>
        <span className="rounded bg-[var(--color-surface)] px-2.5 py-0.5 text-[11px] font-bold text-[var(--color-ink)] border border-[var(--color-ink)]">
          OpenAI &amp; Anthropic Ready
        </span>
      </div>
      <div className="mt-2 flex flex-wrap items-center justify-between gap-2 rounded-xl bg-[var(--color-surface)] border border-[var(--color-ink)] p-3">
        <code className="font-mono text-sm sm:text-base font-bold text-[var(--color-ink)] break-all">
          {baseUrl}
        </code>
        <button
          type="button"
          onClick={handleCopy}
          className="rounded-lg border border-[var(--color-ink)] bg-[var(--color-surface2)] px-3 py-1.5 text-xs font-bold text-[var(--color-ink)] shadow-2xs hover:bg-[var(--color-surface)] transition-colors active:scale-95 cursor-pointer"
        >
          {copied ? "✓ Copied!" : "Copy URL"}
        </button>
      </div>
      <div className="mt-2 text-xs text-[var(--color-muted)] font-medium">
        Paste this one URL into any tool — OpenAI-compatible apps and Claude Code alike. That&apos;s it.
      </div>
    </div>
  );
}
