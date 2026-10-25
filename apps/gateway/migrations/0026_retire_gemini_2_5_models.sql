-- Stop routing to the Gemini 2.5 models Google no longer serves.
--
-- Live QA on 2026-10-25 (docs/qa/2026-10-25-live, LQ-004): Google answers every request for
-- gemini-2.5-flash, gemini-2.5-flash-lite and gemini-2.5-pro with
--   404 "This model models/gemini-2.5-… is no longer available to new users. Please update
--        your code to use models/gemini-3.8-flash / gemini-3.5-flash-lite /
--        gemini-3.1-pro-preview"
-- They were the cheapest Google entries, so the router picked them for cheap traffic and the
-- fallback chain tried them first.
--
-- Non-destructive: the rows stay (usage history keeps pointing at them); only `is_active`
-- changes, and only on current rows that are still active, so re-running is a no-op. The
-- code keeps them out of the seed union too (metering::pricing::RETIRED_MODEL_IDS), and the
-- seed union no longer revives deactivated rows (audit A-029). Undo with the same UPDATE
-- setting is_active = true.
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
      'gemini-2.5-pro'
  );
