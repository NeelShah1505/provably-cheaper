-- Migration 0017: seed GLM 5.3 and extended ZAI models
--
-- Adds GLM-5.3, GLM-5.3 Flash, GLM-5, GLM-4.5 series in a separate migration to avoid
-- checksum mismatch on already-applied migration 0016.

INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, source)
VALUES
-- ---------------- ZAI (Zhipu AI / GLM) ----------------
('zai/glm-5.3',                  'zai',     'GLM-5.3',                        'frontier', 2500000,  2500000, 1000000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-5.3-flash',            'zai',     'GLM-5.3 Flash',                  'cheap',      20000,    20000,  128000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-5',                    'zai',     'GLM-5',                          'frontier', 2000000,  2000000,  128000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4.5',                  'zai',     'GLM-4.5',                        'premium',  1200000,  1200000,  128000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4.5-air',              'zai',     'GLM-4.5 Air',                    'cheap',     120000,   120000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4.5-flash',            'zai',     'GLM-4.5 Flash',                  'cheap',      10000,    10000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-zero-preview',         'zai',     'GLM Zero Preview',               'frontier', 2000000,  2000000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-0520',               'zai',     'GLM-4 0520',                     'premium',  1400000,  1400000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-airx',               'zai',     'GLM-4 AirX',                     'cheap',     140000,   140000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01')

ON CONFLICT (model_id) WHERE effective_to IS NULL DO UPDATE SET
    display_name = EXCLUDED.display_name,
    tier = EXCLUDED.tier,
    input_cost_per_mtok_mc = EXCLUDED.input_cost_per_mtok_mc,
    output_cost_per_mtok_mc = EXCLUDED.output_cost_per_mtok_mc,
    context_window = EXCLUDED.context_window,
    supports_tools = EXCLUDED.supports_tools,
    supports_vision = EXCLUDED.supports_vision,
    supports_chat = EXCLUDED.supports_chat,
    is_active = EXCLUDED.is_active,
    source = EXCLUDED.source;
