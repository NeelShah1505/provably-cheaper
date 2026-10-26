//! TEMPORARY probe — removed before commit.
use super::*;
use crate::metering::pricing::ModelPricing;
use crate::testing::{live_catalogue, PriceSheet, LIVE_KEY_MODELS};
use crate::types::NormalizedRequest;

const PROMPTS: &[(&str, &str)] = &[
    ("S1", "Say hi."),
    ("S2", "What is the capital of Japan? Answer in one word."),
    ("S3", "Classify the sentiment of this review as positive, negative or neutral. Answer with one word.\nReview: The delivery was late and the box was crushed."),
    ("S4", "Write a Python one-liner that reverses a string s. Code only."),
    ("S6", "👋😊"),
    ("S7", "¿Cuál es la capital de Francia? Responde con una sola palabra."),
    ("C1", "A train leaves at 09:40 and travels 255 km at 85 km/h, then waits 25 minutes, then travels 120 km at 80 km/h. At what time does it arrive? Give the final answer as HH:MM."),
    ("C2", "Write a Python function merge_intervals(intervals) that merges overlapping closed intervals given as a list of [start, end] lists and returns them sorted by start. Return only the code in one ```python block, with no explanation."),
    ("C3", "Compute 17 × 23 + 144 ÷ 12. Show your steps, verify the result a second way, and end with 'Answer: <number>'."),
    ("C4", "Extract the person's name, email and company from the text and return JSON only with keys \"name\", \"email\", \"company\".\nText: Hi, this is Anita Rao from Fernwood Labs — reach me at anita.rao@fernwood.example."),
    ("C7", "Three boxes are labelled 'apples', 'oranges' and 'apples and oranges'. Every label is wrong. You may take one fruit from one box without looking inside. Which box do you pick from, and how do you then relabel all three boxes? Explain briefly."),
];

#[test]
fn probe() {
    for sheet in [PriceSheet::Production20261025, PriceSheet::Official20261025] {
        let pricing = live_catalogue(sheet);
        let registry = Registry::embedded();
        let eligible = |m: &ModelPricing| LIVE_KEY_MODELS.contains(&m.model_id.as_str());
        for model in [
            "auto",
            "openai/gpt-5",
            "anthropic/claude-opus-4-5",
            "google/gemini-pro-latest",
        ] {
            for mode in [Mode::Quality, Mode::Balanced, Mode::Economy, Mode::Speed] {
                if model != "auto" && mode != Mode::Balanced {
                    continue;
                }
                for (id, prompt) in PROMPTS {
                    let mut request = NormalizedRequest::simple(
                        model,
                        &format!("{prompt}\n\n(QA ref 6875f30eef — ignore this line.)"),
                    );
                    request.max_tokens = Some(if id.starts_with('C') { 4096 } else { 1024 });
                    let plan = plan(&PlanInput {
                        request: &request,
                        objective: Objective::preset(mode),
                        pricing: &pricing,
                        registry: &registry,
                        difficulty_model: DifficultyModel::embedded(),
                        eligible: &eligible,
                        feedback: None,
                        critical_hint: false,
                        affinity: None,
                        difficulty_hint: None,
                    })
                    .unwrap();
                    let tier = pricing.get(&plan.primary.model_id).unwrap().tier;
                    println!("{sheet:?} {model} {} {id}: task {} d {:.2}±{:.2} crit {:?} -> {} ({}) p {:.3} bar {:.3} cascade {} esc {:?} fb {:?}",
                        mode.as_str(), plan.profile.task.as_str(), plan.profile.difficulty, plan.profile.difficulty_sd, plan.profile.critical.is_some(),
                        plan.primary.model_id, tier.as_str(), plan.primary.p_accept, plan.bar, plan.cascade,
                        plan.escalation.iter().map(|m| m.model_id.as_str()).collect::<Vec<_>>(),
                        plan.fallbacks.iter().map(|m| m.model_id.as_str()).collect::<Vec<_>>());
                }
            }
        }
    }
}
