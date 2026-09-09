//! Semantic response cache — pipeline stage [5b].
//!
//! The exact cache only fires on byte-identical requests. In practice people ask the same
//! question in slightly different words, and an agent loop re-asks with a reworded prompt
//! on every iteration. The semantic cache catches those: embed the request, find a stored
//! request within a cosine similarity threshold, and reuse its answer.
//!
//! # Why the threshold is so high
//!
//! The default is 0.95, which is strict. Below roughly that, embeddings start treating
//! "how do I *enable* X" and "how do I *disable* X" as near-neighbours — semantically
//! opposite questions with very similar vectors. Returning a stored answer for the
//! opposite question is worse than any cache miss, so the threshold is set where false
//! positives become rare rather than where hit rate is maximised.
//!
//! # A hit needs more than similarity
//!
//! Every surveyed implementation that thought hard about semantic caching guards the hit
//! with an identity check beyond the vector (Portkey: exact model/temperature/max_tokens;
//! Bifrost: a hard `params_hash` filter) — and this tier now does too, via
//! [`SemanticContext`]: the stored entry must have been produced for the same requested
//! model and the same sampling parameters, within the sliding TTL, and not from the very
//! conversation now asking again (GPTCache's session filter — a re-ask inside one
//! conversation is a follow-up, not a repeat). Found in the gateway competitive analysis
//! (§3.9/§3.10): before these guards, "same wording, temperature 0.5" could be served the
//! answer stored for temperature 0.0.
//!
//! # Tenant isolation
//!
//! Each organisation gets its own Qdrant collection, named from its id. A query cannot
//! reach another tenant's vectors, for the same structural reason the exact cache keys
//! are org-prefixed.

use crate::error::{AegisError, Result};
use crate::types::{NormalizedRequest, NormalizedResponse};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

/// Default cosine similarity required for a hit.
pub const DEFAULT_SIMILARITY_THRESHOLD: f32 = 0.95;

/// An embedding vector.
pub type Embedding = Vec<f32>;

/// A stored semantic entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticEntry {
    pub id: Uuid,
    /// The response to reuse.
    pub response: NormalizedResponse,
    pub served_model: String,
    pub stored_at: i64,
    /// The model the storing request *asked for* — a semantic hit must not cross model
    /// boundaries the exact tier would have respected. Empty on entries written before
    /// this field existed, which therefore never match (they age out via TTL).
    #[serde(default)]
    pub requested_model: String,
    /// Digest of the sampling parameters that change what an answer means. Empty on
    /// legacy entries; never matches a real digest.
    #[serde(default)]
    pub params_digest: String,
    /// The conversation that produced this entry, when one was identifiable. A hit from
    /// the *same* conversation is suppressed — inside one conversation, a similar
    /// question is a follow-up, not a repeat.
    #[serde(default)]
    pub conversation: Option<String>,
}

/// The identity a stored entry must match, beyond cosine similarity, to be served.
///
/// Built once per request from the request itself; see [`SemanticContext::of`].
#[derive(Debug, Clone)]
pub struct SemanticContext {
    pub requested_model: String,
    pub params_digest: String,
    /// The current conversation's affinity key, when one exists.
    pub conversation: Option<String>,
}

impl SemanticContext {
    /// Build the guard context for a request. The conversation key is the same
    /// org-scoped stem hash conversation affinity uses, so the two features partition
    /// conversations identically.
    pub fn of(request: &NormalizedRequest, conversation: Option<String>) -> Self {
        SemanticContext {
            requested_model: request.model.clone(),
            params_digest: params_digest(request),
            conversation,
        }
    }

    /// Whether a stored entry may be served to this request. Order matters only for
    /// readability — every condition is a hard gate.
    fn admits(
        &self,
        entry: &SemanticEntry,
        now_unix: i64,
        ttl: Duration,
    ) -> std::result::Result<(), SemanticReject> {
        let ttl_secs = ttl.as_secs() as i64;
        if entry.stored_at + ttl_secs < now_unix {
            return Err(SemanticReject::Expired);
        }
        if entry.requested_model != self.requested_model {
            return Err(SemanticReject::ModelMismatch);
        }
        if entry.params_digest != self.params_digest {
            return Err(SemanticReject::ParamsMismatch);
        }
        if let (Some(mine), Some(theirs)) = (&self.conversation, &entry.conversation) {
            if mine == theirs {
                return Err(SemanticReject::SameConversation);
            }
        }
        Ok(())
    }
}

