//! Qdrant over gRPC — a second `VectorStore` implementation, alongside the REST-based one
//! in `cache::semantic`.
//!
//! # Why this exists
//!
//! `cache::semantic::QdrantVectorStore` talks REST/JSON over HTTP/1.1. That's correct and
//! already isolated the same way this module is (one collection per organisation and
//! embedding model, `cache::semantic::collection_name`), but every search sends a
//! ~384-float vector as JSON text — several kilobytes of
//! human-readable digits — parsed on both ends, instead of protobuf's compact binary
//! encoding. Once the embedding side of the semantic cache stopped being the dominant cost
//! (see `cache::onnx_embed`), Qdrant's own round trip became a proportionally bigger slice
//! of what's left, which is what makes this worth doing now rather than leaving deferred.
//!
//! # Why the REST implementation is not deleted
//!
//! It still works, it's still tested, and `QDRANT_GRPC_URL` is a separate, optional
//! setting — an operator who hasn't opened the gRPC port yet keeps running on REST with no
//! code change required. `AppState::semantic_store` picks whichever this config implies;
//! see `main.rs`.
//!
//! # Payload shape
//!
//! Rather than hand-map every field of [`SemanticEntry`] to Qdrant's protobuf `Value`
//! type, this stores it as a single JSON-encoded string field — the same trick
//! `cache::durable` uses for its encrypted blob. Simpler, and the two `VectorStore`
//! implementations then agree on payload shape trivially, since JSON-in-a-field is exactly
//! what the REST client already sends as Qdrant's whole payload.

use crate::cache::semantic::{
    collection_name, is_legacy_collection, is_org_collection, Embedding, SemanticEntry,
    SemanticHit, VectorStore,
};
use crate::error::{AegisError, Result};
use async_trait::async_trait;
use qdrant_client::qdrant::{
    Condition, CountPointsBuilder, CreateCollectionBuilder, CreateFieldIndexCollectionBuilder,
    DeletePointsBuilder, Distance, FieldType, Filter, PointStruct, Range, SearchPointsBuilder,
    UpsertPointsBuilder, VectorParamsBuilder,
};
use qdrant_client::{Payload, Qdrant};
use uuid::Uuid;

/// The payload key the whole [`SemanticEntry`] is stored under, JSON-encoded.
const ENTRY_KEY: &str = "entry";

/// Cache v2's context key, mirrored out of the JSON blob as its own keyword payload field
/// so Qdrant can filter a search to one namespace server-side (and index it).
const NAMESPACE_KEY: &str = "namespace";

/// `SemanticEntry::stored_at`, mirrored out of the JSON blob as its own numeric payload
/// field so the nightly sweep can range-delete expired points (audit A-055) — Qdrant
/// cannot look inside the JSON string the entry is stored as.
const STORED_AT_KEY: &str = "stored_at";

/// Qdrant accessed over its native gRPC port (default 6334) instead of REST (default 6333).
pub struct QdrantGrpcVectorStore {
    client: Qdrant,
}

impl QdrantGrpcVectorStore {
    /// Connect to a Qdrant gRPC endpoint, e.g. `http://localhost:6334`.
    pub fn connect(url: impl AsRef<str>) -> Result<QdrantGrpcVectorStore> {
        let client = Qdrant::from_url(url.as_ref())
            .build()
            .map_err(|e| AegisError::Store(format!("qdrant grpc client: {e}")))?;
        Ok(QdrantGrpcVectorStore { client })
    }

    /// Ensure the collection exists, matching `cache::semantic::QdrantVectorStore`'s
    /// create-on-first-write behaviour. Qdrant treats re-creating an existing collection
    /// as a conflict, which this ignores the same way the REST client does — the name
    /// fixes the dimension, so an existing collection always has the size needed.
    async fn ensure_collection(&self, collection: &str, vector_len: usize) {
        let _ = self
            .client
            .create_collection(CreateCollectionBuilder::new(collection).vectors_config(
                VectorParamsBuilder::new(vector_len as u64, Distance::Cosine),
            ))
            .await;
        // The namespace filter cache v2 searches with, and the stored_at range the nightly
        // sweep deletes on, are both payload fields: indexed here so neither has to scan
        // the organisation's whole collection. Idempotent, like the create above.
        let _ = self
            .client
            .create_field_index(CreateFieldIndexCollectionBuilder::new(
                collection,
                NAMESPACE_KEY,
                FieldType::Keyword,
            ))
            .await;
        let _ = self
            .client
            .create_field_index(CreateFieldIndexCollectionBuilder::new(
                collection,
                STORED_AT_KEY,
                FieldType::Integer,
            ))
            .await;
    }

    /// Every collection `org_id` has — one per embedding model, plus its pre-A-036 one
    /// while that exists. Qdrant has no prefix query, so this lists and filters:
    /// per-organisation housekeeping only, never on the request path.
    async fn org_collections(&self, org_id: Uuid) -> Result<Vec<String>> {
        let response = self
            .client
            .list_collections()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant grpc list: {e}")))?;
        Ok(response
            .collections
            .into_iter()
            .map(|collection| collection.name)
            .filter(|name| is_org_collection(name, org_id))
            .collect())
    }
}

