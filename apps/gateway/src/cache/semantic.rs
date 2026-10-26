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
//! # Tenant isolation, and vector-space isolation
//!
//! Each organisation gets its own Qdrant collections, named from its id. A query cannot
//! reach another tenant's vectors, for the same structural reason the exact cache keys
//! are org-prefixed.
//!
//! Within an organisation there is one collection per embedding model and dimension
//! ([`collection_name`]), so a query vector is only ever compared against vectors the same
//! model produced (audit A-036). A cosine similarity between vectors from two different
//! models is a number with no meaning, and a threshold can still pass it.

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
    /// The embedding model that produced this entry's vector (A-036). The entry lives in
    /// that model's own collection; recording it here as well lets the guard refuse a
    /// cross-model match outright should a vector ever be found anywhere else. Empty on
    /// entries written before this field existed, which therefore never match.
    #[serde(default)]
    pub embedding_model: String,
    /// Cache v2's context key for this entry ([`crate::cache::v2::key::context_key`]):
    /// same system prompt, same earlier turns, same documents, images, tools and format.
    /// A v2 semantic match is only ever looked for inside one namespace, so a paraphrase
    /// of a question can hit while the same question about another document cannot. Empty
    /// on legacy entries, which a namespace search therefore never returns.
    #[serde(default)]
    pub namespace: String,
    /// The question that produced this entry, which cache v2's salient-token guard
    /// compares against the asker's ([`crate::cache::v2::guard::check`]). Empty on legacy
    /// entries.
    #[serde(default)]
    pub question: String,
    /// When this entry's own life ends: `stored_at + ttl_for(task)` as `rules::decide`
    /// set it at store time, as an absolute unix timestamp.
    ///
    /// Carried on the entry because the TTL belongs to the answer, not to the asker. A
    /// semantic hit used to be judged fresh against the *asking* request's TTL, and the
    /// exact-key back-fill then wrote that expiry into the exact tiers: two questions in
    /// one namespace that classify differently (a 1-day FactualQa answer, a 7-day Coding
    /// question) let a one-day answer be served for seven, re-extended by each hit up to
    /// `rules::MAX_AGE`. That is the sliding-life defect A-011 exists about, and the brief
    /// forbids it ("TTL from decide(), never extended on hit"). `0` on entries written
    /// before this field existed, which fall back to the asker's TTL as before (track R
    /// review round 3).
    #[serde(default)]
    pub expires_at: i64,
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
    /// The embedding model that produced this request's vector — `Embedder::model_id` —
    /// which picks the collection searched and written, and which a match must share.
    pub embedding_model: String,
}