/// Why a similarity match was nevertheless not served. Logged at debug, surfaced in
/// tests — a rejected match is a miss, never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticReject {
    Expired,
    ModelMismatch,
    ParamsMismatch,
    SameConversation,
}

impl SemanticReject {
    pub fn as_str(self) -> &'static str {
        match self {
            SemanticReject::Expired => "expired",
            SemanticReject::ModelMismatch => "model_mismatch",
            SemanticReject::ParamsMismatch => "params_mismatch",
            SemanticReject::SameConversation => "same_conversation",
        }
    }
}

/// A digest of the sampling parameters that change what a stored answer means:
/// temperature, top_p, max_tokens. Same fixed-6-decimal rendering the exact fingerprint
/// uses, so equal values always digest equally.
pub fn params_digest(request: &NormalizedRequest) -> String {
    fn fmt(v: Option<f64>) -> String {
        v.map(|x| format!("{x:.6}")).unwrap_or_default()
    }
    let mut hasher = Sha256::new();
    hasher.update(b"aegis-semantic-params-v1\0");
    hasher.update(fmt(request.temperature).as_bytes());
    hasher.update(b"\x1f");
    hasher.update(fmt(request.top_p).as_bytes());
    hasher.update(b"\x1f");
    hasher.update(
        request
            .max_tokens
            .map(|v| v.to_string())
            .unwrap_or_default()
            .as_bytes(),
    );
    hex::encode(hasher.finalize())
}

/// A match returned by a similarity search.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticHit {
    pub entry: SemanticEntry,
    pub similarity: f32,
}

/// Cosine similarity between two vectors.
///
/// Returns 0.0 for mismatched lengths or a zero vector rather than `NaN`: a `NaN`
/// propagating into a threshold comparison silently makes every comparison false, which
/// would disable the cache without any error appearing anywhere.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a <= f32::EPSILON || norm_b <= f32::EPSILON {
        return 0.0;
    }
    let similarity = dot / (norm_a.sqrt() * norm_b.sqrt());
    // Floating point can push a self-comparison a hair past 1.0.
    similarity.clamp(-1.0, 1.0)
}

/// The text embedded for a request.
///
/// Only the system prompt and the final user message: earlier turns add noise that pulls
/// unrelated conversations together, and the last question is what the answer responds to.
pub fn embedding_text(request: &NormalizedRequest) -> String {
    let system = request.system_text();
    let last_user = request.last_user_message().unwrap_or_default();
    if system.is_empty() {
        last_user
    } else {
        format!("{system}\n\n{last_user}")
    }
}

/// The Qdrant collection backing one organisation.
pub fn collection_name(org_id: Uuid) -> String {
    format!("aegis_cache_{}", org_id.simple())
}

/// Vector storage for the semantic cache.
///
/// A trait so the pipeline can be tested without Qdrant, and so a different vector store
/// can be substituted without touching the cache logic.
#[async_trait::async_trait]
pub trait VectorStore: Send + Sync {
    /// Nearest neighbour within `org_id`'s collection, if any meets `threshold`.
    async fn search(
        &self,
        org_id: Uuid,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>>;

    /// Store an entry.
    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()>;

    /// Delete an organisation's collection.
    async fn drop_collection(&self, org_id: Uuid) -> Result<()>;

    /// Number of stored vectors for an organisation.
    async fn count(&self, org_id: Uuid) -> Result<usize>;

    /// Physically delete entries stored before `cutoff_unix`. Correctness never depends
    /// on this — `SemanticCache::get` already refuses expired entries lazily — this is
    /// storage hygiene, run from the scheduler's nightly window. Returns entries
    /// removed where the backend can report it; best-effort by design.
    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        let _ = (org_id, cutoff_unix);
        Ok(0)
    }
}

