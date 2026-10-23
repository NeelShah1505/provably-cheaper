"use client";

import React, { useState, useMemo } from "react";
import { ModelPrice } from "@/lib/api";
import { Badge } from "@/components/ui";
import { ModelModalityBadge } from "@/components/model-modality-badge";

export const SCOPE_PROVIDERS = [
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
] as const;

export const RECOMMENDED_TEXT_MODELS: Record<string, string[]> = {
  anthropic: [
    "anthropic/claude-3-5-sonnet",
    "anthropic/claude-3-5-haiku",
    "anthropic/claude-3-7-sonnet",
    "anthropic/claude-sonnet-4-5",
  ],
  openai: [
    "openai/gpt-4o",
    "openai/gpt-4o-mini",
    "openai/o3-mini",
    "openai/gpt-4.1-mini",
  ],
  google: [
    "google/gemini-2.5-flash",
    "google/gemini-2.5-pro",
    "google/gemini-2.5-flash-lite",
    "google/gemini-1.5-flash",
  ],
  groq: [
    "groq/llama-3.3-70b-versatile",
    "groq/llama-3.1-8b-instant",
  ],
  deepseek: [
    "deepseek/deepseek-v4.1-flash",
    "deepseek/deepseek-chat",
  ],
  mistral: [
    "mistral/mistral-large-2411",
    "mistral/codestral-2501",
  ],
  vertex: [
    "vertex/gemini-2.5-flash",
    "vertex/gemini-2.5-pro",
  ],
};

export interface ScopeSummaryItem {
  provider: string;
  isAll: boolean;
  models: string[];
}

export function parseScope(scope: Set<string> | string[] | null | undefined): ScopeSummaryItem[] {
  if (!scope) return [];
  const list = Array.isArray(scope) ? scope : Array.from(scope);
  if (list.length === 0) return [];

  const map = new Map<string, { isAll: boolean; models: string[] }>();

  for (const item of list) {
    const trimmed = item.trim();
    if (!trimmed) continue;

    if (trimmed.includes("/")) {
      const parts = trimmed.split("/");
      const prov = parts[0];
      if (!prov) continue;
      const model = parts.slice(1).join("/");
      const entry = map.get(prov) ?? { isAll: false, models: [] };
      if (!entry.isAll) {
        entry.models.push(model);
      }
      map.set(prov, entry);
    } else {
      map.set(trimmed, { isAll: true, models: [] });
    }
  }

  return Array.from(map.entries()).map(([provider, data]) => ({
    provider,
    isAll: data.isAll,
    models: data.models,
  }));
}

interface ProviderModelScopePickerProps {
  selected: Set<string>;
  onChange: (next: Set<string>) => void;
  configuredProviders?: string[];
  models?: ModelPrice[];
  disabled?: boolean;
}

