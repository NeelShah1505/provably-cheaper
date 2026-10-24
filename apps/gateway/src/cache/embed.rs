//! Embedding generation for the semantic cache — pipeline stage [5b]'s input.
//!
//! # Whose credential an embedding rides on (audit A-004)
//!
//! An embedding call sends the request's system prompt and latest user message to a
//! provider, so the credential it uses decides whose provider account sees that content
//! and whose invoice carries the call. Exactly two are eligible, in this order:
//!
//! 1. **Aegis's own pooled key** (`providers::pool::SharedKeyPool`, configured through
//!    `SHARED_<PROVIDER>_KEYS`) — the same mechanism the free tier's chat traffic already
//!    uses, so the cost is Aegis's own operating cost, bundled into the plan price the way
//!    Redis and Postgres compute already are. Preferred because a customer whose only
//!    configured provider has no embeddings endpoint (Anthropic) still gets semantic
//!    caching, and no customer sees an unexplained line item for a call Aegis made on its
//!    own initiative.
//! 2. **The requesting organisation's own BYOK credential** for the embedding model's
//!    provider, when no pooled key exists — the common case in local development and
//!    self-hosted installs, where the operator's key stored in the dashboard is the only
//!    credential there is. The organisation pays to embed its own traffic, exactly as it
//!    pays for its own chat calls.
//!
//! **Never another organisation's.** Before A-004 the BYOK fallback took the first
//! credential for the provider across *every* tenant (`WHERE provider = $1`, no
//! `org_id`), so org A's prompt could be embedded under org B's key: B billed for it, A's
//! content in B's provider logs. The lookup is now `repo::find_default_credential`, scoped
//! by `org_id` like every other query. Provider credentials are org-level only — there is
//! no per-user BYOK key; the per-person keys in this product are Aegis API keys — and a
//! credential is revoked by deleting its row, so what that finds is the organisation's own
//! active credential, never a member's personal one. With neither source available the
//! embedder returns `None` and the semantic tier is skipped for that request: an optional
//! cache lookup is never a reason to borrow a key.
//!
//! # Which model (audit A-036)
//!
//! Exactly one, named by the operator — `AEGIS_EMBEDDING_MODEL`, default
//! [`DEFAULT_EMBEDDING_MODEL`] — and never a fallback to a second: vectors from different
//! models live in different spaces, and a cosine similarity between them means nothing.
//! The old choice, the first non-chat model out of the pricing table's `HashMap`, could
//! differ between replicas and across restarts, and admitted text-to-speech,
//! transcription and moderation models along with embedding ones. [`Embedder::model_id`]
//! names the space an embedder's vectors live in, and the semantic cache keeps one
//! collection per model and dimension on the strength of it
//! (`cache::semantic::collection_name`).
//!
//! # Why this is a trait
//!
//! A live embedding call is real network I/O with no local test double worth building
//! against (unlike `cache::semantic::VectorStore`, which has a meaningful in-memory
//! implementation). Rather than leave the whole semantic-cache pipeline untestable, the
//! generation step itself is behind [`Embedder`], so a test can supply
//! [`DeterministicEmbedder`] and exercise the real lookup/promote/store logic around it.

use async_trait::async_trait;
use std::sync::Arc;
use uuid::Uuid;

use crate::config::Config;
use crate::providers::pool::SharedKeyPool;
use crate::providers::{Credential, Provider, ProviderRegistry};

/// The remote embedding model when `AEGIS_EMBEDDING_MODEL` is unset: OpenAI's
/// `text-embedding-3-small` (1536 dimensions), the cheapest embedding model the seeded
/// pricing table carries.
pub const DEFAULT_EMBEDDING_MODEL: &str = "openai/text-embedding-3-small";

/// Whether `model_id` names an embedding model — the only kind [`ProviderEmbedder`] may
/// ask for vectors (A-036).
///
/// The pricing table cannot answer this: it has no modality column, and
/// `supports_chat: false` covers embedding, moderation, transcription, speech, image and
/// video models alike (migration 0023) — which is exactly how a TTS model came to qualify
/// as an embedding model before A-036. The name is what the schema itself classifies
/// embedding models by (`%embed%` and `%bge-%` in migrations 0006 and 0023), so this
/// applies the same rule to the model part of a canonical `provider/model` id.
pub fn is_embedding_model(model_id: &str) -> bool {
    let model = model_id
        .split_once('/')
        .map(|(_, model)| model)
        .unwrap_or(model_id)
        .to_ascii_lowercase();
    model.contains("embed") || model.contains("bge-")
}

