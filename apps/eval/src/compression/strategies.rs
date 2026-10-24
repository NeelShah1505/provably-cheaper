//! Compression strategies under test.

use super::CompressionStrategy;
use aegis_gateway::engine::compressor::{compress, CompressorConfig};
use aegis_gateway::types::NormalizedRequest;

/// No compression: what the client sent, unchanged.
pub struct NoCompression;

impl CompressionStrategy for NoCompression {
    fn name(&self) -> String {
        "none".into()
    }

    fn compress(&self, request: &NormalizedRequest, _window: u32) -> NormalizedRequest {
        request.clone()
    }
}

/// The compressor on the audited commit, with its production default config. It does not
/// take the target model's context window into account (it cannot — `compress` has no
/// model parameter), so the same output is produced for every window.
pub struct LegacyCompressor;

impl CompressionStrategy for LegacyCompressor {
    fn name(&self) -> String {
        "legacy".into()
    }

    fn compress(&self, request: &NormalizedRequest, _window: u32) -> NormalizedRequest {
        let mut out = request.clone();
        let _ = compress(&mut out, &CompressorConfig::default());
        out
    }
}
