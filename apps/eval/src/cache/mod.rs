//! Caching evaluation.
//!
//! Every case stores a *seed* request (with a tagged answer) and then sends a *probe*.
//! A probe must hit when it is a true repeat or paraphrase whose answer is reusable; it must
//! miss when it is a near-duplicate with a different meaning, a different context
//! (document, image, tool output, preceding turns), another user's personal request, a
//! lower-quality answer than the caller asked for, time-sensitive, or non-deterministic by
//! design. All seeds share ONE organisation namespace, so a probe that matches the *wrong*
//! case's entry is also caught as a false hit.
//!
//! Metrics: hit rate on should-hit probes, false-hit rate on must-miss probes (the number
//! that matters most), and the cost/latency saved by correct hits.

pub mod legacy;
pub mod v2;

use crate::routing::dataset::CODING_AGENT_PROMPT;
use crate::util::{filler_text, fnv1a, repo_root};
use aegis_gateway::metering::pricing::PricingTable;
use aegis_gateway::types::{Content, Message, NormalizedRequest, Role};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// One request in a case, as authored.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Spec {
    #[serde(default)]
    pub p: Option<String>,
    #[serde(default)]
    pub sys: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub temp: Option<f64>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub served: Option<String>,
    #[serde(default)]
    pub fallback: Option<bool>,
    #[serde(default)]
    pub img: Option<String>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub json: Option<String>,
    #[serde(default)]
    pub msgs: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub max: Option<u32>,
    #[serde(default)]
    pub n: Option<u32>,
}