/// Generates an embedding for cache-lookup purposes.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Embed `text` for a request made by `org_id`, or return `None` — never an error —
    /// when no embedding provider is available to that organisation or the call failed.
    /// A missing embedding degrades semantic caching to "skip it for this request," never
    /// to a failed request.
    ///
    /// The organisation is an argument because a remote embedder may only spend a
    /// credential that organisation is entitled to (A-004); a local model ignores it.
    async fn embed(&self, org_id: Uuid, text: &str) -> Option<Vec<f32>>;

    /// The model every vector from this embedder comes from — the vector space it lives
    /// in. An implementation must never answer from a second model: vectors from
    /// different models are not comparable, and the semantic cache keeps one collection
    /// per model on the strength of this (A-036).
    fn model_id(&self) -> &str;

    /// Whether this embedder executes locally (in-process) without an external HTTP network hop.
    /// Used by the hot path to skip semantic cache checks when only high-latency remote
    /// embedding providers are available, preserving the sub-millisecond gateway SLA.
    fn is_local(&self) -> bool {
        false
    }
}

/// The real implementation: calls the configured embedding model's provider through its
/// OpenAI-shaped `/embeddings` endpoint, on a credential the requesting organisation is
/// entitled to — Aegis's pooled key first, the organisation's own BYOK credential second,
/// never anyone else's. See the module documentation for why each.
pub struct ProviderEmbedder {
    /// `AEGIS_EMBEDDING_MODEL`, canonical `provider/model` — the only model ever called.
    model: String,
    /// The adapter serving `model`, or `None` when remote embedding is disabled because
    /// the model is not an embedding model or its provider is not registered. Never a
    /// guess at some other provider.
    provider: Option<Arc<dyn Provider>>,
    shared_pool: Arc<SharedKeyPool>,
    config: Arc<Config>,
    http: reqwest::Client,
    /// Database holding the organisations' BYOK credentials, for the own-key fallback.
    db: Option<sqlx::PgPool>,
}

impl ProviderEmbedder {
    /// Construct from the same handles `AppState` already holds — cloned once at startup,
    /// not borrowed from it, so this can live in `AppState` as its own field.
    pub fn new(
        providers: Arc<ProviderRegistry>,
        shared_pool: Arc<SharedKeyPool>,
        config: Arc<Config>,
        http: reqwest::Client,
        db: Option<sqlx::PgPool>,
    ) -> ProviderEmbedder {
        let model = config.embedding_model.clone();
        // `Config::validate` already refuses anything else at startup. Checked again here
        // because a config assembled in code skips that, and asking a TTS model for
        // vectors should be impossible rather than merely unlikely. The provider is the id
        // before the slash, looked up directly — never through
        // `ProviderRegistry::for_model`, whose bare-name fallback scans a HashMap and would
        // bring the per-process nondeterminism of A-036 straight back.
        let provider = model
            .split_once('/')
            .filter(|_| is_embedding_model(&model))
            .and_then(|(provider_id, _)| providers.get(provider_id));
        if provider.is_some() {
            tracing::info!(
                model = %model,
                "semantic cache remote embeddings use this model (AEGIS_EMBEDDING_MODEL)"
            );
        } else {
            tracing::warn!(
                model = %model,
                "AEGIS_EMBEDDING_MODEL is not an embedding model of a registered provider — \
                 remote embedding is disabled"
            );
        }
        ProviderEmbedder {
            model,
            provider,
            shared_pool,
            config,
            http,
            db,
        }
    }

    /// A credential `org_id` may spend on this embedding: Aegis's pooled key for the
    /// provider, else the organisation's own BYOK credential for it, else nothing (A-004).
    async fn resolve_credential(&self, org_id: Uuid, provider_id: &str) -> Option<Credential> {
        if let Ok(credential) = self.shared_pool.next_credential(&self.config, provider_id) {
            return Some(credential);
        }

        // Scoped by `org_id` — the unscoped version of exactly this lookup was A-004.
        let pool = self.db.as_ref()?;
        let stored = crate::db::repo::find_default_credential(pool, org_id, provider_id)
            .await
            .ok()
            .flatten()?;
        // Every configured master key, current first (audit A-039).
        let plaintext = self
            .config
            .master_keys()
            .decrypt(crate::crypto::KeyScope::Global, &stored.encrypted_key)
            .ok()?;
        let key = String::from_utf8(plaintext).ok()?;
        tracing::debug!(
            org_id = %org_id,
            provider = provider_id,
            "embedding on the organisation's own BYOK credential (no pooled key configured)"
        );
        Some(match stored.base_url {
            Some(base_url) => Credential::with_base_url(key, base_url),
            None => Credential::new(key),
        })
    }
}

