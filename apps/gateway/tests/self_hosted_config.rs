//! The self-hosted stack passes through every setting it documents.
//!
//! # Why this test exists
//!
//! `infra/self-hosted.env.example` is the only instruction an operator gets. Four settings
//! it documented — the semantic threshold, the Qdrant gRPC URL, the durable cache TTL and
//! the per-request token ceiling — were never listed in the compose file's `environment:`
//! block, so the operator's edits were read from the env file, validated by `Config`, and
//! then silently ignored: the container kept the built-in defaults whatever the env file
//! said (audit A-054). Nothing failed, nothing warned, and the only way to notice was to
//! observe the behaviour not changing.
//!
//! That is a documentation/configuration mismatch, which no amount of Rust unit testing
//! catches, so it is asserted here against the shipped files themselves.

use std::path::PathBuf;

fn infra_file(name: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", "..", "infra", name]
        .iter()
        .collect();
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// Setting names the env example documents, commented out or not.
fn documented_settings(example: &str) -> Vec<String> {
    example
        .lines()
        .map(str::trim)
        .map(|line| line.strip_prefix('#').map(str::trim).unwrap_or(line))
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name.trim().to_string())
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && (name.starts_with("AEGIS_")
                    || name.starts_with("QDRANT_")
                    || name.starts_with("REDIS_")
                    || name.starts_with("DATABASE_")
                    || name.starts_with("SMTP_")
                    || name.starts_with("RESEND_"))
        })
        .collect()
}

#[test]
fn a054_every_documented_setting_reaches_the_container() {
    let example = infra_file("self-hosted.env.example");
    let compose = infra_file("docker-compose.self-hosted.yml");

    let mut ignored = Vec::new();
    for name in documented_settings(&example) {
        // The test is whether the operator's *value* reaches a container, so look for the
        // interpolation rather than a `NAME:` key — several settings are legitimately
        // composed into another variable (`REDIS_PASSWORD` into `REDIS_URL`, say) instead
        // of being passed through under their own name.
        if !compose.contains(&format!("${{{name}")) {
            ignored.push(name);
        }
    }

    assert!(
        ignored.is_empty(),
        "self-hosted.env.example documents these settings but docker-compose.self-hosted.yml \
         never interpolates them, so editing them does nothing (audit A-054):\n  {}",
        ignored.join("\n  ")
    );
}

#[test]
fn a053_remote_embedding_is_off_unless_the_operator_asks() {
    // The code default is `false` and so is the compose default. A stock self-hosted
    // install must not send prompt text to a remote embedder because nobody mentioned it;
    // the code read every value that was not `false`/`0` as *enabled* (audit A-053).
    let compose = infra_file("docker-compose.self-hosted.yml");
    assert!(
        compose.contains("AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING: ${AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING:-false}"),
        "the compose default for remote embedding must be `false`"
    );

    // And the example must document it, or an operator cannot find the switch at all.
    let example = infra_file("self-hosted.env.example");
    assert!(
        example.contains("AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING"),
        "self-hosted.env.example must document the remote-embedding switch"
    );
}
