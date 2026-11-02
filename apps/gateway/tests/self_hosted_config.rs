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

/// Every environment variable the gateway reads is named in an example file.
///
/// Twenty-one were not (audit D3): plan gating, the savings anchor, data residency, the L1
/// cache sizes, the routing-profile override, local-embedding paths and a read replica were
/// all live configuration whose only documentation was `config.rs` itself. An operator
/// could not discover them, and `A-054` showed the related failure — a setting that is
/// documented but not forwarded is read, validated and then ignored.
#[test]
fn a054_every_setting_the_gateway_reads_is_documented() {
    let root: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", ".."].iter().collect();

    // Names read anywhere in the gateway's source.
    let mut read = std::collections::BTreeSet::new();
    let mut stack = vec![root.join("apps/gateway/src")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let body = std::fs::read_to_string(&path).unwrap_or_default();
                read.extend(env_names_in(&body));
            }
        }
    }
    assert!(
        read.len() > 30,
        "the scan found only {} names, so it is probably broken rather than the config          being tiny",
        read.len()
    );

    let mut documented = String::new();
    for example in [
        ".env.example",
        "infra/self-hosted.env.example",
        "apps/web/.env.example",
    ] {
        documented.push_str(&std::fs::read_to_string(root.join(example)).unwrap_or_default());
    }

    // Names that are deliberately undocumented, each with its reason.
    let exempt = [
        // Set by the test harness and by CI, never by an operator.
        "AEGIS_TEST_REDIS_URL",
        // Read only by the eval harness's own benchmarks.
        "AEGIS_BENCH_ONNX_MODEL",
        "AEGIS_BENCH_TOKENIZER",
        // Standard Rust/Cargo and container variables, not ours to document.
        "RUST_LOG",
        "RUST_BACKTRACE",
        "CARGO_MANIFEST_DIR",
        "HOME",
        "PATH",
        "PORT",
    ];

    let undocumented: Vec<&String> = read
        .iter()
        .filter(|name| !documented.contains(name.as_str()))
        .filter(|name| !exempt.contains(&name.as_str()))
        .collect();

    assert!(
        undocumented.is_empty(),
        "the gateway reads these settings but no example file names them, so an operator          cannot discover them (audit D3):\n  {}",
        undocumented
            .iter()
            .map(|n| n.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

/// Environment-variable names a Rust source file reads, however it reads them: directly
/// through `env::var`, or through `config.rs`'s `opt`/`list`/`flag`/`num`/`fnum` helpers.
fn env_names_in(body: &str) -> Vec<String> {
    let mut names = Vec::new();
    for marker in [
        "env::var(\"",
        "opt(\"",
        "list(\"",
        "flag(\"",
        "num(\"",
        "fnum(\"",
    ] {
        let mut rest = body;
        while let Some(at) = rest.find(marker) {
            rest = &rest[at + marker.len()..];
            if let Some(end) = rest.find('"') {
                let candidate = &rest[..end];
                let shouty = !candidate.is_empty()
                    && candidate
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                // Only the project's own and the few standard names; a lowercase string is
                // some other single-argument call that happens to end in these letters.
                if shouty {
                    names.push(candidate.to_string());
                }
            }
        }
    }
    names
}