/// In-memory vector store.
///
/// Used in development and tests, and correct for a single instance. Linear scan, so it
/// is only appropriate at small scale — Qdrant handles production.
#[derive(Default)]
pub struct MemoryVectorStore {
    collections: dashmap::DashMap<Uuid, Vec<(Embedding, SemanticEntry)>>,
}

impl MemoryVectorStore {
    /// An empty store.
    pub fn new() -> MemoryVectorStore {
        MemoryVectorStore::default()
    }
}

#[async_trait::async_trait]
impl VectorStore for MemoryVectorStore {
    async fn search(
        &self,
        org_id: Uuid,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>> {
        let Some(collection) = self.collections.get(&org_id) else {
            return Ok(None);
        };

        let best = collection
            .iter()
            .map(|(vector, entry)| (cosine_similarity(vector, embedding), entry))
            .filter(|(similarity, _)| *similarity >= threshold)
            .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        Ok(best.map(|(similarity, entry)| SemanticHit {
            entry: entry.clone(),
            similarity,
        }))
    }

    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()> {
        let mut collection = self.collections.entry(org_id).or_default();
        // Same semantics as the Qdrant backend, where the entry id is the point id and
        // the upsert key: re-storing an entry (the TTL refresh on a hit) replaces it,
        // never duplicates — otherwise every hit would grow the collection by one.
        match collection.iter_mut().find(|(_, e)| e.id == entry.id) {
            Some(slot) => *slot = (embedding, entry),
            None => collection.push((embedding, entry)),
        }
        Ok(())
    }

    async fn drop_collection(&self, org_id: Uuid) -> Result<()> {
        self.collections.remove(&org_id);
        Ok(())
    }

    async fn count(&self, org_id: Uuid) -> Result<usize> {
        Ok(self.collections.get(&org_id).map(|c| c.len()).unwrap_or(0))
    }

    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        let mut removed = 0u64;
        if let Some(mut collection) = self.collections.get_mut(&org_id) {
            let before = collection.len();
            collection.retain(|(_, entry)| entry.stored_at >= cutoff_unix);
            removed = (before - collection.len()) as u64;
        }
        Ok(removed)
    }
}

/// Qdrant-backed vector store.
pub struct QdrantVectorStore {
    base_url: String,
    http: reqwest::Client,
}

impl QdrantVectorStore {
    /// Point at a Qdrant instance.
    pub fn new(base_url: impl Into<String>, http: reqwest::Client) -> QdrantVectorStore {
        QdrantVectorStore {
            base_url: base_url.into(),
            http,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }
}

#[async_trait::async_trait]
impl VectorStore for QdrantVectorStore {
    async fn search(
        &self,
        org_id: Uuid,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>> {
        let collection = collection_name(org_id);
        let body = serde_json::json!({
            "vector": embedding,
            "limit": 1,
            "score_threshold": threshold,
            "with_payload": true,
        });

        let response = self
            .http
            .post(self.url(&format!("/collections/{collection}/points/search")))
            .json(&body)
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant search: {e}")))?;

        // A missing collection is simply an organisation with no cache yet.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(AegisError::Store(format!(
                "qdrant search returned {}",
                response.status()
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant decode: {e}")))?;

        let Some(point) = json.pointer("/result/0") else {
            return Ok(None);
        };
        let similarity = point.get("score").and_then(|s| s.as_f64()).unwrap_or(0.0) as f32;
        let Some(payload) = point.get("payload") else {
            return Ok(None);
        };

        match serde_json::from_value::<SemanticEntry>(payload.clone()) {
            Ok(entry) => Ok(Some(SemanticHit { entry, similarity })),
            Err(e) => {
                tracing::warn!(error = %e, "discarding malformed semantic cache payload");
                Ok(None)
            }
        }
    }

    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()> {
        let collection = collection_name(org_id);
        // Create on first write; Qdrant treats an existing collection as a conflict,
        // which is fine to ignore.
        let _ = self
            .http
            .put(self.url(&format!("/collections/{collection}")))
            .json(&serde_json::json!({
                "vectors": {"size": embedding.len(), "distance": "Cosine"}
            }))
            .send()
            .await;

        let body = serde_json::json!({
            "points": [{
                "id": entry.id.to_string(),
                "vector": embedding,
                "payload": entry,
            }]
        });

        let response = self
            .http
            .put(self.url(&format!("/collections/{collection}/points")))
            .json(&body)
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant upsert: {e}")))?;

        if !response.status().is_success() {
            return Err(AegisError::Store(format!(
                "qdrant upsert returned {}",
                response.status()
            )));
        }
        Ok(())
    }

    async fn drop_collection(&self, org_id: Uuid) -> Result<()> {
        let collection = collection_name(org_id);
        self.http
            .delete(self.url(&format!("/collections/{collection}")))
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant drop: {e}")))?;
        Ok(())
    }

    async fn count(&self, org_id: Uuid) -> Result<usize> {
        let collection = collection_name(org_id);
        let response = self
            .http
            .post(self.url(&format!("/collections/{collection}/points/count")))
            .json(&serde_json::json!({"exact": true}))
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant count: {e}")))?;

        if !response.status().is_success() {
            return Ok(0);
        }
        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant decode: {e}")))?;
        Ok(json
            .pointer("/result/count")
            .and_then(|c| c.as_u64())
            .unwrap_or(0) as usize)
    }

    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        // The whole SemanticEntry is the Qdrant payload (REST), so `stored_at` is a
        // top-level numeric field Qdrant can range-filter on directly.
        let collection = collection_name(org_id);
        let response = self
            .http
            .post(self.url(&format!("/collections/{collection}/points/delete")))
            .json(&serde_json::json!({
                "filter": {"must": [{"key": "stored_at", "range": {"lt": cutoff_unix}}]}
            }))
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant purge: {e}")))?;

        // A missing collection is an org with no cache; anything else is real.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(0);
        }
        if !response.status().is_success() {
            return Err(AegisError::Store(format!(
                "qdrant purge returned {}",
                response.status()
            )));
        }
        // Qdrant's delete endpoint does not report the number removed.
        Ok(0)
    }
}

