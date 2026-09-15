//! Alibaba Qwen (DashScope) adapter. OpenAI-compatible chat completions.

crate::openai_compatible_provider!(
    /// Alibaba Qwen — high-reasoning open and proprietary models via DashScope.
    QwenProvider,
    id = "qwen",
    base_url = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    models = &[
        "qwen-max",
        "qwen-plus",
        "qwen-turbo",
        "qwen2.5-72b-instruct",
        "qwen2.5-32b-instruct",
        "qwen2.5-14b-instruct",
        "qwen2.5-7b-instruct",
        "qwen2.5-coder-32b-instruct",
        "qwq-32b-preview",
    ],
);