#[async_trait]
impl VectorStore for QdrantGrpcVectorStore {
    async fn search(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
    ) -> Result<Option<SemanticHit>> {
        let collection = collection_name(org_id, embedding_model, embedding.len());

        let response = match self
            .client
            .search_points(
                SearchPointsBuilder::new(collection, embedding.to_vec(), 1)
                    .score_threshold(threshold)
                    .with_payload(true),
            )
            .await
        {
            Ok(response) => response,
            // A collection that doesn't exist yet is simply an organisation with no cache
            // entries — the same "miss, not an error" contract the REST client's 404
            // handling makes, just reached through gRPC's status-code shape instead.
            Err(_) => return Ok(None),
        };

        let Some(point) = response.result.into_iter().next() else {
            return Ok(None);
        };
        let similarity = point.score;

        let Some(raw) = point.payload.get(ENTRY_KEY).and_then(|v| v.as_str()) else {
            return Ok(None);
        };
        match serde_json::from_str::<SemanticEntry>(raw) {
            Ok(entry) => Ok(Some(SemanticHit { entry, similarity })),
            Err(e) => {
                tracing::warn!(error = %e, "discarding malformed semantic cache payload");
                Ok(None)
            }
        }
    }

    async fn upsert(&self, org_id: Uuid, embedding: Embedding, entry: SemanticEntry) -> Result<()> {
        let collection = collection_name(org_id, &entry.embedding_model, embedding.len());
        self.ensure_collection(&collection, embedding.len()).await;

        let raw = serde_json::to_string(&entry)
            .map_err(|e| AegisError::Internal(format!("semantic cache encode: {e}")))?;
        let payload: Payload = serde_json::json!({
            ENTRY_KEY: raw,
            NAMESPACE_KEY: entry.namespace,
            STORED_AT_KEY: entry.stored_at,
        })
        .try_into()
        .map_err(|e| AegisError::Internal(format!("qdrant payload encode: {e}")))?;

        let point = PointStruct::new(entry.id.to_string(), embedding, payload);

        self.client
            .upsert_points(UpsertPointsBuilder::new(collection, vec![point]))
            .await
            .map_err(|e| AegisError::Store(format!("qdrant grpc upsert: {e}")))?;
        Ok(())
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
        let response = match self
            .client
            .search_points(
                SearchPointsBuilder::new(collection, embedding.to_vec(), limit as u64)
                    .score_threshold(threshold)
                    .filter(Filter::must([Condition::matches(
                        NAMESPACE_KEY,
                        namespace.to_string(),
                    )]))
                    .with_payload(true),
            )
            .await
        {
            Ok(response) => response,
            // A collection that does not exist yet is an organisation with no entries, as
            // in `search`.
            Err(_) => return Ok(Vec::new()),
        };

        Ok(response
            .result
            .into_iter()
            .filter_map(|point| {
                let similarity = point.score;
                let raw = point.payload.get(ENTRY_KEY).and_then(|v| v.as_str())?;
                match serde_json::from_str::<SemanticEntry>(raw) {
                    Ok(entry) => Some(SemanticHit { entry, similarity }),
                    Err(e) => {
                        tracing::warn!(error = %e, "discarding malformed semantic cache payload");
                        None
                    }
                }
            })
            .collect())
    }

    async fn drop_collection(&self, org_id: Uuid) -> Result<()> {
        for collection in self.org_collections(org_id).await? {
            self.client
                .delete_collection(collection)
                .await
                .map_err(|e| AegisError::Store(format!("qdrant grpc drop: {e}")))?;
        }
        Ok(())
    }

    async fn count(&self, org_id: Uuid) -> Result<usize> {
        let mut total = 0usize;
        for collection in self.org_collections(org_id).await? {
            // A collection dropped since the listing counts as zero, matching the REST
            // client.
            if let Ok(response) = self
                .client
                .count(CountPointsBuilder::new(collection).exact(true))
                .await
            {
                total += response.result.map(|r| r.count as usize).unwrap_or(0);
            }
        }
        Ok(total)
    }

    /// Delete points stored before `cutoff_unix`, in every collection the organisation has.
    ///
    /// This backend had no implementation at all, so the default `Ok(0)` meant an
    /// operator who opened the gRPC port silently lost the semantic tier's only expiry
    /// story (audit A-055). Entries written before `STORED_AT_KEY` existed carry no such
    /// field and are not matched by the range; they age out of Qdrant only when their
    /// collection is dropped, which `SemanticCache::get`'s own lazy expiry already makes
    /// harmless.
    async fn purge_expired(&self, org_id: Uuid, cutoff_unix: i64) -> Result<u64> {
        for collection in self.org_collections(org_id).await? {
            let _ = self
                .client
                .delete_points(DeletePointsBuilder::new(collection).points(Filter::must([
                    Condition::range(
                        STORED_AT_KEY,
                        Range {
                            lt: Some(cutoff_unix as f64),
                            ..Default::default()
                        },
                    ),
                ])))
                .await;
        }
        // Qdrant's delete does not report how many points went, as in the REST backend.
        Ok(0)
    }

    async fn purge_expired_sweep(
        &self,
        cutoff_unix: i64,
        own_orgs: &std::collections::HashSet<Uuid>,
    ) -> Result<u64> {
        // One listing for the whole sweep (A-055), restricted to this deployment's own
        // tenants so a shared Qdrant is safe (see the trait's note).
        let collections = self
            .client
            .list_collections()
            .await
            .map_err(|e| AegisError::Store(format!("qdrant grpc list: {e}")))?
            .collections
            .into_iter()
            .map(|collection| collection.name)
            .filter(|name| {
                crate::cache::semantic::owning_org(name).is_some_and(|org| own_orgs.contains(&org))
            });
        for collection in collections {
            if is_legacy_collection(&collection) {
                let _ = self.client.delete_collection(collection).await;
                continue;
            }
            let _ = self
                .client
                .delete_points(DeletePointsBuilder::new(collection).points(Filter::must([
                    Condition::range(
                        STORED_AT_KEY,
                        Range {
                            lt: Some(cutoff_unix as f64),
                            ..Default::default()
                        },
                    ),
                ])))
                .await;
        }
        Ok(0)
    }
}
