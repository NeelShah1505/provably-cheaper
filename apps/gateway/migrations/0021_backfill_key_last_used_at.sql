-- Backfill last_used_at on api_keys from existing usage_records for accurate tracking
UPDATE api_keys k
SET last_used_at = sub.max_time
FROM (
    SELECT api_key_id, MAX(created_at) as max_time
    FROM usage_records
    WHERE api_key_id IS NOT NULL
    GROUP BY api_key_id
) sub
WHERE k.id = sub.api_key_id AND k.last_used_at IS NULL;
