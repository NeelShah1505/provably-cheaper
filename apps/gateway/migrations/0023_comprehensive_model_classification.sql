-- Migration 0023: Comprehensive Model Classification, Capabilities & Modality Segregation

-- ============================================================================
-- 1. NON-CHAT SPECIALIZED MODALITIES
-- ============================================================================

-- Embedding Models: Always Tier 1 Cheap ($0.02 - $0.13/Mtok), non-chat, no tools, no vision
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    supports_vision = false,
    tier = 'cheap',
    input_cost_per_mtok_mc = 20000,
    output_cost_per_mtok_mc = 0
WHERE model_id ILIKE '%embed%' OR model_id ILIKE '%bge-%';

-- Moderation Models: Free/Cheap, non-chat, no tools, no vision
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    supports_vision = false,
    tier = 'cheap',
    input_cost_per_mtok_mc = 0,
    output_cost_per_mtok_mc = 0
WHERE model_id ILIKE '%moderation%';

-- Legacy Completions: Non-chat, Tier 1 Cheap
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    supports_vision = false,
    tier = 'cheap',
    input_cost_per_mtok_mc = 150000,
    output_cost_per_mtok_mc = 200000
WHERE model_id ILIKE '%babbage%' OR model_id ILIKE '%davinci%';

-- Audio & Speech-to-Text / Transcription: Non-chat
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    tier = 'mid',
    input_cost_per_mtok_mc = 600000,
    output_cost_per_mtok_mc = 2400000
WHERE model_id ILIKE '%whisper%' 
   OR model_id ILIKE '%transcribe%' 
   OR model_id ILIKE '%gpt-audio%' 
   OR model_id ILIKE '%gpt-live-transcribe%';

-- Audio Text-to-Speech (TTS): Non-chat
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    tier = 'mid',
    input_cost_per_mtok_mc = 1500000,
    output_cost_per_mtok_mc = 0
WHERE model_id ILIKE '%tts%' OR model_id ILIKE '%speech%' OR model_id ILIKE '%lyria%';

-- Image Generation Models: Non-chat, vision capability
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    supports_vision = true,
    tier = 'mid',
    input_cost_per_mtok_mc = 2000000,
    output_cost_per_mtok_mc = 2000000
WHERE model_id ILIKE '%dall-e%' 
   OR model_id ILIKE '%gpt-image%' 
   OR model_id ILIKE '%chatgpt-image%' 
   OR (model_id ILIKE '%image%' AND model_id NOT ILIKE '%vision%');

-- Video Generation Models: Non-chat, Tier 3 Frontier
UPDATE model_pricing
SET supports_chat = false,
    supports_tools = false,
    supports_vision = true,
    tier = 'frontier',
    input_cost_per_mtok_mc = 5000000,
    output_cost_per_mtok_mc = 20000000
WHERE model_id ILIKE '%sora%' OR model_id ILIKE '%veo%';

-- ============================================================================
-- 2. TIER 1 · ECONOMY (Sub-$1/Mtok, Lightweight Chat, Fast Extraction & Summaries)
-- ============================================================================

-- OpenAI GPT-3.5 Turbo variants: All Cheap
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 500000,
    output_cost_per_mtok_mc = 1500000,
    context_window = 16385,
    supports_chat = true,
    supports_tools = (model_id NOT ILIKE '%instruct%'),
    supports_vision = false
WHERE model_id ILIKE '%gpt-3.5-turbo%';

-- OpenAI GPT-4o Mini & Nano models: Cheap ($0.15 / $0.60 per Mtok)
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 150000,
    output_cost_per_mtok_mc = 600000,
    context_window = 128000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%gpt-4o-mini%' 
   OR model_id ILIKE '%gpt-4.1-nano%' 
   OR model_id ILIKE '%gpt-5-nano%' 
   OR model_id ILIKE '%gpt-5.4-nano%';

-- Google Gemini Flash (all variants: standard, flash-lite, 8b): Cheap ($0.10 / $0.40 per Mtok)
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 100000,
    output_cost_per_mtok_mc = 400000,
    context_window = 1048576,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE (model_id ILIKE '%gemini%' AND model_id ILIKE '%flash%')
  AND model_id NOT ILIKE '%image%'
  AND model_id NOT ILIKE '%tts%';

-- Google Gemini Nano: Cheap
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 100000,
    output_cost_per_mtok_mc = 400000,
    context_window = 128000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%gemini-nano%' OR model_id ILIKE '%nano-banana%';

-- Anthropic Claude 3 Haiku & 3.5 Haiku: Cheap
UPDATE model_pricing
SET tier = 'cheap',
    input_cost_per_mtok_mc = 800000,
    output_cost_per_mtok_mc = 4000000,
    context_window = 200000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%claude-3-haiku%' OR model_id ILIKE '%claude-3-5-haiku%';

-- ZAI & DeepSeek Flash / Air models: Cheap
UPDATE model_pricing
SET tier = 'cheap',
    supports_chat = true,
    supports_tools = true
WHERE (model_id ILIKE '%flash%' OR model_id ILIKE '%air%' OR model_id ILIKE '%instant%')
  AND model_id NOT ILIKE '%image%'
  AND model_id NOT ILIKE '%tts%'
  AND model_id NOT ILIKE '%flashx%';

-- Fine-tunes of cheap models: Cheap
UPDATE model_pricing
SET tier = 'cheap',
    supports_chat = true
