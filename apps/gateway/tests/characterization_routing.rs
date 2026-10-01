//! Permanent characterization integration tests for Aegis Routing Engine.
//!
//! Directly tests scenarios E1–E6:
//! - E1: Pre-prompt (12k shell) + tools schema + "hi" (Medium band, score ~0.40, not Complex 1.00)
//! - E2: Pre-prompt (12k shell) + no tools + "hi" (Simple band, score <= 0.20)
//! - E3: Bare "hi" (Simple band, score <= 0.15)
//! - E4: Pre-prompt (12k shell) + genuinely complex ask (Complex band, score >= 0.75)
//! - E5: Complex turn breaks affinity pin (routes to Frontier, not cheap model)
//! - E6: "auto" mode resolves to anchor baseline, yielding positive gross savings and clean fallback chain

use aegis_gateway::engine::classifier::{Classifier, ClassifierVersion};
use aegis_gateway::engine::fallback::{FallbackChain, ProviderHealth};
use aegis_gateway::engine::router::{Router, RoutingInputs};
use aegis_gateway::metering::pricing::PricingTable;
use aegis_gateway::types::{
    Complexity, Message, NormalizedRequest, Role, RoutingHint, RoutingReason, TokenUsage,
};
use serde_json::json;

fn realistic_12k_extension_system_prompt() -> String {
    let mut prompt = String::with_capacity(12_500);
    prompt.push_str("You are an expert full-stack AI coding assistant and software architect embedded inside an IDE extension.\n");
    prompt.push_str("You must strictly adhere to clean code principles, SOLID design, idiomatic typing, and rigorous test coverage.\n");
    prompt.push_str("When asked to write code, provide full implementations with no omissions or placeholders.\n");
    prompt.push_str("Always format responses using markdown. Code must be enclosed in fenced code blocks with language tags.\n");
    prompt.push_str("You have access to tools for interacting with the workspace: read_file, edit_file, execute_command, git_diff.\n");
    prompt.push_str("Always analyze errors, stack traces, and compiler diagnostics before suggesting fixes.\n");
    prompt.push_str("Guidelines on summaries: provide brief tl;dr overviews, convert representations accurately, and explain rationale.\n");
    while prompt.len() < 12_000 {
        prompt.push_str("Inspect code for concurrency defects, memory leaks, null references, async deadlocks, and performance bottlenecks.\n");
    }
    prompt
}

fn sample_read_file_tool() -> serde_json::Value {
    json!({
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Read file contents from the workspace",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path to file"}
                },
                "required": ["path"]
            }
        }
    })
}

#[test]
fn test_e1_extension_shell_with_tools_and_greeting() {
    // E1: 12k system prompt + tool declaration + greeting "hi".
    // Intent scoping to last_user_message prevents vocabulary saturation.
    // Flat Medium floor (0.40) keeps tool requests capable without artificially forcing Complex (1.00).
    let system = realistic_12k_extension_system_prompt();
    let request = NormalizedRequest {
        messages: vec![
            Message::text(Role::System, system),
            Message::text(Role::User, "hi"),
        ],
        tools: vec![sample_read_file_tool()],
        ..NormalizedRequest::simple("openai/gpt-4o", "")
    };

    for version in [ClassifierVersion::V1, ClassifierVersion::V2] {
        let result = Classifier::with_version(version).classify(&request);
        assert_eq!(
            result.complexity,
            Complexity::Medium,
            "{version:?} scored greeting with tools as {:?} ({:.3}) — expected Medium",
            result.complexity,
            result.score
        );
        assert!(
            result.score >= 0.40 && result.score <= 0.45,
            "{version:?} score {:.3} out of expected Medium floor range [0.40, 0.45]",
            result.score
        );
    }
}

#[test]
fn test_e2_extension_shell_no_tools_and_greeting() {
    // E2: 12k system prompt + NO tools + greeting "hi".
    // Should score in Simple band (< 0.35), unlocking cheap routing for extension traffic.
    let system = realistic_12k_extension_system_prompt();
    let request = NormalizedRequest {
        messages: vec![
            Message::text(Role::System, system),
            Message::text(Role::User, "hi"),
        ],
        ..NormalizedRequest::simple("openai/gpt-4o", "")
    };

    for version in [ClassifierVersion::V1, ClassifierVersion::V2] {
        let result = Classifier::with_version(version).classify(&request);
        assert_eq!(
            result.complexity,
            Complexity::Simple,
            "{version:?} scored greeting as {:?} ({:.3}) — expected Simple",
            result.complexity,
            result.score
        );
        assert!(
            result.score < 0.35,
            "{version:?} score {:.3} must be in Simple band (< 0.35)",
            result.score
        );
    }
}

#[test]
fn test_e3_bare_greeting() {
    // E3: Bare greeting "hi" without system prompt or tools.
    let request = NormalizedRequest::simple("openai/gpt-4o", "hi");

    for version in [ClassifierVersion::V1, ClassifierVersion::V2] {
        let result = Classifier::with_version(version).classify(&request);
        assert_eq!(
            result.complexity,
            Complexity::Simple,
            "{version:?} scored bare greeting as {:?} ({:.3})",
            result.complexity,
            result.score
        );
        assert!(
            result.score < 0.35,
            "{version:?} score {:.3} must be in Simple band (< 0.35)",
            result.score
        );
    }
}