export function ProviderModelScopePicker({
  selected,
  onChange,
  configuredProviders = [],
  models = [],
  disabled = false,
}: ProviderModelScopePickerProps) {
  const [expandedProvider, setExpandedProvider] = useState<string | null>(null);
  const [searchQueries, setSearchQueries] = useState<Record<string, string>>({});

  // Group models by provider
  const modelsByProvider = useMemo(() => {
    const map = new Map<string, ModelPrice[]>();
    for (const m of models) {
      const p = m.provider.toLowerCase();
      const list = map.get(p) ?? [];
      list.push(m);
      map.set(p, list);
    }
    return map;
  }, [models]);

  // Combine providers list: configured providers first, then others
  const providerList = useMemo(() => {
    const set = new Set<string>();
    for (const p of configuredProviders) set.add(p);
    for (const s of selected) {
      if (s.includes("/")) {
        const prov = s.split("/")[0];
        if (prov) set.add(prov);
      } else {
        set.add(s);
      }
    }
    for (const p of SCOPE_PROVIDERS) set.add(p);
    return Array.from(set);
  }, [configuredProviders, selected]);

  const activeScopes = useMemo(() => parseScope(selected), [selected]);
  const activeScopeMap = useMemo(() => {
    const map = new Map<string, { isAll: boolean; models: Set<string> }>();
    for (const item of activeScopes) {
      map.set(item.provider, {
        isAll: item.isAll,
        models: new Set(item.models),
      });
    }
    return map;
  }, [activeScopes]);

  // Helpers to manipulate scope
  function setProviderMode(provider: string, mode: "disabled" | "all" | "custom") {
    const next = new Set(selected);
    // Remove all current references to this provider
    next.delete(provider);
    next.delete(`${provider}/*`);
    for (const s of selected) {
      if (s.startsWith(`${provider}/`)) {
        next.delete(s);
      }
    }

    if (mode === "all") {
      next.add(provider);
      setExpandedProvider(null);
    } else if (mode === "custom") {
      // Pre-select recommended models or top 3 models
      const rec = RECOMMENDED_TEXT_MODELS[provider] ?? [];
      const provModels = modelsByProvider.get(provider) ?? [];
      const recMatches = provModels.filter((m) =>
        rec.includes(m.model_id) || rec.some((r) => r.endsWith(m.model_id))
      );

      if (recMatches.length > 0) {
        for (const m of recMatches) next.add(m.model_id);
      } else if (provModels.length > 0) {
        for (const m of provModels.slice(0, 3)) next.add(m.model_id);
      } else {
        // Fallback placeholder model if models haven't loaded yet
        next.add(`${provider}/*`);
      }
      setExpandedProvider(provider);
    } else {
      if (expandedProvider === provider) setExpandedProvider(null);
    }

    onChange(next);
  }

  function toggleSingleModel(provider: string, modelId: string) {
    const next = new Set(selected);
    // If provider was set to "all", remove the wildcard/provider name first
    next.delete(provider);
    next.delete(`${provider}/*`);

    if (next.has(modelId)) {
      next.delete(modelId);
    } else {
      next.add(modelId);
    }

    onChange(next);
  }

  function selectRecommendedForProvider(provider: string) {
    const provModels = modelsByProvider.get(provider) ?? [];
    const rec = RECOMMENDED_TEXT_MODELS[provider] ?? [];
    const next = new Set(selected);

    next.delete(provider);
    next.delete(`${provider}/*`);
    for (const s of selected) {
      if (s.startsWith(`${provider}/`)) {
        next.delete(s);
      }
    }

    const matches = provModels.filter((m) =>
      rec.includes(m.model_id) || rec.some((r) => r.endsWith(m.model_id))
    );

    if (matches.length > 0) {
      for (const m of matches) next.add(m.model_id);
    } else if (provModels.length > 0) {
      for (const m of provModels.slice(0, 3)) next.add(m.model_id);
    }

    onChange(next);
  }

  function selectAllForProvider(provider: string) {
    const next = new Set(selected);
    for (const s of selected) {
      if (s.startsWith(`${provider}/`)) {
        next.delete(s);
      }
    }
    next.add(provider);
    onChange(next);
  }

  function deselectAllForProvider(provider: string) {
    const next = new Set(selected);
    next.delete(provider);
    next.delete(`${provider}/*`);
    for (const s of selected) {
      if (s.startsWith(`${provider}/`)) {
        next.delete(s);
      }
    }
    onChange(next);
  }

  function applyStandardTextPresets() {
    const next = new Set<string>();
    const activeProvs = configuredProviders.length > 0 ? configuredProviders : ["openai", "anthropic", "google"];

    for (const prov of activeProvs) {
      const rec = RECOMMENDED_TEXT_MODELS[prov] ?? [];
      const provModels = modelsByProvider.get(prov) ?? [];
      const matches = provModels.filter((m) =>
        rec.includes(m.model_id) || rec.some((r) => r.endsWith(m.model_id))
      );

      if (matches.length > 0) {
        for (const m of matches) next.add(m.model_id);
      } else {
        for (const r of rec) next.add(r);
      }
    }

    onChange(next);
  }

  function clearAllScope() {
    onChange(new Set());
    setExpandedProvider(null);
  }

  return (
    <div className="space-y-3 rounded-[14px] border border-[var(--color-line)] bg-[var(--color-surface)] p-3 sm:p-4 text-xs">
      {/* Top Presets & Summary Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--color-line)] pb-3">
        <div>
          <span className="font-semibold text-[var(--color-ink)]">
            Allowed Scope Configuration
          </span>
          <p className="text-[11px] text-[var(--color-muted)]">
            {selected.size === 0
              ? "Unrestricted - This API key can access all reachable models and configured providers."
              : `Restricted - ${activeScopes.length} provider${activeScopes.length === 1 ? "" : "s"} enabled (${
                  selected.size
                } scope token${selected.size === 1 ? "" : "s"}).`}
          </p>
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={disabled}
            onClick={applyStandardTextPresets}
            className="rounded-lg border border-[var(--color-accent)] bg-[var(--color-surface2)] px-2.5 py-1 text-[11px] font-semibold text-[var(--color-accent)] hover:bg-[var(--color-accent)] hover:text-[var(--color-surface)] transition-colors disabled:opacity-50 cursor-pointer"
            title="Automatically select 3-4 standard text models for all configured providers (e.g. Sonnet, Haiku, GPT-4o, Gemini Flash)"
          >
            Apply Standard Text Preset
          </button>
          {selected.size > 0 && (
            <button
              type="button"
              disabled={disabled}
              onClick={clearAllScope}
              className="rounded-lg border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-[11px] font-medium text-[var(--color-muted)] hover:text-[var(--color-ink)] transition-colors disabled:opacity-50 cursor-pointer"
            >
              Reset to All Unrestricted
            </button>
          )}
        </div>
      </div>

      {/* Provider Cards */}
      <div className="space-y-2">
        {providerList.map((provider) => {
          const provInfo = activeScopeMap.get(provider);
          const isActive = Boolean(provInfo);
          const isAll = provInfo?.isAll ?? false;
          const selectedModelCount = provInfo?.models.size ?? 0;
          const isConfigured = configuredProviders.includes(provider);
          const provModels = modelsByProvider.get(provider) ?? [];
          const isExpanded = expandedProvider === provider;
          const query = searchQueries[provider] || "";

          const filteredModels = provModels.filter((m) => {
            if (!query.trim()) return true;
            const q = query.toLowerCase();
            return m.model_id.toLowerCase().includes(q) || m.tier.toLowerCase().includes(q);
          });

          return (
            <div
              key={provider}
              className={`rounded-[12px] border transition-colors ${
                isActive
                  ? "border-[var(--color-accent)] bg-[var(--color-surface2)]"
                  : "border-[var(--color-line)] bg-[var(--color-surface)] opacity-80 hover:opacity-100"
              }`}
            >
              {/* Provider Row Header */}
              <div className="flex flex-wrap items-center justify-between gap-2 p-2.5 sm:px-3 sm:py-2">
                <div className="flex items-center gap-2">
                  <span className="font-bold uppercase tracking-wider text-[11px] text-[var(--color-ink)]">
                    {provider}
                  </span>
                  {isConfigured && (
                    <Badge tone="neutral" size="sm">
                      Configured
                    </Badge>
                  )}
                  {isActive && (
                    <Badge tone={isAll ? "accent" : "warm"} size="sm">
                      {isAll ? "All Models" : `${selectedModelCount} model${selectedModelCount === 1 ? "" : "s"} selected`}
                    </Badge>
                  )}
                  {provModels.length > 0 && (
                    <span className="text-[10px] text-[var(--color-muted)]">
                      ({provModels.length} reachable)
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-1.5">
                  {!isActive ? (
                    <button
                      type="button"
                      disabled={disabled}
                      onClick={() => setProviderMode(provider, "custom")}
                      className="rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2 py-0.5 text-[11px] font-semibold text-[var(--color-ink)] hover:border-[var(--color-accent)] transition-colors disabled:opacity-50 cursor-pointer"
                    >
                      + Allow Provider
                    </button>
                  ) : (
                    <>
                      {/* Segment control: All vs Specific */}
                      <div className="flex rounded-lg border border-[var(--color-line)] bg-[var(--color-surface)] p-0.5">
                        <button
                          type="button"
                          disabled={disabled}
                          onClick={() => setProviderMode(provider, "all")}
                          className={`rounded px-2 py-0.5 text-[10px] font-bold transition-colors cursor-pointer ${
                            isAll
                              ? "bg-[var(--color-accent)] text-[var(--color-surface)]"
                              : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                          }`}
                        >
                          All Models
                        </button>
                        <button
                          type="button"
                          disabled={disabled}
                          onClick={() => {
                            if (isAll) setProviderMode(provider, "custom");
                            setExpandedProvider(isExpanded ? null : provider);
                          }}
                          className={`rounded px-2 py-0.5 text-[10px] font-bold transition-colors cursor-pointer ${
                            !isAll
                              ? "bg-[var(--color-accent)] text-[var(--color-surface)]"
                              : "text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                          }`}
                        >
                          Specific Models
                        </button>
                      </div>

                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => setExpandedProvider(isExpanded ? null : provider)}
                        className="rounded-md border border-[var(--color-line)] bg-[var(--color-surface)] px-2 py-0.5 text-[10px] font-medium text-[var(--color-ink)] hover:bg-[var(--color-surface2)] transition-colors cursor-pointer"
                      >
                        {isExpanded ? "Hide Models" : "Choose Models"}
                      </button>

                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => setProviderMode(provider, "disabled")}
                        className="rounded-md px-1.5 py-0.5 text-[11px] text-[var(--color-muted-light)] hover:text-[var(--color-red)] transition-colors cursor-pointer"
                        title="Block this provider completely on this API key"
                      >
                        Remove
                      </button>
                    </>
                  )}
                </div>
              </div>

              {/* Sub-Option: Expandable Model Checklist */}
              {isExpanded && (
                <div className="border-t border-[var(--color-line)] bg-[var(--color-surface)] p-3 space-y-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="relative flex-1 min-w-[180px]">
                      <input
                        type="text"
                        placeholder={`Filter ${provider} models (e.g. sonnet, flash, 4o)...`}
                        value={query}
                        onChange={(e) =>
                          setSearchQueries((prev) => ({ ...prev, [provider]: e.target.value }))
                        }
                        className="w-full rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-2.5 py-1 text-xs text-[var(--color-ink)] placeholder:text-[var(--color-muted-light)]"
                      />
                    </div>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => selectRecommendedForProvider(provider)}
                        className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-0.5 text-[10px] font-semibold text-[var(--color-ink)] hover:border-[var(--color-accent)] cursor-pointer"
                      >
                        Recommended Text (3-4)
                      </button>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => selectAllForProvider(provider)}
                        className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-0.5 text-[10px] font-medium text-[var(--color-ink)] hover:border-[var(--color-accent)] cursor-pointer"
                      >
                        Select All
                      </button>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => deselectAllForProvider(provider)}
                        className="rounded border border-[var(--color-line)] bg-[var(--color-surface2)] px-2 py-0.5 text-[10px] font-medium text-[var(--color-muted)] hover:text-[var(--color-ink)] cursor-pointer"
                      >
                        Deselect All
                      </button>
                    </div>
                  </div>

                  {provModels.length === 0 ? (
                    <p className="py-2 text-[11px] text-[var(--color-muted)] italic">
                      No models discovered for {provider} yet. The provider will be permitted via wildcard &ldquo;{provider}{"/*"}&rdquo;.
                    </p>
                  ) : (
                    <div className="max-h-56 overflow-y-auto space-y-1 pr-1 border border-[var(--color-line)] rounded-lg p-2 bg-[var(--color-surface2)]">
                      {filteredModels.map((m) => {
                        const isChecked = isAll || selected.has(m.model_id);
                        const bareName = m.model_id.replace(`${provider}/`, "");
                        const isHighCost =
                          m.output_per_mtok_mc >= 25_000_000 ||
                          m.model_id.includes("fable") ||
                          m.model_id.includes("opus-5");

                        return (
                          <label
                            key={m.model_id}
                            className={`flex items-center justify-between gap-2 rounded-md px-2 py-1 transition-colors cursor-pointer ${
                              isChecked
                                ? "bg-[var(--color-surface)] border border-[var(--color-accent)]"
                                : "hover:bg-[var(--color-surface)] border border-transparent"
                            }`}
                          >
                            <div className="flex items-center gap-2 min-w-0">
                              <input
                                type="checkbox"
                                checked={isChecked}
                                disabled={disabled}
                                onChange={() => toggleSingleModel(provider, m.model_id)}
                                className="rounded border-[var(--color-line)] text-[var(--color-accent)] focus:ring-0 cursor-pointer"
                              />
                              <span className="font-mono text-[11px] font-medium text-[var(--color-ink)] truncate">
                                {bareName}
                              </span>
                              <ModelModalityBadge
                                modelId={m.model_id}
                                supportsChat={m.supports_chat}
                                supportsVision={m.supports_vision}
                                supportsTools={m.supports_tools}
                              />
                            </div>

                            <div className="flex items-center gap-1.5 shrink-0">
                              {isHighCost && (
                                <Badge tone="warn" size="sm">
                                  High Cost
                                </Badge>
                              )}
                              <Badge
                                tone={
                                  m.tier === "cheap"
                                    ? "neutral"
                                    : m.tier === "mid"
                                    ? "info"
                                    : m.tier === "premium"
                                    ? "warm"
                                    : "accent"
                                }
                                size="sm"
                              >
                                {m.tier}
                              </Badge>
                              <span className="text-[10px] font-mono text-[var(--color-muted)]">
                                {m.context_window >= 1_000_000
                                  ? `${(m.context_window / 1_000_000).toFixed(1)}M`
                                  : `${Math.round(m.context_window / 1000)}K`}
                              </span>
                            </div>
                          </label>
                        );
                      })}
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
