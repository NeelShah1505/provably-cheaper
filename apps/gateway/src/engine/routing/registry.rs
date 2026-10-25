//! The model capability registry: what routing v2 believes each model is good at.
//!
//! The legacy router's only notion of quality was the pricing table's four-value tier
//! label, several of which are wrong (audit §7.1), so "balanced" could not tell a strong
//! mid-priced model from a weak one. The registry holds, per model, a quality prior on the
//! same 0..1 scale as the request difficulty estimate, per-task adjustments (reasoning
//! models at maths, code models at code), long-context degradation, latency, and hidden
//! reasoning-token overhead.
//!
//! What it deliberately does **not** hold is anything the pricing table already owns —
//! price, context window, tool and vision support — so prices keep coming from the
//! database and a price change never needs a registry release.
//!
//! The file is compiled in (`model_profiles.json`) and can be replaced at startup with
//! `AEGIS_MODEL_PROFILES_PATH`. A model with no profile falls back to a conservative
//! default for its pricing tier and is marked unprofiled, which the planner refuses to use
//! for critical requests unless the caller asked for it by name.

use super::profile::TaskType;
use crate::metering::pricing::ModelPricing;
use crate::types::ModelTier;
use serde::Deserialize;
use std::collections::HashMap;

const EMBEDDED: &str = include_str!("model_profiles.json");

/// Profiled models the code seed does not price: production learned them from provider
/// model discovery and prices them from the database catalogue (migrations 0023 and 0027).
/// Live keys call them (docs/qa/2026-10-25-live), so without a profile they would route on
/// a tier default. Their prices still come only from the live `PricingTable`; a profile
/// never carries a price.
pub const CATALOGUE_ONLY_PROFILES: &[&str] = &[
    "anthropic/claude-haiku-5-5",
    "anthropic/claude-opus-5-5",
    "anthropic/claude-sonnet-5-5",
    "openai/gpt-6-astra",
    "openai/gpt-6",
    "openai/gpt-5.2",
    "openai/gpt-5.1",
    "openai/gpt-5.4-mini",
    "openai/gpt-5.4-nano",
    "google/gemini-4-argon",
    "google/gemini-pro-latest",
    "google/gemini-flash-latest",
    "google/gemini-3.5-flash-lite",
    "google/gemini-3.1-flash-lite",
];

/// Below this many input tokens, no long-context penalty applies.
const LONG_CONTEXT_START: f64 = 32_000.0;

/// Prompt processing speed used for latency estimates, tokens per second.
const PREFILL_TOKENS_PER_SEC: f64 = 25_000.0;

/// One model's profile.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ModelProfile {
    /// Overall ability on the 0..1 difficulty scale.
    pub quality: f64,
    /// Adjustments by task type, keyed by [`TaskType::as_str`].
    #[serde(default)]
    pub tasks: HashMap<String, f64>,
    /// Ability lost per doubling of input beyond 32k tokens.
    #[serde(default = "default_long_context_decay")]
    pub long_context_decay: f64,
    #[serde(default = "default_ttft_ms")]
    pub ttft_ms: f64,
    #[serde(default = "default_tokens_per_sec")]
    pub tokens_per_sec: f64,
    /// Billed-but-invisible reasoning tokens per visible output token at default effort.
    #[serde(default)]
    pub hidden_reasoning_factor: f64,
}

fn default_long_context_decay() -> f64 {
    0.015
}
fn default_ttft_ms() -> f64 {
    800.0
}
fn default_tokens_per_sec() -> f64 {
    80.0
}

/// Router knowledge about a task type.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
pub struct TaskPrior {
    /// Share of a model's failures an output check can detect. The value of trying a
    /// cheaper model first depends on it: an undetectable failure is just a wrong answer.
    pub detectable_failure_share: f64,
    pub default_output_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct RegistryFile {
    version: String,
    sharpness: f64,
    tier_defaults: HashMap<String, f64>,
    tasks: HashMap<String, serde_json::Value>,
    models: HashMap<String, ModelProfile>,
}

/// The loaded registry.
#[derive(Debug, Clone)]
pub struct Registry {
    pub version: String,
    /// How sharply acceptance falls as difficulty passes ability (logistic scale).
    pub sharpness: f64,
    /// Keyed by [`ModelTier::as_str`].
    tier_defaults: HashMap<String, f64>,
    tasks: HashMap<TaskType, TaskPrior>,
    models: HashMap<String, ModelProfile>,
}

/// A model's ability on one request, as the registry sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ability {
    pub quality: f64,
    /// False when the model has no registry entry and a tier default was used.
    pub profiled: bool,
}

impl Registry {
    /// The registry compiled into the binary.
    pub fn embedded() -> Registry {
        Registry::from_json(EMBEDDED).expect("model_profiles.json is validated by a unit test")
    }

