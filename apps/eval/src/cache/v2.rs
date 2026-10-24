//! Cache v2 under test: the gateway's `cache::v2` policy (rules, keys, guard, admission)
//! over in-memory tiers. The storage is a stand-in for L1/Redis/Postgres/Qdrant; every
//! decision about what may be stored, under which key, and what may serve whom is the real
//! code.
//!
//! What it may use is what the gateway would have: the request, the end user's identity,
//! the model the request is routed to, and whether an answer came from a fallback. It never
//! sees the case's category, its labelled task, or whether a probe should hit.

use super::{CacheRequest, CacheStrategy};
use aegis_gateway::cache::embed::Embedder;
use aegis_gateway::cache::semantic::cosine_similarity;
use aegis_gateway::cache::v2::{admission, guard, key, rules, SEMANTIC_THRESHOLD};
use aegis_gateway::engine::routing::checks::ResponseView;
use aegis_gateway::engine::routing::profile::{analyze, DifficultyModel, ProfileHints, TaskType};
use aegis_gateway::engine::routing::registry::Registry;
use aegis_gateway::metering::pricing::PricingTable;
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

struct Stored {
    signature: String,
    served_model: String,
}

struct SemanticEntry {
    namespace: String,
    embedding: Vec<f32>,
    question: String,
    stored: Stored,
}

pub struct CacheV2 {
    org: Uuid,
    exact: HashMap<String, Stored>,
    semantic: Vec<SemanticEntry>,
    embedder: Arc<dyn Embedder>,
    registry: Registry,
    pricing: PricingTable,
    threshold: f32,
    label: String,
}

impl CacheV2 {
    pub fn new(embedder: Arc<dyn Embedder>) -> CacheV2 {
        CacheV2::with_threshold(embedder, SEMANTIC_THRESHOLD, "v2".into())
    }

    /// For the threshold sweep.
    pub fn with_threshold(embedder: Arc<dyn Embedder>, threshold: f32, label: String) -> CacheV2 {
        CacheV2 {
            org: Uuid::from_u128(0x000a_e915_0000_0000_0000_0000_0000_0001),
            exact: HashMap::new(),
            semantic: Vec::new(),
            embedder,
            registry: Registry::embedded(),
            pricing: PricingTable::with_seed_data(),
            threshold,
            label,
        }
    }

    fn task(r: &CacheRequest) -> TaskType {
        analyze(
            &r.request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        )
        .task
    }
}

#[async_trait::async_trait]
impl CacheStrategy for CacheV2 {
    fn name(&self) -> String {
        self.label.clone()
    }

    async fn store(&mut self, r: &CacheRequest, answer_signature: &str) {
        let request = &r.request;
        let profile = analyze(
            request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        let rules::Decision::Cache {
            scope, semantic, ..
        } = rules::decide(request, profile.task, r.user.as_deref(), false)
        else {
            return;
        };
        let answer = format!("ANSWER:{answer_signature}");
        let view = ResponseView {
            content: &answer,
            finish_reason: Some("stop"),
            tool_calls: None,
        };
        if admission::admit(request, &profile, &view, r.via_fallback).is_err() {
            return;
        }
        let stored = || Stored {
            signature: answer_signature.to_string(),
            served_model: r.served_model.clone(),
        };
        self.exact
            .insert(key::exact_key(self.org, 0, &scope, request), stored());
        if semantic {
            let question = request.last_user_message().unwrap_or_default();
            if let Some(embedding) = self.embedder.embed(self.org, &question).await {
                self.semantic.push(SemanticEntry {
                    namespace: key::context_key(self.org, 0, &scope, request),
                    embedding,
                    question,
                    stored: stored(),
                });
            }
        }
    }

    async fn lookup(&mut self, r: &CacheRequest) -> Option<(String, &'static str)> {
        let request = &r.request;
        let task = Self::task(r);
        let rules::Decision::Cache {
            scope, semantic, ..
        } = rules::decide(request, task, r.user.as_deref(), false)
        else {
            return None;
        };
        let serves = |stored: &Stored| {
            admission::serves(
                &self.registry,
                &self.pricing,
                task,
                &stored.served_model,
                &r.served_model,
            )
        };
        if let Some(stored) = self
            .exact
            .get(&key::exact_key(self.org, 0, &scope, request))
        {
            if serves(stored) {
                return Some((stored.signature.clone(), "exact"));
            }
        }
        if !semantic {
            return None;
        }
        let question = request.last_user_message().unwrap_or_default();
        let embedding = self.embedder.embed(self.org, &question).await?;
        let namespace = key::context_key(self.org, 0, &scope, request);
        let mut candidates: Vec<(f32, &SemanticEntry)> = self
            .semantic
            .iter()
            .filter(|e| e.namespace == namespace)
            .map(|e| (cosine_similarity(&embedding, &e.embedding), e))
            .filter(|(sim, _)| *sim >= self.threshold)
            .collect();
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates
            .into_iter()
            .take(3)
            .find(|(_, e)| guard::check(&question, &e.question).is_ok() && serves(&e.stored))
            .map(|(_, e)| (e.stored.signature.clone(), "semantic"))
    }
}

impl CacheV2 {
    /// Why `r` misses (or which entry it hits): for diagnosing the eval, not used by it.
    pub async fn explain(&self, r: &CacheRequest) -> String {
        let request = &r.request;
        let task = Self::task(r);
        let decision = rules::decide(request, task, r.user.as_deref(), false);
        let rules::Decision::Cache {
            scope, semantic, ..
        } = decision.clone()
        else {
            return format!("skip {decision:?}");
        };
        if !semantic {
            return format!("exact-only ({task:?})");
        }
        let question = request.last_user_message().unwrap_or_default();
        let Some(embedding) = self.embedder.embed(self.org, &question).await else {
            return "no embedding".into();
        };
        let namespace = key::context_key(self.org, 0, &scope, request);
        let mut candidates: Vec<(f32, &SemanticEntry)> = self
            .semantic
            .iter()
            .filter(|e| e.namespace == namespace)
            .map(|e| (cosine_similarity(&embedding, &e.embedding), e))
            .collect();
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates
            .iter()
            .take(2)
            .map(|(sim, e)| {
                format!(
                    "{sim:.3} guard={:?} serves={} <{}>",
                    guard::check(&question, &e.question),
                    admission::serves(
                        &self.registry,
                        &self.pricing,
                        task,
                        &e.stored.served_model,
                        &r.served_model
                    ),
                    e.question.chars().take(50).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}