#[async_trait]
impl Embedder for ProviderEmbedder {
    async fn embed(&self, org_id: Uuid, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() {
            return None;
        }
        let provider = self.provider.as_ref()?;

        let Some(credential) = self.resolve_credential(org_id, provider.id()).await else {
            tracing::debug!(
                org_id = %org_id,
                model = %self.model,
                "no embedding credential available to this organisation — semantic cache skipped"
            );
            return None;
        };

        let base = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| provider.default_base_url());
        let url = format!("{}/embeddings", base.trim_end_matches('/'));
        let bare = self
            .model
            .split_once('/')
            .map(|(_, m)| m)
            .unwrap_or(&self.model);

        let mut builder = self.http.post(&url).json(&serde_json::json!({
            "model": bare,
            "input": text,
        }));
        for (name, value) in provider.auth_headers(&credential) {
            builder = builder.header(name, value);
        }

        // One model, one attempt: falling back to a different model on failure would put
        // that model's vector into this one's space (A-036). A failed call is a skipped
        // lookup, nothing more.
        let response = match builder.send().await {
            Ok(response) => response,
            Err(e) => {
                // Without the URL: it can be an organisation's own stored `base_url`, which
                // has no place in the operator's logs.
                tracing::warn!(error = %e.without_url(), model = %self.model, "embedding call failed — semantic cache skipped");
                return None;
            }
        };
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), model = %self.model, "embedding provider returned an error — semantic cache skipped");
            return None;
        }

        let json: serde_json::Value = response.json().await.ok()?;
        let embedding = extract_embedding(&json)?;
        tracing::debug!(model = %self.model, dims = embedding.len(), "embedding generated for semantic cache");
        Some(embedding)
    }

    fn model_id(&self) -> &str {
        &self.model
    }
}

/// Pull the first embedding vector out of an OpenAI-shaped `/embeddings` response.
///
/// Split out as a pure function so the parsing logic is unit-testable without a network
/// call — only the HTTP round trip itself is untested, the same honest gap
/// `cache::semantic::QdrantVectorStore` already has for the same reason.
fn extract_embedding(json: &serde_json::Value) -> Option<Vec<f32>> {
    let array = json.pointer("/data/0/embedding")?.as_array()?;
    let embedding: Vec<f32> = array
        .iter()
        .filter_map(|v| v.as_f64())
        .map(|v| v as f32)
        .collect();
    if embedding.is_empty() || embedding.len() != array.len() {
        None
    } else {
        Some(embedding)
    }
}

/// A deterministic embedder for tests.
///
/// Hashes the input text into a small fixed-size vector so identical text always produces
/// an identical vector — enough to exercise the exact-similarity path of the pipeline.
/// Deliberately does not attempt to approximate real semantic similarity between different
/// text (`cache::semantic::cosine_similarity`'s own tests already cover the similarity
/// math); this only needs to prove the wiring, not the embedding quality.
#[derive(Default)]
pub struct DeterministicEmbedder;

#[async_trait]
impl Embedder for DeterministicEmbedder {
    async fn embed(&self, _org_id: Uuid, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() {
            return None;
        }
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let seed = hasher.finish();

        // 8 dimensions derived from the hash bytes, normalised — enough for
        // `cosine_similarity` to behave sensibly without pulling in a real model.
        let bytes = seed.to_le_bytes();
        let vector: Vec<f32> = bytes.iter().map(|b| (*b as f32) / 255.0 + 0.01).collect();
        Some(vector)
    }

    fn model_id(&self) -> &str {
        "test/deterministic-hash"
    }

    fn is_local(&self) -> bool {
        true
    }
}

/// Never produces an embedding. The default for `AppState::for_tests()`, so every
/// existing test's behaviour is unchanged unless it explicitly opts into
/// [`DeterministicEmbedder`].
#[derive(Default)]
pub struct NullEmbedder;

#[async_trait]
impl Embedder for NullEmbedder {
    async fn embed(&self, _org_id: Uuid, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn model_id(&self) -> &str {
        "test/null"
    }
}

/// Returns the same fixed vector regardless of input text.
///
/// For proving the pipeline actually reaches the semantic-cache path on two genuinely
/// *different* wordings — a real embedder would put two paraphrases close but not
/// identical, which `cosine_similarity`'s own tests already cover in isolation. This
/// stands in for "two different phrasings that a real embedder judged near-identical,"
/// without depending on a real model's actual output.
#[derive(Clone)]
pub struct ConstantEmbedder(pub Vec<f32>);

#[async_trait]
impl Embedder for ConstantEmbedder {
    async fn embed(&self, _org_id: Uuid, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() {
            return None;
        }
        Some(self.0.clone())
    }