/// The semantic cache.
pub struct SemanticCache<'a> {
    store: &'a dyn VectorStore,
    threshold: f32,
}

/// Adapt the semantic similarity threshold based on task domain:
/// - Code tasks require near-exact semantic match (0.96) because a single token/variable difference alters program logic.
/// - Reasoning tasks require high precision (0.92).
/// - Language / General tasks can use 0.85 to capture natural paraphrasing.
pub fn adaptive_threshold(base: f32, domain: crate::engine::classifier::TaskDomain) -> f32 {
    match domain {
        crate::engine::classifier::TaskDomain::Code => base.max(0.96),
        crate::engine::classifier::TaskDomain::Reasoning => base.max(0.92),
        crate::engine::classifier::TaskDomain::Language
        | crate::engine::classifier::TaskDomain::General => base.clamp(0.82, 0.88),
    }
}

impl<'a> SemanticCache<'a> {
    /// Construct with a vector store and similarity threshold.
    pub fn new(store: &'a dyn VectorStore, threshold: f32) -> SemanticCache<'a> {
        SemanticCache { store, threshold }
    }

    /// Construct with a vector store, base threshold, and task domain for adaptive thresholding.
    pub fn with_domain(
        store: &'a dyn VectorStore,
        base_threshold: f32,
        domain: crate::engine::classifier::TaskDomain,
    ) -> SemanticCache<'a> {
        let threshold = adaptive_threshold(base_threshold, domain);
        SemanticCache { store, threshold }
    }

