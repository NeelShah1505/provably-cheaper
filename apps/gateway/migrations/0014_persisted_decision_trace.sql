-- Migration 0014: persist the routing decision explanation onto each usage record.
--
-- `RoutingDecision.explanation: Vec<String>` has always been computed on every request
-- (routes/openai_compat.rs), reflecting the full pipeline's reasoning -- but it only ever
-- reached a client on the `x-aegis-routing-explanation` response header of that one live
-- call. A past request in the dashboard's Request Logs had nothing to show, because the
-- data that would populate a decision trace was thrown away the moment the response was
-- sent. Stored exactly as computed -- a JSON array of strings, no restructuring -- so this
-- is additive and carries no risk to the existing pipeline.
ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS explanation JSONB NULL;
