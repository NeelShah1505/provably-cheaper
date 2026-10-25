/**
 * Which models the overview offers as one-click "copy this id" chips.
 *
 * The live overview (QA 2026-10-25) took the first 16 reachable models in catalogue
 * order, so a customer's first screen offered pinned dated snapshots such as
 * `gpt-4o-2024-05-13` and `gpt-4o-search-preview-2025-03-11` ahead of the models anyone
 * should start a client on. The chips are an invitation to copy an id into Cline, Cursor
 * or an SDK, so they show only ids worth copying today:
 *
 * - active in the catalogue (`is_active`; retired models stay priced for old usage
 *   records but are not routable),
 * - reachable with the organisation's keys,
 * - within the plan's tier ceiling (`within_plan_tier`): a model above it is not refused
 *   but silently served by the best model the plan allows (lib/api.ts), so a Free-plan
 *   owner who copied a frontier chip would get a cheaper model than the id they pasted,
 * - a chat model (the clients the chips are for speak chat completions; image, audio,
 *   embedding and realtime models are one click away on the Models page),
 * - not a dated snapshot - the undated alias of the same model is the one to copy, and
 *   the snapshot is still listed in the full catalogue for whoever needs to pin it.
 *
 * Ordered stable releases before previews, then strongest tier first, then by name, so
 * the first chips are the current flagship models rather than whatever sorted first.
 *
 * No imports, so `lib/model-chips.test.mjs` can load it directly.
 */

export interface ChipModel {
  model_id: string;
  tier: string;
  is_active: boolean;
  is_reachable?: boolean;
  within_plan_tier?: boolean;
  supports_chat?: boolean;
}

/**
 * A pinned, dated snapshot id. The forms providers use:
 * `gpt-4o-2024-05-13`, `claude-sonnet-4-5-20250929`, `gemini-2.5-flash-preview-09-2025`,
 * `gpt-4-0613` / `gpt-3.5-turbo-1106` (MMDD), `mistral-large-2411` (YYMM).
 */
const DATED_SNAPSHOT =
  /-(?:\d{4}-\d{2}-\d{2}|20\d{6}|\d{2}-20\d{2}|(?:0[1-9]|1[0-2])\d{2}|2[3-9](?:0[1-9]|1[0-2]))$/;

/** Ids that are chat-shaped by name but speak audio or a realtime socket. */
const NON_CHAT_NAME = /(realtime|transcribe|tts|audio|speech|whisper|embed|image|moderation)/;

const TIER_RANK: Record<string, number> = { frontier: 0, premium: 1, mid: 2, cheap: 3 };

export function isDatedSnapshot(modelId: string): boolean {
  return DATED_SNAPSHOT.test(modelId.toLowerCase());
}

function isPreview(modelId: string): boolean {
  return /preview|experimental|-exp\b/.test(modelId.toLowerCase());
}

/** Models worth offering as chips, best first. */
export function chipModels<T extends ChipModel>(models: T[]): T[] {
  return models
    .filter(
      (model) =>
        model.is_active &&
        model.is_reachable === true &&
        // Unknown (an older gateway that does not report it) counts as within the plan.
        model.within_plan_tier !== false &&
        model.supports_chat !== false &&
        !NON_CHAT_NAME.test(model.model_id.toLowerCase()) &&
        !isDatedSnapshot(model.model_id),
    )
    .sort((a, b) => {
      const preview = Number(isPreview(a.model_id)) - Number(isPreview(b.model_id));
      if (preview !== 0) return preview;
      const tier = (TIER_RANK[a.tier] ?? 4) - (TIER_RANK[b.tier] ?? 4);
      if (tier !== 0) return tier;
      return a.model_id.localeCompare(b.model_id);
    });
}
