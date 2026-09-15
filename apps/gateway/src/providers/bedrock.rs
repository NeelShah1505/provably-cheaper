//! AWS Bedrock adapter.
//!
//! Serves Anthropic Claude, Amazon Nova, Meta Llama, and Mistral models via AWS Bedrock
//! runtime and OpenAI-compatible proxy endpoints.

crate::openai_compatible_provider!(
    /// AWS Bedrock — enterprise foundation models deployed on AWS.
    BedrockProvider,
    id = "bedrock",
    base_url = "https://bedrock-runtime.us-east-1.amazonaws.com/v1",
    models = &[
        "anthropic.claude-3-5-sonnet-20241022-v2:0",
        "anthropic.claude-3-7-sonnet-20250219-v1:0",
        "anthropic.claude-3-5-haiku-20241022-v1:0",
        "amazon.nova-pro-v1:0",
        "amazon.nova-lite-v1:0",
        "amazon.nova-micro-v1:0",
        "meta.llama3-3-70b-instruct-v1:0",
        "mistral.mistral-large-2407-v1:0",
    ],
);