WHERE model_id ILIKE '%ft:gpt-3.5%' 
   OR model_id ILIKE '%ft:gpt-4o-mini%' 
   OR model_id ILIKE '%ft:babbage%' 
   OR model_id ILIKE '%ft:davinci%';

-- ============================================================================
-- 3. TIER 2 · BALANCED ($1-$4/Mtok, Coding, Multi-Turn, Workhorse & Mini Reasoners)
-- ============================================================================

-- OpenAI Mini-Reasoners and Mid models: Mid
UPDATE model_pricing
SET tier = 'mid',
    input_cost_per_mtok_mc = 400000,
    output_cost_per_mtok_mc = 1600000,
    context_window = 128000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%o1-mini%' 
   OR model_id ILIKE '%o3-mini%' 
   OR model_id ILIKE '%o4-mini%' 
   OR model_id ILIKE '%gpt-4.1-mini%' 
   OR model_id ILIKE '%gpt-5-mini%' 
   OR model_id ILIKE '%gpt-5.4-mini%' 
   OR model_id ILIKE '%gpt-5.1-codex-mini%';

-- OpenAI GPT-4 Turbo & Legacy GPT-4: Mid
UPDATE model_pricing
SET tier = 'mid',
    input_cost_per_mtok_mc = 10000000,
    output_cost_per_mtok_mc = 30000000,
    context_window = 128000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = (model_id ILIKE '%vision%' OR model_id ILIKE '%turbo%')
WHERE model_id ILIKE '%gpt-4-turbo%' OR model_id ILIKE '%gpt-4-0613%';

-- Realtime Mini Voice: Mid
UPDATE model_pricing
SET tier = 'mid',
    supports_chat = true,
    supports_tools = true
WHERE model_id ILIKE '%realtime-mini%';

-- Gemma models: Mid
UPDATE model_pricing
SET tier = 'mid',
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%gemma%';

-- Anthropic Claude Haiku 4.5: Mid
UPDATE model_pricing
SET tier = 'mid',
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%claude-haiku-4-5%';

-- Fine-tunes of mid models: Mid
UPDATE model_pricing
SET tier = 'mid',
    supports_chat = true
WHERE model_id ILIKE '%ft:gpt-4o%' OR model_id ILIKE '%ft:gpt-4%';

-- ============================================================================
-- 4. TIER 3 · FRONTIER & PREMIUM (Flagship Reasoning & Frontier Intelligence)
-- ============================================================================

-- True Flagship OpenAI Reasoners: Frontier
UPDATE model_pricing
SET tier = 'frontier',
    input_cost_per_mtok_mc = 2500000,
    output_cost_per_mtok_mc = 10000000,
    context_window = 200000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE (model_id = 'openai/o1' OR model_id ILIKE 'openai/o1-20%' OR model_id ILIKE 'openai/o1-pro%' OR model_id = 'openai/o3' OR model_id ILIKE 'openai/o3-20%');

-- Full GPT-5 and GPT-6 generations: Frontier
UPDATE model_pricing
SET tier = 'frontier',
    input_cost_per_mtok_mc = 1250000,
    output_cost_per_mtok_mc = 10000000,
    context_window = 400000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE (model_id ILIKE 'openai/gpt-5%' OR model_id ILIKE 'openai/gpt-6%')
  AND model_id NOT ILIKE '%mini%'
  AND model_id NOT ILIKE '%nano%'
  AND model_id NOT ILIKE '%image%'
  AND model_id NOT ILIKE '%audio%'
  AND model_id NOT ILIKE '%realtime%';

-- OpenAI GPT-4o & GPT-4.1 Flagship: Premium
UPDATE model_pricing
SET tier = 'premium',
    input_cost_per_mtok_mc = 2500000,
    output_cost_per_mtok_mc = 10000000,
    context_window = 128000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE (model_id ILIKE '%gpt-4o%' OR model_id ILIKE '%gpt-4.1%')
  AND model_id NOT ILIKE '%mini%'
  AND model_id NOT ILIKE '%nano%'
  AND model_id NOT ILIKE '%image%'
  AND model_id NOT ILIKE '%audio%'
  AND model_id NOT ILIKE '%realtime%'
  AND model_id NOT ILIKE '%transcribe%';

-- Anthropic Claude Opus & Fable: Frontier
UPDATE model_pricing
SET tier = 'frontier',
    input_cost_per_mtok_mc = 5000000,
    output_cost_per_mtok_mc = 25000000,
    context_window = 1000000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%opus%' OR model_id ILIKE '%fable%';

-- Anthropic Claude Sonnet: Premium
UPDATE model_pricing
SET tier = 'premium',
    input_cost_per_mtok_mc = 3000000,
    output_cost_per_mtok_mc = 15000000,
    context_window = 200000,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE model_id ILIKE '%sonnet%';

-- Google Gemini Pro models: Premium
UPDATE model_pricing
SET tier = 'premium',
    input_cost_per_mtok_mc = 1250000,
    output_cost_per_mtok_mc = 10000000,
    context_window = 1048576,
    supports_chat = true,
    supports_tools = true,
    supports_vision = true
WHERE (model_id ILIKE '%gemini%' AND model_id ILIKE '%pro%')
  AND model_id NOT ILIKE '%image%'
  AND model_id NOT ILIKE '%tts%';