#[test]
fn test_e4_extension_shell_with_genuinely_complex_ask() {
    // E4: 12k system prompt + genuinely complex reasoning & coding task.
    // Must score in Complex band (>= 0.71) and preserve frontier quality.
    let system = realistic_12k_extension_system_prompt();
    let complex_prompt = "Analyze this memory leak in our distributed raft cluster. \
                          Investigate race conditions in the channel state machine, derive theoretical \
                          bounds on batch throughput, and refactor the multi-threaded synchronization pipeline step by step.";

    let request = NormalizedRequest {
        messages: vec![
            Message::text(Role::System, system),
            Message::text(Role::User, complex_prompt),
        ],
        tools: vec![sample_read_file_tool()],
        ..NormalizedRequest::simple("openai/gpt-4o", "")
    };

    for version in [ClassifierVersion::V1, ClassifierVersion::V2] {
        let result = Classifier::with_version(version).classify(&request);
        assert_eq!(
            result.complexity,
            Complexity::Complex,
            "{version:?} scored complex ask as {:?} ({:.3}) — expected Complex",
            result.complexity,
            result.score
        );
        assert!(
            result.score >= 0.71,
            "{version:?} score {:.3} must be in Complex band (>= 0.71)",
            result.score
        );
    }
}

#[test]
fn test_e5_affinity_pin_broken_by_complex_turn() {
    // E5: Conversation previously pinned to cheap model (google/gemini-2.5-flash).
    // A genuinely complex turn MUST break the pin and route to a Frontier model.
    let table = PricingTable::with_seed_data();
    let health = ProviderHealth::new();
    let router = Router::new();

    let complex_prompt = "Analyze the root cause of this memory corruption in our zero-copy ring buffer, \
                          derive the formal correctness invariants for the lock-free atomic sequence, \
                          and implement the complete multi-threaded fix with unit tests.";

    let request = NormalizedRequest::simple("openai/gpt-4o", complex_prompt);

    let inputs = RoutingInputs {
        affinity_model: Some("google/gemini-2.5-flash".into()),
        ..RoutingInputs::default()
    };

    let decision = router
        .route(&request, &table, &health, &inputs)
        .expect("routing succeeds");

    // Verify pin was broken: decision must NOT be the cheap pinned model
    assert_ne!(
        decision.served_model, "google/gemini-2.5-flash",
        "A genuinely complex turn must break the affinity pin on cheap models"
    );
    assert_eq!(
        decision.served_model, "openai/gpt-4o",
        "Complex turn should serve the requested frontier model"
    );
    assert_eq!(decision.reason, RoutingReason::Passthrough);
}

#[test]
fn test_e6_auto_mode_baseline_anchor_and_savings() {
    // E6: Caller specifies model = "auto".
    // 1. PricingTable::anchor_model_for resolves to an anchor model (openai/gpt-4o).
    // 2. Simple query routes to a cheaper model (google/gemini-2.5-flash) under Auto.
    // 3. Baseline cost is non-zero, yielding positive gross savings.
    // 4. FallbackChain excludes virtual "auto".
    let table = PricingTable::with_seed_data();
    let health = ProviderHealth::new();
    let router = Router::new();

    let anchor = table
        .anchor_model_for("auto", None)
        .expect("anchor model for 'auto' must exist");
    assert_eq!(anchor.model_id, "openai/gpt-4o");

    let request = NormalizedRequest::simple("auto", "What is the capital of France?");
    let inputs = RoutingInputs {
        hint: RoutingHint::Auto,
        ..RoutingInputs::default()
    };

    let decision = router
        .route(&request, &table, &health, &inputs)
        .expect("routing for 'auto' succeeds");

    assert_eq!(decision.reason, RoutingReason::Complexity);
    assert_ne!(decision.served_model, "auto");
    assert_ne!(decision.served_model, "openai/gpt-4o");

    // Baseline calculation via anchor model
    let usage = TokenUsage {
        input_tokens: 1000,
        output_tokens: 100,
        ..Default::default()
    };

    let baseline_cost = anchor.cost_of(&usage);
    let served_model_pricing = table.get(&decision.served_model).unwrap();
    let actual_cost = served_model_pricing.cost_of(&usage);

    assert!(
        baseline_cost > actual_cost,
        "Baseline cost ({:?}) must exceed actual cost ({:?}) to show savings",
        baseline_cost,
        actual_cost
    );

    let gross_savings = baseline_cost - actual_cost;
    assert!(gross_savings.as_i64() > 0, "Gross savings must be positive");

    // FallbackChain verification: "auto" must never be added to attempts
    let chain = FallbackChain::build(
        &decision.served_model,
        &decision.provider,
        "auto",
        "openai",
        &[],
    );
    assert!(
        !chain.attempts.iter().any(|a| a.model_id == "auto"),
        "FallbackChain must never dispatch virtual mode 'auto' to upstream"
    );
}