    /// Look up a request by embedding.
    ///
    /// Similarity is necessary but not sufficient: the stored entry must also pass
    /// [`SemanticContext::admits`] — same requested model, same sampling params, inside
    /// the sliding TTL, and not from this very conversation. A rejected match is a miss,
    /// never an error. A hit refreshes the entry's TTL lease (best effort).
    pub async fn get(
        &self,
        embedding: &[f32],
        org_id: Uuid,
        zero_retention: bool,
        context: &SemanticContext,
        ttl: Duration,
    ) -> Result<Option<SemanticHit>> {
        if zero_retention {
            return Ok(None);
        }
        let Some(hit) = self.store.search(org_id, embedding, self.threshold).await? else {
            return Ok(None);
        };

        if let Err(why) = context.admits(&hit.entry, chrono::Utc::now().timestamp(), ttl) {
            tracing::debug!(
                org_id = %org_id,
                reason = why.as_str(),
                similarity = hit.similarity,
                "semantic cache match rejected: similarity alone is not a hit"
            );
            return Ok(None);
        }

        // Sliding TTL — a hit renews the entry's lease, the same shape the durable
        // tier's promote-on-hit gives. Best effort: a failed refresh must never turn a
        // free cache hit into a failed request.
        let mut refreshed = hit.entry.clone();
        refreshed.stored_at = chrono::Utc::now().timestamp();
        let _ = self
            .store
            .upsert(org_id, embedding.to_vec(), refreshed)
            .await;

        Ok(Some(hit))
    }

    /// Store a response against its embedding, stamped with the request's identity so
    /// future lookups can enforce the same-model/same-params guard.
    pub async fn put(
        &self,
        embedding: Embedding,
        org_id: Uuid,
        zero_retention: bool,
        context: &SemanticContext,
        response: &NormalizedResponse,
        served_model: &str,
    ) -> Result<bool> {
        if zero_retention {
            return Ok(false);
        }
        let entry = SemanticEntry {
            id: Uuid::new_v4(),
            response: response.clone(),
            served_model: served_model.to_string(),
            stored_at: chrono::Utc::now().timestamp(),
            requested_model: context.requested_model.clone(),
            params_digest: context.params_digest.clone(),
            conversation: context.conversation.clone(),
        };
        self.store.upsert(org_id, embedding, entry).await?;
        Ok(true)
    }

    /// Drop an organisation's collection.
    pub async fn invalidate_org(&self, org_id: Uuid) -> Result<()> {
        self.store.drop_collection(org_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role, TokenUsage};

    fn org() -> Uuid {
        Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap()
    }

    fn other_org() -> Uuid {
        Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap()
    }

    fn response(content: &str) -> NormalizedResponse {
        NormalizedResponse {
            id: "r".into(),
            model: "openai/gpt-4o-mini".into(),
            content: content.into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 5,
                output_tokens: 5,
                estimated: false,
                ..Default::default()
            },
            raw: None,
        }
    }

    /// Long enough that nothing realistic expires mid-test.
    const TEST_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

    fn request_for(model: &str, temperature: Option<f64>) -> NormalizedRequest {
        NormalizedRequest {
            temperature,
            ..NormalizedRequest::simple(model, "What is the capital of France?")
        }
    }

    fn context_for(model: &str, temperature: Option<f64>) -> SemanticContext {
        SemanticContext::of(&request_for(model, temperature), None)
    }

    /// Shift every stored timestamp back by `secs`, directly in the store — `put` stamps
    /// "now", and the TTL guard is what must be exercised against age.
    async fn age_all_entries(store: &MemoryVectorStore, org_id: Uuid, secs: i64) {
        if let Some(mut collection) = store.collections.get_mut(&org_id) {
            for (_, entry) in collection.iter_mut() {
                entry.stored_at -= secs;
            }
        }
    }

    async fn latest_stored_at(store: &MemoryVectorStore, org_id: Uuid) -> i64 {
        store
            .collections
            .get(&org_id)
            .map(|c| c.iter().map(|(_, e)| e.stored_at).max().unwrap_or(0))
            .unwrap_or(0)
    }

