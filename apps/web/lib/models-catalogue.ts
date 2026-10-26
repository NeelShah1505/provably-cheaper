

import type { ModelPrice, UnreachableReason } from "./api";

export interface CatalogModel {
  model_id: string;
  provider: string;
  display_name: string;
  tier: "cheap" | "mid" | "premium" | "frontier";
  context_window: number;
  input_per_mtok_mc: number;
  output_per_mtok_mc: number;
  blended_per_mtok_mc: number;
  supports_vision: boolean;
  supports_tools: boolean;
  supports_chat?: boolean;
  modality?: string;
  description?: string;
}

export const STATIC_CATALOG: CatalogModel[] = [
  // ---------------- ZAI (Zhipu AI / GLM / Z.ai) ----------------
  {
    model_id: "zai/glm-5.3",
    provider: "zai",
    display_name: "GLM-5.3",
    tier: "frontier",
    context_window: 1_000_000,
    input_per_mtok_mc: 2_500_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 2_500_000,
    supports_vision: true,
    supports_tools: true,
    description: "ZAI latest frontier flagship model with mandatory Deep Thinking and 1M context",
  },
  {
    model_id: "zai/glm-5.3-flash",
    provider: "zai",
    display_name: "GLM-5.3 Flash",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 20_000,
    output_per_mtok_mc: 20_000,
    blended_per_mtok_mc: 20_000,
    supports_vision: true,
    supports_tools: true,
    description: "Ultra-fast high-efficiency thinking model with full tool and vision support",
  },
  {
    model_id: "zai/glm-5",
    provider: "zai",
    display_name: "GLM-5",
    tier: "frontier",
    context_window: 128_000,
    input_per_mtok_mc: 2_000_000,
    output_per_mtok_mc: 2_000_000,
    blended_per_mtok_mc: 2_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Next-generation foundation model for advanced software engineering and agentic workflows",
  },
  {
    model_id: "zai/glm-4.5",
    provider: "zai",
    display_name: "GLM-4.5",
    tier: "premium",
    context_window: 128_000,
    input_per_mtok_mc: 1_200_000,
    output_per_mtok_mc: 1_200_000,
    blended_per_mtok_mc: 1_200_000,
    supports_vision: true,
    supports_tools: true,
    description: "High-intelligence reasoning and coding model",
  },
  {
    model_id: "zai/glm-4.5-air",
    provider: "zai",
    display_name: "GLM-4.5 Air",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 120_000,
    output_per_mtok_mc: 120_000,
    blended_per_mtok_mc: 120_000,
    supports_vision: false,
    supports_tools: true,
    description: "Balanced speed and efficiency for high-concurrency tasks",
  },
  {
    model_id: "zai/glm-4.5-flash",
    provider: "zai",
    display_name: "GLM-4.5 Flash",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 10_000,
    output_per_mtok_mc: 10_000,
    blended_per_mtok_mc: 10_000,
    supports_vision: false,
    supports_tools: true,
    description: "Lowest-cost ultra-responsive chat and summary model",
  },
  {
    model_id: "zai/glm-zero-preview",
    provider: "zai",
    display_name: "GLM Zero Preview",
    tier: "frontier",
    context_window: 128_000,
    input_per_mtok_mc: 2_000_000,
    output_per_mtok_mc: 2_000_000,
    blended_per_mtok_mc: 2_000_000,
    supports_vision: false,
    supports_tools: true,
    description: "Specialized mathematical and logical zero-shot reasoning preview",
  },
  {
    model_id: "zai/glm-4-0520",
    provider: "zai",
    display_name: "GLM-4 0520",
    tier: "premium",
    context_window: 128_000,
    input_per_mtok_mc: 1_400_000,
    output_per_mtok_mc: 1_400_000,
    blended_per_mtok_mc: 1_400_000,
    supports_vision: false,
    supports_tools: true,
    description: "Standard high-performance enterprise chat model",
  },
  {
    model_id: "zai/glm-4-airx",
    provider: "zai",
    display_name: "GLM-4 AirX",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 140_000,
    output_per_mtok_mc: 140_000,
    blended_per_mtok_mc: 140_000,
    supports_vision: false,
    supports_tools: true,
    description: "Extreme low-latency variant of GLM-4 Air",
  },
  {
    model_id: "zai/glm-4-plus",
    provider: "zai",
    display_name: "GLM-4 Plus",
    tier: "premium",
    context_window: 128_000,
    input_per_mtok_mc: 1_400_000,
    output_per_mtok_mc: 1_400_000,
    blended_per_mtok_mc: 1_400_000,
    supports_vision: true,
    supports_tools: true,
    description: "ZAI flagship reasoning and multimodal foundation model",
  },
  {
    model_id: "zai/glm-4-air",
    provider: "zai",
    display_name: "GLM-4 Air",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 140_000,
    output_per_mtok_mc: 140_000,
    blended_per_mtok_mc: 140_000,
    supports_vision: false,
    supports_tools: true,
    description: "Cost-efficient high-speed chat model",
  },
  {
    model_id: "zai/glm-4-flash",
    provider: "zai",
    display_name: "GLM-4 Flash",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 10_000,
    output_per_mtok_mc: 10_000,
    blended_per_mtok_mc: 10_000,
    supports_vision: false,
    supports_tools: true,
    description: "Ultra-low latency micro-cost model",
  },
  {
    model_id: "zai/glm-4-long",
    provider: "zai",
    display_name: "GLM-4 Long",
    tier: "mid",
    context_window: 1_000_000,
    input_per_mtok_mc: 140_000,
    output_per_mtok_mc: 140_000,
    blended_per_mtok_mc: 140_000,
    supports_vision: false,
    supports_tools: true,
    description: "1 Million token context window for massive documents",
  },
  {
    model_id: "zai/glm-4v-plus",
    provider: "zai",
    display_name: "GLM-4V Plus",
    tier: "premium",
    context_window: 128_000,
    input_per_mtok_mc: 1_400_000,
    output_per_mtok_mc: 1_400_000,
    blended_per_mtok_mc: 1_400_000,
    supports_vision: true,
    supports_tools: true,
    description: "Next-gen vision-language multimodal foundation model",
  },
  {
    model_id: "zai/codegeex-4",
    provider: "zai",
    display_name: "CodeGeeX-4",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 10_000,
    output_per_mtok_mc: 10_000,
    blended_per_mtok_mc: 10_000,
    supports_vision: false,
    supports_tools: true,
    description: "Specialized code generation and completion engine",
  },

  // ---------------- NVIDIA NIM ----------------
  {
    model_id: "nvidia/llama-3.1-nemotron-70b-instruct",
    provider: "nvidia",
    display_name: "Llama 3.1 Nemotron 70B Instruct",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 700_000,
    output_per_mtok_mc: 800_000,
    blended_per_mtok_mc: 725_000,
    supports_vision: false,
    supports_tools: true,
    description: "NVIDIA-tuned Nemotron with highest Arena alignment",
  },
  {
    model_id: "nvidia/llama-3.1-70b-instruct",
    provider: "nvidia",
    display_name: "Llama 3.1 70B Instruct (NVIDIA)",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 700_000,
    output_per_mtok_mc: 800_000,
    blended_per_mtok_mc: 725_000,
    supports_vision: false,
    supports_tools: true,
    description: "High-throughput GPU-accelerated 70B instruct",
  },
  {
    model_id: "nvidia/llama-3.1-8b-instruct",
    provider: "nvidia",
    display_name: "Llama 3.1 8B Instruct (NVIDIA)",
    tier: "cheap",
    context_window: 131_072,
    input_per_mtok_mc: 50_000,
    output_per_mtok_mc: 80_000,
    blended_per_mtok_mc: 57_500,
    supports_vision: false,
    supports_tools: true,
    description: "Sub-millisecond lightweight instruct model",
  },
  {
    model_id: "nvidia/llama-3.1-405b-instruct",
    provider: "nvidia",
    display_name: "Llama 3.1 405B Instruct (NVIDIA)",
    tier: "frontier",
    context_window: 131_072,
    input_per_mtok_mc: 2_500_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 2_500_000,
    supports_vision: false,
    supports_tools: true,
    description: "Largest open-weights model on NVIDIA TensorRT-LLM",
  },
  {
    model_id: "nvidia/llama-3.3-70b-instruct",
    provider: "nvidia",
    display_name: "Llama 3.3 70B Instruct (NVIDIA)",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 700_000,
    output_per_mtok_mc: 800_000,
    blended_per_mtok_mc: 725_000,
    supports_vision: false,
    supports_tools: true,
    description: "Meta's flagship 3.3 70B running on NIM inference stack",
  },
  {
    model_id: "nvidia/deepseek-r1",
    provider: "nvidia",
    display_name: "DeepSeek R1 (NVIDIA NIM)",
    tier: "premium",
    context_window: 131_072,
    input_per_mtok_mc: 1_500_000,
    output_per_mtok_mc: 4_000_000,
    blended_per_mtok_mc: 2_125_000,
    supports_vision: false,
    supports_tools: true,
    description: "DeepSeek R1 reasoning on NVIDIA enterprise microservice",
  },
  {
    model_id: "nvidia/deepseek-v3",
    provider: "nvidia",
    display_name: "DeepSeek V3 (NVIDIA NIM)",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 700_000,
    output_per_mtok_mc: 900_000,
    blended_per_mtok_mc: 750_000,
    supports_vision: false,
    supports_tools: true,
    description: "671B MoE architecture with ultra-fast NIM acceleration",
  },

  // ---------------- AWS Bedrock ----------------
  {
    model_id: "bedrock/claude-3-5-sonnet",
    provider: "bedrock",
    display_name: "Claude 3.5 Sonnet (Bedrock)",
    tier: "premium",
    context_window: 200_000,
    input_per_mtok_mc: 3_000_000,
    output_per_mtok_mc: 15_000_000,
    blended_per_mtok_mc: 6_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Industry standard coding and reasoning on AWS infrastructure",
  },
  {
    model_id: "bedrock/claude-3-5-haiku",
    provider: "bedrock",
    display_name: "Claude 3.5 Haiku (Bedrock)",
    tier: "cheap",
    context_window: 200_000,
    input_per_mtok_mc: 800_000,
    output_per_mtok_mc: 4_000_000,
    blended_per_mtok_mc: 1_600_000,
    supports_vision: true,
    supports_tools: true,
    description: "High speed, cost-effective Claude on Bedrock",
  },
  {
    model_id: "bedrock/amazon.nova-pro-v1:0",
    provider: "bedrock",
    display_name: "Amazon Nova Pro",
    tier: "mid",
    context_window: 300_000,
    input_per_mtok_mc: 800_000,
    output_per_mtok_mc: 3_200_000,
    blended_per_mtok_mc: 1_400_000,
    supports_vision: true,
    supports_tools: true,
    description: "Amazon's native multimodal intelligence powerhouse",
  },
  {
    model_id: "bedrock/amazon.nova-lite-v1:0",
    provider: "bedrock",
    display_name: "Amazon Nova Lite",
    tier: "cheap",
    context_window: 300_000,
    input_per_mtok_mc: 60_000,
    output_per_mtok_mc: 240_000,
    blended_per_mtok_mc: 105_000,
    supports_vision: true,
    supports_tools: true,
    description: "Ultra-fast low-cost native Amazon model",
  },
  {
    model_id: "bedrock/meta.llama3-3-70b-instruct-v1:0",
    provider: "bedrock",
    display_name: "Llama 3.3 70B (Bedrock)",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 720_000,
    output_per_mtok_mc: 720_000,
    blended_per_mtok_mc: 720_000,
    supports_vision: false,
    supports_tools: true,
    description: "Enterprise managed Llama 3.3 on AWS Bedrock",
  },

  // ---------------- MiniMax ----------------
  {
    model_id: "minimax/MiniMax-Text-01",
    provider: "minimax",
    display_name: "MiniMax Text 01",
    tier: "mid",
    context_window: 1_000_000,
    input_per_mtok_mc: 200_000,
    output_per_mtok_mc: 1_100_000,
    blended_per_mtok_mc: 425_000,
    supports_vision: false,
    supports_tools: true,
    description: "Linear attention model with native 1M token context",
  },
  {
    model_id: "minimax/abab6.5s-chat",
    provider: "minimax",
    display_name: "abab6.5s Chat",
    tier: "mid",
    context_window: 245_760,
    input_per_mtok_mc: 300_000,
    output_per_mtok_mc: 1_200_000,
    blended_per_mtok_mc: 525_000,
    supports_vision: false,
    supports_tools: true,
    description: "High-speed conversational agent with 245K context",
  },

  // ---------------- xAI Grok ----------------
  {
    model_id: "grok/grok-2-latest",
    provider: "grok",
    display_name: "Grok 2",
    tier: "premium",
    context_window: 131_072,
    input_per_mtok_mc: 2_000_000,
    output_per_mtok_mc: 10_000_000,
    blended_per_mtok_mc: 4_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Flagship xAI model with top-tier reasoning and coding",
  },
  {
    model_id: "grok/grok-2-vision-1212",
    provider: "grok",
    display_name: "Grok 2 Vision",
    tier: "premium",
    context_window: 131_072,
    input_per_mtok_mc: 2_000_000,
    output_per_mtok_mc: 10_000_000,
    blended_per_mtok_mc: 4_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Multimodal visual reasoning from xAI",
  },
  {
    model_id: "grok/grok-beta",
    provider: "grok",
    display_name: "Grok Beta",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 5_000_000,
    output_per_mtok_mc: 15_000_000,
    blended_per_mtok_mc: 7_500_000,
    supports_vision: false,
    supports_tools: true,
    description: "Classic Grok developer preview",
  },

  // ---------------- Alibaba Qwen (DashScope) ----------------
  {
    model_id: "qwen/qwen-max",
    provider: "qwen",
    display_name: "Qwen Max",
    tier: "frontier",
    context_window: 32_768,
    input_per_mtok_mc: 2_400_000,
    output_per_mtok_mc: 9_600_000,
    blended_per_mtok_mc: 4_200_000,
    supports_vision: false,
    supports_tools: true,
    description: "Alibaba Cloud's most capable foundation model",
  },
  {
    model_id: "qwen/qwen-plus",
    provider: "qwen",
    display_name: "Qwen Plus",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 400_000,
    output_per_mtok_mc: 1_200_000,
    blended_per_mtok_mc: 600_000,
    supports_vision: false,
    supports_tools: true,
    description: "Balanced high-performance model for reasoning",
  },
  {
    model_id: "qwen/qwen-turbo",
    provider: "qwen",
    display_name: "Qwen Turbo",
    tier: "cheap",
    context_window: 131_072,
    input_per_mtok_mc: 100_000,
    output_per_mtok_mc: 300_000,
    blended_per_mtok_mc: 150_000,
    supports_vision: false,
    supports_tools: true,
    description: "Fast, cost-effective daily driver",
  },
  {
    model_id: "qwen/qwen-long",
    provider: "qwen",
    display_name: "Qwen Long",
    tier: "cheap",
    context_window: 10_000_000,
    input_per_mtok_mc: 70_000,
    output_per_mtok_mc: 280_000,
    blended_per_mtok_mc: 122_500,
    supports_vision: false,
    supports_tools: true,
    description: "Massive 10 Million token context window",
  },
  {
    model_id: "qwen/qwen2.5-72b-instruct",
    provider: "qwen",
    display_name: "Qwen 2.5 72B Instruct",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 400_000,
    output_per_mtok_mc: 1_200_000,
    blended_per_mtok_mc: 600_000,
    supports_vision: false,
    supports_tools: true,
    description: "Flagship open weights 72B instruct on DashScope",
  },
  {
    model_id: "qwen/qwen2.5-coder-32b-instruct",
    provider: "qwen",
    display_name: "Qwen 2.5 Coder 32B Instruct",
    tier: "cheap",
    context_window: 131_072,
    input_per_mtok_mc: 200_000,
    output_per_mtok_mc: 600_000,
    blended_per_mtok_mc: 300_000,
    supports_vision: false,
    supports_tools: true,
    description: "Specialized programming model matching Sonnet 3.5 code",
  },

  // ---------------- OpenAI ----------------
  {
    model_id: "openai/gpt-4o",
    provider: "openai",
    display_name: "GPT-4o",
    tier: "frontier",
    context_window: 128_000,
    input_per_mtok_mc: 2_500_000,
    output_per_mtok_mc: 10_000_000,
    blended_per_mtok_mc: 4_375_000,
    supports_vision: true,
    supports_tools: true,
    description: "OpenAI's high-speed flagship multimodal model",
  },
  {
    model_id: "openai/gpt-4o-mini",
    provider: "openai",
    display_name: "GPT-4o Mini",
    tier: "cheap",
    context_window: 128_000,
    input_per_mtok_mc: 150_000,
    output_per_mtok_mc: 600_000,
    blended_per_mtok_mc: 262_500,
    supports_vision: true,
    supports_tools: true,
    description: "Affordable intelligent model for lightweight tasks",
  },
  {
    model_id: "openai/o3-mini",
    provider: "openai",
    display_name: "o3-mini",
    tier: "mid",
    context_window: 200_000,
    input_per_mtok_mc: 1_100_000,
    output_per_mtok_mc: 4_400_000,
    blended_per_mtok_mc: 1_925_000,
    supports_vision: false,
    supports_tools: true,
    description: "High-reasoning math, science, and coding specialist",
  },
  {
    model_id: "openai/o3",
    provider: "openai",
    display_name: "o3",
    tier: "frontier",
    context_window: 200_000,
    // docs/pricing/official-prices-2026-10-25.json: $2 / $8 (was $10 / $40, o3's launch
    // price, five times what the gateway bills — shown whenever /api/models had no row).
    input_per_mtok_mc: 2_000_000,
    output_per_mtok_mc: 8_000_000,
    blended_per_mtok_mc: 3_500_000,
    supports_vision: true,
    supports_tools: true,
    description: "Frontier reasoning model with state-of-the-art benchmarks",
  },
  {
    model_id: "openai/o1",
    provider: "openai",
    display_name: "o1",
    tier: "frontier",
    context_window: 200_000,
    input_per_mtok_mc: 15_000_000,
    output_per_mtok_mc: 60_000_000,
    blended_per_mtok_mc: 26_250_000,
    supports_vision: true,
    supports_tools: true,
    description: "Deep thinking reasoning model for complex STEM problems",
  },
  {
    model_id: "openai/gpt-4-turbo",
    provider: "openai",
    display_name: "GPT-4 Turbo",
    tier: "premium",
    context_window: 128_000,
    input_per_mtok_mc: 10_000_000,
    output_per_mtok_mc: 30_000_000,
    blended_per_mtok_mc: 15_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Classic high-accuracy GPT-4 Turbo model",
  },

  // ---------------- Anthropic ----------------
  {
    model_id: "anthropic/claude-3-7-sonnet",
    provider: "anthropic",
    display_name: "Claude 3.7 Sonnet",
    tier: "frontier",
    context_window: 200_000,
    input_per_mtok_mc: 3_000_000,
    output_per_mtok_mc: 15_000_000,
    blended_per_mtok_mc: 6_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Hybrid reasoning model with controllable thinking tokens",
  },
  {
    model_id: "anthropic/claude-3-5-sonnet",
    provider: "anthropic",
    display_name: "Claude 3.5 Sonnet",
    tier: "frontier",
    context_window: 200_000,
    input_per_mtok_mc: 3_000_000,
    output_per_mtok_mc: 15_000_000,
    blended_per_mtok_mc: 6_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Anthropic's premier coding and reasoning model",
  },
  {
    model_id: "anthropic/claude-3-5-haiku",
    provider: "anthropic",
    display_name: "Claude 3.5 Haiku",
    tier: "cheap",
    context_window: 200_000,
    input_per_mtok_mc: 800_000,
    output_per_mtok_mc: 4_000_000,
    blended_per_mtok_mc: 1_600_000,
    supports_vision: true,
    supports_tools: true,
    description: "Ultra-fast response latency with high intelligence",
  },
  {
    model_id: "anthropic/claude-opus-3-5",
    provider: "anthropic",
    display_name: "Claude 3.5 Opus",
    tier: "frontier",
    context_window: 200_000,
    input_per_mtok_mc: 15_000_000,
    output_per_mtok_mc: 75_000_000,
    blended_per_mtok_mc: 30_000_000,
    supports_vision: true,
    supports_tools: true,
    description: "Deepest nuance and complex workflow execution",
  },

  // ---------------- Google Gemini (AI Studio) ----------------
  {
    model_id: "google/gemini-2.5-pro",
    provider: "google",
    display_name: "Gemini 2.5 Pro",
    tier: "frontier",
    context_window: 1_048_576,
    input_per_mtok_mc: 1_250_000,
    output_per_mtok_mc: 10_000_000,
    blended_per_mtok_mc: 3_437_500,
    supports_vision: true,
    supports_tools: true,
    description: "Google's 1M context multimodal reasoning powerhouse",
  },
  {
    model_id: "google/gemini-2.5-flash",
    provider: "google",
    display_name: "Gemini 2.5 Flash",
    tier: "mid",
    context_window: 1_048_576,
    input_per_mtok_mc: 300_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 850_000,
    supports_vision: true,
    supports_tools: true,
    description: "High-speed multimodal workhorse with 1M context",
  },
  {
    model_id: "google/gemini-2.5-flash-lite",
    provider: "google",
    display_name: "Gemini 2.5 Flash Lite",
    tier: "cheap",
    context_window: 1_048_576,
    input_per_mtok_mc: 100_000,
    output_per_mtok_mc: 400_000,
    blended_per_mtok_mc: 175_000,
    supports_vision: true,
    supports_tools: true,
    description: "Ultra-budget 1M token context option",
  },

  // ---------------- Google Vertex AI ----------------
  {
    model_id: "vertex/gemini-2.5-pro",
    provider: "vertex",
    display_name: "Gemini 2.5 Pro (Vertex AI)",
    tier: "frontier",
    context_window: 1_048_576,
    input_per_mtok_mc: 1_250_000,
    output_per_mtok_mc: 10_000_000,
    blended_per_mtok_mc: 3_437_500,
    supports_vision: true,
    supports_tools: true,
    description: "Enterprise VPC-SC / IAM secured Gemini on Google Cloud",
  },
  {
    model_id: "vertex/gemini-2.5-flash",
    provider: "vertex",
    display_name: "Gemini 2.5 Flash (Vertex AI)",
    tier: "mid",
    context_window: 1_048_576,
    input_per_mtok_mc: 300_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 850_000,
    supports_vision: true,
    supports_tools: true,
    description: "Enterprise-grade fast Gemini 2.5 on Vertex",
  },
  {
    model_id: "vertex/gemini-3.6-flash",
    provider: "vertex",
    display_name: "Gemini 3.6 Flash (Vertex AI)",
    tier: "mid",
    context_window: 1_048_576,
    input_per_mtok_mc: 300_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 850_000,
    supports_vision: true,
    supports_tools: true,
    description: "Next-gen enterprise preview",
  },

  // ---------------- DeepSeek ----------------
  {
    model_id: "deepseek/deepseek-v4-flash",
    provider: "deepseek",
    display_name: "DeepSeek V4 Flash",
    tier: "cheap",
    context_window: 1_000_000,
    input_per_mtok_mc: 440_000,
    output_per_mtok_mc: 1_320_000,
    blended_per_mtok_mc: 660_000,
    supports_vision: false,
    supports_tools: true,
    description: "Sub-dollar per million 1M context workhorse",
  },
  {
    model_id: "deepseek/deepseek-v4-pro",
    provider: "deepseek",
    display_name: "DeepSeek V4 Pro",
    tier: "mid",
    context_window: 1_000_000,
    input_per_mtok_mc: 1_320_000,
    output_per_mtok_mc: 3_960_000,
    blended_per_mtok_mc: 1_980_000,
    supports_vision: false,
    supports_tools: true,
    description: "Flagship DeepSeek MoE with high multi-turn coherence",
  },

  // ---------------- Mistral AI ----------------
  {
    model_id: "mistral/mistral-large-latest",
    provider: "mistral",
    display_name: "Mistral Large",
    tier: "premium",
    context_window: 131_072,
    input_per_mtok_mc: 500_000,
    output_per_mtok_mc: 1_500_000,
    blended_per_mtok_mc: 750_000,
    supports_vision: false,
    supports_tools: true,
    description: "European frontier reasoning and multilingual model",
  },
  {
    model_id: "mistral/codestral-latest",
    provider: "mistral",
    display_name: "Codestral",
    tier: "mid",
    context_window: 256_000,
    input_per_mtok_mc: 300_000,
    output_per_mtok_mc: 900_000,
    blended_per_mtok_mc: 450_000,
    supports_vision: false,
    supports_tools: true,
    description: "256K context dedicated code completion and reasoning",
  },
  {
    model_id: "mistral/mistral-small-latest",
    provider: "mistral",
    display_name: "Mistral Small",
    tier: "cheap",
    context_window: 131_072,
    input_per_mtok_mc: 150_000,
    output_per_mtok_mc: 600_000,
    blended_per_mtok_mc: 262_500,
    supports_vision: false,
    supports_tools: true,
    description: "Fast, low-latency reasoning agent",
  },

  // ---------------- Groq ----------------
  {
    model_id: "groq/llama-3.3-70b-versatile",
    provider: "groq",
    display_name: "Llama 3.3 70B (Groq)",
    tier: "mid",
    context_window: 131_072,
    input_per_mtok_mc: 590_000,
    output_per_mtok_mc: 790_000,
    blended_per_mtok_mc: 640_000,
    supports_vision: false,
    supports_tools: true,
    description: "Ultra-fast LPU inference at 300+ tokens/sec",
  },
  {
    model_id: "groq/llama-3.1-8b-instant",
    provider: "groq",
    display_name: "Llama 3.1 8B (Groq)",
    tier: "cheap",
    context_window: 131_072,
    input_per_mtok_mc: 50_000,
    output_per_mtok_mc: 80_000,
    blended_per_mtok_mc: 57_500,
    supports_vision: false,
    supports_tools: true,
    description: "Near instantaneous 800+ tokens/sec on Groq LPUs",
  },

  // ---------------- Moonshot (Kimi) ----------------
  {
    model_id: "moonshot/kimi-k2",
    provider: "moonshot",
    display_name: "Kimi K2",
    tier: "mid",
    context_window: 128_000,
    input_per_mtok_mc: 600_000,
    output_per_mtok_mc: 2_500_000,
    blended_per_mtok_mc: 1_075_000,
    supports_vision: false,
    supports_tools: true,
    description: "High-accuracy long-form reasoning by Moonshot AI",
  },
];

