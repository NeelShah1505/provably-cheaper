//! MiniMax adapter. OpenAI-compatible chat completions.

crate::openai_compatible_provider!(
    /// MiniMax — frontier Chinese/English LLMs and multimodal models.
    MiniMaxProvider,
    id = "minimax",
    base_url = "https://api.minimax.chat/v1",
    models = &[
        "MiniMax-Text-01",
        "abab6.5s-chat",
        "abab6.5t-chat",
        "abab7-chat",
    ],
);
