//! Which embedding model the semantic-cache evals use.
//!
//! With `--features local-embeddings` and the model files present under
//! `models/bge-small-en-v1.5/`, the real 384-dimension bge-small-en-v1.5 runs in-process via
//! ONNX Runtime — the same code path the gateway uses when that feature is on. Otherwise the
//! gateway's 8-dimension `DeterministicEmbedder` is used, which has no semantic signal at
//! all; results produced that way are labelled and must not be quoted as semantic-cache
//! quality.

use aegis_gateway::cache::embed::{DeterministicEmbedder, Embedder};
use std::sync::Arc;

pub fn load() -> (Arc<dyn Embedder>, String) {
    #[cfg(feature = "local-embeddings")]
    {
        use aegis_gateway::cache::onnx_embed::{OnnxEmbedder, BGE_SMALL_MAX_SEQUENCE_LENGTH};
        let dir = crate::util::repo_root().join("models/bge-small-en-v1.5");
        match OnnxEmbedder::load(
            dir.join("model.onnx"),
            dir.join("tokenizer.json"),
            2,
            BGE_SMALL_MAX_SEQUENCE_LENGTH,
        ) {
            Ok(e) => return (Arc::new(e), "bge-small-en-v1.5 (onnx, mean-pooled)".into()),
            Err(err) => eprintln!("local embeddings unavailable ({err}); falling back"),
        }
    }
    (
        Arc::new(DeterministicEmbedder),
        "deterministic-hash (NO semantic signal)".into(),
    )
}
