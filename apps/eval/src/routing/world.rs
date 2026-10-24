//! The simulator's ground truth: how good each model *really* is at each task.
//!
//! Loaded from `docs/evals/world/models.json`. Strategies under test never read this; it is
//! what the simulated providers consult to decide whether an answer was acceptable. See the
//! `_doc` field in that file and `docs/evals/README.md` for the model and its limits.

use crate::util::{sigmoid, Rng};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct WorldModel {
    pub skill: f64,
    #[serde(default)]
    pub delta: HashMap<String, f64>,
    pub ttft_ms: f64,
    pub tps: f64,
    pub lc_decay: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Outages {
    pub down_provider: String,
    pub transient_error_rate: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct World {
    pub sharpness: f64,
    pub idiosyncrasy_sigma: f64,
    pub idiosyncrasy_seed: u64,
    pub prefill_tps: f64,
    pub models: HashMap<String, WorldModel>,
    pub failure_shapes: HashMap<String, HashMap<String, f64>>,
    pub regret_probability: f64,
    pub outages: Outages,
}

impl World {
    pub fn load(path: &Path) -> Result<World> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Effective skill of `model` on `task` at `input_tokens` of context.
    ///
    /// Unknown models (not in the world file) get a deliberately mediocre 0.55: a strategy
    /// that wanders onto an unprofiled model should not be rewarded for it.
    pub fn skill(&self, model: &str, task: &str, input_tokens: u64) -> f64 {
        let Some(m) = self.models.get(model) else {
            return 0.55;
        };
        let delta = m.delta.get(task).copied().unwrap_or(0.0);
        let mut rng = Rng::keyed(&["idio", &self.idiosyncrasy_seed.to_string(), model, task]);
        let idio = rng.normal() * self.idiosyncrasy_sigma;
        let long = if input_tokens > 32_000 {
            m.lc_decay * (input_tokens as f64 / 32_000.0).log2()
        } else {
            0.0
        };
        m.skill + delta + idio - long
    }

    /// Probability that `model` answers an item of `difficulty` acceptably, with the
    /// model's skill shifted by `offset` — zero except in the drift scenario, where it is a
    /// silent regression the router is not told about.
    pub fn p_accept_shifted(
        &self,
        model: &str,
        task: &str,
        difficulty: f64,
        input_tokens: u64,
        offset: f64,
    ) -> f64 {
        sigmoid((self.skill(model, task, input_tokens) + offset - difficulty) / self.sharpness)
    }

    /// Simulated wall-clock latency of one call, in milliseconds.
    pub fn latency_ms(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        let (ttft, tps) = self
            .models
            .get(model)
            .map(|m| (m.ttft_ms, m.tps))
            .unwrap_or((800.0, 80.0));
        ttft + input_tokens as f64 / self.prefill_tps * 1000.0 + output_tokens as f64 / tps * 1000.0
    }

    /// The failure-shape distribution for a task, as (shape, weight) pairs.
    pub fn failure_shapes(&self, task: &str) -> Vec<(String, f64)> {
        let shapes = self
            .failure_shapes
            .get(task)
            .or_else(|| self.failure_shapes.get("default"))
            .cloned()
            .unwrap_or_default();
        let mut pairs: Vec<(String, f64)> = shapes.into_iter().filter(|(_, w)| *w > 0.0).collect();
        // HashMap order is random; sort so draws are reproducible.
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        if pairs.is_empty() {
            pairs.push(("plausible_wrong".to_string(), 1.0));
        }
        pairs
    }
}