    #[test]
    fn identical_vectors_have_similarity_one() {
        let v = vec![0.1, 0.2, 0.3, 0.4];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn orthogonal_vectors_have_similarity_zero() {
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn opposite_vectors_have_similarity_minus_one() {
        assert!((cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn degenerate_inputs_return_zero_not_nan() {
        // A NaN here would make every threshold comparison false and silently disable the
        // cache with no error anywhere.
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        assert!(cosine_similarity(&[0.0, 0.0], &[0.0, 0.0]).is_finite());
    }

    #[test]
    fn similarity_is_bounded_even_with_floating_point_error() {
        let v = vec![1e-3f32; 512];
        let similarity = cosine_similarity(&v, &v);
        assert!(
            (-1.0..=1.0).contains(&similarity),
            "out of range: {similarity}"
        );
    }

    #[test]
    fn embedding_text_uses_the_system_prompt_and_last_question() {
        let request = NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "You are terse."),
                Message::text(Role::User, "old question"),
                Message::text(Role::Assistant, "old answer"),
                Message::text(Role::User, "current question"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let text = embedding_text(&request);
        assert!(text.contains("You are terse."));
        assert!(text.contains("current question"));
        // Earlier turns would pull unrelated conversations together.
        assert!(!text.contains("old answer"));
    }

    #[test]
    fn collections_are_named_per_organisation() {
        assert_ne!(collection_name(org()), collection_name(other_org()));
        assert!(collection_name(org()).starts_with("aegis_cache_"));
        // No hyphens: Qdrant collection names are friendlier without them.
        assert!(!collection_name(org()).contains('-'));
    }

    #[tokio::test]
    async fn a_near_identical_request_hits() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", Some(0.0));

        let stored = vec![1.0, 0.0, 0.0];
        cache
            .put(
                stored.clone(),
                org(),
                false,
                &context,
                &response("Paris"),
                "openai/gpt-4o-mini",
            )
            .await
            .unwrap();

        // Slightly rotated, still well above threshold.
        let query = vec![0.999, 0.045, 0.0];
        let hit = cache
            .get(&query, org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hit.entry.response.content, "Paris");
        assert!(hit.similarity >= DEFAULT_SIMILARITY_THRESHOLD);
    }

    #[tokio::test]
    async fn a_dissimilar_request_misses() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", None);

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &context,
                &response("Paris"),
                "m",
            )
            .await
            .unwrap();
        assert!(cache
            .get(&[0.0, 1.0, 0.0], org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn the_threshold_boundary_is_respected() {
        let store = MemoryVectorStore::new();
        let context = context_for("openai/gpt-4o-mini", None);
        cache_put(&store, vec![1.0, 0.0], &context).await;

        // cos(theta) = 0.94 — just under the bar, so it must not hit.
        let angle = 0.94f32.acos();
        let just_below = vec![angle.cos(), angle.sin()];
        let strict = SemanticCache::new(&store, 0.95);
        assert!(strict
            .get(&just_below, org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());

        // Relaxing the threshold lets the same vector through.
        let lenient = SemanticCache::new(&store, 0.90);
        assert!(lenient
            .get(&just_below, org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_some());
    }

    async fn cache_put(store: &MemoryVectorStore, embedding: Embedding, context: &SemanticContext) {
        SemanticCache::new(store, 0.95)
            .put(embedding, org(), false, context, &response("stored"), "m")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn one_org_cannot_match_another_orgs_vectors() {
        // The same isolation guarantee as the exact cache, enforced by collection.
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", None);

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &context,
                &response("confidential"),
                "m",
            )
            .await
            .unwrap();

        assert!(cache
            .get(&[1.0, 0.0, 0.0], other_org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn the_best_match_is_returned_when_several_qualify() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, 0.5);
        let context = context_for("openai/gpt-4o-mini", None);

        cache
            .put(
                vec![1.0, 0.0],
                org(),
                false,
                &context,
                &response("closer"),
                "m",
            )
            .await
            .unwrap();
        cache
            .put(
                vec![0.7, 0.7],
                org(),
                false,
                &context,
                &response("further"),
                "m",
            )
            .await
            .unwrap();

        let hit = cache
            .get(&[1.0, 0.0], org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hit.entry.response.content, "closer");
    }

    #[tokio::test]
    async fn zero_retention_orgs_neither_read_nor_write() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", None);

        assert!(!cache
            .put(vec![1.0, 0.0], org(), true, &context, &response("x"), "m")
            .await
            .unwrap());
        assert_eq!(store.count(org()).await.unwrap(), 0);
        assert!(cache
            .get(&[1.0, 0.0], org(), true, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn invalidation_drops_only_the_named_collection() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, 0.5);
        let context = context_for("openai/gpt-4o-mini", None);

        cache
            .put(vec![1.0, 0.0], org(), false, &context, &response("a"), "m")
            .await
            .unwrap();
        cache
            .put(
                vec![1.0, 0.0],
                other_org(),
                false,
                &context,
                &response("b"),
                "m",
            )
            .await
            .unwrap();

        cache.invalidate_org(org()).await.unwrap();
        assert_eq!(store.count(org()).await.unwrap(), 0);
        assert_eq!(store.count(other_org()).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_empty_collection_is_a_miss_not_an_error() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", None);
        assert!(cache
            .get(&[1.0, 0.0], org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn an_expired_entry_is_a_miss_even_above_threshold() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", Some(0.0));

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &context,
                &response("Paris"),
                "m",
            )
            .await
            .unwrap();
        age_all_entries(&store, org(), TEST_TTL.as_secs() as i64 + 1).await;

        // Perfect similarity, dead lease: still a miss. A stale semantic hit is the
        // failure mode this whole tier is the most sensitive to — it degrades silently.
        assert!(cache
            .get(&[1.0, 0.0, 0.0], org(), false, &context, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_hit_renews_the_sliding_ttl_without_duplicating_and_a_rejection_does_not() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o-mini", Some(0.0));
        let ttl = Duration::from_secs(100);

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &context,
                &response("Paris"),
                "m",
            )
            .await
            .unwrap();
        // 99 seconds old: inside a 100s lease by one second.
        age_all_entries(&store, org(), 99).await;

        let hit = cache
            .get(&[0.999, 0.045, 0.0], org(), false, &context, ttl)
            .await
            .unwrap()
            .expect("inside the TTL");
        assert_eq!(hit.entry.response.content, "Paris");

        // The hit renewed the lease and replaced the entry — it did not add a second
        // one (the memory store now matches Qdrant's id-keyed upsert semantics; a push
        // here would grow the collection by one on every hit, forever).
        assert_eq!(store.count(org()).await.unwrap(), 1);
        let renewed = latest_stored_at(&store, org()).await;
        assert!(
            renewed >= chrono::Utc::now().timestamp() - 5,
            "the hit should have refreshed stored_at to ~now"
        );

        // A rejected match must NOT renew: age past the lease, confirm the miss, and
        // confirm the timestamp was left alone — a rejection refreshing the lease would
        // let an entry live forever off traffic it never served.
        age_all_entries(&store, org(), ttl.as_secs() as i64 + 1).await;
        assert!(cache
            .get(&[0.999, 0.045, 0.0], org(), false, &context, ttl)
            .await
            .unwrap()
            .is_none());
        assert!(
            latest_stored_at(&store, org()).await < renewed,
            "a rejected match must not refresh the lease"
        );
    }

    #[tokio::test]
    async fn a_model_mismatch_is_a_miss() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &context_for("openai/gpt-4o", Some(0.0)),
                &response("big model's answer"),
                "m",
            )
            .await
            .unwrap();

        // Identical wording and embedding, different requested model. The exact tier
        // would have missed on the fingerprint; the semantic tier must not undercut it.
        assert!(cache
            .get(
                &[1.0, 0.0, 0.0],
                org(),
                false,
                &context_for("anthropic/claude-haiku", Some(0.0)),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_sampling_params_mismatch_is_a_miss() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let deterministic = context_for("openai/gpt-4o", Some(0.0));

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &deterministic,
                &response("sampled at 0.0"),
                "m",
            )
            .await
            .unwrap();

        // Same everything except temperature — an answer drawn at 0.5 is not the answer
        // stored at 0.0, even when the question is word-for-word identical.
        assert!(cache
            .get(
                &[1.0, 0.0, 0.0],
                org(),
                false,
                &context_for("openai/gpt-4o", Some(0.5)),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_none());

        // The identical context still hits, proving the miss above was the guard's,
        // not a similarity or store problem.
        assert!(cache
            .get(&[1.0, 0.0, 0.0], org(), false, &deterministic, TEST_TTL)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn a_repeat_inside_the_same_conversation_is_suppressed() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let request = request_for("openai/gpt-4o", Some(0.0));
        let conversation = Some("aegis:affinity:org:conversation-1".to_string());

        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &SemanticContext::of(&request, conversation.clone()),
                &response("turn 1's answer"),
                "m",
            )
            .await
            .unwrap();

        // The same conversation asking something similar again is a follow-up, not a
        // repeat — serving it turn 1's answer is the stale-repeat failure mode every
        // semantic-cache implementer eventually learns to guard (GPTCache's session
        // filter, Bifrost's history threshold).
        assert!(cache
            .get(
                &[1.0, 0.0, 0.0],
                org(),
                false,
                &SemanticContext::of(&request, conversation),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_none());

        // A different conversation — or a request with no conversation at all — may
        // legitimately reuse the stored answer.
        assert!(cache
            .get(
                &[1.0, 0.0, 0.0],
                org(),
                false,
                &SemanticContext::of(
                    &request,
                    Some("aegis:affinity:org:conversation-2".to_string())
                ),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn a_legacy_entry_without_identity_never_matches() {
        // Entries written before the guard fields existed deserialize with empty
        // model/params. They can never equal a real context, so they age out unserved
        // rather than being grandfathered in without the protection.
        let store = MemoryVectorStore::new();
        let legacy = SemanticEntry {
            id: Uuid::new_v4(),
            response: response("old world"),
            served_model: "m".into(),
            stored_at: chrono::Utc::now().timestamp(),
            requested_model: String::new(),
            params_digest: String::new(),
            conversation: None,
        };
        store
            .upsert(org(), vec![1.0, 0.0, 0.0], legacy)
            .await
            .unwrap();

        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        assert!(cache
            .get(
                &[1.0, 0.0, 0.0],
                org(),
                false,
                &context_for("openai/gpt-4o", Some(0.0)),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn purge_expired_removes_only_entries_past_the_cutoff() {
        let store = MemoryVectorStore::new();
        let context = context_for("openai/gpt-4o", Some(0.0));

        // An entry stored 8 days ago, then a fresh one stored "now".
        cache_put(&store, vec![1.0, 0.0, 0.0], &context).await;
        age_all_entries(&store, org(), 8 * 24 * 3600).await;
        cache_put(&store, vec![0.0, 1.0, 0.0], &context).await;
        assert_eq!(store.count(org()).await.unwrap(), 2);

        let cutoff = chrono::Utc::now().timestamp() - 7 * 24 * 3600;
        assert_eq!(store.purge_expired(org(), cutoff).await.unwrap(), 1);
        assert_eq!(store.count(org()).await.unwrap(), 1);
        // The survivor is the fresh one.
        assert!(store
            .search(org(), &[0.0, 1.0, 0.0], 0.99)
            .await
            .unwrap()
            .is_some());
    }

    #[test]
    fn params_digest_is_stable_for_equal_values_and_separating_for_different_ones() {
        assert_eq!(
            params_digest(&request_for("m", Some(0.2))),
            params_digest(&request_for("m", Some(0.2)))
        );
        assert_ne!(
            params_digest(&request_for("m", Some(0.2))),
            params_digest(&request_for("m", Some(0.5)))
        );
        // Absent and explicit-zero are different requests, as the exact fingerprint
        // also treats them.
        assert_ne!(
            params_digest(&request_for("m", None)),
            params_digest(&request_for("m", Some(0.0)))
        );
        // 0.2 and 0.2000000001 agree at the fixed 6-decimal rendering — equal values
        // must digest equally even when the f64s differ in the tail.
        assert_eq!(
            params_digest(&request_for("m", Some(0.2000000001))),
            params_digest(&request_for("m", Some(0.2)))
        );

        let mut bounded = request_for("m", Some(0.2));
        bounded.max_tokens = Some(4_000);
        assert_ne!(
            params_digest(&bounded),
            params_digest(&request_for("m", Some(0.2)))
        );
    }

    #[test]
    fn adaptive_threshold_scales_by_domain() {
        use crate::engine::classifier::TaskDomain;
        let base = 0.90;
        let code_thresh = adaptive_threshold(base, TaskDomain::Code);
        let reason_thresh = adaptive_threshold(base, TaskDomain::Reasoning);
        let lang_thresh = adaptive_threshold(base, TaskDomain::Language);

        assert_eq!(code_thresh, 0.96);
        assert_eq!(reason_thresh, 0.92);
        assert!(lang_thresh <= 0.88);
    }
}