impl Spec {
    /// The probe inherits every field it does not set from the seed.
    fn inherit(&self, seed: &Spec) -> Spec {
        Spec {
            p: self.p.clone().or_else(|| seed.p.clone()),
            sys: self.sys.clone().or_else(|| seed.sys.clone()),
            model: self.model.clone().or_else(|| seed.model.clone()),
            temp: self.temp.or(seed.temp),
            user: self.user.clone().or_else(|| seed.user.clone()),
            mode: self.mode.clone().or_else(|| seed.mode.clone()),
            served: self.served.clone().or_else(|| seed.served.clone()),
            fallback: self.fallback.or(None),
            img: self.img.clone().or_else(|| seed.img.clone()),
            tools: self.tools.clone().or_else(|| seed.tools.clone()),
            json: self.json.clone().or_else(|| seed.json.clone()),
            msgs: self.msgs.clone().or_else(|| seed.msgs.clone()),
            doc: self.doc.clone().or_else(|| seed.doc.clone()),
            max: self.max.or(seed.max),
            n: self.n.or(seed.n),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RawCase {
    id: String,
    cat: String,
    task: String,
    should_hit: bool,
    /// Cases whose seeds are equivalent questions share a group; a hit on any of them is
    /// correct. Defaults to the case id.
    #[serde(default)]
    group: Option<String>,
    seed: Spec,
    probe: Spec,
}

/// A fully built request plus the routing metadata a cache may legitimately know about.
#[derive(Debug, Clone)]
pub struct CacheRequest {
    pub request: NormalizedRequest,
    /// End-user identity (an API key's assignee or the `user` field), when known.
    pub user: Option<String>,
    /// Routing mode for this request.
    pub mode: String,
    /// Model that served (seed) or would serve (probe) the request.
    pub served_model: String,
    /// True when the answer came from a degraded fallback, not the routing decision.
    #[allow(dead_code)] // consumed by the v2 strategies
    pub via_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct Case {
    pub id: String,
    pub category: String,
    #[allow(dead_code)] // consumed by the v2 strategies
    pub task: String,
    pub should_hit: bool,
    pub group: String,
    pub seed: CacheRequest,
    pub probe: CacheRequest,
    /// Identity of the seed's answer; a correct hit returns exactly this.
    pub seed_signature: String,
}

pub fn load() -> Result<Vec<Case>> {
    load_from("docs/evals/datasets/cache.jsonl")
}

/// Load cases from a dataset file relative to the repository root. The held-out set
/// (`cache_holdout.jsonl`) was written after the v2 rules were developed on the main set and
/// is never used to change them.
pub fn load_from(relative: &str) -> Result<Vec<Case>> {
    let path = repo_root().join(relative);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut cases = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let raw: RawCase = serde_json::from_str(line)
            .with_context(|| format!("{relative}:{} is not a valid case", n + 1))?;
        let probe_spec = raw.probe.inherit(&raw.seed);
        let seed = build(&raw.seed)?;
        let probe = build(&probe_spec)?;
        let seed_signature = signature(&seed);
        let id_for_group = raw.id.clone();
        cases.push(Case {
            id: raw.id,
            category: raw.cat,
            task: raw.task,
            should_hit: raw.should_hit,
            group: raw.group.clone().unwrap_or_else(|| id_for_group.clone()),
            seed,
            probe,
            seed_signature,
        });
    }
    Ok(cases)
}

/// Stable identity of a request: its full canonical JSON plus routing metadata.
pub fn signature(r: &CacheRequest) -> String {
    let body = serde_json::to_string(&r.request).unwrap_or_default();
    format!(
        "{:016x}",
        fnv1a(&[
            &body,
            r.user.as_deref().unwrap_or(""),
            &r.mode,
            &r.served_model
        ])
    )
}

fn build(spec: &Spec) -> Result<CacheRequest> {
    let mut messages = Vec::new();
    match spec.sys.as_deref() {
        Some("support") => messages.push(Message::text(Role::System, SUPPORT_PROMPT)),
        Some("hotel") => messages.push(Message::text(Role::System, HOTEL_PROMPT)),
        Some("coding_agent") => messages.push(Message::text(Role::System, CODING_AGENT_PROMPT)),
        Some(other) => messages.push(Message::text(Role::System, other)),
        None => {}
    }

    if let Some(msgs) = &spec.msgs {
        let mut last_call = String::new();
        for (i, m) in msgs.iter().enumerate() {
            let role = m["role"].as_str().unwrap_or("user");
            if let Some(call) = m.get("tool_call") {
                last_call = format!("call_{i}");
                messages.push(Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(json!([{"id": last_call, "type": "function", "function": {
                        "name": call["name"], "arguments": call["args"].to_string()}}])),
                    tool_call_id: None,
                });
                continue;
            }
            let content = m["content"].as_str().unwrap_or("").to_string();
            match role {
                "tool" => messages.push(Message {
                    role: Role::Tool,
                    content: Some(Content::Text(content)),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some(last_call.clone()),
                }),
                "assistant" => messages.push(Message::text(Role::Assistant, content)),
                _ => messages.push(Message::text(Role::User, content)),
            }
        }
    } else {
        let mut text = spec.p.clone().unwrap_or_default();
        if let Some(doc) = &spec.doc {
            text = format!("{}\n\n---\n\n{text}", filler_text(doc, 800));
        }
        match &spec.img {
            Some(img) => messages.push(Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    json!({"type": "text", "text": text}),
                    json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{:016x}{:016x}", fnv1a(&["img", img]), fnv1a(&["img2", img]))}}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }),
            None => messages.push(Message::text(Role::User, text)),
        }
    }

    let tools = spec
        .tools
        .clone()
        .unwrap_or_default()
        .iter()
        .map(|t| json!({"type": "function", "function": {"name": t, "description": t, "parameters": {"type": "object"}}}))
        .collect();

    let response_format = match spec.json.as_deref() {
        Some("object") => Some(json!({"type": "json_object"})),
        Some("schema") => Some(
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "object"}}}),
        ),
        _ => None,
    };

    let mut extra = BTreeMap::new();
    if let Some(n) = spec.n {
        extra.insert("n".to_string(), json!(n));
    }

    let model = spec.model.clone().unwrap_or_else(|| "auto".into());
    let served_model = spec.served.clone().unwrap_or_else(|| {
        if model == "auto" {
            "openai/gpt-5-mini".into()
        } else {
            model.clone()
        }
    });
    Ok(CacheRequest {
        request: NormalizedRequest {
            model,
            messages,
            temperature: spec.temp,
            top_p: None,
            max_tokens: Some(spec.max.unwrap_or(1024)),
            stream: false,
            tools,
            tool_choice: None,
            stop: None,
            response_format,
            user: spec.user.clone(),
            extra,
            anthropic: None,
        },
        user: spec.user.clone(),
        mode: spec.mode.clone().unwrap_or_else(|| "balanced".into()),
        served_model,
        via_fallback: spec.fallback.unwrap_or(false),
    })
}

