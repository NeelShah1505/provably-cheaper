//! Compression evaluation.
//!
//! For every generated conversation and every strategy:
//!
//! * **Final turn** (the whole conversation): fact retention (every planted fact's evidence
//!   must survive, whitespace-insensitively, so lossless JSON/whitespace changes are not
//!   penalised), structural validity (tool pairing in both wire shapes, user-first),
//!   code fidelity (indented code lines in tool output byte-identical), image retention,
//!   token reduction, and whether the result fits a target context window.
//! * **Replay** (the conversation sent up to each user turn, as a client really sends it):
//!   the share of each request's input that is a byte-identical prefix of the previous
//!   request — what a provider prompt cache can actually discount — and the resulting
//!   input cost with provider caching priced in.
//!
//! The replay is the honest cost measure. A compressor that rewrites the prompt prefix on
//! every turn forfeits the provider's 90% cache-read discount and can cost more than no
//! compression at all.

pub mod gen;
pub mod strategies;

use aegis_gateway::types::{Content, Message, NormalizedRequest, Role};
use gen::{Conversation, Shape};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// What a compression strategy must provide.
pub trait CompressionStrategy {
    fn name(&self) -> String;
    /// Compress `request` for a model with `context_window` tokens.
    fn compress(&self, request: &NormalizedRequest, context_window: u32) -> NormalizedRequest;
}

/// Target windows the eval checks fit against.
pub const WINDOWS: &[u32] = &[200_000, 128_000, 32_000];
/// Window used for the headline numbers and the replay.
pub const HEADLINE_WINDOW: u32 = 128_000;

/// claude-sonnet-4-6 published rates (USD per Mtok) and cache multipliers.
const INPUT_USD_PER_MTOK: f64 = 3.0;
const CACHE_READ_MULT: f64 = 0.10;
const CACHE_WRITE_MULT: f64 = 1.25;
/// Providers only cache prefixes above a minimum size.
const MIN_CACHEABLE_TOKENS: u64 = 1024;

