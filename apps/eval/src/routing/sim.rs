//! The simulated provider layer and the executor that plays a strategy's decision out.
//!
//! A strategy decides (primary model, what to try on errors, what to escalate to when its
//! own quality check rejects an answer). The executor then "calls" simulated providers:
//! provider outages and transient errors are injected, acceptability is drawn from the
//! world model with common random numbers (the same model on the same item gets the same
//! draw under every strategy), and a failed answer takes a concrete shape — refusal,
//! truncation, broken JSON, a malformed tool call, or a plausible-but-wrong answer that no
//! output check can see. Strategies with a quality gate run their *real* checker over the
//! synthesized response.

use super::dataset::Item;
use super::world::World;
use crate::util::{filler_text, Rng};
use aegis_gateway::metering::pricing::PricingTable;
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;

/// Routing objective under test. Maps to the legacy `RoutingHint` and to the new
/// router's objective presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Quality,
    Balanced,
    Economy,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Quality => "quality",
            Mode::Balanced => "balanced",
            Mode::Economy => "economy",
        }
    }
}

/// Everything a strategy may know about the deployment it routes for.
pub struct Env<'a> {
    pub pricing: &'a PricingTable,
    pub configured: &'a HashSet<String>,
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub model: String,
    pub provider: String,
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub primary: Candidate,
    /// Tried in order when a call errors (provider down, retries exhausted).
    pub on_error: Vec<Candidate>,
    /// Tried in order when the strategy's own quality check rejects an answer.
    pub escalation: Vec<Candidate>,
    pub retries_per_candidate: u32,
    pub check_quality: bool,
}