    fn model_id(&self) -> &str {
        "test/constant"
    }

    fn is_local(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk};
    use std::sync::Mutex;

    fn org() -> Uuid {
        Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap()
    }

    /// One request the mock `/embeddings` endpoint received.
    #[derive(Debug, Clone)]
    struct Call {
        authorization: String,
        model: String,
        input: String,
    }

    /// An OpenAI-shaped `/embeddings` endpoint on a loopback port that records every call
    /// and answers each with the same 3-dimension vector.
    async fn mock_embeddings_endpoint() -> (String, Arc<Mutex<Vec<Call>>>) {
        use axum::http::HeaderMap;
        use axum::routing::post;
        use axum::{Json, Router};

        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let app = Router::new().route(
            "/embeddings",
            post(
                move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        recorded.lock().unwrap().push(Call {
                            authorization: headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_string(),
                            model: body["model"].as_str().unwrap_or_default().to_string(),
                            input: body["input"].as_str().unwrap_or_default().to_string(),
                        });
                        Json(serde_json::json!({"data": [{"embedding": [0.1, 0.2, 0.3]}]}))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), calls)
    }

    /// Stands in for the `openai` adapter with its default base URL pointed at the mock —
    /// a pooled credential carries no base URL of its own, so this is the only way to
    /// watch the pooled-key path without calling OpenAI.
    struct LoopbackOpenAi(&'static str);

    #[async_trait]
    impl Provider for LoopbackOpenAi {
        fn id(&self) -> &'static str {
            "openai"
        }
        fn supported_models(&self) -> &[&'static str] {
            &[]
        }
        fn default_base_url(&self) -> &'static str {
            self.0
        }
        fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
            crate::providers::openai::build_body(request, model)
        }
        fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
            crate::providers::openai::parse_response(body)
        }
        fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
            crate::providers::openai::parse_stream_chunk(data)
        }
        fn chat_path(&self, _model: &str) -> String {
            "/chat/completions".to_string()
        }
        fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
            vec![(
                "authorization".to_string(),
                format!("Bearer {}", credential.api_key),
            )]
        }
        async fn chat_stream(
            &self,
            _http: &reqwest::Client,
            _request: &NormalizedRequest,
            _model: &str,
            _credential: &Credential,
            _timeouts: crate::providers::StreamTimeouts,
            _idempotency_key: Option<&str>,
        ) -> Result<crate::providers::ChunkStream> {
            Err(crate::error::AegisError::Internal(
                "the embedder never streams a chat completion".into(),
            ))
        }
    }

    /// A `ProviderEmbedder` whose `openai` provider is the mock, configured for `model`,
    /// with `pooled_keys` as the deployment's own OpenAI keys and no database.
    fn embedder_against(base_url: &str, model: &str, pooled_keys: &[&str]) -> ProviderEmbedder {
        let mut registry = ProviderRegistry::with_builtins();
        // Leaked so the adapter can hand out a `&'static str` like a real one; a few bytes
        // per test.
        registry.register(Arc::new(LoopbackOpenAi(Box::leak(
            base_url.to_string().into_boxed_str(),
        ))));
        let mut config = Config::for_tests();
        config.embedding_model = model.to_string();
        if !pooled_keys.is_empty() {
            config.shared_provider_keys.insert(
                "openai".into(),
                pooled_keys.iter().map(|k| k.to_string()).collect(),
            );
        }
        ProviderEmbedder::new(
            Arc::new(registry),
            Arc::new(SharedKeyPool::new()),
            Arc::new(config),
            reqwest::Client::builder().no_proxy().build().unwrap(),
            None,
        )
    }

    #[test]
    fn extracts_the_first_embedding_from_an_openai_shaped_response() {
        let json = serde_json::json!({
            "data": [{"embedding": [0.1, 0.2, 0.3]}]
        });
        assert_eq!(extract_embedding(&json), Some(vec![0.1, 0.2, 0.3]));
    }

    #[test]
    fn a_missing_data_array_produces_none_not_a_panic() {
        assert_eq!(extract_embedding(&serde_json::json!({})), None);
        assert_eq!(extract_embedding(&serde_json::json!({"data": []})), None);
    }

    #[test]
    fn a_non_numeric_entry_is_dropped_and_the_result_is_rejected() {
        // Silent truncation would corrupt every dimension after the bad entry rather than
        // failing loudly — better to discard the whole vector than store a wrong one.
        let json = serde_json::json!({"data": [{"embedding": [0.1, "not a number", 0.3]}]});
        assert_eq!(extract_embedding(&json), None);
    }

    #[tokio::test]
    async fn the_deterministic_embedder_is_actually_deterministic() {
        let embedder = DeterministicEmbedder;
        let a = embedder
            .embed(org(), "how do I reset my password")
            .await
            .unwrap();
        let b = embedder
            .embed(org(), "how do I reset my password")
            .await
            .unwrap();
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn the_deterministic_embedder_refuses_empty_text() {
        assert!(DeterministicEmbedder.embed(org(), "").await.is_none());
        assert!(DeterministicEmbedder.embed(org(), "   ").await.is_none());
    }

    #[tokio::test]
    async fn the_null_embedder_never_produces_anything() {
        assert!(NullEmbedder.embed(org(), "anything").await.is_none());
    }

    #[test]
    fn a036_only_embedding_models_count_as_embedding_models() {
        for model in [
            "openai/text-embedding-3-small",
            "openai/text-embedding-3-large",
            "openai/text-embedding-ada-002",
            "mistral/mistral-embed",
            "google/gemini-embedding-001",
            "google/text-embedding-004",
            "nvidia/baai/bge-m3",
            "custom/bge-small-en-v1.5",
            "openrouter/openai/text-embedding-3-small",
        ] {
            assert!(is_embedding_model(model), "{model} is an embedding model");
        }
        // Every one of these has `supports_chat: false` in the pricing table — the filter
        // the old selection used — and none of them can produce a vector.
        for model in [
            "openai/tts-1",
            "openai/tts-1-hd",
            "openai/gpt-4o-mini-tts",
            "openai/whisper-1",
            "openai/gpt-4o-transcribe",
            "openai/omni-moderation-latest",
            "openai/text-moderation-latest",
            "openai/dall-e-3",
            "openai/gpt-image-1",
            "openai/babbage-002",
            "openai/sora-2",
            "openai/gpt-4o-mini",
            "anthropic/claude-haiku-4-5",
        ] {
            assert!(
                !is_embedding_model(model),
                "{model} is not an embedding model"
            );
        }
    }

    #[tokio::test]
    async fn a036_every_call_asks_for_the_configured_model_and_only_that_model() {
        // The old selection walked the pricing table's HashMap for any non-chat model, so
        // which model answered — and so which vector space the cache filled with — could
        // differ between two replicas, or between two restarts of one.
        let (base_url, calls) = mock_embeddings_endpoint().await;
        let embedder = embedder_against(&base_url, DEFAULT_EMBEDDING_MODEL, &["pooled-key"]);
        assert_eq!(embedder.model_id(), DEFAULT_EMBEDDING_MODEL);

        for text in ["first question", "second question", "third question"] {
            assert_eq!(embedder.embed(org(), text).await, Some(vec![0.1, 0.2, 0.3]));
        }

        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            3,
            "one call per embedding, no retries elsewhere"
        );
        for call in calls.iter() {
            assert_eq!(call.model, "text-embedding-3-small");
            // The deployment's own pooled key — no organisation's credential involved.
            assert_eq!(call.authorization, "Bearer pooled-key");
        }
        assert_eq!(calls[0].input, "first question");
    }

    #[tokio::test]
    async fn a036_a_non_embedding_model_is_never_asked_for_vectors() {
        let (base_url, calls) = mock_embeddings_endpoint().await;
        for model in [
            "openai/tts-1",
            "openai/whisper-1",
            "openai/omni-moderation-latest",
            "openai/gpt-4o-mini",
        ] {
            // Bypasses `Config::validate`, which would refuse these at startup, to prove
            // the embedder refuses them on its own as well.
            let embedder = embedder_against(&base_url, model, &["pooled-key"]);
            assert_eq!(embedder.embed(org(), "anything").await, None, "{model}");
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a004_with_no_pooled_key_and_no_database_nothing_is_embedded() {
        // No credential this organisation is entitled to means no remote embedding at all,
        // not a search for some other credential to use instead.
        let (base_url, calls) = mock_embeddings_endpoint().await;
        let embedder = embedder_against(&base_url, DEFAULT_EMBEDDING_MODEL, &[]);
        assert_eq!(embedder.embed(org(), "a private question").await, None);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn every_test_embedder_names_its_own_vector_space() {
        let spaces = [
            DeterministicEmbedder.model_id().to_string(),
            NullEmbedder.model_id().to_string(),
            ConstantEmbedder(vec![1.0]).model_id().to_string(),
        ];
        assert!(spaces.iter().all(|s| !s.is_empty()));
        assert_ne!(spaces[0], spaces[2], "different vectors, different spaces");
    }
}