/** A catalogue entry with the gateway's reachability verdict for the caller's org. */
export type CatalogEntry = CatalogModel & {
  /** `/api/models`'s `is_reachable`; `undefined` until that list has loaded. */
  is_reachable?: boolean;
  /** Why not, when the gateway says the model is not reachable. A model the gateway has
   *  no row for at all reads as `unpriced`: it has no price there, so nothing routes it. */
  unreachable_reason?: UnreachableReason | null;
};

/** The gateway's verdict on a static entry, from its `/api/models` row. */
function reachabilityOf(
  dyn: ModelPrice | undefined,
  loaded: boolean,
): Pick<CatalogEntry, "is_reachable" | "unreachable_reason"> {
  if (dyn) {
    return { is_reachable: dyn.is_reachable, unreachable_reason: dyn.unreachable_reason ?? null };
  }
  return loaded
    ? { is_reachable: false, unreachable_reason: "unpriced" }
    : { is_reachable: undefined, unreachable_reason: undefined };
}

/**
 * Returns merged models for a provider, combining static catalog data with any dynamic models
 * loaded from the gateway API.
 *
 * Reachability is always the gateway's answer (`/api/models`, `engine::reachability`), never
 * "the provider has a key": the static list still carries Gemini 2.5, o1, GPT-4 Turbo and
 * Claude 3.x, and the Providers page marked every one of them reachable for any configured
 * key. A static entry the gateway lists as inactive (retired, a price alias, unverified) is
 * left out once `/api/models` has loaded (reachability review, round 2).
 */
