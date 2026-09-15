//! xAI Grok adapter. OpenAI-compatible chat completions.

crate::openai_compatible_provider!(
    /// xAI Grok — reasoning, code, and vision models with real-time knowledge.
    GrokProvider,
    id = "grok",
    base_url = "https://api.x.ai/v1",
    models = &[
        "grok-2-latest",
        "grok-2-vision-latest",
        "grok-beta",
        "grok-2-1212",
        "grok-3",
    ],
);
