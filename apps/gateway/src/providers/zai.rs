//! Zhipu AI (Z.ai) adapter. OpenAI-compatible chat completions for the GLM model family.

crate::openai_compatible_provider!(
    /// Zhipu AI — bilingual frontier models (GLM-4 series).
    ZaiProvider,
    id = "zai",
    base_url = "https://open.bigmodel.cn/api/paas/v4",
    models = &[
        "glm-4-plus",
        "glm-4-air",
        "glm-4-flash",
        "glm-4-long",
        "glm-zero-preview",
        "glm-4v-plus",
    ],
);