    /// The registry from `AEGIS_MODEL_PROFILES_PATH`, or the compiled-in one.
    pub fn load() -> anyhow::Result<Registry> {
        match std::env::var("AEGIS_MODEL_PROFILES_PATH") {
            Ok(path) if !path.trim().is_empty() => {
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    anyhow::anyhow!("reading AEGIS_MODEL_PROFILES_PATH {path}: {e}")
                })?;
                Registry::from_json(&text)
                    .map_err(|e| anyhow::anyhow!("invalid model profiles in {path}: {e}"))
            }
            _ => Ok(Registry::embedded()),
        }
    }

    /// Parse and validate a registry file. Every task type needs a prior, every quality must
    /// be on the 0..1 scale, and the sharpness must be positive — a registry that fails any
    /// of these would route nonsensically, so it is rejected at startup instead.
    pub fn from_json(text: &str) -> anyhow::Result<Registry> {
        let file: RegistryFile = serde_json::from_str(text)?;
        anyhow::ensure!(file.sharpness > 0.0, "sharpness must be positive");

        let mut tasks = HashMap::new();
        for (name, value) in &file.tasks {
            if name.starts_with('_') {
                continue;
            }
            let task = TaskType::parse(name)
                .ok_or_else(|| anyhow::anyhow!("unknown task type `{name}`"))?;
            let prior: TaskPrior = serde_json::from_value(value.clone())?;
            anyhow::ensure!(
                (0.0..=1.0).contains(&prior.detectable_failure_share),
                "{name}: detectable_failure_share must be within 0..1"
            );
            tasks.insert(task, prior);
        }
        for task in TaskType::ALL {
            anyhow::ensure!(
                tasks.contains_key(&task),
                "no prior for task `{}`",
                task.as_str()
            );
        }

        let mut tier_defaults = HashMap::new();
        for (tier, quality) in &file.tier_defaults {
            anyhow::ensure!(
                (0.0..=1.0).contains(quality),
                "tier default {tier} out of range"
            );
            tier_defaults.insert(ModelTier::parse(tier).as_str().to_string(), *quality);
        }

        for (id, profile) in &file.models {
            anyhow::ensure!(
                (0.0..=1.0).contains(&profile.quality),
                "{id}: quality must be within 0..1"
            );
            anyhow::ensure!(
                profile.tokens_per_sec > 0.0,
                "{id}: tokens_per_sec must be positive"
            );
            for task in profile.tasks.keys() {
                anyhow::ensure!(
                    TaskType::parse(task).is_some(),
                    "{id}: unknown task `{task}`"
                );
            }
        }

        Ok(Registry {
            version: file.version,
            sharpness: file.sharpness,
            tier_defaults,
            tasks,
            models: file.models,
        })
    }

    pub fn profile(&self, model_id: &str) -> Option<&ModelProfile> {
        self.models.get(model_id)
    }

    pub fn task_prior(&self, task: TaskType) -> TaskPrior {
        self.tasks[&task]
    }

    /// Ability of `model` on `task` at `input_tokens` of context.
    pub fn ability(&self, model: &ModelPricing, task: TaskType, input_tokens: u64) -> Ability {
        match self.models.get(&model.model_id) {
            Some(profile) => {
                let adjust = profile.tasks.get(task.as_str()).copied().unwrap_or(0.0);
                Ability {
                    quality: profile.quality + adjust
                        - long_context_penalty(profile.long_context_decay, input_tokens),
                    profiled: true,
                }
            }
            None => {
                let base = self
                    .tier_defaults
                    .get(model.tier.as_str())
                    .copied()
                    .unwrap_or(0.6);
                Ability {
                    quality: base
                        - long_context_penalty(default_long_context_decay(), input_tokens),
                    profiled: false,
                }
            }
        }
    }

    /// Expected wall-clock latency of one call, milliseconds.
    pub fn latency_ms(&self, model_id: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        let (ttft, tps) = self
            .models
            .get(model_id)
            .map(|p| (p.ttft_ms, p.tokens_per_sec))
            .unwrap_or((default_ttft_ms(), default_tokens_per_sec()));
        ttft + input_tokens as f64 / PREFILL_TOKENS_PER_SEC * 1000.0
            + output_tokens as f64 / tps * 1000.0
    }

    /// Billed output tokens for `visible` answer tokens, counting hidden reasoning.
    pub fn billed_output_tokens(&self, model_id: &str, visible: u64) -> u64 {
        let factor = self
            .models
            .get(model_id)
            .map(|p| p.hidden_reasoning_factor)
            .unwrap_or(0.0);
        visible + (visible as f64 * factor).round() as u64
    }

    /// Mutable access to every profile — for loading feedback-derived corrections and for
    /// the eval's prior-perturbation experiment.
    pub fn profiles_mut(&mut self) -> impl Iterator<Item = (&String, &mut ModelProfile)> {
        self.models.iter_mut()
    }
}

