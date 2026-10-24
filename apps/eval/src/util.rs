//! Deterministic hashing, random numbers, and statistics shared by every eval.
//!
//! Reproducibility is the point: the same dataset, seed, and code must produce the same
//! numbers on any machine, so results can be committed and re-checked. No dependency on
//! `rand`'s versioned stream; a tiny, documented generator is used instead.

/// 64-bit FNV-1a. Stable across platforms and Rust versions.
pub fn fnv1a(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            // Length-prefix-free separator that cannot collide with UTF-8 text.
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// SplitMix64 — a small, well-studied generator; plenty for simulation draws.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator seeded from string parts, for draws that must be identical across
    /// strategies (common random numbers).
    pub fn keyed(parts: &[&str]) -> Rng {
        Rng(fnv1a(parts))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Standard normal via Box-Muller.
    pub fn normal(&mut self) -> f64 {
        let u1 = self.uniform().max(f64::MIN_POSITIVE);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    /// Pick a key from a discrete distribution given as (key, weight) pairs.
    pub fn categorical<'a>(&mut self, weights: &'a [(String, f64)]) -> &'a str {
        let total: f64 = weights.iter().map(|(_, w)| w).sum();
        let mut target = self.uniform() * total;
        for (key, weight) in weights {
            if target < *weight {
                return key;
            }
            target -= weight;
        }
        &weights.last().expect("non-empty distribution").0
    }
}

pub fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// Percentile by nearest rank over an unsorted slice. `p` in [0, 100].
pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

pub fn stdev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let m = mean(values);
    (values.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (values.len() - 1) as f64).sqrt()
}

/// Repository root, found by walking up from this crate's manifest directory.
pub fn repo_root() -> std::path::PathBuf {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or(manifest)
}

/// Deterministic filler text of roughly `tokens` tokens (at ~4 chars/token), used to
/// stand in for long documents. The words are fixed per `seed`, so a cached or
/// compressed copy is byte-identical across runs.
pub fn filler_text(seed: &str, tokens: u32) -> String {
    const WORDS: &[&str] = &[
        "the",
        "agreement",
        "shall",
        "party",
        "service",
        "data",
        "provider",
        "customer",
        "section",
        "term",
        "notice",
        "within",
        "days",
        "revenue",
        "quarter",
        "system",
        "request",
        "latency",
        "report",
        "policy",
        "security",
        "access",
        "control",
        "review",
        "incident",
        "timeline",
        "owner",
        "decision",
        "risk",
        "metric",
        "growth",
        "margin",
        "cost",
        "region",
        "storage",
        "backup",
        "release",
        "feature",
        "account",
        "invoice",
        "payment",
        "schedule",
        "obligation",
        "liability",
        "warranty",
        "confidential",
        "employee",
        "analysis",
        "result",
        "method",
        "sample",
        "effect",
        "model",
        "network",
    ];
    let target_chars = tokens as usize * 4;
    let mut rng = Rng::keyed(&["filler", seed]);
    let mut out = String::with_capacity(target_chars + 16);
    let mut sentence_len = 0;
    while out.len() < target_chars {
        let word = WORDS[(rng.next_u64() % WORDS.len() as u64) as usize];
        if sentence_len == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        } else {
            out.push_str(word);
        }
        sentence_len += 1;
        if sentence_len > 8 && rng.uniform() < 0.18 {
            out.push_str(". ");
            sentence_len = 0;
            if rng.uniform() < 0.12 {
                out.push_str("\n\n");
            }
        } else {
            out.push(' ');
        }
    }
    out
}
