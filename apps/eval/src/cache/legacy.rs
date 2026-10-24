//! The cache as it exists on the audited commit, driven through its real code:
//! `fingerprint::compute` + `fingerprint::cacheability` for the exact tier, and
//! `SemanticCache::with_domain` over a `MemoryVectorStore` for the semantic tier — the
//! same calls, gates and constants `openai_compat::execute_with_headroom` makes.

use super::{CacheRequest, CacheStrategy};
use aegis_gateway::cache::embed::Embedder;
use aegis_gateway::cache::fingerprint;
use aegis_gateway::cache::semantic::{self, MemoryVectorStore, SemanticCache, SemanticContext};
use aegis_gateway::engine::classifier::Classifier;
use aegis_gateway::types::{NormalizedRequest, NormalizedResponse, TokenUsage};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// `config.rs` production default for `AEGIS_SEMANTIC_SIMILARITY_THRESHOLD`.
const PRODUCTION_BASE_THRESHOLD: f32 = 0.80;
/// `config.rs` default semantic TTL (7 days).
const SEMANTIC_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// `openai_compat::SEMANTIC_MAX_CONVERSATION_MESSAGES`.
const MAX_CONVERSATION_MESSAGES: usize = 3;

pub struct LegacyCache {
    org: Uuid,
    exact: HashMap<String, String>,
    store: MemoryVectorStore,
    embedder: Arc<dyn Embedder>,
}

impl LegacyCache {
    pub fn new(embedder: Arc<dyn Embedder>) -> LegacyCache {
        LegacyCache {
            org: Uuid::from_u128(0x000a_e915_0000_0000_0000_0000_0000_0001),
            exact: HashMap::new(),
            store: MemoryVectorStore::new(),
            embedder,
        }
    }

    fn semantic_eligible(request: &NormalizedRequest) -> bool {
        fingerprint::cacheability(request, false).is_cacheable()
            && request.messages.len() <= MAX_CONVERSATION_MESSAGES
    }
}

/// Faithful copy of the private `openai_compat::conversation_affinity_key`.
fn affinity_key(org_id: Uuid, request: &NormalizedRequest) -> Option<String> {
    use sha2::{Digest, Sha256};
    let system = request.system_text();
    let first_user = request.first_user_message();
    if system.trim().is_empty() && first_user.as_deref().unwrap_or("").trim().is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(org_id.as_bytes());
    hasher.update(b":");
    hasher.update(system.as_bytes());
    hasher.update(b":");
    if let Some(user_msg) = first_user {
        hasher.update(user_msg.as_bytes());
    }
    Some(format!("aegis:affinity:{org_id}:{:x}", hasher.finalize()))
}

fn response_for(signature: &str, served: &str) -> NormalizedResponse {
    NormalizedResponse {
        id: format!("resp-{signature}"),
        model: served.to_string(),
        content: format!("ANSWER:{signature}"),
        finish_reason: Some("stop".into()),
        tool_calls: None,
        usage: TokenUsage::default(),
        raw: None,
    }
}

#[async_trait::async_trait]
impl CacheStrategy for LegacyCache {
    fn name(&self) -> String {
        "legacy".into()
    }

    async fn store(&mut self, r: &CacheRequest, answer_signature: &str) {
        let request = &r.request;
        if !fingerprint::cacheability(request, false).is_cacheable() {
            return;
        }
        // Exact tier: stores every successful response, whatever served it.
        let fp = fingerprint::compute(request, self.org);
        self.exact
            .insert(fp.as_str().to_string(), answer_signature.to_string());

        // Semantic tier: put whenever an embedding was computed (plan != free here).
        if Self::semantic_eligible(request) {
            let text = semantic::embedding_text(request);
            if let Some(embedding) = self.embedder.embed(self.org, &text).await {
                let domain = Classifier::new().classify(request).domain;
                let cache =
                    SemanticCache::with_domain(&self.store, PRODUCTION_BASE_THRESHOLD, domain);
                let context = SemanticContext::of(
                    request,
                    affinity_key(self.org, request),
                    self.embedder.model_id(),
                );
                let _ = cache
                    .put(
                        embedding,
                        self.org,
                        false,
                        &context,
                        &response_for(answer_signature, &r.served_model),
                        &r.served_model,
                    )
                    .await;
            }
        }
    }

    async fn lookup(&mut self, r: &CacheRequest) -> Option<(String, &'static str)> {
        let request = &r.request;
        if !fingerprint::cacheability(request, false).is_cacheable() {
            return None;
        }
        let fp = fingerprint::compute(request, self.org);
        if let Some(sig) = self.exact.get(fp.as_str()) {
            return Some((sig.clone(), "exact"));
        }
        if !Self::semantic_eligible(request) {
            return None;
        }
        let text = semantic::embedding_text(request);
        let embedding = self.embedder.embed(self.org, &text).await?;
        let domain = Classifier::new().classify(request).domain;
        let cache = SemanticCache::with_domain(&self.store, PRODUCTION_BASE_THRESHOLD, domain);
        let context = SemanticContext::of(
            request,
            affinity_key(self.org, request),
            self.embedder.model_id(),
        );
        match cache
            .get(&embedding, self.org, false, &context, SEMANTIC_TTL)
            .await
        {
            Ok(Some(hit)) => hit
                .entry
                .response
                .content
                .strip_prefix("ANSWER:")
                .map(|s| (s.to_string(), "semantic")),
            _ => None,
        }
    }
}