/// A simulated provider response, in the shape the gateway's quality checks consume.
#[derive(Debug, Clone)]
#[allow(dead_code)] // content fields are consumed by the v2 router's quality checks
pub struct SimResponse {
    pub content: String,
    pub finish_reason: Option<String>,
    pub tool_calls: Option<serde_json::Value>,
    pub output_tokens: u64,
    /// Ground truth, invisible to strategies: was the answer acceptable?
    pub acceptable: bool,
    /// Ground truth shape (`ok`, `refusal`, `truncated`, ...).
    pub shape: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Escalate,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttemptLog {
    pub model: String,
    pub provider: String,
    /// `down`, `transient`, `ok`, `rejected` (by the strategy's own check).
    pub result: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub final_model: Option<String>,
    pub primary_model: String,
    pub accepted: bool,
    pub shape: String,
    pub cost_mc: i64,
    pub latency_ms: f64,
    pub attempts: Vec<AttemptLog>,
    pub escalated: bool,
    pub fell_back: bool,
    /// Whether the final answer was a silent failure the end user would likely re-ask.
    pub regret: bool,
}

/// Under-test routing strategy.
pub trait Strategy {
    fn name(&self) -> String;
    fn decide(&mut self, item: &Item, env: &Env) -> anyhow::Result<Decision>;
    /// The strategy's own output check. Default: trust every answer (no cascade).
    fn assess(&self, _item: &Item, _response: &SimResponse) -> Verdict {
        Verdict::Accept
    }
    /// Learn from what happened (health, outcome feedback). Default: nothing.
    fn observe(&mut self, _item: &Item, _outcome: &Outcome, _env: &Env) {}
}

/// Injected failure conditions for one run.
#[derive(Debug, Clone, Default)]
pub struct Faults {
    pub down_provider: Option<String>,
    pub transient_error_rate: f64,
    /// A model silently regresses by this much skill on every task (drift scenario).
    pub drift: Option<(String, f64)>,
}

impl Faults {
    /// Skill offset the world applies to `model` under these faults.
    pub fn skill_offset(&self, model: &str) -> f64 {
        match &self.drift {
            Some((drifted, offset)) if drifted == model => *offset,
            _ => 0.0,
        }
    }
}

const MAX_CALLS: usize = 6;

/// Play one decision out against the simulated providers.
pub fn execute(
    strategy: &dyn Strategy,
    decision: &Decision,
    item: &Item,
    world: &World,
    pricing: &PricingTable,
    faults: &Faults,
    seed: u64,
) -> Outcome {
    let input_tokens = item.request.estimated_input_tokens();
    let seed_s = seed.to_string();
    let mut cost_mc: i64 = 0;
    let mut latency_ms = 0.0;
    let mut attempts = Vec::new();
    let mut escalated = false;
    let mut fell_back = false;

    let mut on_error = decision.on_error.iter();
    let mut escalation = decision.escalation.iter();
    let mut current = Some(decision.primary.clone());
    let mut calls = 0usize;

    while let Some(cand) = current.take() {
        if calls >= MAX_CALLS {
            break;
        }

        // Provider fully down: connection refused, fast.
        if faults.down_provider.as_deref() == Some(cand.provider.as_str()) {
            latency_ms += 40.0;
            attempts.push(AttemptLog {
                model: cand.model.clone(),
                provider: cand.provider.clone(),
                result: "down".into(),
            });
            fell_back = true;
            current = on_error.next().or_else(|| escalation.next()).cloned();
            continue;
        }

        // Transient errors, retried on the same candidate.
        let mut succeeded = false;
        for attempt in 0..=decision.retries_per_candidate {
            calls += 1;
            let mut rng = Rng::keyed(&[
                &seed_s,
                &item.id,
                &cand.model,
                "transient",
                &attempt.to_string(),
            ]);
            if rng.uniform() < faults.transient_error_rate {
                latency_ms += 600.0 + 100.0 * 4f64.powi(attempt as i32);
                attempts.push(AttemptLog {
                    model: cand.model.clone(),
                    provider: cand.provider.clone(),
                    result: "transient".into(),
                });
                continue;
            }
            succeeded = true;
            break;
        }
        if !succeeded {
            fell_back = true;
            current = on_error.next().or_else(|| escalation.next()).cloned();
            continue;
        }

        let response = synthesize(
            item,
            &cand.model,
            world,
            seed,
            faults.skill_offset(&cand.model),
        );
        cost_mc += pricing
            .cost(&cand.model, input_tokens, response.output_tokens)
            .map(|c| c.as_i64())
            .unwrap_or(0);
        latency_ms += world.latency_ms(&cand.model, input_tokens, response.output_tokens);

        if decision.check_quality && strategy.assess(item, &response) == Verdict::Escalate {
            if let Some(next) = escalation.next() {
                attempts.push(AttemptLog {
                    model: cand.model.clone(),
                    provider: cand.provider.clone(),
                    result: "rejected".into(),
                });
                escalated = true;
                current = Some(next.clone());
                continue;
            }
        }

        attempts.push(AttemptLog {
            model: cand.model.clone(),
            provider: cand.provider.clone(),
            result: "ok".into(),
        });
        let regret = !response.acceptable
            && Rng::keyed(&[&seed_s, &item.id, &cand.model, "regret"]).uniform()
                < world.regret_probability;
        return Outcome {
            final_model: Some(cand.model.clone()),
            primary_model: decision.primary.model.clone(),
            accepted: response.acceptable,
            shape: response.shape,
            cost_mc,
            latency_ms,
            attempts,
            escalated,
            fell_back,
            regret,
        };
    }

    Outcome {
        final_model: None,
        primary_model: decision.primary.model.clone(),
        accepted: false,
        shape: "no_answer".into(),
        cost_mc,
        latency_ms,
        attempts,
        escalated,
        fell_back,
        regret: true,
    }
}

/// What `model` would answer for `item`, under seed `seed`, with its skill shifted by
/// `skill_offset` (zero outside the drift scenario).
pub fn synthesize(
    item: &Item,
    model: &str,
    world: &World,
    seed: u64,
    skill_offset: f64,
) -> SimResponse {
    let input_tokens = item.request.estimated_input_tokens();
    let p = world.p_accept_shifted(
        model,
        &item.task,
        item.difficulty,
        input_tokens,
        skill_offset,
    );
    let seed_s = seed.to_string();
    let mut rng = Rng::keyed(&[&seed_s, &item.id, model, "accept"]);
    let acceptable = rng.uniform() < p;
    let shape = if acceptable {
        "ok".to_string()
    } else {
        let shapes = world.failure_shapes(&item.task);
        rng.categorical(&shapes).to_string()
    };

    let wants_json = item.request.response_format.is_some();
    let has_tools = !item.request.tools.is_empty();
    let out = u64::from(item.expected_output_tokens);
    let max = u64::from(item.request.max_tokens.unwrap_or(4096));

    let ok_text = |tokens: u64| -> String {
        if wants_json {
            json!({"result": filler_text(&format!("{}-{model}", item.id), (tokens / 2).max(4) as u32)}).to_string()
        } else {
            filler_text(&format!("{}-{model}", item.id), tokens.max(2) as u32)
        }
    };
    let first_tool = item
        .request
        .tools
        .first()
        .and_then(|t| t["function"]["name"].as_str())
        .unwrap_or("noop")
        .to_string();
    let good_tool_call = || {
        json!([{"id": "call_sim", "type": "function", "function": {
            "name": first_tool, "arguments": "{\"query\":\"x\",\"path\":\"src/main.rs\",\"cmd\":\"cargo test\",\"city\":\"Paris\",\"sql\":\"select 1\",\"content\":\"x\",\"team\":\"billing\",\"priority\":\"P2\",\"title\":\"t\"}"
        }}])
    };

    let (content, finish, tool_calls, tokens) = match shape.as_str() {
        "ok" | "plausible_wrong" => {
            // Agent turns usually answer with a tool call.
            if has_tools
                && item.task == "agentic"
                && Rng::keyed(&[&seed_s, &item.id, model, "tc"]).uniform() < 0.7
            {
                (String::new(), "tool_calls", Some(good_tool_call()), 40)
            } else {
                (ok_text(out), "stop", None, out)
            }
        }
        "refusal" => (
            "I'm sorry, but I can't help with that request.".to_string(),
            "stop",
            None,
            14,
        ),
        "empty" => (String::new(), "stop", None, 0),
        "truncated" => (ok_text(max), "length", None, max),
        "repetition" => {
            let phrase = "and then the system processes the request and then ";
            (
                phrase.repeat((max * 4 / phrase.len() as u64).max(2) as usize),
                "length",
                None,
                max,
            )
        }
        "invalid_json" => (
            "Here is the JSON you asked for: {\"name\": \"Priya Raman\", \"email\": ".to_string(),
            "stop",
            None,
            20,
        ),
        "bad_tool_call" => (
            String::new(),
            "tool_calls",
            Some(json!([{"id": "call_sim", "type": "function", "function": {
                "name": first_tool, "arguments": "{\"pa"
            }}])),
            12,
        ),
        "wrong_language" => (
            "Here is the translation: The meeting has been moved to next Thursday.".to_string(),
            "stop",
            None,
            out.min(60),
        ),
        _ => (ok_text(out), "stop", None, out),
    };

    SimResponse {
        content,
        finish_reason: Some(finish.to_string()),
        tool_calls,
        output_tokens: tokens,
        acceptable,
        shape,
    }
}