fn long_context_penalty(decay: f64, input_tokens: u64) -> f64 {
    let tokens = input_tokens as f64;
    if tokens > LONG_CONTEXT_START {
        decay * (tokens / LONG_CONTEXT_START).log2()
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metering::pricing::PricingTable;

    #[test]
    fn the_embedded_registry_is_valid() {
        let registry = Registry::embedded();
        assert!(registry.sharpness > 0.0);
        for task in TaskType::ALL {
            let prior = registry.task_prior(task);
            assert!(prior.default_output_tokens > 0);
        }
    }

    #[test]
    fn every_profiled_model_exists_in_the_seed_or_the_database_catalogue() {
        // A profile for a model the price table does not know is dead weight that hides a
        // renamed model: the renamed one silently falls back to its tier default. Models
        // only the database catalogue prices are listed explicitly, so a typo in either
        // place still fails here.
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        for id in registry.models.keys() {
            assert!(
                pricing.get(id).is_some() || CATALOGUE_ONLY_PROFILES.contains(&id.as_str()),
                "{id} has a profile but no price"
            );
        }
        for id in CATALOGUE_ONLY_PROFILES {
            assert!(registry.profile(id).is_some(), "{id} is listed but not profiled");
        }
    }

    #[test]
    fn every_model_the_live_qa_key_could_call_is_profiled() {
        // The live key's catalogue (docs/qa/2026-10-25-live): none of it may route on a
        // tier default.
        let registry = Registry::embedded();
        for id in crate::testing::LIVE_KEY_MODELS {
            assert!(registry.profile(id).is_some(), "{id} has no profile");
        }
    }

    #[test]
    fn a_successor_is_profiled_at_least_as_able_as_its_predecessor() {
        // ASSUMPTION (docs: the decisions list for the lead): with no published evaluation
        // of a successor, its prior is held at or above the model it replaces.
        let registry = Registry::embedded();
        let quality = |id: &str| registry.profile(id).expect(id).quality;
        for (successor, predecessor) in [
            ("anthropic/claude-haiku-5-5", "anthropic/claude-haiku-4-5"),
            ("anthropic/claude-opus-5-5", "anthropic/claude-opus-5"),
            ("anthropic/claude-sonnet-5-5", "anthropic/claude-sonnet-5"),
            ("openai/gpt-5.1", "openai/gpt-5"),
            ("openai/gpt-5.2", "openai/gpt-5.1"),
            ("openai/gpt-6-astra", "openai/gpt-5.2"),
            ("openai/gpt-5.4-mini", "openai/gpt-5-mini"),
            ("openai/gpt-5.4-nano", "openai/gpt-5-nano"),
            ("google/gemini-pro-latest", "google/gemini-3.1-pro-preview"),
            ("google/gemini-flash-latest", "google/gemini-3.8-flash"),
            ("google/gemini-3.1-flash-lite", "google/gemini-2.5-flash-lite"),
            ("google/gemini-3.5-flash-lite", "google/gemini-3.1-flash-lite"),
        ] {
            assert!(
                quality(successor) >= quality(predecessor),
                "{successor} below {predecessor}"
            );
        }
    }

    #[test]
    fn task_adjustments_and_long_context_apply() {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        let o4 = pricing.get("openai/o4-mini").expect("seeded");
        let math = registry.ability(o4, TaskType::Math, 1_000).quality;
        let chat = registry.ability(o4, TaskType::Chat, 1_000).quality;
        assert!(
            math > chat + 0.1,
            "a reasoning model is better at maths than chat"
        );

        let short = registry.ability(o4, TaskType::Math, 10_000).quality;
        let long = registry.ability(o4, TaskType::Math, 256_000).quality;
        assert!(long < short, "long context costs ability");
    }

    #[test]
    fn unprofiled_models_get_a_conservative_tier_default() {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        let unprofiled = pricing
            .all()
            .find(|m| m.supports_chat && registry.profile(&m.model_id).is_none())
            .expect("the seed has providers the registry does not profile");
        let ability = registry.ability(unprofiled, TaskType::Chat, 100);
        assert!(!ability.profiled);
        assert!(ability.quality <= 0.88);
    }

    #[test]
    fn invalid_files_are_rejected() {
        assert!(Registry::from_json("{}").is_err());
        let mut text: serde_json::Value = serde_json::from_str(EMBEDDED).unwrap();
        text["models"]["openai/gpt-5"]["quality"] = serde_json::json!(1.7);
        assert!(Registry::from_json(&text.to_string()).is_err());
        let mut text: serde_json::Value = serde_json::from_str(EMBEDDED).unwrap();
        text["tasks"].as_object_mut().unwrap().remove("coding");
        assert!(Registry::from_json(&text.to_string()).is_err());
    }

    #[test]
    fn hidden_reasoning_tokens_are_billed() {
        let registry = Registry::embedded();
        assert_eq!(registry.billed_output_tokens("openai/o3", 100), 300);
        assert_eq!(
            registry.billed_output_tokens("anthropic/claude-sonnet-4-6", 100),
            100
        );
    }
}