#[derive(Debug, Clone, Serialize, Default)]
pub struct ConversationResult {
    pub id: String,
    pub scenario: String,
    pub shape: String,
    pub messages: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub facts: usize,
    pub facts_retained: usize,
    pub lost_facts: Vec<String>,
    pub valid: bool,
    pub validity_errors: Vec<String>,
    pub code_blocks_checked: usize,
    pub code_blocks_corrupted: usize,
    pub images_before: usize,
    pub images_after: usize,
    pub fits: BTreeMap<u32, bool>,
    /// Replay: mean share of input tokens that are a cacheable prefix of the previous turn.
    pub prefix_cache_share: f64,
    /// Replay: total input cost over every turn, with provider caching (USD).
    pub replay_cost_usd: f64,
    /// Replay: same, if the provider had no prompt cache at all (USD).
    pub replay_cost_nocache_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompressionMetrics {
    pub strategy: String,
    pub conversations: usize,
    pub fact_retention: f64,
    pub critical_retention: f64,
    pub valid_rate: f64,
    pub code_corruption_rate: f64,
    pub image_retention: f64,
    pub token_reduction: f64,
    pub fits_rate: BTreeMap<u32, f64>,
    pub prefix_cache_share: f64,
    pub replay_cost_usd: f64,
    pub replay_cost_nocache_usd: f64,
    pub per_conversation: Vec<ConversationResult>,
}

/// Every string leaf of a message, including content blocks and tool-call arguments.
pub fn message_text(m: &Message) -> String {
    let mut out = String::new();
    if let Some(c) = &m.content {
        match c {
            Content::Text(t) => out.push_str(t),
            Content::Parts(parts) => {
                for p in parts {
                    collect_strings(p, &mut out);
                }
            }
        }
    }
    if let Some(calls) = &m.tool_calls {
        collect_strings(calls, &mut out);
    }
    out
}

fn collect_strings(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_strings(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| collect_strings(x, out)),
        serde_json::Value::Number(n) => {
            out.push_str(&n.to_string());
            out.push('\n');
        }
        _ => {}
    }
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn count_images(r: &NormalizedRequest) -> usize {
    r.messages
        .iter()
        .filter_map(|m| m.content.as_ref())
        .map(|c| match c {
            Content::Parts(parts) => parts
                .iter()
                .filter(|p| p["type"].as_str().is_some_and(|t| t.contains("image")))
                .count(),
            Content::Text(_) => 0,
        })
        .sum()
}

/// Would a provider accept this message sequence?
pub fn validity_errors(r: &NormalizedRequest, shape: Shape) -> Vec<String> {
    let mut errors = Vec::new();
    let first = r
        .messages
        .iter()
        .find(|m| !matches!(m.role, Role::System | Role::Developer));
    if let Some(m) = first {
        if m.role != Role::User {
            errors.push(format!(
                "first non-system message is {:?}, not user",
                m.role
            ));
        }
    }
    match shape {
        Shape::OpenAi => {
            let mut seen_calls: HashSet<String> = HashSet::new();
            for (i, m) in r.messages.iter().enumerate() {
                if let Some(calls) = m.tool_calls.as_ref().and_then(|c| c.as_array()) {
                    for c in calls {
                        if let Some(id) = c["id"].as_str() {
                            seen_calls.insert(id.to_string());
                        }
                    }
                }
                if m.role == Role::Tool {
                    let id = m.tool_call_id.clone().unwrap_or_default();
                    if !seen_calls.contains(&id) {
                        errors.push(format!(
                            "message {i}: tool result {id} has no preceding tool call"
                        ));
                    }
                }
            }
        }
        Shape::Anthropic => {
            for (i, m) in r.messages.iter().enumerate() {
                let uses = block_ids(m, "tool_use", "id");
                if !uses.is_empty() {
                    let next_results = r
                        .messages
                        .get(i + 1)
                        .map(|n| block_ids(n, "tool_result", "tool_use_id"))
                        .unwrap_or_default();
                    for u in &uses {
                        if !next_results.contains(u) {
                            errors.push(format!(
                                "message {i}: tool_use {u} not answered by the next message"
                            ));
                        }
                    }
                }
                let results = block_ids(m, "tool_result", "tool_use_id");
                if !results.is_empty() {
                    let prev_uses = i
                        .checked_sub(1)
                        .and_then(|p| r.messages.get(p))
                        .map(|p| block_ids(p, "tool_use", "id"))
                        .unwrap_or_default();
                    for res in &results {
                        if !prev_uses.contains(res) {
                            errors.push(format!(
                                "message {i}: tool_result {res} does not follow its tool_use"
                            ));
                        }
                    }
                }
            }
        }
    }
    errors
}

fn block_ids(m: &Message, block_type: &str, field: &str) -> Vec<String> {
    match &m.content {
        Some(Content::Parts(parts)) => parts
            .iter()
            .filter(|p| p["type"].as_str() == Some(block_type))
            .filter_map(|p| p[field].as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// Tool outputs carrying indented code, keyed by call id, with their text.
fn code_results(r: &NormalizedRequest) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for m in &r.messages {
        if m.role == Role::Tool {
            let text = m.content.as_ref().map(|c| c.as_text()).unwrap_or_default();
            if text.lines().any(|l| l.starts_with("    ")) {
                out.insert(m.tool_call_id.clone().unwrap_or_default(), text);
            }
        }
        if let Some(Content::Parts(parts)) = &m.content {
            for p in parts {
                if p["type"].as_str() == Some("tool_result") {
                    let text = p["content"].as_str().unwrap_or_default().to_string();
                    if text.lines().any(|l| l.starts_with("    ")) {
                        out.insert(
                            p["tool_use_id"].as_str().unwrap_or_default().to_string(),
                            text,
                        );
                    }
                }
            }
        }
    }
    out
}

/// Every line of compressed code output must appear verbatim (indentation included) in the
/// original, except lines a compressor adds as explicit markers ("[...]").
fn code_corrupted(original: &str, compressed: &str) -> bool {
    let lines: HashSet<&str> = original.lines().collect();
    compressed
        .lines()
        .filter(|l| !l.trim_start().starts_with('[') && !l.trim().is_empty())
        .any(|l| !lines.contains(l))
}

fn canonical(m: &Message) -> String {
    serde_json::to_string(m).unwrap_or_default()
}

/// Leading identical messages between two requests, in estimated tokens (plus tools).
fn common_prefix_tokens(prev: &NormalizedRequest, next: &NormalizedRequest) -> u64 {
    if prev.tools != next.tools {
        return 0;
    }
    let mut count = 0;
    for (a, b) in prev.messages.iter().zip(next.messages.iter()) {
        if canonical(a) != canonical(b) {
            break;
        }
        count += 1;
    }
    let mut prefix = next.clone();
    prefix.messages.truncate(count);
    if count == 0 {
        return 0;
    }
    prefix.estimated_input_tokens()
}

fn turn_cost(total: u64, cached: u64) -> f64 {
    let rate = INPUT_USD_PER_MTOK / 1_000_000.0;
    let uncached = total.saturating_sub(cached);
    cached as f64 * rate * CACHE_READ_MULT + uncached as f64 * rate * CACHE_WRITE_MULT
}

pub fn evaluate(
    strategy: &dyn CompressionStrategy,
    conversations: &[Conversation],
) -> CompressionMetrics {
    let mut results = Vec::new();
    for conv in conversations {
        let compressed = strategy.compress(&conv.request, HEADLINE_WINDOW);
        let all_text = squash(
            &compressed
                .messages
                .iter()
                .map(message_text)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let lost: Vec<String> = conv
            .facts
            .iter()
            .filter(|f| !all_text.contains(&squash(&f.evidence)))
            .map(|f| format!("{}:{}", f.kind, f.evidence))
            .collect();

        let errors = validity_errors(&compressed, conv.shape);
        let before_code = code_results(&conv.request);
        let after_code = code_results(&compressed);
        let mut checked = 0;
        let mut corrupted = 0;
        // Compare only the most recent copy of each code result that survives.
        for (id, after) in &after_code {
            if let Some(before) = before_code.get(id) {
                checked += 1;
                if code_corrupted(before, after) {
                    corrupted += 1;
                }
            }
        }
        // A code result that survived but no longer looks like code was flattened.
        for m in &compressed.messages {
            if m.role == Role::Tool {
                let id = m.tool_call_id.clone().unwrap_or_default();
                if before_code.contains_key(&id) && !after_code.contains_key(&id) {
                    checked += 1;
                    corrupted += 1;
                }
            }
        }

        let mut fits = BTreeMap::new();
        for w in WINDOWS {
            let c = strategy.compress(&conv.request, *w);
            let need = c.estimated_input_tokens() + u64::from(c.max_tokens.unwrap_or(0));
            fits.insert(*w, need <= u64::from(*w));
        }

        // Replay every user turn as the client would send it.
        let mut prev: Option<NormalizedRequest> = None;
        let (mut cost, mut cost_nocache) = (0.0, 0.0);
        let mut shares = Vec::new();
        for &turn in &conv.user_turns {
            let mut req = conv.request.clone();
            req.messages.truncate(turn + 1);
            let c = strategy.compress(&req, HEADLINE_WINDOW);
            let total = c.estimated_input_tokens();
            let cached = match &prev {
                Some(p) => {
                    let common = common_prefix_tokens(p, &c);
                    if common >= MIN_CACHEABLE_TOKENS {
                        common
                    } else {
                        0
                    }
                }
                None => 0,
            };
            shares.push(if total > 0 {
                cached as f64 / total as f64
            } else {
                0.0
            });
            cost += turn_cost(total, cached);
            cost_nocache += total as f64 * INPUT_USD_PER_MTOK / 1_000_000.0;
            prev = Some(c);
        }

        results.push(ConversationResult {
            id: conv.id.clone(),
            scenario: conv.scenario.clone(),
            shape: format!("{:?}", conv.shape).to_lowercase(),
            messages: conv.request.messages.len(),
            tokens_before: conv.request.estimated_input_tokens(),
            tokens_after: compressed.estimated_input_tokens(),
            facts: conv.facts.len(),
            facts_retained: conv.facts.len() - lost.len(),
            lost_facts: lost,
            valid: errors.is_empty(),
            validity_errors: errors.into_iter().take(3).collect(),
            code_blocks_checked: checked,
            code_blocks_corrupted: corrupted,
            images_before: count_images(&conv.request),
            images_after: count_images(&compressed),
            fits,
            prefix_cache_share: crate::util::mean(&shares),
            replay_cost_usd: cost,
            replay_cost_nocache_usd: cost_nocache,
        });
    }
    summarize(strategy.name(), results, conversations)
}

fn summarize(
    name: String,
    results: Vec<ConversationResult>,
    conversations: &[Conversation],
) -> CompressionMetrics {
    let n = results.len().max(1) as f64;
    let facts: usize = results.iter().map(|r| r.facts).sum();
    let kept: usize = results.iter().map(|r| r.facts_retained).sum();
    let critical: Vec<(usize, usize)> = results
        .iter()
        .zip(conversations)
        .map(|(r, c)| {
            let crit: Vec<_> = c
                .facts
                .iter()
                .filter(|f| matches!(f.kind.as_str(), "constraint" | "decision" | "instruction"))
                .collect();
            let lost = crit
                .iter()
                .filter(|f| r.lost_facts.iter().any(|l| l.ends_with(&f.evidence)))
                .count();
            (crit.len(), crit.len() - lost)
        })
        .collect();
    let crit_total: usize = critical.iter().map(|c| c.0).sum();
    let crit_kept: usize = critical.iter().map(|c| c.1).sum();
    let code_checked: usize = results.iter().map(|r| r.code_blocks_checked).sum();
    let code_bad: usize = results.iter().map(|r| r.code_blocks_corrupted).sum();
    let img_before: usize = results.iter().map(|r| r.images_before).sum();
    let img_after: usize = results.iter().map(|r| r.images_after).sum();
    let before: u64 = results.iter().map(|r| r.tokens_before).sum();
    let after: u64 = results.iter().map(|r| r.tokens_after).sum();
    let mut fits_rate = BTreeMap::new();
    for w in WINDOWS {
        let ok = results
            .iter()
            .filter(|r| r.fits.get(w).copied().unwrap_or(false))
            .count();
        fits_rate.insert(*w, ok as f64 / n);
    }
    CompressionMetrics {
        strategy: name,
        conversations: results.len(),
        fact_retention: kept as f64 / facts.max(1) as f64,
        critical_retention: crit_kept as f64 / crit_total.max(1) as f64,
        valid_rate: results.iter().filter(|r| r.valid).count() as f64 / n,
        code_corruption_rate: code_bad as f64 / code_checked.max(1) as f64,
        image_retention: img_after as f64 / img_before.max(1) as f64,
        token_reduction: 1.0 - after as f64 / before.max(1) as f64,
        fits_rate,
        prefix_cache_share: crate::util::mean(
            &results
                .iter()
                .map(|r| r.prefix_cache_share)
                .collect::<Vec<_>>(),
        ),
        replay_cost_usd: results.iter().map(|r| r.replay_cost_usd).sum(),
        replay_cost_nocache_usd: results.iter().map(|r| r.replay_cost_nocache_usd).sum(),
        per_conversation: results,
    }
}

pub fn markdown(metrics: &[CompressionMetrics]) -> String {
    let mut s = String::from(
        "| strategy | fact retention | critical retention | valid requests | code corrupted | images kept | token reduction | fits 200k | fits 128k | fits 32k | prefix-cache share | replay cost (cached) | replay cost (no cache) |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for m in metrics {
        let fit = |w: u32| {
            m.fits_rate
                .get(&w)
                .map(|f| format!("{:.0}%", f * 100.0))
                .unwrap_or_default()
        };
        s.push_str(&format!(
            "| {} | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {:.0}% | {:.1}% | {} | {} | {} | {:.1}% | ${:.3} | ${:.3} |\n",
            m.strategy,
            m.fact_retention * 100.0,
            m.critical_retention * 100.0,
            m.valid_rate * 100.0,
            m.code_corruption_rate * 100.0,
            m.image_retention * 100.0,
            m.token_reduction * 100.0,
            fit(200_000),
            fit(128_000),
            fit(32_000),
            m.prefix_cache_share * 100.0,
            m.replay_cost_usd,
            m.replay_cost_nocache_usd,
        ));
    }
    s
}
