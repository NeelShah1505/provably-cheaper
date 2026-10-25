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

// Current models only (2026-10-25 price sheets). Retired ids (Gemini 2.5, o1/o3-mini,
// GPT-4 Turbo, Claude 3.x) and price aliases (gemini-*-latest, gemini-3.5-flash) are
// never routed to, so a key "Recommended" onto them had nothing smart routing could use.
export const RECOMMENDED_TEXT_MODELS: Record<string, string[]> = {
  anthropic: [
    "anthropic/claude-haiku-5-5",
    "anthropic/claude-haiku-4-5",
    "anthropic/claude-sonnet-4-6",
    "anthropic/claude-sonnet-5",
    "anthropic/claude-sonnet-5-5",
    "anthropic/claude-opus-4-5",
  ],
  openai: [
    "openai/gpt-4o-mini",
    "openai/gpt-4.1-mini",
    "openai/gpt-5.4-mini",
    "openai/gpt-4.1",
    "openai/gpt-5.4",
    "openai/gpt-4o",
  ],
  google: [
    "google/gemini-3.8-flash",
    "google/gemini-3.6-flash",
    "google/gemini-3.5-flash-lite",
    "google/gemini-3.1-flash-lite",
    "google/gemini-3.1-pro-preview",
  ],
  groq: [
    "groq/llama-3.3-70b-versatile",
    "groq/llama-3.1-8b-instant",
    "groq/mixtral-8x7b-32768",
  ],
  deepseek: [
    "deepseek/deepseek-chat",
    "deepseek/deepseek-reasoner",
    "deepseek/deepseek-v4.1-flash",
  ],
  mistral: [
    "mistral/mistral-large-2411",
    "mistral/mistral-large-2512",
    "mistral/codestral-2501",
    "mistral/mistral-small-latest",
  ],
  vertex: [
    "vertex/gemini-3.6-flash",
    "vertex/gemini-3.1-pro-preview",
  ],
  zai: [
    "zai/glm-5",
    "zai/glm-5.3",
    "zai/glm-4.7-flashx",
    "zai/glm-4.5v",
  ],
  qwen: [
    "qwen/qwen-max",
    "qwen/qwen-plus",
    "qwen/qwen-turbo",
    "qwen/qwen-long",
  ],
  bedrock: [
    "bedrock/amazon.nova-lite-v1:0",
    "bedrock/amazon.nova-pro-v1:0",
    "bedrock/anthropic.claude-3-5-sonnet-20241022-v2:0",
  ],
  moonshot: [
    "moonshot/kimi-k3",
    "moonshot/kimi-chat",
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
  onSave?: () => void;
  isSaving?: boolean;
}

export function ProviderModelScopePicker({
  selected,
  onChange,
  configuredProviders = [],
  models = [],
  disabled = false,
  onSave,
  isSaving = false,
}: ProviderModelScopePickerProps) {
  const [expandedProvider, setExpandedProvider] = useState<string | null>(null);
  const [searchQueries, setSearchQueries] = useState<Record<string, string>>({});
  const [presetFeedback, setPresetFeedback] = useState<Record<string, "rec" | "all" | "none">>({});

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
      setPresetFeedback((prev) => ({ ...prev, [provider]: "all" }));
      setExpandedProvider(null);
    } else if (mode === "custom") {
      selectRecommendedForProvider(provider);
      setExpandedProvider(provider);
      return;
    } else {
      setPresetFeedback((prev) => ({ ...prev, [provider]: "none" }));
      if (expandedProvider === provider) setExpandedProvider(null);
    }

    onChange(next);
  }

  function toggleSingleModel(provider: string, modelId: string) {
    const next = new Set(selected);
    next.delete(provider);
    next.delete(`${provider}/*`);

    if (next.has(modelId)) {
      next.delete(modelId);
    } else {
      next.add(modelId);
    }

    setPresetFeedback((prev) => {
      const copy = { ...prev };
      delete copy[provider];
      return copy;
    });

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

    const matches: string[] = [];
    for (const r of rec) {
      const bareR = r.replace(`${provider}/`, "").toLowerCase();
      const found = provModels.find(
        (m) =>
          m.model_id.toLowerCase() === r.toLowerCase() ||
          m.model_id.toLowerCase().replace(`${provider}/`, "") === bareR
      );
      if (found && !matches.includes(found.model_id)) {
        matches.push(found.model_id);
      }
    }

    // Always ensure at least 3-4 models are picked
    if (matches.length < 4 && provModels.length > 0) {
      const candidates = provModels.filter((m) => {
        if (matches.includes(m.model_id)) return false;
        if (m.supports_chat === false) return false;
        const id = m.model_id.toLowerCase();
        if (
          id.includes("embed") ||
          id.includes("bge-") ||
          id.includes("whisper") ||
          id.includes("tts") ||
          id.includes("speech") ||
          id.includes("moderation") ||
          id.includes("dall-e") ||
          id.includes("image") ||
          id.includes("video") ||
          id.includes("sora") ||
          id.includes("realtime")
        ) {
          return false;
        }
        return true;
      });

      const cheapOrMid = candidates.filter((m) => m.tier === "cheap" || m.tier === "mid");
      const frontier = candidates.filter((m) => m.tier === "frontier" || m.tier === "premium");

      for (const m of cheapOrMid) {
        if (matches.length >= 3) break;
        matches.push(m.model_id);
      }
      for (const m of frontier) {
        if (matches.length >= 4) break;
        matches.push(m.model_id);
      }
      for (const m of candidates) {
        if (matches.length >= 3) break;
        matches.push(m.model_id);
      }
    }

    if (matches.length === 0 && provModels.length > 0) {
      for (const m of provModels.slice(0, 3)) {
        matches.push(m.model_id);
      }
    }

    for (const mId of matches) {
      next.add(mId);
    }

    setPresetFeedback((prev) => ({ ...prev, [provider]: "rec" }));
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
    setPresetFeedback((prev) => ({ ...prev, [provider]: "all" }));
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
    setPresetFeedback((prev) => ({ ...prev, [provider]: "none" }));
    onChange(next);
  }

  function getActivePreset(
    provider: string,
    isAll: boolean,
    selectedCount: number,
    totalCount: number
  ): "rec" | "all" | "none" | null {
    if (presetFeedback[provider]) return presetFeedback[provider];
    if (isAll || (totalCount > 0 && selectedCount === totalCount)) return "all";
    if (selectedCount === 0) return "none";
    if (selectedCount >= 3 && selectedCount <= 5) return "rec";
    return null;
  }

  function applyStandardTextPresets() {
    const next = new Set<string>();
    const activeProvs = configuredProviders.length > 0 ? configuredProviders : ["openai", "anthropic", "google"];

    for (const prov of activeProvs) {
      const provModels = modelsByProvider.get(prov) ?? [];
      const rec = RECOMMENDED_TEXT_MODELS[prov] ?? [];
      const matches: string[] = [];

      for (const r of rec) {
        const bareR = r.replace(`${prov}/`, "").toLowerCase();
        const found = provModels.find(
          (m) =>
            m.model_id.toLowerCase() === r.toLowerCase() ||
            m.model_id.toLowerCase().replace(`${prov}/`, "") === bareR
        );
        if (found && !matches.includes(found.model_id)) {
          matches.push(found.model_id);
        }
      }

      if (matches.length < 4 && provModels.length > 0) {
        const candidates = provModels.filter((m) => {
          if (matches.includes(m.model_id)) return false;
          if (m.supports_chat === false) return false;
          const id = m.model_id.toLowerCase();
          return !(
            id.includes("embed") ||
            id.includes("bge-") ||
            id.includes("whisper") ||
            id.includes("tts") ||
            id.includes("speech") ||
            id.includes("moderation") ||
            id.includes("dall-e") ||
            id.includes("image") ||
            id.includes("video") ||
            id.includes("sora") ||
            id.includes("realtime")
          );
        });

        const cheapOrMid = candidates.filter((m) => m.tier === "cheap" || m.tier === "mid");
        const frontier = candidates.filter((m) => m.tier === "frontier" || m.tier === "premium");

        for (const m of cheapOrMid) {
          if (matches.length >= 3) break;
          matches.push(m.model_id);
        }
        for (const m of frontier) {
          if (matches.length >= 4) break;
          matches.push(m.model_id);
        }
        for (const m of candidates) {
          if (matches.length >= 3) break;
          matches.push(m.model_id);
        }
      }

      for (const mId of matches) {
        next.add(mId);
      }
    }

    setPresetFeedback({});
    onChange(next);
  }

  function clearAllScope() {
    onChange(new Set());
    setPresetFeedback({});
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

        <div className="flex items-center gap-1.5 flex-wrap">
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
          {onSave && (
            <button
              type="button"
              disabled={disabled || isSaving}
              onClick={onSave}
              className="rounded-lg border-[1.5px] border-[var(--color-ink)] bg-[var(--color-ink)] px-3 py-1 text-[11px] font-bold text-[var(--color-surface)] shadow-[2px_2px_0_var(--shadow-color)] hover:-translate-x-px hover:-translate-y-px transition-all cursor-pointer disabled:opacity-50"
            >
              {isSaving ? "Saving Scope…" : "Save Scope"}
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
          const activePreset = getActivePreset(provider, isAll, selectedModelCount, provModels.length);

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

                <div className="flex items-center gap-1.5 flex-wrap">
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

                      {onSave && (
                        <button
                          type="button"
                          disabled={disabled || isSaving}
                          onClick={onSave}
                          className="rounded-md border border-[var(--color-ink)] bg-[var(--color-ink)] px-2 py-0.5 text-[10px] font-bold text-[var(--color-surface)] hover:bg-[var(--color-accent)] transition-colors cursor-pointer disabled:opacity-50"
                          title={`Save scope including ${provider}`}
                        >
                          {isSaving ? "Saving…" : "Save Scope"}
                        </button>
                      )}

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
                    <div className="flex items-center gap-1.5 flex-wrap">
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => selectRecommendedForProvider(provider)}
                        className={`rounded px-2.5 py-1 text-[10px] font-bold transition-all cursor-pointer ${
                          activePreset === "rec"
                            ? "border-2 border-[var(--color-accent)] bg-[var(--color-surface)] text-[var(--color-accent)] ring-1 ring-[var(--color-accent)] shadow-sm"
                            : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:border-[var(--color-ink)]"
                        }`}
                        title="Select 3-4 standard text chat models for this provider"
                      >
                        Recommended Text (3-4)
                      </button>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => selectAllForProvider(provider)}
                        className={`rounded px-2.5 py-1 text-[10px] font-bold transition-all cursor-pointer ${
                          activePreset === "all"
                            ? "border-2 border-[var(--color-accent)] bg-[var(--color-surface)] text-[var(--color-accent)] ring-1 ring-[var(--color-accent)] shadow-sm"
                            : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-ink)] hover:border-[var(--color-ink)]"
                        }`}
                      >
                        Select All
                      </button>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => deselectAllForProvider(provider)}
                        className={`rounded px-2.5 py-1 text-[10px] font-bold transition-all cursor-pointer ${
                          activePreset === "none"
                            ? "border-2 border-[var(--color-accent)] bg-[var(--color-surface)] text-[var(--color-accent)] ring-1 ring-[var(--color-accent)] shadow-sm"
                            : "border border-[var(--color-line)] bg-[var(--color-surface2)] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
                        }`}
                      >
                        Deselect All
                      </button>
                      {onSave && (
                        <button
                          type="button"
                          disabled={disabled || isSaving}
                          onClick={onSave}
                          className="rounded border border-[var(--color-ink)] bg-[var(--color-ink)] px-2.5 py-1 text-[10px] font-bold text-[var(--color-surface)] hover:bg-[var(--color-accent)] transition-colors cursor-pointer disabled:opacity-50"
                        >
                          {isSaving ? "Saving…" : "Save Scope"}
                        </button>
                      )}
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