export function getCatalogModelsForProvider(
  provider: string,
  dynamicModels: ModelPrice[] = [],
): CatalogEntry[] {
  // Normalize provider alias
  const normalizedProvider = provider.toLowerCase();
  const loaded = dynamicModels.length > 0;
  const dynamicMap = new Map<string, ModelPrice>();
  for (const m of dynamicModels) {
    dynamicMap.set(m.model_id, m);
  }
  const current = (sm: CatalogModel) => {
    const dyn = dynamicMap.get(sm.model_id);
    return !dyn || dyn.is_active;
  };
  const enrich = (sm: CatalogModel): CatalogEntry => {
    const dyn = dynamicMap.get(sm.model_id);
    return {
      ...sm,
      input_per_mtok_mc: dyn?.input_per_mtok_mc ?? sm.input_per_mtok_mc,
      output_per_mtok_mc: dyn?.output_per_mtok_mc ?? sm.output_per_mtok_mc,
      blended_per_mtok_mc: dyn?.blended_per_mtok_mc ?? sm.blended_per_mtok_mc,
      context_window: dyn?.context_window ?? sm.context_window,
      ...reachabilityOf(dyn, loaded),
    };
  };

  // OpenRouter is an aggregator: it can serve any model in the catalog, not just
  // models explicitly labelled provider="openrouter". Without this special case,
  // adding an OpenRouter key showed "0 Reachable Models" because the static catalog
  // stores entries under their native providers (openai, anthropic, google, etc.).
  if (normalizedProvider === "openrouter") {
    // Every model from the full catalog, enriched with dynamic pricing. Reachability is
    // the gateway's answer, not assumed: an OpenRouter key reaches what /api/models says
    // it reaches, and nothing the gateway does not list.
    return STATIC_CATALOG.filter(current).map(enrich);
  }

  // Find all static models matching this provider
  const result: CatalogEntry[] = STATIC_CATALOG.filter(
    (m) => m.provider.toLowerCase() === normalizedProvider,
  )
    .filter(current)
    .map(enrich);

  // Check dynamic models for any extra ones
  for (const dm of dynamicModels) {
    // /api/models also lists retired and unpriced rows (with the reason); this browse view
    // only adds current ones.
    if (
      dm.is_active &&
      dm.provider.toLowerCase() === normalizedProvider &&
      !result.some((r) => r.model_id === dm.model_id)
    ) {
      result.push({
        model_id: dm.model_id,
        provider: dm.provider,
        display_name: dm.model_id.split("/")[1] || dm.model_id,
        tier: dm.tier,
        context_window: dm.context_window,
        input_per_mtok_mc: dm.input_per_mtok_mc,
        output_per_mtok_mc: dm.output_per_mtok_mc,
        blended_per_mtok_mc: dm.blended_per_mtok_mc,
        supports_vision: dm.supports_vision,
        supports_tools: dm.supports_tools,
        is_reachable: dm.is_reachable,
        unreachable_reason: dm.unreachable_reason ?? null,
      });
    }
  }

  return result;
}

export function getAllCatalogModels(dynamicModels: ModelPrice[] = []): CatalogEntry[] {
  const providers = Array.from(new Set(STATIC_CATALOG.map((m) => m.provider)));
  const all: CatalogEntry[] = [];
  for (const p of providers) {
    all.push(...getCatalogModelsForProvider(p, dynamicModels));
  }
  return all;
}
