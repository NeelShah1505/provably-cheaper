-- Stop routing to the Gemini 2.5 models, without un-pricing them.
--
-- * Vertex AI lists gemini-2.5-pro, -flash and -flash-lite as retired on 2026-10-20.
-- * Google AI Studio still serves them only to projects that used them before. Live QA on
--   2026-10-25 (docs/qa/2026-10-25-live, LQ-004) got, for a new project,
--     404 "This model models/gemini-2.5-… is no longer available to new users. Please
--          update your code to use models/gemini-3.8-flash / gemini-3.5-flash-lite /
--          gemini-3.1-pro-preview"
--   and the router kept choosing them for cheap traffic because they were the cheapest
--   Google rows.
--
-- Non-destructive: the rows stay, and stay priced. The gateway now loads inactive rows as
-- inactive (still billed at their price for history and for accounts that can reach them,
-- never selected by the router), and neither the seed union
-- (metering::pricing::merge_with_seed) nor provider discovery re-activates them (audit
-- A-029). Only current rows that are still active change, so re-running is a no-op.
-- Undo with the same UPDATE setting is_active = true.
UPDATE model_pricing
SET is_active = false
WHERE effective_to IS NULL
  AND is_active
  AND model_id IN (
      'google/gemini-2.5-flash',
      'gemini-2.5-flash',
      'google/gemini-2.5-flash-lite',
      'gemini-2.5-flash-lite',
      'google/gemini-2.5-pro',
      'gemini-2.5-pro',
      'vertex/gemini-2.5-flash',
      'vertex/gemini-2.5-flash-lite',
      'vertex/gemini-2.5-pro'
  );