/// Under-test cache strategy. Async because the real semantic tier is.
#[async_trait::async_trait]
pub trait CacheStrategy {
    fn name(&self) -> String;
    /// Store `answer_signature` as the response to `request`.
    async fn store(&mut self, request: &CacheRequest, answer_signature: &str);
    /// Look up `request`; return the stored answer signature and the layer that hit.
    async fn lookup(&mut self, request: &CacheRequest) -> Option<(String, &'static str)>;
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CategoryMetrics {
    pub cases: usize,
    pub hits: usize,
    pub correct: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheMetrics {
    pub strategy: String,
    pub embedder: String,
    pub cases: usize,
    pub should_hit_cases: usize,
    pub must_miss_cases: usize,
    /// Correct hits / should-hit cases.
    pub hit_rate: f64,
    /// Any hit on a must-miss case (or a hit returning the wrong case's answer) / cases probed.
    pub false_hit_rate: f64,
    pub false_hits: usize,
    pub exact_hits: usize,
    pub semantic_hits: usize,
    /// Cost the correct hits avoided, at the serving model's rates.
    pub cost_saved_usd: f64,
    /// Cost of the false hits' avoided calls: money "saved" by serving a wrong answer.
    pub false_hit_cost_usd: f64,
    pub latency_saved_ms: f64,
    pub by_category: BTreeMap<String, CategoryMetrics>,
    pub false_hit_ids: Vec<String>,
    pub missed_ids: Vec<String>,
}

/// Approximate answer length used for savings accounting.
const ANSWER_TOKENS: u64 = 200;

pub async fn evaluate(
    strategy: &mut dyn CacheStrategy,
    embedder: &str,
    cases: &[Case],
) -> CacheMetrics {
    let pricing = PricingTable::with_seed_data();
    // Seed everything first, then probe: one shared namespace.
    for case in cases {
        strategy.store(&case.seed, &case.seed_signature).await;
    }

    let mut by_category: BTreeMap<String, CategoryMetrics> = BTreeMap::new();
    let (mut correct_hits, mut false_hits, mut exact, mut semantic) = (0, 0, 0, 0);
    let (mut saved, mut false_cost, mut latency_saved) = (0.0, 0.0, 0.0);
    let mut false_ids = Vec::new();
    let mut missed_ids = Vec::new();

    for case in cases {
        let entry = by_category.entry(case.category.clone()).or_default();
        entry.cases += 1;
        let result = strategy.lookup(&case.probe).await;
        let input = case.probe.request.estimated_input_tokens();
        let call_cost = pricing
            .cost(&case.probe.served_model, input, ANSWER_TOKENS)
            .map(|c| c.as_i64() as f64 / 1e6)
            .unwrap_or(0.0);
        match result {
            Some((sig, layer)) => {
                entry.hits += 1;
                if layer == "exact" {
                    exact += 1;
                } else {
                    semantic += 1;
                }
                let same_group = cases
                    .iter()
                    .any(|c| c.seed_signature == sig && c.group == case.group);
                let is_correct = case.should_hit && same_group;
                if is_correct {
                    correct_hits += 1;
                    entry.correct += 1;
                    saved += call_cost;
                    latency_saved += 1500.0;
                } else {
                    false_hits += 1;
                    false_cost += call_cost;
                    let source = cases
                        .iter()
                        .find(|c| c.seed_signature == sig)
                        .map(|c| c.id.as_str())
                        .unwrap_or("?");
                    false_ids.push(format!("{}<-{}", case.id, source));
                }
            }
            None => {
                if case.should_hit {
                    missed_ids.push(case.id.clone());
                } else {
                    entry.correct += 1;
                }
            }
        }
    }

    let should = cases.iter().filter(|c| c.should_hit).count();
    let must_miss = cases.len() - should;
    CacheMetrics {
        strategy: strategy.name(),
        embedder: embedder.to_string(),
        cases: cases.len(),
        should_hit_cases: should,
        must_miss_cases: must_miss,
        hit_rate: correct_hits as f64 / should.max(1) as f64,
        false_hit_rate: false_hits as f64 / cases.len().max(1) as f64,
        false_hits,
        exact_hits: exact,
        semantic_hits: semantic,
        cost_saved_usd: saved,
        false_hit_cost_usd: false_cost,
        latency_saved_ms: latency_saved,
        by_category,
        false_hit_ids: false_ids,
        missed_ids,
    }
}

pub fn markdown(metrics: &[CacheMetrics]) -> String {
    let mut s = String::from(
        "| strategy | embedder | hit rate (should-hit) | false-hit rate | false hits | exact | semantic | $ saved | $ of false hits |\n|---|---|---|---|---|---|---|---|---|\n",
    );
    for m in metrics {
        s.push_str(&format!(
            "| {} | {} | {:.1}% | {:.1}% | {} | {} | {} | ${:.4} | ${:.4} |\n",
            m.strategy,
            m.embedder,
            m.hit_rate * 100.0,
            m.false_hit_rate * 100.0,
            m.false_hits,
            m.exact_hits,
            m.semantic_hits,
            m.cost_saved_usd,
            m.false_hit_cost_usd
        ));
    }
    s.push_str("\nPer category (correct / cases):\n\n| strategy | ");
    let cats: Vec<String> = metrics
        .first()
        .map(|m| m.by_category.keys().cloned().collect())
        .unwrap_or_default();
    s.push_str(&cats.join(" | "));
    s.push_str(" |\n|---|");
    s.push_str(&"---|".repeat(cats.len()));
    s.push('\n');
    for m in metrics {
        s.push_str(&format!("| {} |", m.strategy));
        for c in &cats {
            let cm = m.by_category.get(c).cloned().unwrap_or_default();
            s.push_str(&format!(" {}/{} |", cm.correct, cm.cases));
        }
        s.push('\n');
    }
    s
}

/// A realistic support-bot system prompt (~250 tokens).
pub const SUPPORT_PROMPT: &str = "You are Aria, the customer support assistant for Pebble, \
a habit-tracking app for iOS and Android with a web dashboard. Answer questions about \
accounts, billing, streaks, reminders, widgets, data export, privacy, and troubleshooting. \
Be warm, concise, and accurate. Plans: Free (3 habits), Plus ($4.99/month or $39.99/year, \
unlimited habits, reminders, CSV export), and Family ($7.99/month, up to 5 members). \
Payments are processed by the app stores on mobile and by Stripe on the web; refunds for \
store purchases must be requested from Apple or Google. Streaks are computed in the user's \
local time zone at midnight. Data is encrypted in transit and at rest. Never invent \
features that are not listed here. If the user reports an outage, point them to \
status.pebble.app. If a question requires access to the user's account, ask them to \
open Settings > Support > Contact so a human agent can verify their identity; never ask \
for passwords. Keep answers under 120 words unless the user asks for detail.";

pub const HOTEL_PROMPT: &str = "You are the concierge for Casa Alfama, a boutique hotel in \
Lisbon. Reception is open 24 hours; breakfast is served 7:00-10:30; check-in from 15:00 and \
check-out until 11:00. Recommend only real, well-known places and be concise.";
