-- Migration 0022: Reclassify common discovered model snapshots into appropriate tiers and context windows

-- 1. Gemini Flash & Flash-Lite models
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 100000,
    output_cost_per_mtok_mc = 400000,
    context_window = 1048576
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND (model_id ILIKE '%flash-lite%' OR model_id ILIKE '%flash-8b%');

UPDATE model_pricing
SET tier = 'mid',
    input_cost_per_mtok_mc = 300000,
    output_cost_per_mtok_mc = 1200000,
    context_window = 1048576
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND model_id ILIKE '%flash%'
  AND model_id NOT ILIKE '%flash-lite%'
  AND model_id NOT ILIKE '%flash-8b%';

-- 2. Gemini Pro models
UPDATE model_pricing
SET tier = 'premium',
    input_cost_per_mtok_mc = 1250000,
    output_cost_per_mtok_mc = 5000000,
    context_window = 1048576
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND model_id ILIKE '%gemini%'
  AND model_id ILIKE '%pro%';

-- 3. OpenAI Mini & Nano models
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 150000,
    output_cost_per_mtok_mc = 600000,
    context_window = 128000
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND (model_id ILIKE '%gpt-4o-mini%' OR model_id ILIKE '%gpt-4.1-nano%' OR model_id ILIKE '%gpt-5-nano%');

UPDATE model_pricing
SET tier = 'mid',
    input_cost_per_mtok_mc = 400000,
    output_cost_per_mtok_mc = 1600000,
    context_window = 128000
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND (model_id ILIKE '%o3-mini%' OR model_id ILIKE '%o1-mini%' OR model_id ILIKE '%gpt-4.1-mini%' OR model_id ILIKE '%gpt-5-mini%');

-- 4. Anthropic Claude Haiku models
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 800000,
    output_cost_per_mtok_mc = 4000000,
    context_window = 200000
WHERE (source LIKE '%UNVERIFIED%' OR source LIKE '%Discovered%')
  AND model_id ILIKE '%haiku%';
