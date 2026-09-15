//! NVIDIA NIM adapter. OpenAI-compatible chat completions on NVIDIA accelerated infrastructure.

crate::openai_compatible_provider!(
    /// NVIDIA NIM — high-performance inference for open-weight and frontier architectures.
    NvidiaProvider,
    id = "nvidia",
    base_url = "https://integrate.api.nvidia.com/v1",
    models = &[
        "meta/llama-3.1-405b-instruct",
        "meta/llama-3.1-70b-instruct",
        "meta/llama-3.1-8b-instruct",
        "meta/llama-3.3-70b-instruct",
        "deepseek-ai/deepseek-r1",
        "nvidia/llama-3.1-nemotron-70b-instruct",
        "mistralai/mistral-large-2-instruct",
    ],
);
