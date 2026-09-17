-- Migration 0016: seed extended providers (ZAI, NVIDIA NIM, AWS Bedrock, MiniMax, Grok, Qwen)
--
-- Automatically seeds or updates model_pricing rows so existing databases carry all
-- supported models without requiring a manual database wipe or seed.sql re-run.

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
('zai/glm-4-airx',               'zai',     'GLM-4 AirX',                     'cheap',     140000,   140000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-plus',               'zai',     'GLM-4 Plus',                     'premium',  1400000,  1400000,  128000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-air',                'zai',     'GLM-4 Air',                      'cheap',     140000,   140000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-flash',              'zai',     'GLM-4 Flash',                    'cheap',      10000,    10000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4-long',               'zai',     'GLM-4 Long',                     'mid',       140000,   140000, 1000000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/glm-4v-plus',              'zai',     'GLM-4V Plus',                    'premium',  1400000,  1400000,  128000, true, true,  true, true, 'ZAI published pricing — verified 2026-09-01'),
('zai/codegeex-4',               'zai',     'CodeGeeX-4',                     'cheap',      10000,    10000,  128000, true, false, true, true, 'ZAI published pricing — verified 2026-09-01'),

-- ---------------- NVIDIA NIM ----------------
('nvidia/llama-3.1-nemotron-70b-instruct', 'nvidia', 'Llama 3.1 Nemotron 70B Instruct', 'mid',  700000,  800000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/llama-3.1-70b-instruct',          'nvidia', 'Llama 3.1 70B Instruct (NVIDIA)',   'mid',  700000,  800000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/llama-3.1-8b-instruct',           'nvidia', 'Llama 3.1 8B Instruct (NVIDIA)',    'cheap',  50000,   80000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/llama-3.1-405b-instruct',         'nvidia', 'Llama 3.1 405B Instruct (NVIDIA)',  'frontier', 2500000, 2500000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/llama-3.3-70b-instruct',          'nvidia', 'Llama 3.3 70B Instruct (NVIDIA)',   'mid',  700000,  800000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/deepseek-r1',                     'nvidia', 'DeepSeek R1 (NVIDIA NIM)',          'premium', 1500000, 4000000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),
('nvidia/deepseek-v3',                     'nvidia', 'DeepSeek V3 (NVIDIA NIM)',          'mid',   700000,  900000, 131072, true, false, true, true, 'NVIDIA NIM pricing — verified 2026-09-01'),

-- ---------------- AWS Bedrock ----------------
('bedrock/claude-3-5-sonnet',             'bedrock', 'Claude 3.5 Sonnet (Bedrock)',       'premium', 3000000, 15000000, 200000, true, true,  true, true, 'AWS Bedrock pricing — verified 2026-09-01'),
('bedrock/claude-3-5-haiku',              'bedrock', 'Claude 3.5 Haiku (Bedrock)',        'cheap',    800000,  4000000, 200000, true, true,  true, true, 'AWS Bedrock pricing — verified 2026-09-01'),
('bedrock/amazon.nova-pro-v1:0',          'bedrock', 'Amazon Nova Pro',                   'mid',      800000,  3200000, 300000, true, true,  true, true, 'AWS Bedrock pricing — verified 2026-09-01'),
('bedrock/amazon.nova-lite-v1:0',         'bedrock', 'Amazon Nova Lite',                  'cheap',     60000,   240000, 300000, true, true,  true, true, 'AWS Bedrock pricing — verified 2026-09-01'),
('bedrock/meta.llama3-3-70b-instruct-v1:0', 'bedrock', 'Llama 3.3 70B (Bedrock)',        'mid',      720000,   720000, 131072, true, false, true, true, 'AWS Bedrock pricing — verified 2026-09-01'),

-- ---------------- MiniMax ----------------
('minimax/MiniMax-Text-01',               'minimax', 'MiniMax Text 01',                  'mid',      200000,  1100000, 1000000, true, false, true, true, 'MiniMax pricing — verified 2026-09-01'),
('minimax/abab6.5s-chat',                 'minimax', 'abab6.5s Chat',                     'mid',      300000,  1200000,  245760, true, false, true, true, 'MiniMax pricing — verified 2026-09-01'),

-- ---------------- xAI Grok ----------------
('grok/grok-2-latest',                    'grok',    'Grok 2',                           'premium',  2000000, 10000000, 131072, true, true,  true, true, 'xAI Grok pricing — verified 2026-09-01'),
('grok/grok-2-vision-1212',               'grok',    'Grok 2 Vision',                    'premium',  2000000, 10000000, 131072, true, true,  true, true, 'xAI Grok pricing — verified 2026-09-01'),
('grok/grok-beta',                        'grok',    'Grok Beta',                        'mid',      5000000, 15000000, 131072, true, false, true, true, 'xAI Grok pricing — verified 2026-09-01'),

-- ---------------- Alibaba Qwen ----------------
('qwen/qwen-max',                         'qwen',    'Qwen Max',                         'frontier', 2400000,  9600000,  32768, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),
('qwen/qwen-plus',                        'qwen',    'Qwen Plus',                        'mid',       400000,  1200000, 131072, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),
('qwen/qwen-turbo',                       'qwen',    'Qwen Turbo',                       'cheap',     100000,   300000, 131072, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),
('qwen/qwen-long',                        'qwen',    'Qwen Long',                        'cheap',      70000,   280000, 10000000, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),
('qwen/qwen2.5-72b-instruct',             'qwen',    'Qwen 2.5 72B Instruct',            'mid',       400000,  1200000, 131072, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),
('qwen/qwen2.5-coder-32b-instruct',       'qwen',    'Qwen 2.5 Coder 32B Instruct',       'cheap',     200000,   600000, 131072, true, false, true, true, 'Alibaba DashScope pricing — verified 2026-09-01'),

-- ---------------- Mistral ----------------
('mistral/codestral-latest',              'mistral', 'Codestral',                        'mid',       300000,   900000, 256000, true, false, true, true, 'Mistral published pricing — verified 2026-09-01')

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