impl SemanticContext {
    /// Build the guard context for a request. The conversation key is the same
    /// org-scoped stem hash conversation affinity uses, so the two features partition
    /// conversations identically. `embedding_model` is the embedder's
    /// [`model_id`](crate::cache::embed::Embedder::model_id).
    pub fn of(
        request: &NormalizedRequest,
        conversation: Option<String>,
        embedding_model: &str,
    ) -> Self {
        SemanticContext {
            requested_model: request.model.clone(),
            params_digest: params_digest(request),
            conversation,
            embedding_model: embedding_model.to_string(),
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
        if entry.embedding_model != self.embedding_model {
            return Err(SemanticReject::EmbeddingModelMismatch);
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
        // The legacy tier is namespace-blind: it reads the same Qdrant collection through
        // `VectorStore::search`, which has no namespace filter. Cache v2 is the first
        // thing here to cache a *personal* request, and the only thing keeping one user's
        // personal answer away from another's is the `user_scope` folded into
        // `key::context_key` and matched by `search_namespace`. On `shadow` or `ab:N` a
        // paraphrase can land on this arm, where every other gate passes (same embedding
        // model, same requested model, same params digest, and `conversation` is `None` on
        // every v2 entry) — so user A's answer was servable to user B, and the refresh
        // below would also slide a v2 entry's `stored_at`, which A-011 exists to prevent.
        // The legacy tier writes `namespace: String::new()` unconditionally, so this costs
        // it nothing (track R review round 3, CLAUDE.md rule 2).
        if !entry.namespace.is_empty() {
            return Err(SemanticReject::NamespaceMismatch);
        }
        Ok(())
    }
}

/// Why a similarity match was nevertheless not served. Logged at debug, surfaced in
/// tests — a rejected match is a miss, never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticReject {
    Expired,
    /// The stored vector came from a different embedding model than the query's.
    EmbeddingModelMismatch,
    ModelMismatch,
    ParamsMismatch,
    SameConversation,
    /// A cache v2 entry, which carries a namespace and may only be served through
    /// `search_namespace`. The namespace-blind legacy tier must never return one.
    NamespaceMismatch,
}

impl SemanticReject {
    pub fn as_str(self) -> &'static str {
        match self {
            SemanticReject::Expired => "expired",
            SemanticReject::EmbeddingModelMismatch => "embedding_model_mismatch",
            SemanticReject::ModelMismatch => "model_mismatch",
            SemanticReject::ParamsMismatch => "params_mismatch",
            SemanticReject::SameConversation => "same_conversation",
            SemanticReject::NamespaceMismatch => "namespace_mismatch",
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

/// Whether a request's answer depends on tool traffic, which an embedding cannot see.
///
/// The semantic tier matches on the last question's meaning. A turn that carries tool
/// definitions, a model's tool call, or a tool's result has an answer that depends on
/// *those*, and two requests whose questions read alike can need different answers — or,
/// worse, a stored answer that is itself a tool call gets handed to a plain question.
///
/// Both happened on the deployment (live QA 2026-10-27, requests 303, 306 and 311): a
/// `[question, assistant tool_call, tool result]` turn was answered from a semantic entry
/// stored for the bare question, so the caller received a repeat tool call instead of the
/// answer, and one of those entries still carried a provider's own pre-release shape. The
/// exact tier covers this through the fingerprint (A-005); the semantic tier cannot, so it
/// stands aside: no lookup, and nothing stored.
pub fn carries_tool_traffic(request: &NormalizedRequest) -> bool {
    if !request.tools.is_empty() || request.tool_choice.is_some() {
        return true;
    }
    request.messages.iter().any(|message| {
        message.role == crate::types::Role::Tool
            || message.tool_call_id.is_some()
            || message.tool_calls.as_ref().is_some_and(|calls| {
                calls
                    .as_array()
                    .map(|list| !list.is_empty())
                    .unwrap_or(true)
            })
    })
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

/// The Qdrant collection holding one organisation's vectors from one embedding model at
/// one dimension.
///
/// Tenant isolation is the org id at the front. Vector-space isolation (A-036) is the
/// rest: a query vector is only ever compared against vectors the same model produced at
/// the same dimension, because nothing else is in the collection it searches. Before
/// A-036 an organisation had a single collection holding whatever its replicas' embedders
/// happened to produce, with two failure modes. A switch to a model of another dimension
/// (bge-small's 384 to text-embedding-3-small's 1536) made Qdrant reject every later
/// search and write for that organisation with a dimension error — its semantic cache
/// silently over. A switch between two models of the *same* dimension
/// (text-embedding-ada-002 and text-embedding-3-small are both 1536) raised no error at
/// all: vectors from different spaces were compared, and the similarity scores meant
/// nothing.
///
/// The name spells out a slug of the model id and the dimension, for an operator reading
/// Qdrant's collection list, then a short digest of the exact model id and dimension, so
/// two ids that differ only in punctuation or case can never share a collection.
pub fn collection_name(org_id: Uuid, embedding_model: &str, dims: usize) -> String {
    let slug: String = embedding_model
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(MAX_MODEL_SLUG)
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(b"aegis-semantic-space-v1\0");
    hasher.update(embedding_model.as_bytes());
    hasher.update(b"\0");
    hasher.update(dims.to_string().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!(
        "{}_{slug}_{dims}_{}",
        org_collection_prefix(org_id),
        &digest[..8]
    )
}

/// How much of the model id a collection name spells out. Qdrant stores each collection
/// in a directory named after it, so the whole name has to stay well inside a
/// filesystem's 255-byte limit; the digest keeps truncated names distinct.
const MAX_MODEL_SLUG: usize = 64;

/// The start of every collection name belonging to `org_id`. On its own it is also the
/// exact name of the organisation's single pre-A-036 collection, whose vectors came from
/// an unrecorded mix of models: never searched again, only purged as its entries expire.
fn org_collection_prefix(org_id: Uuid) -> String {
    format!("aegis_cache_{}", org_id.simple())
}

/// Is this the pre-A-036 collection name — `aegis_cache_<org>` with no embedding-model
/// suffix? Its vectors came from an unrecorded mix of models, so none of them is ever
/// searched again (`collection_name` always appends a model and a dimension). The nightly
/// sweep drops the whole collection rather than waiting for every entry to expire
/// (audit A-055).
pub(crate) fn is_legacy_collection(name: &str) -> bool {
    match name.strip_prefix("aegis_cache_") {
        Some(rest) => rest.len() == 32 && rest.chars().all(|c| c.is_ascii_hexdigit()),
        None => false,
    }
}

/// The organisation a collection name belongs to, if it is one of ours at all.
///
/// Every Aegis collection name starts `aegis_cache_<org id as 32 hex chars>`
/// ([`org_collection_prefix`]), so this both identifies the tenant and rejects a
/// collection that merely happens to share the prefix.
pub(crate) fn owning_org(name: &str) -> Option<Uuid> {
    let rest = name.strip_prefix("aegis_cache_")?;
    let (hex, tail) = rest.split_at_checked(32)?;
    if !(tail.is_empty() || tail.starts_with('_')) {
        return None;
    }
    Uuid::parse_str(hex).ok()
}

/// Whether a collection belongs to `org_id` — one of its per-model collections, or its
/// pre-A-036 one. Org ids are fixed-width hex, so one organisation's prefix can never be
/// the start of another organisation's collection name.
pub(crate) fn is_org_collection(name: &str, org_id: Uuid) -> bool {
    match name.strip_prefix(&org_collection_prefix(org_id)) {
        Some(rest) => rest.is_empty() || rest.starts_with('_'),
        None => false,
    }
}

/// Vector storage for the semantic cache.
///
/// A trait so the pipeline can be tested without Qdrant, and so a different vector store
/// can be substituted without touching the cache logic.
///
/// Searches and writes address one collection — an organisation's vectors from one
/// embedding model at one dimension ([`collection_name`]). The per-organisation
/// housekeeping (`drop_collection`, `count`, `purge_expired`) covers every collection the
/// organisation has.
#[async_trait::async_trait]
pub trait VectorStore: Send + Sync {
    /// Nearest neighbour among `org_id`'s vectors from `embedding_model` at this
    /// embedding's dimension, if any meets `threshold`.
    async fn search(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>>;

    /// Up to `limit` nearest neighbours at or above `threshold`, best first, restricted to
    /// one cache v2 namespace ([`SemanticEntry::namespace`]).
    ///
    /// Cache v2 needs several candidates, not one: the nearest neighbour may fail the
    /// salient-token guard while the second passes it, and the single-best `search` would
    /// turn that into a miss. An entry with no namespace is never returned, and an empty
    /// `namespace` matches nothing — a request whose context is unknown must not see
    /// everyone else's answers.
    async fn search_namespace(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<SemanticHit>>;

    /// Store an entry in the collection of the model that embedded it
    /// (`entry.embedding_model`) at this embedding's dimension, so a vector can only ever
    /// land among vectors from its own space.
    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()>;

    /// Delete every collection an organisation has.
    async fn drop_collection(&self, org_id: Uuid) -> Result<()>;

    /// Number of stored vectors for an organisation, across all of its collections.
    async fn count(&self, org_id: Uuid) -> Result<usize>;

    /// Physically delete entries stored before `cutoff_unix` in every collection
    /// belonging to one of `own_orgs`, and drop any pre-A-036 collection of theirs
    /// outright (audit A-055).
    ///
    /// One sweep, not one call per organisation: `purge_expired` has to list Qdrant's
    /// collections to find an organisation's, and the nightly job ran it once per tenant,
    /// so the listing cost grew with the customer count for no reason. Entry expiry does
    /// not depend on which organisation an entry belongs to, so one pass over the
    /// collections does the whole job. Returns entries removed where the backend can
    /// report it; best-effort by design, like `purge_expired`.
    ///
    /// `own_orgs` is what keeps that one pass safe on a **shared Qdrant**, which is a
    /// supported self-hosted shape: filtering on the `aegis_cache_` prefix alone, as the
    /// first cut of this sweep did, let whichever deployment ran its nightly job first
    /// range-delete another deployment's points at its own `semantic_cache_ttl` and drop
    /// another deployment's pre-A-036 collections outright. The replaced per-org loop was
    /// accidentally safe because it only ever named a known org's collections (track R
    /// review round 3).
    async fn purge_expired_sweep(
        &self,
        cutoff_unix: i64,
        own_orgs: &std::collections::HashSet<Uuid>,
    ) -> Result<u64>;

    /// Physically delete entries stored before `cutoff_unix`, in every collection the
    /// organisation has — the pre-A-036 one included, whose entries are never read again
    /// and are cleaned out here as they expire. Correctness never depends on this —
    /// `SemanticCache::get` already refuses expired entries lazily — this is storage
    /// hygiene, run from the scheduler's nightly window. Returns entries removed where
    /// the backend can report it; best-effort by design.
    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        let _ = (org_id, cutoff_unix);
        Ok(0)
    }
}

/// In-memory vector store.
///
/// Used in development and tests, and correct for a single instance. Linear scan, so it
/// is only appropriate at small scale — Qdrant handles production.
///
/// Keyed by [`collection_name`] exactly as Qdrant is, so the two backends partition
/// tenants and embedding spaces the same way.
#[derive(Default)]
pub struct MemoryVectorStore {
    collections: dashmap::DashMap<String, Vec<(Embedding, SemanticEntry)>>,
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
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>> {
        let name = collection_name(org_id, embedding_model, embedding.len());
        let Some(collection) = self.collections.get(&name) else {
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

    async fn search_namespace(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<SemanticHit>> {
        if namespace.is_empty() {
            return Ok(Vec::new());
        }
        let name = collection_name(org_id, embedding_model, embedding.len());
        let Some(collection) = self.collections.get(&name) else {
            return Ok(Vec::new());
        };
        let mut hits: Vec<SemanticHit> = collection
            .iter()
            .filter(|(_, entry)| entry.namespace == namespace)
            .map(|(vector, entry)| SemanticHit {
                similarity: cosine_similarity(vector, embedding),
                entry: entry.clone(),
            })
            .filter(|hit| hit.similarity >= threshold)
            .collect();
        hits.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
        hits.truncate(limit);
        Ok(hits)
    }

    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()> {
        let name = collection_name(org_id, &entry.embedding_model, embedding.len());
        let mut collection = self.collections.entry(name).or_default();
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
        self.collections
            .retain(|name, _| !is_org_collection(name, org_id));
        Ok(())
    }

    async fn count(&self, org_id: Uuid) -> Result<usize> {
        Ok(self
            .collections
            .iter()
            .filter(|collection| is_org_collection(collection.key(), org_id))
            .map(|collection| collection.value().len())
            .sum())
    }

    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        let mut removed = 0u64;
        for mut collection in self.collections.iter_mut() {
            if !is_org_collection(collection.key(), org_id) {
                continue;
            }
            let before = collection.len();
            collection.retain(|(_, entry)| entry.stored_at >= cutoff_unix);
            removed += (before - collection.len()) as u64;
        }
        Ok(removed)
    }

    async fn purge_expired_sweep(
        &self,
        cutoff_unix: i64,
        own_orgs: &std::collections::HashSet<Uuid>,
    ) -> Result<u64> {
        let ours = |name: &str| owning_org(name).is_some_and(|org| own_orgs.contains(&org));
        let mut removed = 0u64;
        let legacy: Vec<String> = self
            .collections
            .iter()
            .map(|c| c.key().clone())
            .filter(|name| is_legacy_collection(name) && ours(name))
            .collect();
        for name in legacy {
            if let Some((_, entries)) = self.collections.remove(&name) {
                removed += entries.len() as u64;
            }
        }
        for mut collection in self.collections.iter_mut() {
            if !ours(collection.key()) {
                continue;
            }
            let before = collection.len();
            collection.retain(|(_, entry)| entry.stored_at >= cutoff_unix);
            removed += (before - collection.len()) as u64;
        }
        Ok(removed)
    }
}

/// Qdrant-backed vector store.
pub struct QdrantVectorStore {
    base_url: String,
    http: reqwest::Client,
    /// Collections whose `namespace` payload index this process has already created, so
    /// the idempotent index call costs one round trip per collection per process rather
    /// than one per write.
    indexed: dashmap::DashSet<String>,
}

impl QdrantVectorStore {
    /// Point at a Qdrant instance.
    pub fn new(base_url: impl Into<String>, http: reqwest::Client) -> QdrantVectorStore {
        QdrantVectorStore {
            base_url: base_url.into(),
            http,
            indexed: dashmap::DashSet::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }

    /// Every collection `org_id` has. Qdrant has no prefix query, so this lists all
    /// collections and filters — per-organisation housekeeping only, never on the
    /// request path.
    async fn org_collections(&self, org_id: Uuid) -> Result<Vec<String>> {
        let response = self
            .http
            .get(self.url("/collections"))
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant list: {e}")))?;
        if !response.status().is_success() {
            return Err(AegisError::Store(format!(
                "qdrant list returned {}",
                response.status()
            )));
        }
        let listing: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant decode: {e}")))?;
        Ok(org_collections_in(&listing, org_id))
    }

    /// Every `aegis_cache_*` collection, whoever owns it: the nightly sweep's single
    /// listing (audit A-055).
    async fn all_aegis_collections(&self) -> Result<Vec<String>> {
        let response = self
            .http
            .get(self.url("/collections"))
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant list: {e}")))?;
        if !response.status().is_success() {
            return Err(AegisError::Store(format!(
                "qdrant list returned {}",
                response.status()
            )));
        }
        let listing: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant decode: {e}")))?;
        Ok(listing
            .pointer("/result/collections")
            .and_then(|collections| collections.as_array())
            .into_iter()
            .flatten()
            .filter_map(|collection| collection.get("name").and_then(|name| name.as_str()))
            .filter(|name| name.starts_with("aegis_cache_"))
            .map(str::to_string)
            .collect())
    }

    /// Index the `namespace` payload field as a keyword, so cache v2's namespace filter is
    /// an index lookup rather than a scan of the organisation's whole collection. Called
    /// on every write and idempotent: Qdrant treats an existing index as a conflict, which
    /// is as good as success here.
    ///
    /// The collection is remembered only *after* a response arrives. It used to be
    /// inserted into `indexed` before the PUT, with the result discarded, so a Qdrant that
    /// was briefly unreachable on the first write to a new collection left that replica
    /// believing the index existed for the rest of the process's life. Correctness was
    /// unaffected (Qdrant filters without an index) — it was a silent latency cliff, every
    /// v2 semantic search scanning the organisation's whole collection (track R review
    /// round 3).
    async fn ensure_namespace_index(&self, collection: &str) {
        if self.indexed.contains(collection) {
            return;
        }
        let response = self
            .http
            .put(self.url(&format!("/collections/{collection}/index")))
            .json(&serde_json::json!({
                "field_name": "namespace", "field_schema": "keyword"
            }))
            .send()
            .await;
        match response {
            // 409 included: an index that already exists is the state we wanted.
            Ok(r) if r.status().is_success() || r.status() == reqwest::StatusCode::CONFLICT => {
                self.indexed.insert(collection.to_string());
            }
            Ok(r) => tracing::debug!(
                collection,
                status = %r.status(),
                "namespace payload index not created; retrying on the next write"
            ),
            Err(e) => tracing::debug!(
                collection,
                error = %e,
                "namespace payload index not created; retrying on the next write"
            ),
        }
    }
}

/// The names in a Qdrant `GET /collections` response that belong to `org_id`.
fn org_collections_in(listing: &serde_json::Value, org_id: Uuid) -> Vec<String> {
    listing
        .pointer("/result/collections")
        .and_then(|collections| collections.as_array())
        .into_iter()
        .flatten()
        .filter_map(|collection| collection.get("name").and_then(|name| name.as_str()))
        .filter(|name| is_org_collection(name, org_id))
        .map(str::to_string)
        .collect()
}

#[async_trait::async_trait]
impl VectorStore for QdrantVectorStore {
    async fn search(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>> {
        let collection = collection_name(org_id, embedding_model, embedding.len());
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

    async fn search_namespace(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<SemanticHit>> {
        if namespace.is_empty() {
            return Ok(Vec::new());
        }
        let collection = collection_name(org_id, embedding_model, embedding.len());
        // The namespace is a keyword payload filter, indexed on first write
        // (`ensure_namespace_index`), so Qdrant narrows to one context before scoring
        // rather than after.
        let body = serde_json::json!({
            "vector": embedding,
            "limit": limit,
            "score_threshold": threshold,
            "with_payload": true,
            "filter": {"must": [{"key": "namespace", "match": {"value": namespace}}]},
        });

        let response = self
            .http
            .post(self.url(&format!("/collections/{collection}/points/search")))
            .json(&body)
            .send()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant search: {e}")))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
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

        Ok(json
            .pointer("/result")
            .and_then(|r| r.as_array())
            .into_iter()
            .flatten()
            .filter_map(|point| {
                let similarity = point.get("score").and_then(|s| s.as_f64())? as f32;
                let payload = point.get("payload")?;
                match serde_json::from_value::<SemanticEntry>(payload.clone()) {
                    Ok(entry) => Some(SemanticHit { entry, similarity }),
                    Err(e) => {
                        tracing::warn!(error = %e, "discarding malformed semantic cache payload");
                        None
                    }
                }
            })
            .collect())
    }

    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()> {
        let collection = collection_name(org_id, &entry.embedding_model, embedding.len());
        // Create on first write; Qdrant treats an existing collection as a conflict,
        // which is fine to ignore — the name already fixes the dimension, so an existing
        // collection always has the size this vector needs.
        let _ = self
            .http
            .put(self.url(&format!("/collections/{collection}")))
            .json(&serde_json::json!({
                "vectors": {"size": embedding.len(), "distance": "Cosine"}
            }))
            .send()
            .await;
        self.ensure_namespace_index(&collection).await;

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
        for collection in self.org_collections(org_id).await? {
            let response = self
                .http
                .delete(self.url(&format!("/collections/{collection}")))
                .send()
                .await
                .map_err(|e| AegisError::Store(format!("qdrant drop: {e}")))?;
            // `reqwest` answers `Ok` for a 500 too, so ignoring the status reported a
            // vector-tier purge that did not happen: `purge_org` set `vectors_dropped`,
            // `failed_tiers` stayed empty, the route answered 200 and the audit row said
            // `complete: true` while the questions and answers were still in Qdrant — in
            // the one tier that stores them as plaintext. Checked the way `purge_expired`
            // checks it, so a failure reaches `failed_tiers` and the operator is told to
            // retry (track R review round 3, A-033).
            if !response.status().is_success()
                && response.status() != reqwest::StatusCode::NOT_FOUND
            {
                return Err(AegisError::Store(format!(
                    "qdrant drop returned {}",
                    response.status()
                )));
            }
        }
        Ok(())
    }

    async fn count(&self, org_id: Uuid) -> Result<usize> {
        let mut total = 0usize;
        for collection in self.org_collections(org_id).await? {
            let response = self
                .http
                .post(self.url(&format!("/collections/{collection}/points/count")))
                .json(&serde_json::json!({"exact": true}))
                .send()
                .await
                .map_err(|e| AegisError::Store(format!("qdrant count: {e}")))?;

            if !response.status().is_success() {
                continue;
            }
            let json: serde_json::Value = response
                .json()
                .await
                .map_err(|e| AegisError::Store(format!("qdrant decode: {e}")))?;
            total += json
                .pointer("/result/count")
                .and_then(|c| c.as_u64())
                .unwrap_or(0) as usize;
        }
        Ok(total)
    }

    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        // The whole SemanticEntry is the Qdrant payload (REST), so `stored_at` is a
        // top-level numeric field Qdrant can range-filter on directly.
        for collection in self.org_collections(org_id).await? {
            let response = self
                .http
                .post(self.url(&format!("/collections/{collection}/points/delete")))
                .json(&serde_json::json!({
                    "filter": {"must": [{"key": "stored_at", "range": {"lt": cutoff_unix}}]}
                }))
                .send()
                .await
                .map_err(|e| AegisError::Store(format!("qdrant purge: {e}")))?;

            // A collection dropped since the listing has nothing left to purge; anything
            // else is real.
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                continue;
            }
            if !response.status().is_success() {
                return Err(AegisError::Store(format!(
                    "qdrant purge returned {}",
                    response.status()
                )));
            }
        }
        // Qdrant's delete endpoint does not report the number removed.
        Ok(0)
    }

    async fn purge_expired_sweep(
        &self,
        cutoff_unix: i64,
        own_orgs: &std::collections::HashSet<Uuid>,
    ) -> Result<u64> {
        // One listing for the whole sweep (A-055), restricted to this deployment's own
        // tenants so a shared Qdrant is safe (see the trait's note).
        for collection in self.all_aegis_collections().await? {
            if !owning_org(&collection).is_some_and(|org| own_orgs.contains(&org)) {
                continue;
            }
            if is_legacy_collection(&collection) {
                let _ = self
                    .http
                    .delete(self.url(&format!("/collections/{collection}")))
                    .send()
                    .await;
                continue;
            }
            let response = self
                .http
                .post(self.url(&format!("/collections/{collection}/points/delete")))
                .json(&serde_json::json!({
                    "filter": {"must": [{"key": "stored_at", "range": {"lt": cutoff_unix}}]}
                }))
                .send()
                .await
                .map_err(|e| AegisError::Store(format!("qdrant purge: {e}")))?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                continue;
            }
            if !response.status().is_success() {
                return Err(AegisError::Store(format!(
                    "qdrant purge returned {}",
                    response.status()
                )));
            }
        }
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
    /// Only the collection of `context.embedding_model` at this embedding's dimension is
    /// searched (A-036). Similarity is necessary but not sufficient: the stored entry must
    /// also pass [`SemanticContext::admits`] — same embedding model, same requested model,
    /// same sampling params, inside the sliding TTL, and not from this very conversation.
    /// A rejected match is a miss, never an error. A hit refreshes the entry's TTL lease
    /// (best effort).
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
        let Some(hit) = self
            .store
            .search(org_id, &context.embedding_model, embedding, self.threshold)
            .await?
        else {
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
    /// future lookups can enforce the same-model/same-params guard — and with the
    /// embedding model, which also decides the collection it is written to.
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
            // The legacy semantic tier has no notion of a cache v2 namespace or a stored
            // question, so its entries are never returned by a namespace search.
            namespace: String::new(),
            question: String::new(),
            // The legacy tier has no per-task TTL either: it expires on the collection's
            // own `semantic_cache_ttl`, as it always has.
            expires_at: 0,
            id: Uuid::new_v4(),
            response: response.clone(),
            served_model: served_model.to_string(),
            stored_at: chrono::Utc::now().timestamp(),
            requested_model: context.requested_model.clone(),
            params_digest: context.params_digest.clone(),
            conversation: context.conversation.clone(),
            embedding_model: context.embedding_model.clone(),
        };
        self.store.upsert(org_id, embedding, entry).await?;
        Ok(true)
    }

    /// Drop every collection an organisation has.
    pub async fn invalidate_org(&self, org_id: Uuid) -> Result<()> {
        self.store.drop_collection(org_id).await
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn tool_traffic_is_not_semantically_cacheable() {
        use crate::types::{Message, NormalizedRequest, Role};

        let plain = NormalizedRequest::simple("gpt-4o-mini", "What is the capital of France?");
        assert!(!carries_tool_traffic(&plain));

        let mut with_tools = plain.clone();
        with_tools.tools = vec![serde_json::json!({
            "type": "function",
            "function": {"name": "get_weather"}
        })];
        assert!(carries_tool_traffic(&with_tools), "tool definitions");

        let mut forced = plain.clone();
        forced.tool_choice = Some(serde_json::json!("required"));
        assert!(carries_tool_traffic(&forced), "tool_choice");

        // The live failure: a question, the model's call, the tool's answer. Answered from
        // an entry stored for the bare question, the caller got the call back again.
        let mut loop_turn = plain.clone();
        loop_turn.messages.push(Message {
            role: Role::Assistant,
            content: None,
            name: None,
            tool_calls: Some(serde_json::json!([{
                "id": "call_1",
                "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
            }])),
            tool_call_id: None,
        });
        assert!(carries_tool_traffic(&loop_turn), "an assistant tool call");

        let mut with_result = plain.clone();
        with_result.messages.push(Message {
            role: Role::Tool,
            content: Some(crate::types::Content::Text("17C, light rain".into())),
            name: None,
            tool_calls: None,
            tool_call_id: Some("call_1".into()),
        });
        assert!(carries_tool_traffic(&with_result), "a tool result");

        // An assistant turn that merely carries an empty list is still a plain turn.
        let mut empty_calls = plain.clone();
        empty_calls.messages.push(Message {
            role: Role::Assistant,
            content: Some(crate::types::Content::Text("Paris.".into())),
            name: None,
            tool_calls: Some(serde_json::json!([])),
            tool_call_id: None,
        });
        assert!(!carries_tool_traffic(&empty_calls));
    }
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

    /// The embedding model every test context below embeds with, unless it says otherwise.
    const TEST_EMBEDDING_MODEL: &str = "test/embedder";

    fn context_for(model: &str, temperature: Option<f64>) -> SemanticContext {
        SemanticContext::of(&request_for(model, temperature), None, TEST_EMBEDDING_MODEL)
    }

    /// The same request identity as [`context_for`], embedded by `embedding_model`.
    fn context_embedded_by(embedding_model: &str) -> SemanticContext {
        SemanticContext::of(
            &request_for("openai/gpt-4o-mini", Some(0.0)),
            None,
            embedding_model,
        )
    }

    /// Shift every stored timestamp back by `secs`, directly in the store — `put` stamps
    /// "now", and the TTL guard is what must be exercised against age.
    async fn age_all_entries(store: &MemoryVectorStore, org_id: Uuid, secs: i64) {
        for mut collection in store.collections.iter_mut() {
            if !is_org_collection(collection.key(), org_id) {
                continue;
            }
            for (_, entry) in collection.iter_mut() {
                entry.stored_at -= secs;
            }
        }
    }

    async fn latest_stored_at(store: &MemoryVectorStore, org_id: Uuid) -> i64 {
        store
            .collections
            .iter()
            .filter(|collection| is_org_collection(collection.key(), org_id))
            .flat_map(|collection| {
                collection
                    .value()
                    .iter()
                    .map(|(_, e)| e.stored_at)
                    .collect::<Vec<_>>()
            })
            .max()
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
        let name = |org_id| collection_name(org_id, "openai/text-embedding-3-small", 1536);
        assert_ne!(name(org()), name(other_org()));
        assert!(name(org()).starts_with("aegis_cache_"));
        // No hyphens: Qdrant collection names are friendlier without them.
        assert!(!name(org()).contains('-'));
    }

    #[test]
    fn a036_collections_are_named_per_organisation_embedding_model_and_dimension() {
        let small = collection_name(org(), "openai/text-embedding-3-small", 1536);
        // Same dimension, different model: the case that used to compare silently.
        let ada = collection_name(org(), "openai/text-embedding-ada-002", 1536);
        // Same model id, different dimension.
        let resized = collection_name(org(), "openai/text-embedding-3-small", 512);
        let bge = collection_name(org(), "local/bge-small-en-v1.5", 384);
        let all = [&small, &ada, &resized, &bge];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }

        // Deterministic — the property A-036 is about: every replica and every restart
        // must address the same collection for the same model.
        assert_eq!(
            small,
            collection_name(org(), "openai/text-embedding-3-small", 1536)
        );
        // Ids that differ only in punctuation or case share a slug, never a collection.
        assert_ne!(
            collection_name(org(), "custom/a-b", 8),
            collection_name(org(), "custom/a_b", 8)
        );
        assert_ne!(
            collection_name(org(), "custom/Model", 8),
            collection_name(org(), "custom/model", 8)
        );

        for name in all {
            assert!(name.starts_with(&format!("aegis_cache_{}_", org().simple())));
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{name} must be safe as a Qdrant collection name"
            );
            assert!(is_org_collection(name, org()));
            assert!(!is_org_collection(name, other_org()));
        }
        // A model id of any length still yields a name well inside the 255-byte limit.
        let long = collection_name(org(), &"x".repeat(1_000), 1536);
        assert!(long.len() < 200, "{} bytes", long.len());
    }

    #[test]
    fn a036_the_pre_a036_collection_still_counts_as_the_organisations() {
        // So the nightly purge keeps expiring the vectors written before collections were
        // per model, instead of leaving them behind forever.
        let legacy = format!("aegis_cache_{}", org().simple());
        assert!(is_org_collection(&legacy, org()));
        assert!(!is_org_collection(&legacy, other_org()));
        assert!(!is_org_collection("aegis_cache_", org()));
        assert!(!is_org_collection("unrelated_collection", org()));
    }

    #[test]
    fn a036_only_the_organisations_collections_are_picked_out_of_a_qdrant_listing() {
        let mine = collection_name(org(), "openai/text-embedding-3-small", 1536);
        let my_bge = collection_name(org(), "local/bge-small-en-v1.5", 384);
        let legacy = format!("aegis_cache_{}", org().simple());
        let theirs = collection_name(other_org(), "openai/text-embedding-3-small", 1536);
        // The shape of Qdrant's `GET /collections` response.
        let listing = serde_json::json!({
            "result": {"collections": [
                {"name": mine}, {"name": theirs}, {"name": legacy},
                {"name": "something_else"}, {"name": my_bge},
            ]},
            "status": "ok",
            "time": 0.0001
        });
        let mut found = org_collections_in(&listing, org());
        found.sort();
        let mut expected = vec![mine, my_bge, legacy];
        expected.sort();
        assert_eq!(found, expected);
        assert!(org_collections_in(&serde_json::json!({}), org()).is_empty());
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
    async fn the_namespace_blind_legacy_tier_never_returns_a_cache_v2_entry() {
        // Track R review round 3, CLAUDE.md rule 2: cache v2 is the first thing here to
        // cache a personal request, and a user scope folded into `key::context_key` is all
        // that keeps one user's personal answer away from another's. The legacy tier reads
        // the same collection through `VectorStore::search`, which has no namespace
        // filter, so on `shadow` or `ab:N` user B's paraphrase could be served user A's
        // answer — and the sliding refresh would reset a v2 entry's `stored_at`, which
        // A-011 forbids.
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let context = context_for("openai/gpt-4o", Some(0.0));
        // A v2-shaped entry: identical on every legacy gate, and scoped to one user.
        let stored_at = chrono::Utc::now().timestamp();
        let v2_entry = SemanticEntry {
            namespace: "org:1:epoch:0:user:key:A".into(),
            question: "what does HTTP 409 mean".into(),
            expires_at: stored_at + 86_400,
            id: Uuid::new_v4(),
            response: response("user A's personal answer"),
            served_model: "openai/gpt-4o".into(),
            stored_at,
            requested_model: context.requested_model.clone(),
            params_digest: context.params_digest.clone(),
            conversation: None,
            embedding_model: TEST_EMBEDDING_MODEL.into(),
        };
        store
            .upsert(org(), vec![1.0, 0.0, 0.0], v2_entry.clone())
            .await
            .unwrap();

        assert!(
            cache
                .get(&[1.0, 0.0, 0.0], org(), false, &context, TEST_TTL)
                .await
                .unwrap()
                .is_none(),
            "the legacy tier must not reach a namespaced entry"
        );
        // And the refresh did not slide it (A-011).
        let found = store
            .search(org(), TEST_EMBEDDING_MODEL, &[1.0, 0.0, 0.0], 0.0)
            .await
            .unwrap()
            .expect("the entry is still stored");
        assert_eq!(found.entry.stored_at, stored_at);

        // The same entry without a namespace is a legacy entry and does hit, proving the
        // miss above was this guard's.
        let mut legacy = v2_entry;
        legacy.namespace = String::new();
        store
            .upsert(org(), vec![1.0, 0.0, 0.0], legacy)
            .await
            .unwrap();
        assert!(cache
            .get(&[1.0, 0.0, 0.0], org(), false, &context, TEST_TTL)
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
                &SemanticContext::of(&request, conversation.clone(), TEST_EMBEDDING_MODEL),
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
                &SemanticContext::of(&request, conversation, TEST_EMBEDDING_MODEL),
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
                    Some("aegis:affinity:org:conversation-2".to_string()),
                    TEST_EMBEDDING_MODEL
                ),
                TEST_TTL
            )
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn the_nightly_sweep_only_touches_this_deployments_own_organisations() {
        // Track R review round 3: the sweep filtered on the `aegis_cache_` prefix alone,
        // so on a Qdrant shared between two Aegis deployments (a supported self-hosted
        // shape) whichever ran its nightly job first range-deleted the *other*
        // deployment's points at its own TTL, and dropped its pre-A-036 collections
        // outright. The per-org loop it replaced was accidentally safe because it only
        // ever named a known org's collections.
        let store = MemoryVectorStore::new();
        let ours = Uuid::new_v4();
        let theirs = Uuid::new_v4();
        let stale = chrono::Utc::now().timestamp() - 90 * 86_400;
        let entry = |org: Uuid| SemanticEntry {
            namespace: String::new(),
            question: String::new(),
            expires_at: 0,
            id: Uuid::new_v4(),
            response: response("old"),
            served_model: "m".into(),
            stored_at: stale,
            requested_model: format!("{org}"),
            params_digest: String::new(),
            conversation: None,
            embedding_model: TEST_EMBEDDING_MODEL.into(),
        };
        for org in [ours, theirs] {
            store
                .upsert(org, vec![1.0, 0.0, 0.0], entry(org))
                .await
                .unwrap();
        }

        let own_orgs = std::collections::HashSet::from([ours]);
        let removed = store
            .purge_expired_sweep(chrono::Utc::now().timestamp(), &own_orgs)
            .await
            .unwrap();
        assert_eq!(removed, 1, "only our own expired entry went");
        assert_eq!(store.count(ours).await.unwrap(), 0);
        assert_eq!(
            store.count(theirs).await.unwrap(),
            1,
            "another deployment's entries are not this sweep's to delete"
        );
    }

    #[test]
    fn a_collection_name_identifies_the_organisation_that_owns_it() {
        let org = Uuid::new_v4();
        assert_eq!(owning_org(&org_collection_prefix(org)), Some(org));
        assert_eq!(
            owning_org(&collection_name(org, TEST_EMBEDDING_MODEL, 384)),
            Some(org)
        );
        // Not ours, however much it looks like it.
        assert_eq!(owning_org("aegis_cache_not_a_uuid_at_all_really"), None);
        assert_eq!(owning_org("other_product_cache_abc"), None);
        // A longer hex run is a different name, not this org's with a suffix.
        assert_eq!(
            owning_org(&format!("{}deadbeef", org_collection_prefix(org))),
            None
        );
    }

    #[tokio::test]
    async fn a_legacy_entry_without_identity_never_matches() {
        // Entries written before the guard fields existed deserialize with empty
        // model/params. They can never equal a real context, so they age out unserved
        // rather than being grandfathered in without the protection. (Placed in the
        // collection the lookup searches, so it is the guard that refuses it, not the
        // collection boundary.)
        let store = MemoryVectorStore::new();
        let legacy = SemanticEntry {
            namespace: String::new(),
            question: String::new(),
            expires_at: 0,
            id: Uuid::new_v4(),
            response: response("old world"),
            served_model: "m".into(),
            stored_at: chrono::Utc::now().timestamp(),
            requested_model: String::new(),
            params_digest: String::new(),
            conversation: None,
            embedding_model: TEST_EMBEDDING_MODEL.into(),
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
            .search(org(), TEST_EMBEDDING_MODEL, &[0.0, 1.0, 0.0], 0.99)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn a036_vectors_from_another_embedding_model_are_never_compared() {
        // The dangerous case: two models of the same dimension (text-embedding-ada-002 and
        // text-embedding-3-small are both 1536), so nothing errors, and a stored vector
        // that sits close to the query in a *different* space scores as a near-perfect
        // match. Here the two are identical — before A-036, a guaranteed false hit.
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let stored_by = context_embedded_by("openai/text-embedding-ada-002");
        cache
            .put(
                vec![1.0, 0.0, 0.0],
                org(),
                false,
                &stored_by,
                &response("ada's answer"),
                "m",
            )
            .await
            .unwrap();

        let other_model = context_embedded_by("openai/text-embedding-3-small");
        assert!(cache
            .get(&[1.0, 0.0, 0.0], org(), false, &other_model, TEST_TTL)
            .await
            .unwrap()
            .is_none());

        // The same model still hits — the miss above was the vector-space boundary, not a
        // broken cache.
        let hit = cache
            .get(&[1.0, 0.0, 0.0], org(), false, &stored_by, TEST_TTL)
            .await
            .unwrap()
            .expect("same model, same space");
        assert_eq!(hit.entry.response.content, "ada's answer");
        assert_eq!(hit.entry.embedding_model, "openai/text-embedding-ada-002");
    }

    #[tokio::test]
    async fn a036_a_dimension_mismatch_is_a_miss_not_an_error() {
        // bge-small (384) on one replica, text-embedding-3-small (1536) on another. Before
        // A-036 both wrote to the organisation's one collection, and Qdrant answered every
        // search and write in the second dimension with a 400 — that organisation's
        // semantic cache silently over. Each model now has a collection of its own size.
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        let bge = context_embedded_by("local/bge-small-en-v1.5");
        let small = context_embedded_by("openai/text-embedding-3-small");
        cache
            .put(
                vec![0.5; 384],
                org(),
                false,
                &bge,
                &response("from bge"),
                "m",
            )
            .await
            .unwrap();
        cache
            .put(
                vec![0.5; 1536],
                org(),
                false,
                &small,
                &response("from 3-small"),
                "m",
            )
            .await
            .unwrap();
        assert_eq!(store.count(org()).await.unwrap(), 2);

        // Each model finds its own entry, and only its own.
        let hit = cache
            .get(&[0.5; 384], org(), false, &bge, TEST_TTL)
            .await
            .unwrap()
            .expect("bge's own entry");
        assert_eq!(hit.entry.response.content, "from bge");
        let hit = cache
            .get(&[0.5; 1536], org(), false, &small, TEST_TTL)
            .await
            .unwrap()
            .expect("3-small's own entry");
        assert_eq!(hit.entry.response.content, "from 3-small");

        // A vector of a size the claimed model never produced is a plain miss.
        assert!(cache
            .get(&[0.5; 1536], org(), false, &bge, TEST_TTL)
            .await
            .unwrap()
            .is_none());
    }

    #[test]
    fn a036_the_guard_refuses_an_entry_from_another_embedding_model() {
        // Defence in depth behind the collection boundary: an entry stamped by another
        // model — or by none, written before the field existed — is refused even if it
        // were ever found in the collection being searched.
        let context = context_embedded_by("openai/text-embedding-3-small");
        let now = chrono::Utc::now().timestamp();
        let entry = |embedding_model: &str| SemanticEntry {
            namespace: String::new(),
            question: String::new(),
            expires_at: 0,
            id: Uuid::new_v4(),
            response: response("x"),
            served_model: "m".into(),
            stored_at: now,
            requested_model: context.requested_model.clone(),
            params_digest: context.params_digest.clone(),
            conversation: None,
            embedding_model: embedding_model.into(),
        };
        assert_eq!(
            context.admits(&entry("openai/text-embedding-3-small"), now, TEST_TTL),
            Ok(())
        );
        assert_eq!(
            context.admits(&entry("openai/text-embedding-ada-002"), now, TEST_TTL),
            Err(SemanticReject::EmbeddingModelMismatch)
        );
        assert_eq!(
            context.admits(&entry(""), now, TEST_TTL),
            Err(SemanticReject::EmbeddingModelMismatch)
        );
    }

    #[tokio::test]
    async fn a036_housekeeping_covers_every_collection_the_organisation_has() {
        let store = MemoryVectorStore::new();
        let cache = SemanticCache::new(&store, DEFAULT_SIMILARITY_THRESHOLD);
        for model in ["local/bge-small-en-v1.5", "openai/text-embedding-3-small"] {
            cache
                .put(
                    vec![1.0, 0.0],
                    org(),
                    false,
                    &context_embedded_by(model),
                    &response("a"),
                    "m",
                )
                .await
                .unwrap();
        }
        // A vector still sitting in the organisation's single pre-A-036 collection.
        store.collections.insert(
            format!("aegis_cache_{}", org().simple()),
            vec![(
                vec![1.0, 0.0],
                SemanticEntry {
                    namespace: String::new(),
                    question: String::new(),
                    expires_at: 0,
                    id: Uuid::new_v4(),
                    response: response("old world"),
                    served_model: "m".into(),
                    stored_at: chrono::Utc::now().timestamp(),
                    requested_model: String::new(),
                    params_digest: String::new(),
                    conversation: None,
                    embedding_model: String::new(),
                },
            )],
        );
        cache
            .put(
                vec![1.0, 0.0],
                other_org(),
                false,
                &context_embedded_by("openai/text-embedding-3-small"),
                &response("b"),
                "m",
            )
            .await
            .unwrap();
        assert_eq!(store.count(org()).await.unwrap(), 3);

        // Everything this organisation stored ages past the cutoff, and the purge reaches
        // all three of its collections — the pre-A-036 one included, so those vectors
        // expire instead of lingering forever.
        age_all_entries(&store, org(), 8 * 24 * 3600).await;
        let cutoff = chrono::Utc::now().timestamp() - 7 * 24 * 3600;
        assert_eq!(store.purge_expired(org(), cutoff).await.unwrap(), 3);
        assert_eq!(store.count(org()).await.unwrap(), 0);
        assert_eq!(store.count(other_org()).await.unwrap(), 1);

        // Invalidation drops every collection the organisation has, and nobody else's.
        cache
            .put(
                vec![1.0, 0.0],
                org(),
                false,
                &context_embedded_by("openai/text-embedding-3-small"),
                &response("c"),
                "m",
            )
            .await
            .unwrap();
        cache.invalidate_org(org()).await.unwrap();
        assert!(store
            .collections
            .iter()
            .all(|collection| !is_org_collection(collection.key(), org())));
        assert_eq!(store.count(other_org()).await.unwrap(), 1);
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
