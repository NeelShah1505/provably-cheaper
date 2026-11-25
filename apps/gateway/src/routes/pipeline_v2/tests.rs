//! Routing v2 and compression v2 through the real axum router, against mock providers
//! standing in for OpenAI, Anthropic and Google, on the live catalogue the 2026-10-25 QA
//! key could call (`crate::testing`).

use super::*;
use crate::config::RoutingStrategy;
use crate::metering::pricing::PricingSnapshot;
use crate::providers::mock::{MockBehavior, MockProvider};
use crate::providers::ProviderRegistry;
use crate::testing::{live_catalogue, PriceSheet, LIVE_KEY_MODELS, LIVE_KEY_RETIRED_MODELS};
use crate::types::{Content, Message, Role};
use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use std::collections::HashSet;
use std::sync::RwLock;

/// The live QA prompts (docs/qa/2026-10-25-live, phase P2), with the request tag the QA
/// harness appended to every routing request.
const QA_TAG: &str = "\n\n(QA ref 6875f30eef — ignore this line.)";
const S1: &str = "Say hi.";
const S2: &str = "What is the capital of Japan? Answer in one word.";
const S4: &str = "Write a Python one-liner that reverses a string s. Code only.";
const C1: &str = "A train leaves at 09:40 and travels 255 km at 85 km/h, then waits 25 minutes, \
                  then travels 120 km at 80 km/h. At what time does it arrive? Give the final \
                  answer as HH:MM.";
const C2: &str = "Write a Python function merge_intervals(intervals) that merges overlapping \
                  closed intervals given as a list of [start, end] lists and returns them sorted \
                  by start. Return only the code in one ```python block, with no explanation.";
const C3: &str = "Compute 17 × 23 + 144 ÷ 12. Show your steps, verify the result a second way, \
                  and end with 'Answer: <number>'.";
const C7: &str = "Three boxes are labelled 'apples', 'oranges' and 'apples and oranges'. Every \
                  label is wrong. You may take one fruit from one box without looking inside. \
                  Which box do you pick from, and how do you then relabel all three boxes? \
                  Explain briefly.";
const HARD: [(&str, &str); 4] = [
    ("train", C1),
    ("merge_intervals", C2),
    ("verified arithmetic", C3),
    ("three boxes", C7),
];

/// A gateway whose OpenAI, Anthropic and Google adapters are mocks, on the live catalogue
/// at `sheet`, with pooled keys for exactly those three providers.
struct Live {
    state: AppState,
    openai: Arc<MockProvider>,
    anthropic: Arc<MockProvider>,
    google: Arc<MockProvider>,
}

impl Live {
    fn new(sheet: PriceSheet) -> Live {
        Live::with_pricing(live_catalogue(sheet))
    }

    fn with_pricing(pricing: PricingTable) -> Live {
        let openai = Arc::new(MockProvider::serving("openai"));
        let anthropic = Arc::new(MockProvider::serving("anthropic"));
        let google = Arc::new(MockProvider::serving("google"));
        let mut registry = ProviderRegistry::with_builtins();
        for mock in [&openai, &anthropic, &google] {
            registry.register(Arc::clone(mock) as Arc<dyn Provider>);
        }
        let mut config = Config::for_tests();
        for provider in ["openai", "anthropic", "google"] {
            config
                .shared_provider_keys
                .insert(provider.into(), vec!["pooled-test-key".into()]);
        }
        let state = AppState {
            config: Arc::new(config),
            pricing: Arc::new(RwLock::new(PricingSnapshot::from_table(pricing))),
            providers: Arc::new(registry),
            ..AppState::for_tests()
        };
        Live {
            state,
            openai,
            anthropic,
            google,
        }
    }

    fn strategy(mut self, strategy: RoutingStrategy) -> Live {
        let mut config = (*self.state.config).clone();
        config.routing_strategy = strategy;
        self.state.config = Arc::new(config);
        self
    }

    /// The operator's `AEGIS_RETIREMENT_EXEMPT` list (LQ-036, commit 4a8ab66). Once
    /// `request_checks::check_request` sits in front of routing, a request naming a model
    /// its provider shut down is answered 410 before the router sees it, so an exemption
    /// is how such a name reaches `named_model_route`'s passthrough branch at all.
    fn exempt_retirement(mut self, models: &[&str]) -> Live {
        let mut config = (*self.state.config).clone();
        config.retirement_exempt_models = models.iter().map(|m| (*m).to_string()).collect();
        self.state.config = Arc::new(config);
        self
    }

    fn with_inspect_prompt(mut self, enabled: bool) -> Live {
        let mut config = (*self.state.config).clone();
        config.debug_inspect_prompt = enabled;
        self.state.config = Arc::new(config);
        self
    }

    fn mock(&self, provider: &str) -> &MockProvider {
        match provider {
            "openai" => &self.openai,
            "anthropic" => &self.anthropic,
            "google" => &self.google,
            other => panic!("no mock for {other}"),
        }
    }

    fn calls(&self) -> Vec<(String, crate::providers::mock::RecordedCall)> {
        let mut all = Vec::new();
        for (name, mock) in [
            ("openai", &self.openai),
            ("anthropic", &self.anthropic),
            ("google", &self.google),
        ] {
            for call in mock.calls() {
                all.push((name.to_string(), call));
            }
        }
        all
    }

    /// An API key on `plan` limited to the live key's models, in the key cache (no
    /// database needed). Returns the token and its org.
    fn key(&self, plan: &str) -> (String, Uuid) {
        self.key_with(plan, Some(LIVE_KEY_MODELS), false)
    }

    fn key_with(
        &self,
        plan: &str,
        allowed: Option<&[&str]>,
        zero_retention: bool,
    ) -> (String, Uuid) {
        let generated = crate::crypto::generate_api_key();
        let org_id = Uuid::new_v4();
        let mut models: Vec<&str> = allowed.map(|a| a.to_vec()).unwrap_or_default();
        // The live key could also name the retired models (priced, never routed).
        models.extend_from_slice(LIVE_KEY_RETIRED_MODELS);
        let context = crate::db::repo::KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id,
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 10_000,
            monthly_budget_mc: None,
            allowed_models: allowed.map(|_| serde_json::json!(models)),
            plan: plan.to_string(),
            savings_share_bp: 2_000,
            zero_retention,
            org_region: "test".into(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        };
        self.state
            .key_cache
            .put(&crate::crypto::hash_token(&generated.plaintext), context);
        (generated.plaintext, org_id)
    }

    fn auth(&self, token: &str) -> AuthContext {
        let context = self
            .state
            .key_cache
            .get(&crate::crypto::hash_token(token))
            .expect("seeded key");
        AuthContext::from_key(context)
    }

    async fn post(
        &self,
        path: &str,
        token: &str,
        body: serde_json::Value,
        extra: &[(&str, &str)],
    ) -> Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        crate::router::build_router(self.state.clone())
            .oneshot(
                request
                    .body(Body::from(body.to_string()))
                    .expect("request builds"),
            )
            .await
            .expect("the router always answers")
    }

    async fn chat(&self, token: &str, model: &str, prompt: &str) -> Response {
        self.post(
            "/v1/chat/completions",
            token,
            serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": format!("{prompt}{QA_TAG}")}],
                "max_tokens": 4096,
            }),
            &[],
        )
        .await
    }

    fn tier(&self, model: &str) -> ModelTier {
        self.state.pricing().get(model).expect("priced").tier
    }
}

/// A `$0.0000`-style header value (the decimal count is the formatter's, not the test's).
fn is_zero_usd(value: &str) -> bool {
    value
        .strip_prefix('$')
        .and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|v| v == 0.0)
}

fn header_of<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

fn served(response: &Response) -> String {
    header_of(response, "x-aegis-model")
        .expect("x-aegis-model")
        .to_string()
}

/// The usage rows the metering closures emitted, in order. The streaming paths bill from
/// inside the body, so this is the only place a streamed request's savings split can be
/// read back without a database.
async fn usage_rows(live: &Live) -> Vec<crate::metering::usage::UsageEvent> {
    live.state
        .store
        .stream_read(crate::metering::usage::USAGE_STREAM, "0", 1_000)
        .await
        .expect("the in-memory store always answers")
        .iter()
        .filter_map(|entry| serde_json::from_str(&entry.payload).ok())
        .collect()
}

async fn body_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The plan routing v2 makes for `model`/`prompt` for this key, without calling anything.
fn plan_for(live: &Live, token: &str, model: &str, prompt: &str) -> Route {
    plan_for_request(live, token, model, prompt, false)
}

/// [`plan_for`] for a streamed request: the planner prices a stream's cascade differently
/// (only what is visible before the first byte can escalate).
fn plan_for_stream(live: &Live, token: &str, model: &str, prompt: &str) -> Route {
    plan_for_request(live, token, model, prompt, true)
}

fn plan_for_request(live: &Live, token: &str, model: &str, prompt: &str, stream: bool) -> Route {
    let auth = live.auth(token);
    let ctx = RouteContext {
        policy: None,
        reach: OrgReach {
            configured_providers: Some(
                ["openai", "anthropic", "google"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            ),
            ..OrgReach::default()
        },
        plan_ceiling: None,
    };
    let pricing = live.state.pricing();
    let planner = Planner {
        state: &live.state,
        auth: &auth,
        ctx: &ctx,
        pricing: &pricing,
        headroom_mc: None,
        affinity: None,
    };
    let mut request = NormalizedRequest::simple(model, &format!("{prompt}{QA_TAG}"));
    request.max_tokens = Some(4096);
    request.stream = stream;
    route_request(&planner, &request, RoutingHint::Auto).expect("plan")
}

#[tokio::test]
async fn routing_v2_sends_a_trivial_request_cheap_and_a_hard_proof_to_a_strong_model() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    let response = live.chat(&token, "auto", "thanks!").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-routing-strategy"), Some("v2"));
    let trivial = served(&response);
    assert!(live.tier(&trivial) <= ModelTier::Mid, "{trivial}");

    let response = live
        .chat(&token, "auto", "Is 2^61 - 1 prime? Prove it rigorously.")
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let proof = served(&response);
    assert!(live.tier(&proof) >= ModelTier::Premium, "{proof}");
    let ability = live
        .state
        .routing_v2
        .registry
        .profile(&proof)
        .map(|p| p.quality)
        .unwrap_or(0.0);
    assert!(ability >= 0.85, "{proof} ({ability})");
}

#[tokio::test]
async fn routing_v2_never_sends_the_live_hard_prompts_to_a_cheap_model() {
    // Live QA (P2): legacy served the train problem on gpt-4o-mini, which answered 14:35
    // wrong, and sent strict code, verified arithmetic and the three-boxes puzzle to cheap
    // models in auto, balanced and speed modes. Under the prices production bills today and
    // under the official list prices the pricing track is moving to.
    for sheet in [PriceSheet::Production20261025, PriceSheet::Official20261025] {
        let live = Live::new(sheet);
        let (token, _) = live.key("pro");
        for mode in ["auto", "balanced", "quality"] {
            for (name, prompt) in HARD {
                let response = live.chat(&token, mode, prompt).await;
                assert_eq!(response.status(), StatusCode::OK, "{sheet:?} {mode} {name}");
                let model = served(&response);
                assert!(
                    live.tier(&model) > ModelTier::Cheap,
                    "{sheet:?} {mode} {name}: served by cheap {model}: {:?}",
                    header_of(&response, "x-aegis-routing-explanation")
                );
            }
        }
    }
}

#[tokio::test]
async fn routing_v2_lets_the_live_simple_prompts_go_cheap() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for prompt in [S1, S2] {
        let response = live.chat(&token, "auto", prompt).await;
        assert_eq!(response.status(), StatusCode::OK);
        let model = served(&response);
        assert!(live.tier(&model) <= ModelTier::Mid, "{prompt}: {model}");
    }
}

#[tokio::test]
async fn quality_mode_does_not_pick_a_frontier_model_for_a_one_liner() {
    // Live QA: quality mode sent this to anthropic/claude-fable-5-1 ($10/$50 per MTok).
    for sheet in [PriceSheet::Production20261025, PriceSheet::Official20261025] {
        let live = Live::new(sheet);
        let (token, _) = live.key("pro");
        let response = live.chat(&token, "quality", S4).await;
        assert_eq!(response.status(), StatusCode::OK);
        let model = served(&response);
        assert!(
            live.tier(&model) < ModelTier::Frontier,
            "{sheet:?}: {model} for a one-liner"
        );
    }
}

#[tokio::test]
async fn a_named_premium_model_with_a_complex_prompt_is_never_served_below_it_silently() {
    // Live QA: openai/gpt-5, anthropic/claude-opus-4-5 and google/gemini-pro-latest named
    // without a hint were downgraded to cheap models for the train problem.
    for sheet in [PriceSheet::Production20261025, PriceSheet::Official20261025] {
        let live = Live::new(sheet);
        let (token, _) = live.key("pro");
        let registry = &live.state.routing_v2.registry;
        for named in [
            "openai/gpt-5",
            "anthropic/claude-opus-4-5",
            "google/gemini-pro-latest",
        ] {
            for (name, prompt) in HARD {
                let response = live.chat(&token, named, prompt).await;
                assert_eq!(response.status(), StatusCode::OK, "{named} {name}");
                let model = served(&response);
                let degraded = header_of(&response, "x-aegis-degraded") == Some("true");
                let below = live.tier(&model) < live.tier(named)
                    || registry.profile(&model).map(|p| p.quality).unwrap_or(0.0)
                        < registry.profile(named).map(|p| p.quality).unwrap_or(1.0) - 1e-9;
                assert!(
                    !below || degraded,
                    "{sheet:?} {named} {name}: served below it by {model} without x-aegis-degraded"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_refusal_from_the_primary_escalates_to_a_stronger_model() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let route = plan_for(&live, &token, "balanced", C2);
    let primary = route.plan.primary.clone();
    let next = route
        .plan
        .escalation
        .first()
        .expect("this plan has an escalation ladder")
        .clone();
    live.mock(&primary.provider)
        .set_behavior(MockBehavior::Sequence(vec![
            MockBehavior::Refuse {
                message: "I'm sorry, but I can't help with that.".into(),
            },
            MockBehavior::default(),
        ]));

    let response = live.chat(&token, "balanced", C2).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-escalated"), Some("true"));
    assert_eq!(served(&response), next.model_id);
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    assert!(
        explanation.contains(&format!(
            "{}'s answer failed the refusal check",
            primary.model_id
        )),
        "{explanation}"
    );
    // Exactly the refused primary and its escalation were called (the mocks record per
    // provider, so the order across providers is not the call order).
    let opened: HashSet<String> = live.calls().into_iter().map(|(_, c)| c.model).collect();
    assert_eq!(
        opened,
        HashSet::from([primary.model_id.clone(), next.model_id.clone()])
    );
    assert_eq!(live.calls().len(), 2, "{opened:?}");
}

#[tokio::test]
async fn a_provider_error_falls_back_to_another_provider_at_the_same_bar() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let route = plan_for(&live, &token, "auto", C1);
    let primary = route.plan.primary.clone();
    let fallback = route
        .plan
        .fallbacks
        .first()
        .expect("this plan has fallbacks")
        .clone();
    assert_ne!(
        fallback.provider, primary.provider,
        "another provider first"
    );
    assert!(
        fallback.p_accept >= route.plan.bar - 1e-9,
        "at the same bar"
    );
    live.mock(&primary.provider)
        .set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });

    let response = live.chat(&token, "auto", C1).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(served(&response), fallback.model_id);
    assert_eq!(header_of(&response, "x-aegis-routing"), Some("fallback"));
    assert_eq!(header_of(&response, "x-aegis-degraded"), None);
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    // Names the model that failed and why — not the virtual name the caller sent.
    assert!(
        explanation.contains(&format!(
            "{} failed (provider error 503); fell back to {}",
            primary.model_id, fallback.model_id
        )),
        "{explanation}"
    );
    assert!(
        !explanation.contains("(auto) was unavailable"),
        "{explanation}"
    );
    // One retry on the failing primary, then the fallback.
    assert_eq!(live.mock(&primary.provider).call_count(), 2);
}

#[tokio::test]
async fn exact_decisions_never_fall_back_to_another_model() {
    // LQ-002: a passthrough request for openai/gpt-4.1-mini was answered by
    // google/gemini-pro-latest. The hint, a policy pin and a policy passthrough name one
    // model; it is retried and its error is returned.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    live.openai.set_behavior(MockBehavior::Fail {
        status: 503,
        message: "overloaded".into(),
    });
    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "openai/gpt-4.1-mini",
                "messages": [{"role": "user", "content": "Say hi."}]}),
            &[("x-aegis-routing-hint", "passthrough")],
        )
        .await;
    assert!(response.status().is_server_error(), "{}", response.status());
    let models: HashSet<String> = live.calls().into_iter().map(|(_, c)| c.model).collect();
    assert_eq!(models, HashSet::from(["openai/gpt-4.1-mini".to_string()]));
    assert_eq!(
        live.openai.call_count(),
        1 + u64::from(fallback::MAX_RETRIES)
    );

    for rules in [
        r#"[{"when": {}, "then": {"pin_model": "anthropic/claude-haiku-5-5"}}]"#,
        r#"[{"when": {}, "then": {"passthrough": true}}]"#,
    ] {
        // A fresh gateway per rule: the previous rule's 503s opened Anthropic's breaker,
        // and an exact model behind an open breaker is skipped, not substituted.
        let live = Live::new(PriceSheet::Production20261025);
        let (token, org_id) = live.key("pro");
        live.anthropic.set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });
        live.state
            .store
            .set_ex(
                &format!("aegis:policy:{org_id}"),
                rules,
                Duration::from_secs(300),
            )
            .await
            .unwrap();
        let response = live
            .chat(&token, "anthropic/claude-haiku-5-5", "Say hi.")
            .await;
        assert!(
            response.status().is_server_error(),
            "{rules}: {}",
            response.status()
        );
        let models: HashSet<String> = live.calls().into_iter().map(|(_, c)| c.model).collect();
        assert_eq!(
            models,
            HashSet::from(["anthropic/claude-haiku-5-5".to_string()]),
            "{rules}"
        );
    }
}

/// A 30-turn session (60 messages) of about 36k tokens with four planted facts.
fn long_session() -> (Vec<serde_json::Value>, [&'static str; 4]) {
    let facts = [
        "The production deploy region is ap-south-1.",
        "The database listens on port 6543.",
        "The service owner is Meera Iyer.",
        "The migration deadline is 14 November.",
    ];
    let filler = "We reviewed the rollout checklist, the dashboards, and the on-call notes in \
                  detail, and agreed the next step before moving on to the following item. ";
    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "You are the release assistant for the payments team."}),
    ];
    for turn in 0..30 {
        let mut user = format!("Turn {turn}: ");
        if turn % 7 == 3 {
            user.push_str(facts[(turn / 7) % 4]);
            user.push(' ');
        }
        user.push_str(&filler.repeat(14));
        messages.push(serde_json::json!({"role": "user", "content": user}));
        messages.push(serde_json::json!({"role": "assistant", "content": filler.repeat(14)}));
    }
    messages.push(serde_json::json!({"role": "user",
        "content": "Remind me: deploy region, database port, owner, and deadline?"}));
    (messages, facts)
}

#[tokio::test]
async fn a_long_session_that_fits_the_window_reaches_the_provider_byte_identical() {
    // Live QA: legacy compression truncated a 30-turn, ~36k-token session that fit every
    // candidate's window, lost all four planted facts, and reported $0.02 of savings.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let (messages, facts) = long_session();
    let original: NormalizedRequest = serde_json::from_value(serde_json::json!({
        "model": "auto",
        "messages": messages,
    }))
    .unwrap();
    let tokens = original.estimated_input_tokens();
    assert!((30_000..45_000).contains(&tokens), "{tokens} tokens");

    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "auto", "messages": messages}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    for name in [
        "x-aegis-compression-tokens-saved",
        "x-aegis-compression-before-tokens",
        "x-aegis-compression-savings-estimate",
    ] {
        assert_eq!(header_of(&response, name), None, "{name}");
    }
    if let Some(compression) = header_of(&response, "x-aegis-savings-compression") {
        assert!(
            is_zero_usd(compression),
            "no compression savings are reported: {compression}"
        );
    }
    let calls = live.calls();
    assert_eq!(calls.len(), 1);
    let call = &calls[0].1;
    assert_eq!(call.messages, original.messages, "byte-identical messages");
    assert_eq!(call.sent_text, original.all_text());
    for fact in facts {
        assert!(call.sent_text.contains(fact), "{fact}");
    }
}

#[tokio::test]
async fn compression_v2_keeps_every_tool_result_with_its_call_when_it_must_compact() {
    // A conversation larger than every eligible window must be compacted; a compacted
    // request must still be one a provider accepts (no orphaned tool results, A-014).
    let mut pricing = PricingTable::new();
    let mut small = PricingTable::with_seed_data()
        .get("openai/gpt-4.1-mini")
        .expect("seeded")
        .clone();
    small.context_window = 8_000;
    pricing.insert(small);
    let live = Live::with_pricing(pricing);
    let (token, _) = live.key_with("pro", Some(&["openai/gpt-4.1-mini"]), false);

    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "You are a coding agent."}),
        serde_json::json!({"role": "user", "content": "Fix the failing build. Keep the public API unchanged."}),
    ];
    for i in 0..24 {
        let id = format!("call_{i}");
        messages.push(serde_json::json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": id, "type": "function",
            "function": {"name": "read_file", "arguments": format!("{{\"path\": \"src/module_{i}.rs\"}}")}
        }]}));
        messages.push(serde_json::json!({"role": "tool", "tool_call_id": id,
            "content": format!("// module {i}\n{}", "fn helper() { do_the_thing(); }\n".repeat(60))}));
        messages.push(serde_json::json!({"role": "assistant", "content": format!("Read module {i}; nothing broken there.")}));
    }
    messages.push(serde_json::json!({"role": "user", "content": "What did you find?"}));

    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "auto", "messages": messages, "max_tokens": 512,
                "tools": [{"type": "function", "function": {"name": "read_file",
                    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved: u64 = header_of(&response, "x-aegis-compression-tokens-saved")
        .unwrap_or_else(|| panic!("compacted: {:?}", response.headers()))
        .parse()
        .unwrap();
    assert!(saved > 0);
    // D-024 reversed A-020: a real compaction now enters the fee-bearing savings, priced on
    // the tokens the requested model would have been sent (the delivered prompt plus what
    // compression removed). The chars/4 estimate is still reported on its own header.
    assert!(header_of(&response, "x-aegis-compression-savings-estimate").is_some());
    let compression =
        header_of(&response, "x-aegis-savings-compression").expect("x-aegis-savings-compression");
    assert!(
        !is_zero_usd(compression),
        "a real compaction must be invoiced (D-024): {compression}"
    );

    let calls = live.calls();
    let sent = &calls.last().expect("called").1.messages;
    assert!(sent.len() < messages.len(), "turns were removed");
    let mut open_calls: HashSet<String> = HashSet::new();
    for message in sent {
        if let Some(calls) = message.tool_calls.as_ref().and_then(|c| c.as_array()) {
            for call in calls {
                open_calls.insert(call["id"].as_str().unwrap().to_string());
            }
        }
        if message.role == Role::Tool {
            let id = message.tool_call_id.as_deref().expect("tool_call_id");
            assert!(
                open_calls.remove(id),
                "tool result {id} has no call before it"
            );
        }
    }
    assert!(
        open_calls.is_empty(),
        "calls without results: {open_calls:?}"
    );
    // The task and the latest turn survive verbatim.
    let text: Vec<String> = sent.iter().map(Message::text_content).collect();
    assert!(text
        .iter()
        .any(|t| t.contains("Keep the public API unchanged")));
    assert_eq!(text.last().map(String::as_str), Some("What did you find?"));
}

#[tokio::test]
async fn shadow_serves_legacy_and_records_the_v2_plan() {
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::Shadow);
    let (token, _) = live.key("pro");

    let response = live.chat(&token, "auto", C1).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "x-aegis-routing-strategy"),
        Some("shadow")
    );
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    assert!(
        explanation.contains("shadow_v2: would serve "),
        "{explanation}"
    );
    // Legacy served; the v2 plan was computed, not called: one upstream call.
    assert_eq!(live.calls().len(), 1);
    assert!(
        explanation.contains("classified"),
        "legacy's own explanation: {explanation}"
    );
    assert!(live
        .state
        .metrics
        .render()
        .contains("aegis_routing_shadow_agreement_total{agreed="));
}

#[tokio::test]
async fn shadow_records_the_v2_plan_in_the_usage_decision() {
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::Shadow);
    let (token, _) = live.key("pro");
    let auth = live.auth(&token);
    let mut request = NormalizedRequest::simple("auto", &format!("{C1}{QA_TAG}"));
    request.max_tokens = Some(4096);
    let outcome =
        crate::routes::openai_compat::execute(&live.state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();
    let decision = outcome.annotations.decision.expect("decision record");
    assert_eq!(decision["arm"], "legacy");
    let shadow = &decision["shadow_v2"];
    assert!(shadow["primary"].as_str().is_some());
    assert!(shadow["p_accept"].as_f64().is_some());
    assert!(shadow["expected_cost_mc"].as_i64().is_some());
    let event = outcome_event(&outcome.explanation);
    assert!(
        event.iter().any(|line| line.starts_with("shadow_v2:")),
        "{event:?}"
    );
}

fn outcome_event(explanation: &[String]) -> Vec<String> {
    explanation.to_vec()
}

#[tokio::test]
async fn ab_bucketing_is_deterministic_per_conversation() {
    let org = Uuid::new_v4();
    let turn = |turns: usize| {
        let mut request =
            NormalizedRequest::simple("auto", "Plan the migration for the orders table.");
        request.messages.insert(
            0,
            Message::text(Role::System, "You are the database assistant."),
        );
        for i in 0..turns {
            request
                .messages
                .push(Message::text(Role::Assistant, format!("Step {i} done.")));
            request
                .messages
                .push(Message::text(Role::User, format!("And step {}?", i + 1)));
        }
        request
    };
    let first = ab_bucket(org, &turn(0));
    for turns in 1..6 {
        assert_eq!(
            ab_bucket(org, &turn(turns)),
            first,
            "a conversation never changes bucket"
        );
    }
    // Different conversations spread over the buckets.
    let buckets: HashSet<u8> = (0..200)
        .map(|i| {
            ab_bucket(
                org,
                &NormalizedRequest::simple("auto", &format!("question {i}")),
            )
        })
        .collect();
    assert!(buckets.len() > 50, "{} distinct buckets", buckets.len());

    let config_with = |strategy| {
        let mut config = Config::for_tests();
        config.routing_strategy = strategy;
        config
    };
    let request = turn(2);
    assert!(!choose_strategy(&config_with(RoutingStrategy::Ab(0)), org, &request).serve_v2);
    assert!(choose_strategy(&config_with(RoutingStrategy::Ab(100)), org, &request).serve_v2);
    let split = choose_strategy(&config_with(RoutingStrategy::Ab(50)), org, &request);
    assert_eq!(split.bucket, Some(first));
    assert_eq!(split.serve_v2, first < 50);
    assert!(split
        .header_value()
        .starts_with(&format!("ab:50;bucket={first};arm=")));
}

#[tokio::test]
async fn an_ab_arm_is_reported_on_the_response() {
    for (share, arm) in [(0, "legacy"), (100, "v2")] {
        let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::Ab(share));
        let (token, _) = live.key("pro");
        let response = live.chat(&token, "auto", S1).await;
        assert_eq!(response.status(), StatusCode::OK);
        let strategy = header_of(&response, "x-aegis-routing-strategy").unwrap_or_default();
        assert!(
            strategy.starts_with(&format!("ab:{share};bucket=")),
            "{strategy}"
        );
        assert!(strategy.ends_with(&format!("arm={arm}")), "{strategy}");
    }
}

#[tokio::test]
async fn legacy_is_the_kill_switch_and_routes_as_before() {
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::Legacy);
    let (token, _) = live.key("pro");
    let response = live.chat(&token, "auto", S1).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "x-aegis-routing-strategy"),
        Some("legacy")
    );
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    assert!(explanation.contains("classified"), "{explanation}");
    assert!(!explanation.contains("routing v2"), "{explanation}");
}

#[tokio::test]
async fn the_legacy_explanation_names_only_configured_providers_without_gaps() {
    // Live QA: "task domain: language   routing prefers mistral, groq, google providers"
    // for an org with OpenAI, Anthropic and Google only.
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::Legacy);
    let (token, _) = live.key("pro");
    let response = live
        .chat(&token, "auto", "Translate 'good morning' into French.")
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    assert!(!explanation.contains("  "), "doubled space: {explanation}");
    for absent in ["mistral", "groq", "deepseek"] {
        assert!(!explanation.contains(absent), "{absent}: {explanation}");
    }
}

#[tokio::test]
async fn routing_v2_streams_with_the_plan_in_the_initial_headers() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "auto", "stream": true,
                "messages": [{"role": "user", "content": format!("{C1}{QA_TAG}")}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-routing-strategy"), Some("v2"));
    let explanation = header_of(&response, "x-aegis-routing-explanation").unwrap_or_default();
    assert!(
        explanation.starts_with("routing v2 (v2), balanced objective: task "),
        "{explanation}"
    );
    let model = served(&response);
    assert!(live.tier(&model) > ModelTier::Cheap, "{model}");
    let request_id = header_of(&response, "x-aegis-request-id")
        .unwrap()
        .to_string();
    let sse = body_text(response).await;
    assert!(sse.contains("[DONE]"), "{sse}");
    assert!(
        sse.contains(&request_id),
        "the stored id is the id the client sees (LQ-018)"
    );
}

#[tokio::test]
async fn a_streamed_refusal_before_the_first_byte_escalates() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let route = plan_for_stream(&live, &token, "balanced", C2);
    let primary = route.plan.primary.clone();
    let next = route
        .plan
        .escalation
        .first()
        .expect("escalation ladder")
        .clone();
    live.mock(&primary.provider)
        .set_behavior(MockBehavior::Sequence(vec![
            MockBehavior::Refuse {
                message: "I'm sorry, but I can't help with that.".into(),
            },
            MockBehavior::default(),
        ]));
    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "balanced", "stream": true, "max_tokens": 4096,
                "messages": [{"role": "user", "content": format!("{C2}{QA_TAG}")}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        served(&response),
        next.model_id,
        "x-aegis-model is the model that opened"
    );
    assert_eq!(
        header_of(&response, "x-aegis-escalated"),
        Some("true"),
        "{:?}",
        response.headers()
    );
    let sse = body_text(response).await;
    assert!(
        !sse.contains("can't help"),
        "the refusal never reached the client: {sse}"
    );
}

#[tokio::test]
async fn the_anthropic_stream_is_planned_by_routing_v2() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let response = live
        .post(
            "/v1/messages",
            &token,
            serde_json::json!({"model": "auto", "stream": true, "max_tokens": 4096,
                "messages": [{"role": "user", "content": format!("{C7}{QA_TAG}")}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-routing-strategy"), Some("v2"));
    let model = served(&response);
    assert!(live.tier(&model) > ModelTier::Cheap, "{model}");
    let sse = body_text(response).await;
    assert!(sse.contains("message_stop"), "{sse}");
}

#[tokio::test]
async fn the_anthropic_endpoint_is_planned_by_routing_v2() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let response = live
        .post(
            "/v1/messages",
            &token,
            serde_json::json!({"model": "auto", "max_tokens": 4096,
                "messages": [{"role": "user", "content": format!("{C1}{QA_TAG}")}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-routing-strategy"), Some("v2"));
    let model = served(&response);
    assert!(live.tier(&model) > ModelTier::Cheap, "{model}");
}

#[tokio::test]
async fn retired_models_are_never_routed_to() {
    // A-029 / LQ-004: the retired Gemini 2.5 rows and gpt-4-turbo are priced, never routed.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for (_, prompt) in HARD.iter().chain([("hi", S1)].iter()) {
        let route = plan_for(&live, &token, "auto", prompt);
        for planned in std::iter::once(&route.plan.primary)
            .chain(&route.plan.fallbacks)
            .chain(&route.plan.escalation)
        {
            assert!(
                !LIVE_KEY_RETIRED_MODELS.contains(&planned.model_id.as_str()),
                "{} planned",
                planned.model_id
            );
        }
    }
}

/// Open every pooled-key circuit this gateway's three mock providers serve, so nothing
/// the live key may use is admitted and the request path reaches its last resort
/// ([`breaker_bypassed`]).
fn open_every_circuit(live: &Live) {
    let now = Instant::now();
    for provider in ["openai", "anthropic", "google"] {
        for _ in 0..5 {
            live.state
                .routing_v2
                .health
                .record(provider, "pool", CallOutcome::ProviderError, now);
        }
        assert!(!live
            .state
            .routing_v2
            .health
            .is_available(provider, "pool", now));
    }
}

#[tokio::test]
async fn a_request_nothing_can_serve_is_tried_once_rather_than_refused_untried() {
    // LQ-004 / CLAUDE.md rule 4: when every model the caller may use is behind an open
    // circuit there is nowhere to steer to, so one attempt is made instead of returning an
    // error with nothing tried. Non-streaming and streaming.
    for stream in [false, true] {
        let live = Live::new(PriceSheet::Production20261025);
        let (token, _) = live.key("pro");
        open_every_circuit(&live);
        let response = live
            .post(
                "/v1/chat/completions",
                &token,
                serde_json::json!({"model": "auto", "stream": stream, "max_tokens": 1024,
                    "messages": [{"role": "user", "content": S2}]}),
                &[],
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "stream={stream}");
        let calls = live.calls();
        assert_eq!(
            calls.len(),
            1,
            "stream={stream}: one last-resort attempt, no retry storm: {calls:?}"
        );
        assert_eq!(calls[0].1.streamed, stream);
    }

    // And when the provider really is down, the last resort probes it once per candidate
    // rather than retrying it: a request must not become a retry storm against a provider
    // whose circuit is already open (track R review round 1).
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for provider in ["openai", "anthropic", "google"] {
        live.mock(provider).set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });
    }
    open_every_circuit(&live);
    let response = live.chat(&token, "auto", S2).await;
    assert!(response.status().is_server_error(), "{}", response.status());
    let mut once: HashSet<String> = HashSet::new();
    for (_, call) in live.calls() {
        assert!(
            once.insert(call.model.clone()),
            "{} was called twice: no retries on a bypassed attempt",
            call.model
        );
    }
}

#[tokio::test]
async fn lq004_a_downgrade_an_outage_forced_claims_no_savings_even_without_a_substitute() {
    // Track R review round 2, LQ-004/A-020: `named_model_route` returns `None` when the
    // named model cannot be served *and* nothing at its tier or above is reachable, and the
    // generic plan below used to be billed as a routing decision — so Aegis invoiced its
    // savings share on a downgrade the customer did not choose and the response itself
    // reported as `x-aegis-degraded`. The released regression
    // `lq004_a_substitution_forced_by_a_credential_gap_or_an_outage_claims_no_savings_or_fee`
    // misses this: there a like-for-like substitute exists, so the substitution branch runs.
    let named = "anthropic/claude-opus-4-5";
    let live = Live::new(PriceSheet::Production20261025);
    // Only the named frontier model and one cheap model on another provider: nothing at the
    // named model's tier is reachable once its own provider's circuit opens.
    let (token, _) = live.key_with("pro", Some(&[named, "google/gemini-3.8-flash"]), false);
    let now = Instant::now();
    for _ in 0..5 {
        live.state
            .routing_v2
            .health
            .record("anthropic", "pool", CallOutcome::ProviderError, now);
    }
    assert!(!live
        .state
        .routing_v2
        .health
        .is_available("anthropic", "pool", now));

    let route = plan_for(&live, &token, named, C1);
    assert_ne!(
        route.plan.primary.model_id, named,
        "the fixture must actually downgrade: {:?}",
        route.notes
    );
    assert!(route.plan.degraded, "{:?}", route.plan.explanation);
    assert!(
        route.forced_substitution,
        "an outage forced this downgrade, so it claims no savings: {:?}",
        route.notes
    );

    let response = live.chat(&token, named, C1).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "x-aegis-degraded"), Some("true"));
    let savings = header_of(&response, "x-aegis-savings").expect("x-aegis-savings");
    assert!(
        is_zero_usd(savings),
        "no savings are claimed on a forced downgrade, so there is no fee: {savings}"
    );
}

#[tokio::test]
async fn a_second_last_resort_call_is_refused_while_the_probe_lease_is_held() {
    // Track R review round 1: the bypass skipped `HealthBook::admit` altogether, so every
    // concurrent request was dispatched to the dead provider with its full retry budget.
    // The lease is taken here to stand in for a probe already in flight.
    for stream in [false, true] {
        let live = Live::new(PriceSheet::Production20261025);
        let (token, _) = live.key("pro");
        open_every_circuit(&live);
        let now = Instant::now();
        for provider in ["openai", "anthropic", "google"] {
            assert!(live
                .state
                .routing_v2
                .health
                .claim_last_resort_probe(provider, "pool", now));
        }
        let response = live
            .post(
                "/v1/chat/completions",
                &token,
                serde_json::json!({"model": "auto", "stream": stream, "max_tokens": 1024,
                    "messages": [{"role": "user", "content": S2}]}),
                &[],
            )
            .await;
        assert!(
            response.status().is_server_error(),
            "stream={stream}: {}",
            response.status()
        );
        assert!(
            live.calls().is_empty(),
            "stream={stream}: nothing was dispatched: {:?}",
            live.calls()
        );
    }
}

#[tokio::test]
async fn a_failed_last_resort_probe_does_not_re_arm_the_bypass_for_the_next_request() {
    // Track R review round 2: `HealthBook::record` clears `admit`'s probe lease whenever the
    // circuit reopens, which on the bypass path is every failed probe. While the bypass
    // shared that lease, each failure re-armed it, so sustained load made one upstream call
    // per request into a provider already known to be down — the retry storm the round-1
    // fix set out to stop. The ration is now the bypass's own, one call per lease interval.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for provider in ["openai", "anthropic", "google"] {
        live.mock(provider).set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });
    }
    open_every_circuit(&live);

    let first = live.chat(&token, "auto", S2).await;
    assert!(first.status().is_server_error(), "{}", first.status());
    let after_first = live.calls().len();
    assert!(
        after_first > 0,
        "the first request probes once per provider"
    );

    let second = live.chat(&token, "auto", S2).await;
    assert!(second.status().is_server_error(), "{}", second.status());
    assert_eq!(
        live.calls().len(),
        after_first,
        "the next request is refused fast, not sent to the providers that just failed: {:?}",
        live.calls()
    );
}

#[tokio::test]
async fn a_named_model_an_operator_deactivated_is_substituted_rather_than_dispatched() {
    // Brief behaviour (d) / track R review round 2: `reachability` reports one
    // `Unreachable::Retired` for two different situations, because it comes from
    // `!is_active`. A model the *provider* retired may still be served when the caller names
    // it (A-029, `router::passthrough_capped`), but a catalogue row an operator switched off
    // — a wrong price, a vendor withdrawing it — must not be dispatched at all: Aegis would
    // pay the real price and meter the stale one.
    let mut pricing = live_catalogue(PriceSheet::Production20261025);
    let deactivated = "anthropic/claude-sonnet-4-6";
    let mut row = pricing.get(deactivated).expect("priced").clone();
    assert!(
        !crate::metering::pricing::RETIRED_MODEL_IDS.contains(&deactivated),
        "the fixture needs a row that is inactive without being a provider retirement"
    );
    row.is_active = false;
    pricing.insert(row);
    let live = Live::with_pricing(pricing);
    let (token, _) = live.key("pro");

    let route = plan_for(&live, &token, deactivated, S2);
    assert_ne!(
        route.plan.primary.model_id, deactivated,
        "a deactivated row is never dispatched: {:?}",
        route.notes
    );

    let response = live.chat(&token, deactivated, S2).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(served(&response), deactivated);
    assert!(
        live.calls()
            .iter()
            .all(|(_, call)| call.model != deactivated),
        "{:?}",
        live.calls()
    );
}

#[tokio::test]
async fn a_last_resort_call_obeys_a_rate_limit_retry_after() {
    // The cooldown is set from the provider's own 429 `Retry-After`
    // (`engine::routing::health`): an instruction the gateway was given, not a guess about
    // the provider's health, so the last resort does not call through it.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let now = Instant::now();
    for provider in ["openai", "anthropic", "google"] {
        live.state.routing_v2.health.record(
            provider,
            "pool",
            CallOutcome::RateLimited {
                retry_after: Some(Duration::from_secs(60)),
            },
            now,
        );
    }
    let response = live.chat(&token, "auto", S2).await;
    assert!(response.status().is_server_error(), "{}", response.status());
    assert!(
        live.calls().is_empty(),
        "nothing was called through the cooldown: {:?}",
        live.calls()
    );
}

#[tokio::test]
async fn the_last_resort_explanation_reads_as_one_sentence() {
    // The note is stored on the usage record and rendered in the dashboard's request log,
    // where a run of spaces from source indentation is visible (LQ-039).
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    open_every_circuit(&live);
    let route = plan_for(&live, &token, "auto", S2);
    let note = route
        .notes
        .iter()
        .find(|note| note.contains("circuit is open"))
        .unwrap_or_else(|| panic!("the last-resort note: {:?}", route.notes));
    assert!(!note.contains("  "), "{note:?}");
    assert!(note.contains(&route.plan.primary.model_id), "{note:?}");
}

#[tokio::test]
async fn a_named_retired_model_is_served_as_named_and_never_chosen_for_anyone_else() {
    // A-029: a retired row stays priced and an explicit request a provider still answers
    // is served on it (`RETIRED_MODEL_IDS`, `router::passthrough_capped`) — the exclusion
    // in `Planner::eligible_with` is about what Aegis *chooses*. Pinned here because the
    // decision lives in one branch of `named_model_route` that a later tightening of
    // `servable` would silently change.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let retired = LIVE_KEY_RETIRED_MODELS
        .iter()
        .find(|id| live.state.pricing().get(id).is_some())
        .expect("a retired row is priced");
    let route = plan_for(&live, &token, retired, S2);
    assert_eq!(route.plan.primary.model_id, **retired);
    assert!(
        route.notes.iter().any(|n| n.contains("you named")),
        "{:?}",
        route.notes
    );
    // Not an exact decision, and not a plan of one model either: `exact` clears the
    // fallbacks, and LQ-002 reserves it for a passthrough hint, a policy passthrough and
    // a pin — never for a request that merely named a model. A retirement flag or a stale
    // provider listing is exactly the case most likely to 404, so legacy gives it
    // same-tier redundancy (`router::passthrough_capped`) and so does v2 (track R review
    // round 3).
    assert!(!route.exact, "{:?}", route.notes);
    assert!(
        !route.plan.fallbacks.is_empty(),
        "a named model the provider may 404 keeps its same-tier redundancy"
    );
    assert!(
        route.plan.fallbacks.iter().all(|f| f.model_id != **retired),
        "the chain never ends on the named model again: {:?}",
        route.plan.fallbacks
    );
    let tier = live.tier(retired);
    for fallback in &route.plan.fallbacks {
        assert!(
            live.tier(&fallback.model_id) >= tier,
            "{} is below {retired}",
            fallback.model_id
        );
    }
}

#[tokio::test]
async fn a_named_model_whose_provider_is_failing_is_failed_over_rather_than_refused() {
    // Track R review round 3: the passthrough branch returned `exact: true`, which clears
    // the fallbacks, so a named model whose only problem was a retirement flag, an
    // unpriced row or a provider listing that can be hours old was planned alone and a
    // provider 5xx ended the request, where legacy served it from one of two same-tier
    // alternates on another provider.
    //
    // A 404 is deliberately not failed over: a request naming a model its provider answers
    // "no such model" for still gets that answer, and the 404 is what marks the model so
    // the next such request is substituted like for like (A-029, track Q review round 3,
    // `ends_the_chain`).
    //
    // The fixture names a retired model on the operator's exemption list. Since
    // `request_checks::check_request` was merged from track X a retired spelling is
    // answered 410 before routing sees it (LQ-036), so an exempted name is what now
    // reaches the passthrough branch — which is exactly the situation the branch is for:
    // the operator has said "dispatch it anyway", and the provider decides.
    let retired = "google/gemini-2.5-pro";
    let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[retired]);
    let (token, _) = live.key("pro");
    assert!(
        crate::metering::pricing::RETIRED_MODEL_IDS.contains(&retired)
            && live.state.pricing().get(retired).is_some(),
        "the fixture needs a priced, retired row"
    );
    let provider = live
        .state
        .pricing()
        .get(retired)
        .expect("priced")
        .provider
        .clone();
    live.mock(&provider).set_behavior(MockBehavior::Fail {
        status: 503,
        message: "overloaded".into(),
    });

    let response = live.chat(&token, retired, S2).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "an alternate answers instead of the provider's outage"
    );
    let answered_by = served(&response);
    assert_ne!(answered_by, retired);
    assert!(
        live.tier(&answered_by) >= live.tier(retired),
        "{answered_by} is weaker than the model named"
    );
    // The model the caller named is still dispatched first (`live.calls()` groups by
    // provider, so it is membership that is asserted here).
    let calls = live.calls();
    assert!(
        calls.iter().any(|(_, call)| call.model == retired),
        "the named model was never tried: {calls:?}"
    );

    // The money. The alternates are `same_tier_or_better` sorted ascending by blended
    // price, so the first one tried is the *cheapest* model at the named model's tier or
    // above — tier >= named.tier does not imply price >= named price. The route keeps
    // `forced_substitution: false` (the caller's own model was dispatched first), so the
    // savings share was invoiced on a downgrade an upstream outage forced, on the same
    // response that reports `x-aegis-degraded` (track R review round 5, LQ-004, A-020).
    let savings = header_of(&response, "x-aegis-savings").expect("x-aegis-savings");
    assert!(
        is_zero_usd(savings),
        "an outage-forced alternate claims no saving: {savings}"
    );
    assert_eq!(
        header_of(&response, "x-aegis-degraded"),
        Some("true"),
        "and the response says the answer was degraded"
    );

    // Every fallback is on another provider, like the legacy set this mirrors
    // (`openai_compat::alternates_for`). Redundancy against the named model's own provider
    // failing is the case this branch carries fallbacks for, and at plan time that
    // provider has not failed yet, so nothing else filters it out (round 4).
    let route = plan_for(&live, &token, retired, S2);
    assert!(!route.plan.fallbacks.is_empty(), "{:?}", route.notes);
    for fallback in &route.plan.fallbacks {
        assert_ne!(
            fallback.provider, provider,
            "a fallback on the named model's own provider is no redundancy: {:?}",
            route.plan.fallbacks
        );
    }

    // Round 4: the transient statuses. `ends_the_chain` ended the chain on *every* 4xx on
    // a passthrough primary, and 429 and 408 are 4xx — so the two fallbacks this fix added
    // were reachable only for a 5xx, and a rate limit on a pooled key (the likeliest
    // upstream failure of all) was handed back to the caller on the default strategy while
    // legacy served it from an alternate. 401 is here for the same reason: a credential one
    // provider rejects says nothing about another provider's credential.
    for status in [429, 408, 401] {
        let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[retired]);
        let (token, _) = live.key("pro");
        live.mock(&provider).set_behavior(MockBehavior::Fail {
            status,
            message: "transient".into(),
        });
        let response = live.chat(&token, retired, S2).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{status} on the named model's provider must reach an alternate"
        );
        let answered_by = served(&response);
        assert_ne!(answered_by, retired, "{status}");
        assert!(
            live.tier(&answered_by) >= live.tier(retired),
            "{status}: {answered_by} is weaker than the model named"
        );

        // Round 5: and no fee on any of them. Asserted on the outcome itself, so the
        // arithmetic is pinned and not just the header's rounding.
        let auth = live.auth(&token);
        let mut request = NormalizedRequest::simple(retired, &format!("{S2}{QA_TAG}"));
        request.max_tokens = Some(1024);
        let outcome =
            crate::routes::openai_compat::execute(&live.state, &auth, request, RoutingHint::Auto)
                .await
                .expect("an alternate serves the request");
        assert_ne!(outcome.served_model, retired, "{status}");
        assert_eq!(
            outcome.savings.gross_savings,
            MicroCents::ZERO,
            "{status}: an outage-forced alternate claims no savings"
        );
        assert_eq!(
            outcome.savings.aegis_fee,
            MicroCents::ZERO,
            "{status}: and therefore carries no savings-share fee"
        );
        assert!(
            outcome.annotations.degraded,
            "{status}: the response reports the degradation"
        );
    }

    // The same fixture with a 404: the caller gets the provider's own answer, and nothing
    // else is called.
    let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[retired]);
    let (token, _) = live.key("pro");
    live.mock(&provider).set_behavior(MockBehavior::Fail {
        status: 404,
        message: format!("model {retired} does not exist"),
    });
    let response = live.chat(&token, retired, S2).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let calls = live.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].1.model, retired);
}

#[tokio::test]
async fn a_named_models_streamed_request_fails_over_and_claims_no_savings() {
    // Track R review round 5: every failover test the round-3/round-4 change brought went
    // through `live.chat`. `ends_the_chain` has a second call site on the streaming path
    // and the streaming degraded / forced-substitution reporting is a separate copy of the
    // logic — and the two copies have diverged before: that is exactly what the round-3
    // `x-aegis-degraded` finding was. Both wire formats, because `/v1/messages` streaming
    // is its own entry point with its own metering closure.
    let retired = "google/gemini-2.5-pro";
    for anthropic in [false, true] {
        let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[retired]);
        let (token, _) = live.key("pro");
        let provider = live
            .state
            .pricing()
            .get(retired)
            .expect("priced")
            .provider
            .clone();
        live.mock(&provider).set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });

        let response = live.stream(&token, retired, S2, anthropic).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "anthropic={anthropic}: an alternate answers instead of the outage"
        );
        // LQ-018: the header is the model the stream was opened on, not the plan's pick.
        let answered_by = served(&response);
        assert_ne!(answered_by, retired, "anthropic={anthropic}");
        assert!(
            live.tier(&answered_by) >= live.tier(retired),
            "anthropic={anthropic}: {answered_by} is weaker than the model named"
        );
        assert_eq!(
            header_of(&response, "x-aegis-degraded"),
            Some("true"),
            "anthropic={anthropic}: an outage substitution is degraded on the wire too"
        );
        let body = body_text(response).await;
        assert!(!body.is_empty(), "anthropic={anthropic}");

        // The money, read from the row the stream billed: a fallback that answered for a
        // model the caller named claims no saving and carries no fee, as on the
        // non-streaming path (`Route::claims_no_savings`).
        let rows = usage_rows(&live).await;
        let row = rows.last().expect("the stream emitted its usage row");
        assert_eq!(row.served_model, answered_by, "anthropic={anthropic}");
        assert_eq!(
            row.gross_savings_mc, 0,
            "anthropic={anthropic}: an outage-forced alternate claims no savings"
        );
        assert_eq!(
            row.aegis_fee_mc, 0,
            "anthropic={anthropic}: and therefore carries no savings-share fee"
        );

        // The same money assertion as the non-streaming path, on the fixture where the
        // alternate really is cheaper than the model the caller named: a retired Frontier
        // model on the exemption list beside the cheap Frontier alternate the chain
        // reaches (see
        // `a_cheaper_alternate_answering_for_a_named_model_claims_no_savings_and_no_fee`).
        let dear = "anthropic/claude-opus-4-1";
        let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[dear]);
        let (token, _) = live.key_with("pro", Some(&[dear, "openai/gpt-5"]), false);
        live.mock("anthropic").set_behavior(MockBehavior::Fail {
            status: 503,
            message: "overloaded".into(),
        });
        let response = live.stream(&token, dear, S2, anthropic).await;
        assert_eq!(response.status(), StatusCode::OK, "anthropic={anthropic}");
        assert_eq!(served(&response), "openai/gpt-5", "anthropic={anthropic}");
        assert_eq!(
            header_of(&response, "x-aegis-degraded"),
            Some("true"),
            "anthropic={anthropic}"
        );
        let body = body_text(response).await;
        assert!(!body.is_empty());
        let rows = usage_rows(&live).await;
        let row = rows.last().expect("the stream emitted its usage row");
        assert_eq!(
            row.gross_savings_mc, 0,
            "anthropic={anthropic}: a cheaper alternate forced by an outage claims no \
             savings on the streaming path either: {row:?}"
        );
        assert_eq!(row.aegis_fee_mc, 0, "anthropic={anthropic}: and no fee");

        // And a 404 is still the caller's own answer on the streaming path: one upstream
        // call, no alternate (`ends_the_chain`, A-029).
        let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[retired]);
        let (token, _) = live.key("pro");
        live.mock(&provider).set_behavior(MockBehavior::Fail {
            status: 404,
            message: format!("model {retired} does not exist"),
        });
        let response = live.stream(&token, retired, S2, anthropic).await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "anthropic={anthropic}"
        );
        let calls = live.calls();
        assert_eq!(calls.len(), 1, "anthropic={anthropic}: {calls:?}");
        assert_eq!(calls[0].1.model, retired, "anthropic={anthropic}");
    }
}

#[tokio::test]
async fn another_tenants_incident_does_not_substitute_this_tenants_named_model() {
    // A-018 / track R review round 1: whether a named model is honoured used to depend on
    // the process-wide `ProviderHealth`, which every organisation's errors feed. One
    // tenant's incident force-substituted another tenant's named model — claiming no
    // savings, on a dearer model — while this credential scope's own breaker said the
    // provider was fine.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for _ in 0..10 {
        live.state.health.record_failure("openai");
    }
    assert!(!live.state.health.is_available("openai"));
    let now = Instant::now();
    assert!(live
        .state
        .routing_v2
        .health
        .is_available("openai", "pool", now));

    // v2 plans freely around the named model, holding it as the quality floor
    // (`Planner::objective_for`): no forced substitution, and no "unavailable" note.
    let route = plan_for(&live, &token, "openai/gpt-4.1", C2);
    assert!(!route.forced_substitution, "{:?}", route.notes);
    assert!(!route.exact, "{:?}", route.notes);
    assert!(
        route.notes.iter().all(|n| !n.contains("unavailable")),
        "{:?}",
        route.notes
    );
}

#[tokio::test]
async fn health_is_scoped_to_the_credential_that_failed() {
    // A-018: one organisation's own key failing must not take the provider away from an
    // organisation on the deployment's pooled key.
    let live = Live::new(PriceSheet::Production20261025);
    let engine = &live.state.routing_v2;
    let now = Instant::now();
    let byok_org = Uuid::new_v4();
    for _ in 0..5 {
        engine.health.record(
            "openai",
            &format!("byok:{byok_org}"),
            CallOutcome::ProviderError,
            now,
        );
    }
    // The scope is the one `engine::reachability` keeps learned unavailability under.
    let byok = RouteContext {
        policy: None,
        reach: OrgReach {
            configured_providers: Some(HashSet::from(["openai".to_string()])),
            scope: crate::engine::reachability::credential_scope(byok_org, true),
            ..OrgReach::default()
        },
        plan_ceiling: None,
    };
    assert_eq!(byok.health_scope(), format!("byok:{byok_org}"));
    assert!(!engine
        .health
        .is_available("openai", byok.health_scope(), now));
    let pooled = RouteContext {
        policy: None,
        reach: OrgReach {
            configured_providers: Some(HashSet::from(["openai".to_string()])),
            scope: crate::engine::reachability::credential_scope(Uuid::new_v4(), false),
            ..OrgReach::default()
        },
        plan_ceiling: None,
    };
    assert_eq!(pooled.health_scope(), "pool");
    assert!(engine
        .health
        .is_available("openai", pooled.health_scope(), now));
}

/// A-051: the free-tier allowance on every inference path, both strategies.
#[tokio::test]
async fn a051_the_free_tier_allowance_holds_on_every_inference_path() {
    for strategy in [RoutingStrategy::V2, RoutingStrategy::Legacy] {
        let live = Live::new(PriceSheet::Production20261025).strategy(strategy);
        let mut config = (*live.state.config).clone();
        config.free_tier_monthly_requests = 3;
        let live = Live {
            state: AppState {
                config: Arc::new(config),
                ..live.state.clone()
            },
            ..live
        };
        let (token, org_id) = live.key("free");
        live.state
            .store
            .incr_by(
                &crate::metering::usage::org_requests_key(org_id, chrono::Utc::now()),
                3,
                None,
            )
            .await
            .unwrap();
        let chat = |stream: bool| {
            serde_json::json!({"model": "auto", "stream": stream,
                "messages": [{"role": "user", "content": "Say hi."}]})
        };
        let messages = |stream: bool| {
            serde_json::json!({"model": "auto", "stream": stream, "max_tokens": 64,
                "messages": [{"role": "user", "content": "Say hi."}]})
        };
        for (path, body, name) in [
            ("/v1/chat/completions", chat(false), "chat"),
            ("/v1/chat/completions", chat(true), "streaming chat"),
            ("/v1/messages", messages(false), "messages"),
            ("/v1/messages", messages(true), "streaming messages"),
        ] {
            let response = live.post(path, &token, body, &[]).await;
            assert_eq!(
                response.status(),
                StatusCode::PAYMENT_REQUIRED,
                "{strategy:?} {name}: a Free org past its allowance must be refused"
            );
        }
        assert!(
            live.calls().is_empty(),
            "{strategy:?}: no provider was called"
        );
    }
}

#[tokio::test]
async fn a_zero_retention_org_gets_its_prompt_exactly_as_written() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key_with("pro", Some(LIVE_KEY_MODELS), true);
    let messages = serde_json::json!([
        {"role": "user", "content": "run the tests"},
        {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
            "function": {"name": "sh", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "\u{1b}[32mok\u{1b}[0m   {\"a\":  1}"},
        {"role": "user", "content": "and now?"}
    ]);
    let original: Vec<Message> = serde_json::from_value(messages.clone()).unwrap();
    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "auto", "messages": messages,
                "tools": [{"type": "function", "function": {"name": "sh", "parameters": {"type": "object"}}}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let calls = live.calls();
    assert_eq!(calls[0].1.messages, original, "not even lossless rewriting");
}

#[tokio::test]
async fn lossless_compression_cleans_tool_output_and_is_recorded() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let messages = serde_json::json!([
        {"role": "user", "content": "run the tests"},
        {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
            "function": {"name": "sh", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1",
            "content": format!("{}\u{1b}[32mtests passed\u{1b}[0m", "\u{1b}[2K\rprogress 10%\r\u{1b}[2K\rprogress 90%\r".repeat(40))},
        {"role": "user", "content": "and now?"}
    ]);
    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({"model": "auto", "messages": messages,
                "tools": [{"type": "function", "function": {"name": "sh", "parameters": {"type": "object"}}}]}),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let calls = live.calls();
    let tool = calls[0]
        .1
        .messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("tool message");
    let text = match &tool.content {
        Some(Content::Text(text)) => text.clone(),
        other => panic!("{other:?}"),
    };
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains("tests passed"), "{text}");
}

#[test]
fn the_header_explanation_is_ascii_without_gaps() {
    let line = "routing v2 (v2), balanced objective: task math, difficulty 0.65 ± 0.15; \
                predicted acceptance 0.955 ≥ bar 0.945 — chose x";
    let safe = crate::routes::openai_compat::header_safe(line);
    assert!(safe.is_ascii());
    assert!(!safe.contains("  "), "{safe}");
    assert!(safe.contains("0.65 +/- 0.15"));
    assert!(safe.contains(">= bar"));
    assert!(axum::http::HeaderValue::from_str(&safe).is_ok());
}

#[test]
fn failure_classes_name_the_status_never_the_message() {
    let error = AegisError::Provider {
        provider: "openai".into(),
        status: 503,
        message: "secret prompt echoed here".into(),
    };
    assert_eq!(failure_class(&error), "provider error 503");
    assert_eq!(failure_class(&AegisError::ProviderTimeout(30)), "timeout");
    assert_eq!(
        call_outcome(&AegisError::Provider {
            provider: "openai".into(),
            status: 401,
            message: String::new()
        }),
        CallOutcome::ClientError,
        "a credential's 4xx never moves the breaker (LQ-003)"
    );
    let _ = HeaderMap::new();
}

/// The planner's choice and expected cost for `request` in `mode`, with and without
/// [`Planner::objective_for`]'s named-model quality floor. Everything else — eligibility,
/// feedback, the registry, the difficulty model — is what `plan_with_health` uses.
fn plan_with_and_without_the_named_floor(
    live: &Live,
    auth: &AuthContext,
    request: &NormalizedRequest,
    mode: Mode,
    floor: bool,
) -> Option<(String, i64)> {
    let ctx = RouteContext {
        policy: None,
        reach: OrgReach {
            configured_providers: Some(
                ["openai", "anthropic", "google"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            ),
            ..OrgReach::default()
        },
        plan_ceiling: None,
    };
    let pricing = live.state.pricing();
    let planner = Planner {
        state: &live.state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        headroom_mc: None,
        affinity: None,
    };
    let engine = &live.state.routing_v2;
    let inputs = RoutingInputs {
        allowed_models: auth.allowed_models.clone(),
        ..Default::default()
    };
    let now = Instant::now();
    let eligible = |m: &ModelPricing| planner.eligible(m, None, &inputs, now);
    let scope = auth.org_id.to_string();
    let feedback = engine.feedback.for_scope(&scope);
    let objective = if floor {
        planner.objective_for(request, mode)
    } else {
        Objective::preset(mode)
    };
    let plan = routing::plan(&PlanInput {
        request,
        objective,
        pricing: &pricing,
        registry: &engine.registry,
        difficulty_model: engine.difficulty_model,
        eligible: &eligible,
        feedback: Some(&feedback),
        critical_hint: false,
        affinity: None,
        difficulty_hint: None,
    })
    .ok()?;
    Some((plan.primary.model_id.clone(), plan.primary.expected_cost_mc))
}

#[tokio::test]
async fn the_named_model_quality_floor_is_measured_on_the_live_logs_named_requests() {
    // Track R review round 2: the named-model quality floor lives in
    // `Planner::objective_for`, which the routing eval cannot reach (its harness drives
    // `engine::routing` directly and never enters this module), so the behaviour the
    // founder is asked to sign off had no cost measurement behind it. This replays the
    // live log's *planned* named-model requests
    // (docs/qa/2026-10-25-live/02-request-log.jsonl) with and without the
    // epsilon/max_ability_drop override and pins what the floor costs.
    //
    // Measured 2026-10-27 on the production 2026-10-25 sheet: 14 of the log's 276 requests
    // name a model *and* are planned — every other named request carries
    // `hint: passthrough`, an exact directive the floor never touches. 8 of those 14
    // change model, and the planner's expected cost over them is 13,582 against 10,854
    // micro-cents: +195 micro-cents per named request, +9.9 per request across the whole
    // log. The README's assumption that "a cheap equal still wins a trivial prompt" does
    // not hold for a named *frontier* model on a trivial prompt (`openai/gpt-5` on S2
    // stays on gpt-5 at 453 rather than `google/gemini-3.8-flash` at 140); that is the
    // floor working as specified (LQ-004, CLAUDE.md rule 4), and it is what the founder is
    // signing off.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let auth = live.auth(&token);
    // (requests in the live log, named model, prompt, max_tokens) — the prompts are the QA
    // batch's own (`docs/qa/2026-10-25-live/tools`): P2-named simple/complex, the named
    // streams, and the two Anthropic-native named requests.
    let cases: Vec<(u32, &str, &str, u32)> = vec![
        (1, "openai/gpt-5", S2, 512),
        (1, "anthropic/claude-opus-4-5", S2, 512),
        (1, "google/gemini-pro-latest", S2, 512),
        (1, "openai/gpt-5", C1, 4096),
        (1, "anthropic/claude-opus-4-5", C1, 4096),
        (1, "google/gemini-pro-latest", C1, 4096),
        (
            3,
            "anthropic/claude-haiku-5-5",
            "Count from 1 to 5, separated by commas.",
            300,
        ),
        (
            3,
            "openai/gpt-4o-mini",
            "Count from 1 to 5, separated by commas.",
            300,
        ),
        (1, "anthropic/claude-haiku-5-5", S1, 512),
        (
            1,
            "anthropic/claude-sonnet-4-6",
            "What's the weather in Oslo?",
            1024,
        ),
    ];
    let mut requests = 0u32;
    let mut changed = 0u32;
    let mut with_floor_mc = 0i64;
    let mut without_floor_mc = 0i64;
    for (count, model, prompt, max_tokens) in cases {
        let mut request = NormalizedRequest::simple(model, &format!("{prompt}{QA_TAG}"));
        request.max_tokens = Some(max_tokens);
        let with_floor =
            plan_with_and_without_the_named_floor(&live, &auth, &request, Mode::Balanced, true)
                .unwrap_or_else(|| panic!("{model} plans with the floor"));
        let without =
            plan_with_and_without_the_named_floor(&live, &auth, &request, Mode::Balanced, false)
                .unwrap_or_else(|| panic!("{model} plans without the floor"));
        assert!(
            with_floor.1 >= without.1,
            "the floor never makes a named request cheaper: {model} {with_floor:?} {without:?}"
        );
        requests += count;
        with_floor_mc += with_floor.1 * i64::from(count);
        without_floor_mc += without.1 * i64::from(count);
        if with_floor.0 != without.0 {
            changed += count;
        }
    }
    assert_eq!(
        requests, 14,
        "the planned named-model slice of the live log"
    );
    assert_eq!(
        changed, 8,
        "named requests the floor moves to another model"
    );
    assert_eq!((with_floor_mc, without_floor_mc), (13_582, 10_854));
}

// ---------------------------------------------------------------------------
// Cache v2 in the request path (stage 2)
//
// The live QA's cache defects, pinned through the real router: an answer to "what is
// today's date?" served from L1 on the second ask (LQ-032), a Sonnet request answered by
// Gemini's reply (LQ-019), no way to skip the cache for one request (LQ-022), and a $0
// saving reported on every virtual-model hit (A-038).
// ---------------------------------------------------------------------------

/// A stable, cacheable question: no "now", nothing personal, nothing creative.
/// A high-stakes request (`TaskProfile::critical` = `HighStakes("production-incident")`),
/// for the budget-steering parity test: neither strategy may downgrade it.
const INCIDENT: &str = "Production incident: our payment service is dropping 3% of Stripe \
     webhooks under load. Here is the handler, the Postgres advisory-lock code and the Kafka \
     consumer config. Diagnose the race, prove the fix is correct under concurrent retries, \
     and give the migration plan.";

const STABLE: &str = "What does HTTP status 409 mean? Answer in one sentence.";

impl Live {
    /// As [`Live::chat`], with extra request headers.
    async fn chat_with(
        &self,
        token: &str,
        model: &str,
        prompt: &str,
        extra: &[(&str, &str)],
    ) -> Response {
        self.post(
            "/v1/chat/completions",
            token,
            serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": format!("{prompt}{QA_TAG}")}],
                "max_tokens": 4096,
            }),
            extra,
        )
        .await
    }

    /// As [`Live::chat`], streamed, on either wire format: `/v1/chat/completions` with
    /// OpenAI SSE, or `/v1/messages` with Anthropic's event sequence.
    async fn stream(&self, token: &str, model: &str, prompt: &str, anthropic: bool) -> Response {
        let path = if anthropic {
            "/v1/messages"
        } else {
            "/v1/chat/completions"
        };
        self.post(
            path,
            token,
            serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": format!("{prompt}{QA_TAG}")}],
                "max_tokens": 4096,
                "stream": true,
            }),
            &[],
        )
        .await
    }

    /// Every embedding is the same vector, so similarity is always 1.0 and what decides a
    /// semantic match is exactly what cache v2 claims decides it: the context namespace,
    /// the salient-token guard and admission.
    fn with_constant_embedder(mut self) -> Live {
        self.state.embedder = Arc::new(crate::cache::embed::ConstantEmbedder(vec![1.0, 0.0, 0.0]));
        self
    }

    fn cache_calls(&self) -> usize {
        self.calls().len()
    }

    /// A second key in an organisation that already has one — a restricted project key
    /// beside an unrestricted one, which is how two callers in one tenant end up planned
    /// onto very different models for the same question.
    fn key_in_org(&self, org_id: Uuid, plan: &str, allowed: &[&str]) -> String {
        let generated = crate::crypto::generate_api_key();
        let context = crate::db::repo::KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id,
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 10_000,
            monthly_budget_mc: None,
            allowed_models: Some(serde_json::json!(allowed)),
            plan: plan.to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: "test".into(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        };
        self.state
            .key_cache
            .put(&crate::crypto::hash_token(&generated.plaintext), context);
        generated.plaintext
    }
}

fn cache_header(response: &Response) -> Option<&str> {
    header_of(response, "x-aegis-cache")
}

#[tokio::test]
async fn an_exact_repeat_is_served_from_cache_and_priced_on_the_virtual_baseline() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    let first = live.chat(&token, "auto", STABLE).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(cache_header(&first), Some("miss"));
    assert_eq!(live.cache_calls(), 1);

    let second = live.chat(&token, "auto", STABLE).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(cache_header(&second), Some("exact"));
    assert_eq!(live.cache_calls(), 1, "the repeat called no provider");

    // A-038: the baseline of a hit on a virtual name used to be `baseline_of("auto")`,
    // which is $0, so the cache — one of the three savings pillars — reported nothing on
    // the traffic it serves most of.
    let savings = header_of(&second, "x-aegis-savings").expect("x-aegis-savings");
    assert!(
        !is_zero_usd(savings),
        "a cache hit on a virtual model must still report its saving: {savings}"
    );
}

#[tokio::test]
async fn a_cache_hit_charges_the_savings_share_fee_on_its_measured_saving() {
    // The billing policy A-038 implies, pinned as a decision rather than left as a
    // consequence of reusing `SavingsBreakdown::compute` (track R review round 3).
    //
    // WHY a cache hit is invoiced: its actual cost is a measured $0 — no provider call
    // happened — against the same priced baseline a miss would have carried, so there is
    // nothing approximate to over-bill. (D-024 later brought compression into the fee as
    // well, pricing it on the tokens the requested model would have been sent; A-020's old
    // estimate-exclusion no longer holds.) See the ASSUMPTION in
    // docs/evals/results/2026-10-27-r-stage2/README.md and docs/decisions.md D-024.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro"); // savings_share_bp = 2_000 (20%)
    let auth = live.auth(&token);
    let bp = auth.savings_share_bp;
    assert_eq!(bp, 2_000, "the Pro share this test's arithmetic assumes");

    let request = || {
        let mut request = NormalizedRequest::simple("auto", &format!("{STABLE}{QA_TAG}"));
        request.max_tokens = Some(4096);
        request
    };

    let miss =
        crate::routes::openai_compat::execute(&live.state, &auth, request(), RoutingHint::Auto)
            .await
            .expect("the first request is served by a provider");
    assert_eq!(miss.cache, crate::types::CacheOutcome::Miss);

    let hit =
        crate::routes::openai_compat::execute(&live.state, &auth, request(), RoutingHint::Auto)
            .await
            .expect("the repeat is served from the cache");
    assert_eq!(hit.cache, crate::types::CacheOutcome::Exact);
    assert_eq!(live.calls().len(), 1, "the repeat called no provider");

    // The whole baseline is the saving, because the actual cost really is zero.
    assert_eq!(hit.savings.actual_cost, MicroCents::ZERO);
    assert!(
        hit.savings.gross_savings > MicroCents::ZERO,
        "A-038: a virtual-name hit reports its real saving"
    );
    assert_eq!(hit.savings.gross_savings, hit.savings.baseline_cost);

    // And the fee is exactly the org's share of it — the decision this test exists to
    // pin. If someone later decides a cache hit should be free of the share, this is the
    // assertion that must change, deliberately.
    assert_eq!(
        hit.savings.aegis_fee,
        hit.savings.gross_savings.mul_basis_points(bp),
        "a cache hit's measured saving carries the savings-share fee"
    );
    assert!(hit.savings.aegis_fee > MicroCents::ZERO);
    assert_eq!(
        hit.savings.aegis_fee + hit.savings.customer_net,
        hit.savings.gross_savings
    );

    // The same figure is what the customer is invoiced from: the usage record, not just
    // the header.
    let event = hit.usage_event(&auth, 200, "test");
    assert_eq!(event.aegis_fee_mc, hit.savings.aegis_fee.as_i64());
    assert!(event.aegis_fee_mc > 0);
}

#[tokio::test]
async fn a_cache_hit_on_a_substituted_plan_still_reports_the_degradation() {
    // Track R review round 3: a cache hit built `RoutingAnnotations::default()`, so
    // `x-aegis-degraded` was dropped on a replay. The substitution is a property of the
    // request — the caller named a model their credentials cannot reach — not of where
    // the answer came from, so a client that gates on the header must not see the same
    // request as undegraded merely because it was answered twice (LQ-004 reports the
    // substitution; this is the header, not the fee).
    //
    // The entry has to be stored *before* the outage, because admission deliberately
    // refuses a degraded answer (A-011) — so the shape of this fixture is the shape of
    // the only way the bug is reachable: a healthy request stores the answer, the named
    // model's provider then goes down, and the repeat is both substituted and replayed.
    let named = "anthropic/claude-opus-4-5";
    for stream in [false, true] {
        let live = Live::new(PriceSheet::Production20261025);
        let (token, _) = live.key_with("pro", Some(&[named, "google/gemini-3.8-flash"]), false);

        let miss = live.chat(&token, named, C1).await;
        assert_eq!(cache_header(&miss), Some("miss"));
        assert_eq!(header_of(&miss, "x-aegis-degraded"), None, "healthy first");

        let now = Instant::now();
        for _ in 0..5 {
            live.state.routing_v2.health.record(
                "anthropic",
                "pool",
                CallOutcome::ProviderError,
                now,
            );
        }
        let route = plan_for(&live, &token, named, C1);
        assert!(
            route.plan.degraded && route.forced_substitution,
            "the fixture must actually substitute: {:?}",
            route.notes
        );

        let hit = if stream {
            live.stream(&token, named, C1, false).await
        } else {
            live.chat(&token, named, C1).await
        };
        assert_eq!(hit.status(), StatusCode::OK);
        assert_eq!(cache_header(&hit), Some("exact"), "stream={stream}");
        assert_eq!(
            header_of(&hit, "x-aegis-degraded"),
            Some("true"),
            "a replay of a substituted plan still reports it (stream={stream})"
        );
        assert_eq!(live.calls().len(), 1, "the repeat called no provider");
    }
}

#[tokio::test]
async fn a_question_about_today_always_reaches_the_provider() {
    // LQ-032: the live QA asked this twice and got the first answer back from L1.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let prompt = "What is today's date? Answer in ISO format.";

    for _ in 0..2 {
        let response = live.chat(&token, "auto", prompt).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(cache_header(&response), Some("skipped"));
    }
    assert_eq!(
        live.cache_calls(),
        2,
        "a question about now is never cached"
    );

    // And the refusal is visible to an operator, with its reason.
    let metrics = live.state.metrics.render();
    assert!(
        metrics.contains(r#"aegis_cache_v2_lookups_total{result="skip_time_sensitive"} 2"#),
        "{metrics}"
    );

    // The live log's other question about now (requests 199-200, the weather tool call).
    for _ in 0..2 {
        let response = live
            .chat(&token, "auto", "What's the weather in Paris right now?")
            .await;
        assert_eq!(cache_header(&response), Some("skipped"));
    }
    assert_eq!(live.cache_calls(), 4);
}

#[tokio::test]
async fn an_economy_answer_never_serves_a_caller_who_asked_for_quality() {
    // LQ-019/A-009: the key holds the model the caller *asked* for, so an answer economy
    // routing produced on a cheap model was replayed to a later caller who had asked for
    // no downgrade. Same request, same key, different routing mode.
    let live = Live::new(PriceSheet::Production20261025);
    let (full, org_id) = live.key("pro");
    // A restricted project key in the same organisation: it can only reach the cheap
    // models, so the three-boxes puzzle (C7) is answered on a mini model for it and on a
    // frontier model for the unrestricted key. Same organisation, same question, same
    // virtual model name — so the same exact key.
    let restricted = live.key_in_org(org_id, "pro", &["openai/gpt-4o-mini"]);

    let cheap = live.chat(&restricted, "auto", C7).await;
    assert_eq!(cache_header(&cheap), Some("miss"));
    assert_eq!(served(&cheap), "openai/gpt-4o-mini");

    let strong = live.chat(&full, "auto", C7).await;
    assert_eq!(
        cache_header(&strong),
        Some("miss"),
        "a frontier-planned request must not be served by the mini model's answer"
    );
    assert!(
        live.tier(&served(&strong)) >= ModelTier::Premium,
        "{}",
        served(&strong)
    );
    assert_eq!(live.cache_calls(), 2);

    // The other direction is free: a stronger answer may serve a cheaper request.
    let cheap_again = live.chat(&restricted, "auto", C7).await;
    assert_eq!(cache_header(&cheap_again), Some("exact"));
    assert_eq!(live.cache_calls(), 2);
}

#[tokio::test]
async fn lq019_a_passthrough_request_is_never_answered_from_another_models_entry() {
    // LQ-019, exactly as the live QA saw it: stored rows show `anthropic/claude-sonnet-4-5`
    // requests served from cache by `google/gemini-pro-latest`'s answer. The requested
    // model is part of the key, so the entry under that key was written by an earlier
    // *planned* request for the same model that routing moved elsewhere. A passthrough
    // request is an exact decision (LQ-002) and may only be served by its own model.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    // `google/gemini-pro-latest` is the live log's own case: routing v2 plans this trivial
    // prompt onto an equal it can reach more cheaply, so the entry under the named model's
    // key was written by another model — the trap LQ-019 fell into.
    let named = "google/gemini-pro-latest";

    let planned = live.chat(&token, named, STABLE).await;
    assert_eq!(planned.status(), StatusCode::OK);
    let answered_by = served(&planned);
    assert_ne!(
        answered_by, named,
        "the trivial prompt is routed off the named model, which is what sets the trap"
    );

    let passthrough = live
        .chat_with(
            &token,
            named,
            STABLE,
            &[("x-aegis-routing-hint", "passthrough")],
        )
        .await;
    assert_eq!(
        cache_header(&passthrough),
        Some("miss"),
        "an exact decision must not be served by {answered_by}'s answer"
    );
    assert_eq!(served(&passthrough), named);
    assert_eq!(live.cache_calls(), 2);

    // Its own answer does serve the next passthrough request.
    let again = live
        .chat_with(
            &token,
            named,
            STABLE,
            &[("x-aegis-routing-hint", "passthrough")],
        )
        .await;
    assert_eq!(cache_header(&again), Some("exact"));
    assert_eq!(served(&again), named);
    assert_eq!(live.cache_calls(), 2);

    // The no-hint branch, which this test could not see before: round 3 made the
    // named-model passthrough `exact: false` so its chain could fail over, and
    // `Serving.exact` was `route.exact` — so a request that named a model by its own id
    // fell through to `admission::serves` and could be replayed from *another* model's
    // entry, the LQ-019 shape above, while the route's own note says "<model> is the model
    // you named; it is served by it unchanged". Cache replay identity is now its own
    // question (`Route::serve_only_primary`), and the failover switch stays `exact`
    // (track R review round 5).
    let exempted = "google/gemini-2.5-pro";
    let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[exempted]);
    let (token, _) = live.key("pro");
    let route = plan_for(&live, &token, exempted, STABLE);
    assert_eq!(route.plan.primary.model_id, exempted, "{:?}", route.notes);
    assert!(
        !route.exact,
        "the chain may still fail over: {:?}",
        route.notes
    );
    assert!(
        route.serve_only_primary(),
        "but only the named model's own answers may replay for it: {:?}",
        route.notes
    );
    // A planned route is the opposite case: it may be served from any model admission
    // accepts for it, which is the whole point of cache v2 (A-009).
    let planned = plan_for(&live, &token, "auto", STABLE);
    assert!(!planned.serve_only_primary(), "{:?}", planned.notes);
}

#[tokio::test]
async fn a_refusal_is_never_stored() {
    // A-011: the legacy cache stored any 200, refusals included, and then served them for
    // a day.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    for mock in ["openai", "anthropic", "google"] {
        live.mock(mock).set_behavior(MockBehavior::Refuse {
            message: "I'm sorry, but I can't help with that.".into(),
        });
    }

    for _ in 0..2 {
        let response = live.chat(&token, "auto", STABLE).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_ne!(cache_header(&response), Some("exact"));
    }
    assert!(
        live.cache_calls() >= 2,
        "a refusal must never be served from the cache"
    );
}

/// A store that answers every read but refuses the cache epoch key, to stand in for a
/// Redis blip or an eviction of a key written with no TTL under `allkeys-lru`.
struct EpochUnreadableStore {
    inner: crate::store::MemoryStore,
}

#[async_trait::async_trait]
impl crate::store::KvStore for EpochUnreadableStore {
    async fn get(&self, key: &str) -> crate::error::Result<Option<String>> {
        if key.starts_with("aegis:cache-v2-epoch:") {
            return Err(crate::error::AegisError::Store("redis is away".into()));
        }
        self.inner.get(key).await
    }
    async fn set_ex(
        &self,
        key: &str,
        value: &str,
        ttl: std::time::Duration,
    ) -> crate::error::Result<()> {
        self.inner.set_ex(key, value, ttl).await
    }
    async fn del(&self, key: &str) -> crate::error::Result<bool> {
        self.inner.del(key).await
    }
    async fn del_prefix(&self, prefix: &str) -> crate::error::Result<u64> {
        self.inner.del_prefix(prefix).await
    }
    async fn incr_by(
        &self,
        key: &str,
        by: i64,
        ttl: Option<std::time::Duration>,
    ) -> crate::error::Result<i64> {
        self.inner.incr_by(key, by, ttl).await
    }
    async fn rate_limit(
        &self,
        key: &str,
        limit: u32,
        window: std::time::Duration,
    ) -> crate::error::Result<crate::store::RateLimitOutcome> {
        self.inner.rate_limit(key, limit, window).await
    }
    async fn stream_append(
        &self,
        stream: &str,
        payload: &str,
        max_len: usize,
    ) -> crate::error::Result<String> {
        self.inner.stream_append(stream, payload, max_len).await
    }
    async fn stream_read(
        &self,
        stream: &str,
        after: &str,
        count: usize,
    ) -> crate::error::Result<Vec<crate::store::StreamEntry>> {
        self.inner.stream_read(stream, after, count).await
    }
    async fn ping(&self) -> crate::error::Result<()> {
        self.inner.ping().await
    }
    fn backend_name(&self) -> &'static str {
        "memory"
    }
}

#[tokio::test]
async fn an_unreadable_cache_epoch_skips_the_cache_rather_than_reading_the_old_namespace() {
    // Track R review round 3 (both lenses), CLAUDE.md rule 4. `read_epoch` used to answer
    // 0 on a store error, which is not "no epoch" but *the pre-purge namespace*: after a
    // purge that bumped the epoch and failed to delete the durable rows (a 207 with
    // `failed_tiers`), a later Redis blip or an eviction of the no-TTL epoch key put every
    // key back where the purged content still lives. An unreadable epoch now switches the
    // cache off for that request: the key being computed is known to be wrong, and one
    // provider call is the cheaper mistake.
    let live = Live::new(PriceSheet::Production20261025);
    let live = Live {
        state: AppState {
            store: Arc::new(EpochUnreadableStore {
                inner: crate::store::MemoryStore::new(),
            }),
            ..live.state.clone()
        },
        ..live
    };
    let (token, _) = live.key("pro");

    for attempt in 1..=2 {
        let response = live.chat(&token, "auto", STABLE).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            cache_header(&response),
            Some("skipped"),
            "attempt {attempt}: neither read nor written under a guessed epoch"
        );
    }
    assert_eq!(
        live.calls().len(),
        2,
        "the repeat really did reach a provider"
    );
}

#[tokio::test]
async fn no_cache_skips_the_lookup_but_still_stores_while_no_store_does_neither() {
    // LQ-022: the live QA had no way to ask one request for a fresh answer.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    live.chat(&token, "auto", STABLE).await;
    assert_eq!(live.cache_calls(), 1);

    let fresh = live
        .chat_with(&token, "auto", STABLE, &[("cache-control", "no-cache")])
        .await;
    assert_eq!(cache_header(&fresh), Some("miss"), "the lookup was skipped");
    assert_eq!(live.cache_calls(), 2);

    // ... and it stored, so the next ordinary request is a hit again.
    let after = live.chat(&token, "auto", STABLE).await;
    assert_eq!(cache_header(&after), Some("exact"));
    assert_eq!(live.cache_calls(), 2);

    for header in [("cache-control", "no-store"), ("x-aegis-cache", "bypass")] {
        let bypassed = live.chat_with(&token, "auto", STABLE, &[header]).await;
        assert_eq!(
            cache_header(&bypassed),
            Some("bypass"),
            "{header:?} is reported back"
        );
    }
    assert_eq!(live.cache_calls(), 4, "neither bypass read the cache");
}

#[tokio::test]
async fn cache_control_is_honoured_on_the_kill_switch_too() {
    // Track R review round 4: `CacheControl` was parsed by both handlers and then honoured
    // on the v2 arm only, so on `AEGIS_ROUTING_STRATEGY=legacy` — the kill switch an
    // operator reaches for during an incident — a caller who sent `no-store` was still
    // served from cache and still had their answer stored, with `x-aegis-cache` reporting
    // `exact`. The header is the caller's instruction about their own data; which pipeline
    // an operator has selected is none of their business.
    for strategy in [RoutingStrategy::Legacy, RoutingStrategy::V2] {
        let live = Live::new(PriceSheet::Production20261025).strategy(strategy);
        let (token, _) = live.key("pro");

        live.chat(&token, "auto", STABLE).await;
        assert_eq!(live.cache_calls(), 1, "{strategy:?}");
        let hit = live.chat(&token, "auto", STABLE).await;
        assert_eq!(cache_header(&hit), Some("exact"), "{strategy:?}");
        assert_eq!(live.cache_calls(), 1, "{strategy:?}");

        // `no-store` on a question already in the cache: not served from it.
        let bypassed = live
            .chat_with(&token, "auto", STABLE, &[("cache-control", "no-store")])
            .await;
        assert_eq!(cache_header(&bypassed), Some("bypass"), "{strategy:?}");
        assert_eq!(live.cache_calls(), 2, "{strategy:?}: the cache was read");

        // ... and not written to it: a question whose only answer so far was bypassed is
        // still a miss when it is asked ordinarily.
        let other = "What does HTTP status 412 mean? Answer in one sentence.";
        let stored_nowhere = live
            .chat_with(&token, "auto", other, &[("x-aegis-cache", "bypass")])
            .await;
        assert_eq!(
            cache_header(&stored_nowhere),
            Some("bypass"),
            "{strategy:?}"
        );
        let again = live.chat(&token, "auto", other).await;
        assert_eq!(
            cache_header(&again),
            Some("miss"),
            "{strategy:?}: a bypassed answer must not have been stored"
        );
        assert_eq!(live.cache_calls(), 4, "{strategy:?}");
    }
}

#[tokio::test]
async fn a_bypassed_answer_is_not_stored_either() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    let first = live
        .chat_with(&token, "auto", STABLE, &[("x-aegis-cache", "bypass")])
        .await;
    assert_eq!(cache_header(&first), Some("bypass"));
    let second = live.chat(&token, "auto", STABLE).await;
    assert_eq!(
        cache_header(&second),
        Some("miss"),
        "a bypassed answer must not have been stored"
    );
    assert_eq!(live.cache_calls(), 2);
}

/// One request carrying `text` and one inline image.
fn image_body(model: &str, text: &str, image: &str) -> serde_json::Value {
    serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": text},
            {"type": "image_url", "image_url": {"url": image}},
        ]}],
        "max_tokens": 4096,
    })
}

#[tokio::test]
async fn two_different_images_with_the_same_question_never_share_an_entry() {
    // A-005: the legacy fingerprint hashed text parts only, so two users asking "what
    // does this show?" about different screenshots shared one entry.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let question = "What does this diagram show? One sentence.";

    let first = live
        .post(
            "/v1/chat/completions",
            &token,
            image_body("auto", question, "data:image/png;base64,AAAA"),
            &[],
        )
        .await;
    assert_eq!(first.status(), StatusCode::OK);

    let other_image = live
        .post(
            "/v1/chat/completions",
            &token,
            image_body("auto", question, "data:image/png;base64,BBBB"),
            &[],
        )
        .await;
    assert_eq!(cache_header(&other_image), Some("miss"));
    assert_eq!(
        live.cache_calls(),
        2,
        "a different image is a different request"
    );

    let repeat = live
        .post(
            "/v1/chat/completions",
            &token,
            image_body("auto", question, "data:image/png;base64,AAAA"),
            &[],
        )
        .await;
    assert_eq!(cache_header(&repeat), Some("exact"));
}

#[tokio::test]
async fn a_tool_result_is_part_of_the_key() {
    // A-005: Anthropic `tool_result` blocks never reached the legacy fingerprint, so two
    // requests differing only in what a tool returned shared one answer.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let body = |failure: &str| {
        serde_json::json!({
            "model": "auto",
            "messages": [
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": failure}
                ]},
                {"role": "user", "content": "Which test failed? Name it."},
            ],
            "max_tokens": 4096,
        })
    };

    live.post("/v1/chat/completions", &token, body("test_a FAILED"), &[])
        .await;
    let other = live
        .post("/v1/chat/completions", &token, body("test_b FAILED"), &[])
        .await;
    assert_eq!(cache_header(&other), Some("miss"));
    assert_eq!(live.cache_calls(), 2);
}

#[tokio::test]
async fn a_personal_answer_is_never_served_to_another_user_or_another_organisation() {
    // Engineering rule 2. A personal request is scoped to the asker; the entry is keyed by
    // the organisation *and* by the key's assignee.
    let live = Live::new(PriceSheet::Production20261025);
    let (alice, _) = live.key("pro");
    let (bob, _) = live.key("pro");
    let (other_org, _) = live.key("pro");
    let personal = "Why is my invoice higher than last month?";

    // Each key needs an assignee, or a personal request is not cached at all.
    for (token, user) in [(&alice, 1u128), (&bob, 2), (&other_org, 3)] {
        let hash = crate::crypto::hash_token(token);
        let mut context = live.state.key_cache.get(&hash).expect("seeded key");
        context.assigned_to_user_id = Some(Uuid::from_u128(user));
        live.state.key_cache.put(&hash, context);
    }

    let first = live.chat(&alice, "auto", personal).await;
    assert_eq!(first.status(), StatusCode::OK);
    let repeat = live.chat(&alice, "auto", personal).await;
    assert_eq!(
        cache_header(&repeat),
        Some("exact"),
        "the asker's own repeat"
    );

    for (token, who) in [(&bob, "another user"), (&other_org, "another organisation")] {
        let response = live.chat(token, "auto", personal).await;
        assert_eq!(
            cache_header(&response),
            Some("miss"),
            "{who} must never read it"
        );
    }
    assert_eq!(live.cache_calls(), 3);
}

#[tokio::test]
async fn a_semantic_hit_needs_the_same_context_and_the_same_salient_tokens() {
    let live = Live::new(PriceSheet::Production20261025).with_constant_embedder();
    let (token, _) = live.key("pro");

    // Stored by one wording...
    live.chat(&token, "auto", "How do I reset my password?")
        .await;
    assert_eq!(live.cache_calls(), 1);

    // ... and served to another, inside the same context, past the guard.
    let reworded = live
        .chat(&token, "auto", "How can I reset my password?")
        .await;
    assert_eq!(cache_header(&reworded), Some("semantic"));
    assert_eq!(live.cache_calls(), 1);

    // A different number is a different question, however similar the vectors are.
    live.chat(&token, "auto", "What is 15% of 200?").await;
    let other_number = live.chat(&token, "auto", "What is 15% of 300?").await;
    assert_eq!(
        cache_header(&other_number),
        Some("miss"),
        "the guard refuses a numeric mismatch (A-010)"
    );

    // And a different context is a different namespace. The same pair of questions, asked
    // under one system prompt and then under another: only the context changes, so a hit
    // in the first pair and a miss in the second can be nothing else.
    async fn in_context(live: &Live, token: &str, system: &str, question: &str) -> Response {
        live.post(
            "/v1/chat/completions",
            token,
            serde_json::json!({
                "model": "auto",
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": format!("{question}{QA_TAG}")},
                ],
                "max_tokens": 4096,
            }),
            &[],
        )
        .await
    }
    let concierge = "You are a hotel concierge. Answer in one sentence.";
    let teller = "You are a bank teller. Answer in one sentence.";

    let stored = in_context(&live, &token, concierge, "How do I cancel my booking?").await;
    assert_eq!(cache_header(&stored), Some("miss"));
    let same_context = in_context(&live, &token, concierge, "How can I cancel my booking?").await;
    assert_eq!(
        cache_header(&same_context),
        Some("semantic"),
        "a paraphrase inside the same context"
    );
    let other_context = in_context(&live, &token, teller, "How can I cancel my booking?").await;
    assert_eq!(
        cache_header(&other_context),
        Some("miss"),
        "a semantic match never crosses contexts"
    );
    assert_eq!(served(&same_context), served(&other_context));
}

#[tokio::test]
async fn redaction_precedes_the_key_so_two_secrets_share_one_entry() {
    // LQ-023/LQ-024: redaction runs before any cache tier sees the request. Two requests
    // differing only in the email they carry redact to the same text, so they are the
    // same request as far as the cache is concerned — and neither secret is ever part of
    // a key.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, org_id) = live.key("pro");
    live.state
        .store
        .set_ex(
            &format!("aegis:policy:{org_id}"),
            r#"[{"when": {}, "then": {"redact_pii": true}}]"#,
            Duration::from_secs(300),
        )
        .await
        .unwrap();

    let first = live
        .chat(
            &token,
            "auto",
            "Confirm receipt for priya@fernwood.example.",
        )
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    let second = live
        .chat(
            &token,
            "auto",
            "Confirm receipt for arjun@fernwood.example.",
        )
        .await;
    assert_eq!(cache_header(&second), Some("exact"));
    assert_eq!(live.cache_calls(), 1);
    for (_, call) in live.calls() {
        assert!(
            !call.sent_text.contains("@fernwood.example"),
            "sent: {}",
            call.sent_text
        );
    }
}

#[tokio::test]
async fn purging_an_organisations_cache_makes_every_stored_answer_unreachable() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, org_id) = live.key("pro");

    live.chat(&token, "auto", STABLE).await;
    let hit = live.chat(&token, "auto", STABLE).await;
    assert_eq!(cache_header(&hit), Some("exact"));

    let purged = crate::cache::v2::engine::purge_org(&live.state, org_id).await;
    assert_eq!(purged.epoch, 1, "the epoch moved");
    // A purge reports what it actually managed to do: the handler answers 200 only when
    // this is empty, 500 when the epoch itself did not move (track R review round 3).
    assert!(purged.failed_tiers.is_empty(), "{:?}", purged.failed_tiers);
    assert!(!purged.nothing_invalidated());

    let after = live.chat(&token, "auto", STABLE).await;
    assert_eq!(cache_header(&after), Some("miss"));
    assert_eq!(live.cache_calls(), 2);
}

#[tokio::test]
async fn bumping_the_epoch_alone_orphans_every_stored_key() {
    // The epoch is folded into every key, which is what makes a purge reach the L1 caches
    // of replicas this process cannot empty: no tier is touched here, only the counter.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, org_id) = live.key("pro");

    live.chat(&token, "auto", STABLE).await;
    assert_eq!(
        cache_header(&live.chat(&token, "auto", STABLE).await),
        Some("exact")
    );

    assert_eq!(
        crate::cache::v2::engine::bump_epoch(&live.state, org_id).await,
        Some(1)
    );
    let after = live.chat(&token, "auto", STABLE).await;
    assert_eq!(
        cache_header(&after),
        Some("miss"),
        "every key computed under the old epoch is unreachable"
    );
}

#[tokio::test]
async fn purging_a_cache_needs_an_owner_or_admin_session() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    // An API key is not a dashboard session: this route is owner/admin only.
    let response = live
        .post("/api/cache/purge", &token, serde_json::json!({}), &[])
        .await;
    assert!(
        response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN,
        "{}",
        response.status()
    );
}

#[tokio::test]
async fn a_zero_retention_organisation_is_never_cached_at_all() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key_with("pro", Some(LIVE_KEY_MODELS), true);

    for _ in 0..2 {
        let response = live.chat(&token, "auto", STABLE).await;
        assert_eq!(cache_header(&response), Some("skipped"));
    }
    assert_eq!(live.cache_calls(), 2);
}

#[tokio::test]
async fn a_streamed_repeat_is_replayed_from_the_cache() {
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    live.chat(&token, "auto", STABLE).await;
    assert_eq!(live.cache_calls(), 1);

    let streamed = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({
                "model": "auto",
                "messages": [{"role": "user", "content": format!("{STABLE}{QA_TAG}")}],
                "max_tokens": 4096,
                "stream": true,
            }),
            &[],
        )
        .await;
    assert_eq!(streamed.status(), StatusCode::OK);
    assert_eq!(cache_header(&streamed), Some("exact"));
    let body = body_text(streamed).await;
    assert!(body.contains("data: "), "{body}");
    assert!(body.contains("[DONE]"), "{body}");
    assert_eq!(
        live.cache_calls(),
        1,
        "a streaming repeat opened no upstream stream"
    );
}

#[tokio::test]
async fn an_anthropic_stream_is_replayed_from_the_cache_in_anthropic_shape() {
    // Track R review round 3: nothing drove the `anthropic_shape: true` branch of
    // `stream_cache_v2` into `replay_cache_v2_hit` end to end. `to_anthropic_sse_chunks`
    // is unit-tested, but a mis-wired shape flag, or a lookup placed after the stream was
    // opened, would hang an Anthropic SDK state-machining over the event sequence and no
    // test would have said so.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");

    live.chat(&token, "auto", STABLE).await;
    assert_eq!(live.cache_calls(), 1);

    let streamed = live.stream(&token, "auto", STABLE, true).await;
    assert_eq!(streamed.status(), StatusCode::OK);
    assert_eq!(cache_header(&streamed), Some("exact"));
    assert_eq!(
        live.cache_calls(),
        1,
        "the Anthropic streaming repeat opened no upstream stream"
    );

    // The event sequence an Anthropic client state-machines over, in order.
    let body = body_text(streamed).await;
    let order = [
        "event: message_start",
        "event: content_block_start",
        "event: content_block_delta",
        "event: content_block_stop",
        "event: message_delta",
        "event: message_stop",
    ];
    let mut from = 0usize;
    for event in order {
        let at = body[from..]
            .find(event)
            .unwrap_or_else(|| panic!("{event} missing or out of order in:\n{body}"));
        from += at + event.len();
    }
    // And it is Anthropic's shape, not OpenAI's wearing Anthropic headers.
    assert!(!body.contains("[DONE]"), "{body}");
}

#[tokio::test]
async fn a_streamed_answer_is_stored_and_serves_the_next_asker() {
    // The other direction of the streaming lookup: a stream's own answer has to reach the
    // cache, or over 80% of agent and IDE traffic fills nothing.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let body = |stream: bool| {
        serde_json::json!({
            "model": "auto",
            "messages": [{"role": "user", "content": format!("{STABLE}{QA_TAG}")}],
            "max_tokens": 4096,
            "stream": stream,
        })
    };

    let streamed = live
        .post("/v1/chat/completions", &token, body(true), &[])
        .await;
    assert_eq!(streamed.status(), StatusCode::OK);
    // The body has to be drained: the answer is assembled and stored as the stream ends.
    let sse = body_text(streamed).await;
    assert!(sse.contains("[DONE]"), "{sse}");
    assert_eq!(live.cache_calls(), 1);

    let repeat = live
        .post("/v1/chat/completions", &token, body(false), &[])
        .await;
    assert_eq!(cache_header(&repeat), Some("exact"));
    assert_eq!(live.cache_calls(), 1, "the streamed answer was stored");

    // ... and on `/v1/messages` too, which is the same store under the same key.
    let anthropic = live
        .post(
            "/v1/messages",
            &token,
            serde_json::json!({
                "model": "auto",
                "messages": [{"role": "user", "content": format!("{STABLE}{QA_TAG}")}],
                "max_tokens": 4096,
            }),
            &[],
        )
        .await;
    assert_eq!(anthropic.status(), StatusCode::OK);
    assert_eq!(cache_header(&anthropic), Some("exact"));
    assert_eq!(live.cache_calls(), 1);
}

#[tokio::test]
async fn an_answer_whose_stream_never_reported_a_finish_reason_is_not_stored() {
    // A-011, and brief item 5: `StreamAccumulator::finish` substitutes `stop` for a
    // missing reason so clients always see one. A cut-off stream must not be stored as a
    // complete answer because of that substitution.
    use crate::cache::v2::engine as v2;

    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let auth = live.auth(&token);
    let mut request = NormalizedRequest::simple("auto", STABLE);
    request.max_tokens = Some(4096);
    let route = plan_for(&live, &token, "auto", STABLE);

    let decided = v2::decide(
        &live.state,
        &auth,
        &request,
        route.plan.profile.task,
        crate::cache::v2::CacheControl::default(),
    )
    .await;
    let store = v2::StreamStore {
        decided: decided.clone(),
        profile: route.plan.profile.clone(),
        via_fallback: false,
    };
    let answer = NormalizedResponse {
        id: "r".into(),
        model: route.plan.primary.model_id.clone(),
        content: "A 409 means the request conflicts with the resource's current state.".into(),
        // What the client is shown — the accumulator's substitution.
        finish_reason: Some("stop".into()),
        tool_calls: None,
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 10,
            ..Default::default()
        },
        raw: None,
    };
    let serving = v2::Serving {
        task: route.plan.profile.task,
        model: &route.plan.primary.model_id,
        exact: route.exact,
    };

    // Nothing was reported, so nothing is stored.
    v2::store_stream(
        &live.state,
        &auth,
        &store,
        &request,
        &answer,
        None,
        &route.plan.primary.model_id,
    )
    .await;
    let mut probe = decided.clone();
    assert!(
        v2::lookup(&live.state, &auth, &mut probe, serving)
            .await
            .is_none(),
        "a stream with no finish reason must not be stored"
    );

    // The same answer, with a reason the provider actually sent, is stored.
    v2::store_stream(
        &live.state,
        &auth,
        &store,
        &request,
        &answer,
        Some("stop"),
        &route.plan.primary.model_id,
    )
    .await;
    let mut probe = decided;
    assert!(v2::lookup(&live.state, &auth, &mut probe, serving)
        .await
        .is_some());
}

#[tokio::test]
async fn lq004_a_substitution_nobody_chose_claims_no_savings_however_easy_the_prompt() {
    // Track R review round 3, LQ-004/A-020. The round-2 fix inferred "nobody chose this
    // substitution" from `plan.degraded`, which is `best_p < target - 0.005`
    // (`engine::routing::planner`). Predicted acceptance saturates near 1.0 on an easy
    // prompt, so the flag stayed false exactly when the planner's empty-acceptable
    // fallback had already thrown away the named model's ability floor: a model the
    // registry scores 0.07 lower was served silently, `x-aegis-degraded` was absent, and
    // the savings share was invoiced on a "saving" the customer never asked for.
    // `named_model_route` now reports which answer it gave, so the billing does not depend
    // on the prompt's difficulty at all.
    let named = "anthropic/claude-opus-4-5";
    for prompt in [S1, S2, S4, C1] {
        let live = Live::new(PriceSheet::Production20261025);
        // Only the named frontier model and one cheap model on another provider: nothing
        // at the named model's tier is reachable once its own provider's circuit opens.
        let (token, _) = live.key_with("pro", Some(&[named, "google/gemini-3.8-flash"]), false);
        let now = Instant::now();
        for _ in 0..5 {
            live.state.routing_v2.health.record(
                "anthropic",
                "pool",
                CallOutcome::ProviderError,
                now,
            );
        }
        let route = plan_for(&live, &token, named, prompt);
        assert_ne!(
            route.plan.primary.model_id, named,
            "the fixture must actually downgrade: {:?}",
            route.notes
        );
        assert!(
            route.forced_substitution,
            "an outage forced this downgrade, so it claims no savings: {:?}",
            route.notes
        );
        assert!(
            route.notes.iter().any(|n| n.contains("is unavailable")),
            "the explanation says so: {:?}",
            route.notes
        );
        // And the plan itself says it is below the named model's ability floor, whatever
        // the prompt's difficulty: when `acceptable` comes out empty the planner
        // re-selects with no ability test, and `degraded`'s 0.005 slack used to hide that
        // on S1/S2/S4 while reporting it on C1 (track R review round 3).
        assert!(
            route.plan.degraded,
            "prompt {prompt:?}: served below the named model's floor: {:?}",
            route.plan.explanation
        );

        // The money, not just the flag: no savings, and therefore no savings-share fee.
        let auth = live.auth(&token);
        let mut request = NormalizedRequest::simple(named, &format!("{prompt}{QA_TAG}"));
        request.max_tokens = Some(1024);
        let outcome =
            crate::routes::openai_compat::execute(&live.state, &auth, request, RoutingHint::Auto)
                .await
                .expect("the substitute serves the request");
        assert_ne!(outcome.served_model, named);
        assert_eq!(
            outcome.savings.gross_savings,
            MicroCents::ZERO,
            "prompt {prompt:?}: a downgrade nobody chose claims no savings"
        );
        assert_eq!(
            outcome.savings.aegis_fee,
            MicroCents::ZERO,
            "prompt {prompt:?}: and therefore carries no savings-share fee"
        );
        assert!(
            outcome.annotations.degraded,
            "prompt {prompt:?}: the response reports the degradation"
        );

        let response = live.chat(&token, named, prompt).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header_of(&response, "x-aegis-degraded"),
            Some("true"),
            "prompt {prompt:?}"
        );
        let savings = header_of(&response, "x-aegis-savings").expect("x-aegis-savings");
        assert!(is_zero_usd(savings), "prompt {prompt:?}: {savings}");
    }
}

#[tokio::test]
async fn a_named_model_that_was_servable_is_a_real_routing_decision_and_carries_the_fee() {
    // The other branch of the same change (`NamedRoute::PlanFreely`), asserted so the
    // billing fix above cannot be read as "a named model never saves anything": when the
    // named model *could* have served the request and v2 planned a cheaper equal around it
    // — never below its own predicted quality (`Planner::objective_for`) — that is a real
    // routing decision, it claims its measured saving, and the savings share applies
    // (A-038). Track R review round 3.
    let live = Live::new(PriceSheet::Production20261025);
    let (token, _) = live.key("pro");
    let auth = live.auth(&token);
    let bp = auth.savings_share_bp;
    assert_eq!(bp, 2_000, "the Pro share this test's arithmetic assumes");
    let named = "google/gemini-pro-latest";

    let route = plan_for(&live, &token, named, S2);
    assert_ne!(
        route.plan.primary.model_id, named,
        "the fixture must route off the named model: {:?}",
        route.notes
    );
    assert!(
        !route.forced_substitution,
        "nothing forced this: the named model was servable: {:?}",
        route.notes
    );

    let mut request = NormalizedRequest::simple(named, &format!("{S2}{QA_TAG}"));
    request.max_tokens = Some(1024);
    let outcome =
        crate::routes::openai_compat::execute(&live.state, &auth, request, RoutingHint::Auto)
            .await
            .expect("a provider serves the request");
    assert!(
        outcome.savings.gross_savings > MicroCents::ZERO,
        "a free plan around a servable named model is a measured saving"
    );
    assert_eq!(
        outcome.savings.aegis_fee,
        outcome.savings.gross_savings.mul_basis_points(bp),
        "and it carries the savings share"
    );
    assert!(!outcome.annotations.degraded);
}

#[tokio::test]
async fn a_near_cap_organisation_is_steered_on_both_strategies_and_v2_alone_spares_a_high_stakes_one(
) {
    // Track R review round 3 / brief step 2: `execute` took the budget headroom but built
    // its planner with `headroom_mc: None`, so legacy's budget-pressure steering —
    // "a far better outcome than a wall of 402s at 4pm on the last day of the month"
    // (`engine::router::budget_pressure`) — was dropped by a switch that defaults to v2.
    // It is a tier ceiling in v2 too, so a near-cap organisation is steered to cheaper
    // capable models on either strategy, and a high-stakes request is steered by neither.
    //
    // One request's worth of headroom is `Critical` pressure, which legacy answers with a
    // Cheap ceiling.
    for strategy in [RoutingStrategy::V2, RoutingStrategy::Legacy] {
        let live = Live::new(PriceSheet::Production20261025).strategy(strategy);
        let (token, _) = live.key("pro");
        let auth = live.auth(&token);
        let serve = |prompt: &str, headroom: Option<i64>, tag: &str| {
            let mut request =
                NormalizedRequest::simple("auto", &format!("{prompt}{QA_TAG} [{tag}]"));
            request.max_tokens = Some(1024);
            crate::routes::openai_compat::execute_with_headroom(
                &live.state,
                &auth,
                request,
                RoutingHint::Auto,
                headroom,
                crate::cache::v2::CacheControl::default(),
            )
        };

        // With headroom to spare the two strategies disagree about this medium prompt —
        // v2 takes it upmarket, legacy's own Medium ceiling keeps it at Mid or below —
        // which is what makes the steering observable on v2 at all.
        let comfortable = serve(C1, None, "comfortable")
            .await
            .expect("a provider serves it");
        if strategy == RoutingStrategy::V2 {
            assert!(
                live.tier(&comfortable.served_model) > ModelTier::Mid,
                "the fixture needs a prompt v2 takes upmarket, got {}",
                comfortable.served_model
            );
        }

        // One request's worth from the cap, both strategies serve it cheaply instead.
        let tight = serve(C1, Some(1), "tight").await.expect("still served");
        assert!(
            live.tier(&tight.served_model) <= ModelTier::Cheap,
            "{strategy:?}: a near-cap request is steered to a cheaper capable model, got {}",
            tight.served_model
        );
        assert!(
            live.tier(&tight.served_model) <= live.tier(&comfortable.served_model),
            "{strategy:?}: budget pressure never routes a request *up*"
        );

        // A high-stakes request is not steered at all on v2: saving money by downgrading
        // a production incident is the trade this product never makes (CLAUDE.md rule 4),
        // so `budget_tier_ceiling` leaves a critical profile alone.
        //
        // Legacy is deliberately *not* held to this. Its gate is its classifier's own
        // band, which calls this prompt Medium rather than Complex, so a near-cap legacy
        // request is downgraded to a cheap model — pre-existing behaviour on the kill
        // switch, recorded for the lead rather than changed here. v2 is the stricter of
        // the two, which is the direction rule 4 asks for.
        let critical = serve(INCIDENT, Some(1), "tight")
            .await
            .expect("still served");
        if strategy == RoutingStrategy::V2 {
            assert!(
                live.tier(&critical.served_model) > ModelTier::Mid,
                "a production incident must not be downgraded by budget pressure, got {}",
                critical.served_model
            );
        }
    }
}

#[tokio::test]
async fn a_near_cap_organisation_with_no_cheap_model_is_served_rather_than_refused() {
    // Track R review round 4, confirmed regression in the round-3 budget-headroom fix:
    // `budget_tier_ceiling` tightened the ceiling before `plan_or_last_resort`, and when
    // nothing was eligible *under* the tightened ceiling v2 did not relax it —
    // `PlanError::NoCapableModel` fell through to `nothing_available` and the request was
    // REFUSED with "no active models permitted by this API key's allowed scope are
    // currently available", which was also untrue: they were available, a budget ceiling
    // had excluded them. Legacy does the opposite (`engine::router`: nothing at the
    // tightened tier means `passthrough_capped`, and the request is served), so the
    // mechanism whose whole point is "a far better outcome than a wall of 402s" produced
    // a hard error on the strategy that is the default.
    //
    // The fixture is any organisation whose key, configured providers or plan ceiling
    // leave no Cheap-tier row: here a key allowed only two Premium/Mid Anthropic models.
    for strategy in [RoutingStrategy::V2, RoutingStrategy::Legacy] {
        let live = Live::new(PriceSheet::Production20261025).strategy(strategy);
        let (token, _) = live.key_with(
            "pro",
            Some(&["anthropic/claude-opus-4-5", "anthropic/claude-sonnet-4-6"]),
            false,
        );
        let auth = live.auth(&token);
        let mut request = NormalizedRequest::simple("auto", &format!("{S2}{QA_TAG} [no-cheap]"));
        request.max_tokens = Some(1024);
        let outcome = crate::routes::openai_compat::execute_with_headroom(
            &live.state,
            &auth,
            request,
            RoutingHint::Auto,
            // One request's worth of headroom: `Critical` budget pressure.
            Some(1),
            crate::cache::v2::CacheControl::default(),
        )
        .await
        .unwrap_or_else(|e| {
            panic!("{strategy:?}: budget pressure refused a servable request: {e}")
        });
        assert!(
            ["anthropic/claude-opus-4-5", "anthropic/claude-sonnet-4-6"]
                .contains(&outcome.served_model.as_str()),
            "{strategy:?}: served {}",
            outcome.served_model
        );
        // The ceiling was relaxed rather than applied, so the note that explains a
        // tightened ceiling must not be on a request that was never limited by one.
        assert!(
            outcome
                .explanation
                .iter()
                .all(|note| !note.contains("tier models or below")),
            "{strategy:?}: {:?}",
            outcome.explanation
        );
    }
}

#[tokio::test]
async fn a_near_cap_organisation_is_not_steered_onto_a_provider_whose_circuit_is_open() {
    // Track R review round 5: the relax probe accepted a plan that only succeeded with the
    // breakers set aside. `plan_or_last_resort(...).is_ok()` is also true for the
    // `(plan, last_resort = true)` case, so the tightened ceiling held even when the one
    // candidate under it was behind an open circuit — and the real call then took the
    // last-resort path, which is rationed to one probe per 20s per credential
    // (`claim_last_resort_probe`). Every other concurrent request got a 503 "cooling down
    // after provider errors" while the untightened ceiling had a healthy higher-tier
    // candidate: the wall of 402s this mechanism exists to prevent, turned into a wall of
    // 503s.
    let cheap = "google/gemini-3.5-flash-lite";
    let healthy = "anthropic/claude-sonnet-4-6";
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::V2);
    let (token, _) = live.key_with("pro", Some(&[cheap, healthy]), false);
    assert_eq!(
        live.tier(cheap),
        ModelTier::Cheap,
        "the fixture needs the only Cheap-tier row to be the one behind the open circuit"
    );
    // The Cheap-tier provider's circuit, in this credential's own scope (A-018).
    let now = Instant::now();
    for _ in 0..5 {
        live.state
            .routing_v2
            .health
            .record("google", "pool", CallOutcome::ProviderError, now);
    }

    let auth = live.auth(&token);
    let mut request = NormalizedRequest::simple("auto", &format!("{S2}{QA_TAG} [open-circuit]"));
    request.max_tokens = Some(1024);
    let outcome = crate::routes::openai_compat::execute_with_headroom(
        &live.state,
        &auth,
        request,
        RoutingHint::Auto,
        // One request's worth of headroom: `Critical` pressure, so the steered ceiling is
        // Cheap — the tier the open circuit is on.
        Some(1),
        crate::cache::v2::CacheControl::default(),
    )
    .await
    .expect("the healthy model serves it");
    assert_eq!(
        outcome.served_model, healthy,
        "a budget ceiling that only plans with the breakers set aside must be relaxed: {:?}",
        outcome.explanation
    );
    assert!(
        outcome
            .explanation
            .iter()
            .all(|note| !note.contains("circuit is open")),
        "no last-resort probe was consumed: {:?}",
        outcome.explanation
    );
    assert!(
        outcome
            .explanation
            .iter()
            .all(|note| !note.contains("tier models or below")),
        "and the ceiling was never applied: {:?}",
        outcome.explanation
    );
}

#[tokio::test]
async fn the_budget_ceiling_note_is_written_only_when_the_ceiling_moved_the_model() {
    // Track R review round 5: the "limited to <tier> tier models or below" note was pushed
    // whenever the steered ceiling planned successfully and differed from the original,
    // whether or not it changed the model chosen. Under `Tight` pressure the ceiling is
    // `min(Mid)`, which a Simple prompt was going to be served at anyway — so the stored
    // explanation, which the dashboard's request log shows, told the customer their budget
    // had limited a request it had not.
    let live = Live::new(PriceSheet::Production20261025).strategy(RoutingStrategy::V2);
    let (token, _) = live.key("pro");
    let auth = live.auth(&token);
    // The same prompt every time, with the cache off, so the only thing that varies
    // between these requests is the headroom.
    let serve = |headroom: Option<i64>| {
        let mut request = NormalizedRequest::simple("auto", &format!("{S1}{QA_TAG} [ceiling]"));
        request.max_tokens = Some(1024);
        crate::routes::openai_compat::execute_with_headroom(
            &live.state,
            &auth,
            request,
            RoutingHint::Auto,
            headroom,
            crate::cache::v2::CacheControl {
                skip_lookup: true,
                skip_store: true,
            },
        )
    };
    let unsteered = serve(None).await.expect("a provider serves it");
    // A spread wide enough to cover Comfortable, Tight and Critical pressure for this
    // prompt without the test having to compute the projection itself.
    for headroom in [10_000_000i64, 1_000_000, 100_000, 10_000, 1_000, 100, 1] {
        let outcome = serve(Some(headroom)).await.expect("still served");
        let noted = outcome
            .explanation
            .iter()
            .any(|note| note.contains("tier models or below"));
        if outcome.served_model == unsteered.served_model {
            assert!(
                !noted,
                "headroom {headroom}: the ceiling did not change the model, so nothing \
                 limited this request: {:?}",
                outcome.explanation
            );
        } else {
            assert!(
                noted,
                "headroom {headroom}: the ceiling moved the request from {} to {}, so the \
                 explanation must say so: {:?}",
                unsteered.served_model, outcome.served_model, outcome.explanation
            );
        }
    }
}

#[tokio::test]
async fn a_near_cap_organisation_naming_a_premium_model_is_steered_without_a_fee() {
    // Track R review round 5 (should_fix 5 and 12), recorded as an ASSUMPTION for the lead
    // rather than changed: the budget ceiling is applied to the generic plan after
    // `NamedRoute::PlanFreely`, exactly as legacy applies it after `passthrough_capped`.
    // Because `objective_for` pins `epsilon` and `max_ability_drop` to 0.0 for a named
    // model, nothing under the tightened ceiling clears the named model's ability floor,
    // `acceptable` comes out empty, the planner's no-ability-test fallback selects a cheap
    // model and `plan.degraded` makes it a `forced_substitution` — so v2 serves the request
    // below the model the caller named, reports `x-aegis-degraded` and charges no savings
    // share. That is the conservative direction (Aegis under-charges rather than invoicing
    // a downgrade nobody chose), and this test pins it so the choice cannot drift silently.
    //
    // Legacy's own budget-steered decision is `forced_substitution: false`, so it claims
    // the saving and invoices the share on the identical request. The divergence is
    // asserted here rather than hidden: the two strategies bill a budget-steered named
    // request differently, and the lead has the call.
    let named = "openai/gpt-5";
    for strategy in [RoutingStrategy::V2, RoutingStrategy::Legacy] {
        let live = Live::new(PriceSheet::Production20261025).strategy(strategy);
        let (token, _) = live.key("pro");
        let auth = live.auth(&token);
        assert!(
            live.state
                .pricing()
                .get(named)
                .is_some_and(|m| m.tier >= ModelTier::Premium),
            "the fixture needs a priced Premium model"
        );
        let mut request = NormalizedRequest::simple(named, &format!("{S1}{QA_TAG} [named-cap]"));
        request.max_tokens = Some(1024);
        let outcome = crate::routes::openai_compat::execute_with_headroom(
            &live.state,
            &auth,
            request,
            RoutingHint::Auto,
            // One request's worth of headroom: `Critical` pressure, a Cheap ceiling.
            Some(1),
            crate::cache::v2::CacheControl::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{strategy:?}: a near-cap named request must be served: {e}"));
        assert_ne!(
            outcome.served_model, named,
            "{strategy:?}: budget pressure steers a named model too"
        );
        assert!(
            live.tier(&outcome.served_model) < live.tier(named),
            "{strategy:?}: served {}",
            outcome.served_model
        );
        match strategy {
            RoutingStrategy::V2 => {
                assert!(
                    outcome.annotations.degraded,
                    "v2 reports the downgrade on the wire"
                );
                assert_eq!(
                    outcome.savings.gross_savings,
                    MicroCents::ZERO,
                    "and claims no saving on a plan below the named model's own floor"
                );
                assert_eq!(
                    outcome.savings.aegis_fee,
                    MicroCents::ZERO,
                    "so no savings share is invoiced"
                );
            }
            RoutingStrategy::Legacy => {
                // The divergence, asserted so it is a recorded decision and not a surprise
                // on the kill switch: legacy treats its own budget steering as a routing
                // win and invoices the share.
                assert!(
                    outcome.savings.aegis_fee > MicroCents::ZERO,
                    "the legacy arm still charges the savings share on this request"
                );
            }
            RoutingStrategy::Shadow | RoutingStrategy::Ab(_) => unreachable!(),
        }
    }
}

#[tokio::test]
async fn a_compacted_streamed_request_stores_its_savings_split() {
    // Track R review round 5: the streaming event builder set the gross figure and the
    // saved-token count but never `routing_savings_mc`, `compression_savings_mc` or
    // `cache_savings_mc` — only `PipelineOutcome::usage_event` did, on the non-streaming
    // paths. So `usage_summary`'s `SUM(compression_savings_mc)` and the dashboard's
    // savings breakdown read $0 for every streamed request while the response's own
    // `x-aegis-compression-*` headers reported the saving: the pillar the founder demos,
    // invisible for streamed traffic.
    let mut pricing = PricingTable::new();
    let seed = PricingTable::with_seed_data();
    // A cheap model with a window the session cannot fit (so compression v2 must compact)
    // beside a dearer one the planner is measured against.
    let mut small = seed.get("openai/gpt-4.1-mini").expect("seeded").clone();
    small.context_window = 8_000;
    pricing.insert(small);
    // The same window on the dearer row, so the compaction is not what decides the
    // routing: the planner picks the cheaper model and the baseline is the dearer one.
    let mut dear = seed.get("openai/gpt-4.1").expect("seeded").clone();
    dear.context_window = 8_000;
    pricing.insert(dear);
    let live = Live::with_pricing(pricing);
    let (token, _) = live.key("pro");

    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "You are a coding agent."}),
        serde_json::json!({"role": "user", "content": "Fix the failing build."}),
    ];
    for i in 0..24 {
        messages.push(serde_json::json!({"role": "assistant", "content":
            format!("// module {i}\n{}", "fn helper() { do_the_thing(); }\n".repeat(60))}));
        messages.push(serde_json::json!({"role": "user", "content": format!("And module {i}?")}));
    }
    messages.push(serde_json::json!({"role": "user", "content": "What did you find?"}));

    let response = live
        .post(
            "/v1/chat/completions",
            &token,
            serde_json::json!({
                "model": "auto",
                "messages": messages,
                "max_tokens": 512,
                "stream": true,
            }),
            &[],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved: u64 = header_of(&response, "x-aegis-compression-tokens-saved")
        .unwrap_or_else(|| panic!("the fixture must compact: {:?}", response.headers()))
        .parse()
        .expect("a token count");
    assert!(saved > 0);
    let body = body_text(response).await;
    assert!(!body.is_empty());

    let rows = usage_rows(&live).await;
    let row = rows.last().expect("the stream emitted its usage row");
    assert!(
        row.gross_savings_mc > 0,
        "the fixture needs a measured saving for the split to divide: {row:?}"
    );
    assert_eq!(
        row.routing_savings_mc + row.compression_savings_mc + row.cache_savings_mc,
        row.gross_savings_mc,
        "the three components always sum to the gross saving (`SavingsComponents`)"
    );
    assert!(
        row.compression_savings_mc > 0,
        "a compacted streamed request stores its compression saving: {row:?}"
    );
    assert_eq!(
        row.tokens_saved_by_compression, saved,
        "and the stored token count is the one the headers reported"
    );
}

#[tokio::test]
async fn a_cheaper_alternate_answering_for_a_named_model_claims_no_savings_and_no_fee() {
    // Track R review round 5, the billing half of the round-3/round-4 failover change.
    // `same_tier_or_better` sorts the passthrough branch's cross-provider alternates
    // ascending by blended price, so the first one tried is the *cheapest* model at the
    // named model's tier or above — tier >= named.tier does not imply price >= named
    // price. The route keeps `forced_substitution: false` (the caller's own model was
    // dispatched first), so `baseline` was the named model, `actual` the cheaper alternate,
    // and the savings share was invoiced on a downgrade an upstream outage forced — on a
    // response the gateway itself marks `x-aegis-degraded`.
    //
    // The fixture is a retired Frontier model on the operator's exemption list whose
    // cheapest reachable Frontier alternate costs a fraction of it.
    let named = "anthropic/claude-opus-4-1";
    for status in [503, 429, 408, 401] {
        let live = Live::new(PriceSheet::Production20261025).exempt_retirement(&[named]);
        // The named model and the cheap Frontier alternate the chain will reach.
        let (token, _) = live.key_with("pro", Some(&[named, "openai/gpt-5"]), false);
        let auth = live.auth(&token);
        assert_eq!(auth.savings_share_bp, 2_000, "the Pro share");
        let route = plan_for(&live, &token, named, S2);
        assert_eq!(route.plan.primary.model_id, named, "{:?}", route.notes);
        let alternate = route
            .plan
            .fallbacks
            .first()
            .expect("the passthrough branch carries cross-provider redundancy")
            .model_id
            .clone();
        assert!(
            live.state
                .pricing()
                .get(&alternate)
                .expect("priced")
                .blended_per_mtok()
                < live
                    .state
                    .pricing()
                    .get(named)
                    .expect("priced")
                    .blended_per_mtok(),
            "the fixture needs the first alternate to be cheaper than the model named: \
             {alternate}"
        );
        live.mock("anthropic").set_behavior(MockBehavior::Fail {
            status,
            message: "upstream".into(),
        });

        let mut request = NormalizedRequest::simple(named, &format!("{S2}{QA_TAG}"));
        request.max_tokens = Some(1024);
        let outcome =
            crate::routes::openai_compat::execute(&live.state, &auth, request, RoutingHint::Auto)
                .await
                .unwrap_or_else(|e| panic!("{status}: the alternate must serve it: {e}"));
        assert_eq!(outcome.served_model, alternate, "{status}");
        assert_eq!(
            outcome.savings.gross_savings,
            MicroCents::ZERO,
            "{status}: a substitution an outage forced claims no savings"
        );
        assert_eq!(
            outcome.savings.aegis_fee,
            MicroCents::ZERO,
            "{status}: and carries no savings-share fee"
        );
        assert!(
            outcome.annotations.degraded,
            "{status}: and the response says the answer was degraded"
        );
    }
}

#[tokio::test]
async fn inspect_mode_respects_flag_redacts_dpdp_pii_and_works_across_routing_options() {
    // 1. Disabled by default: /api/v1/inspect returns 404 and X-Aegis-Inspect is ignored.
    let disabled = Live::new(PriceSheet::Production20261025);
    let (token, org_id) = disabled.key("enterprise");
    let res_404 = disabled
        .post(
            "/api/v1/inspect",
            &token,
            serde_json::json!({
                "model": "auto",
                "messages": [{"role": "user", "content": "hi"}]
            }),
            &[],
        )
        .await;
    assert_eq!(res_404.status(), StatusCode::NOT_FOUND);

    let res_normal = disabled
        .post(
            "/api/v1/chat/completions",
            &token,
            serde_json::json!({
                "model": "openai/gpt-4o-mini",
                "messages": [{"role": "user", "content": "hi"}]
            }),
            &[("x-aegis-inspect", "dry-run")],
        )
        .await;
    assert_eq!(res_normal.status(), StatusCode::OK);
    let normal_bytes = axum::body::to_bytes(res_normal.into_body(), usize::MAX)
        .await
        .unwrap();
    let normal_json: serde_json::Value = serde_json::from_slice(&normal_bytes).unwrap();
    assert!(normal_json.get("aegis_inspect").is_none(), "{normal_json}");
    assert!(normal_json.get("choices").is_some(), "{normal_json}");
    assert_eq!(disabled.calls().len(), 1);
    let _ = org_id;

    // 2. Enabled: seed DPDP redaction + passthrough policy and test every routing mode & model.
    let live = Live::new(PriceSheet::Production20261025).with_inspect_prompt(true);
    let (token, org_id) = live.key("enterprise");
    live.state
        .store
        .set_ex(
            &format!("aegis:policy:{org_id}"),
            r#"[{"when":{},"then":{"redact_pii":true}},{"when":{"model_requested":"openai/gpt-4o-mini"},"then":{"passthrough":true}}]"#,
            Duration::from_secs(300),
        )
        .await
        .expect("policy seeded");

    let payload = |model: &str| {
        serde_json::json!({
            "model": model,
            "messages": [
                {
                    "role": "user",
                    "content": "Aadhaar 2345 6789 0123, PAN ABCDE1234F, Mobile +91 9876543210, Email test@example.com"
                },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "kyc", "arguments": "{\"pan\":\"ABCDE1234F\"}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
            ]
        })
    };

    for model in [
        "auto",
        "economy",
        "balanced",
        "quality",
        "speed",
        "openai/gpt-4o-mini",
    ] {
        let res = live
            .post("/api/v1/inspect", &token, payload(model), &[])
            .await;
        assert_eq!(res.status(), StatusCode::OK, "model={model}");
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["mode"], "dry_run");
        assert_eq!(body["provider_called"], false);
        assert_eq!(body["requested_model"], model);
        assert_eq!(body["policy"]["active_policy"], true);
        assert_eq!(body["policy"]["redact_pii_applied"], true);
        assert!(body["policy"]["redactions_count"].as_u64().unwrap_or(0) >= 2);
        let outbound = body["outbound_query"].to_string();
        assert!(outbound.contains("[REDACTED:AADHAAR]"), "{outbound}");
        assert!(outbound.contains("[REDACTED:PAN]"), "{outbound}");
        assert!(outbound.contains("[REDACTED:PHONE]"), "{outbound}");
        assert!(outbound.contains("[REDACTED:EMAIL]"), "{outbound}");
        assert!(!outbound.contains("2345 6789 0123"), "{outbound}");
        assert!(!outbound.contains("ABCDE1234F"), "{outbound}");
        assert!(!outbound.contains("9876543210"), "{outbound}");
        assert!(!outbound.contains("test@example.com"), "{outbound}");
    }

    // Dry-run via header on /api/v1/chat/completions (named model + hint, policy passthrough precedence, and virtual model) and /api/v1/messages.
    let chat_dry_hinted = live
        .post(
            "/api/v1/chat/completions",
            &token,
            payload("openai/gpt-4.1"),
            &[
                ("x-aegis-inspect", "dry-run"),
                ("x-aegis-routing-hint", "economy"),
            ],
        )
        .await;
    assert_eq!(chat_dry_hinted.status(), StatusCode::OK);
    let hinted_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(chat_dry_hinted.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(hinted_json["mode"], "dry_run");
    assert_eq!(hinted_json["routing_mode"], "economy");

    let anthropic_dry = live
        .post(
            "/api/v1/messages",
            &token,
            serde_json::json!({
                "model": "auto",
                "max_tokens": 128,
                "messages": [{"role": "user", "content": "PAN ABCDE1234F"}]
            }),
            &[("x-aegis-inspect", "dry-run")],
        )
        .await;
    assert_eq!(anthropic_dry.status(), StatusCode::OK);
    let anthropic_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(anthropic_dry.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(anthropic_json["mode"], "dry_run");
    assert!(anthropic_json["outbound_query"]
        .to_string()
        .contains("[REDACTED:PAN]"));
    assert!(!anthropic_json["outbound_query"]
        .to_string()
        .contains("ABCDE1234F"));

    assert_eq!(live.calls().len(), 0, "dry-run must not call any provider");

    // 3. Live mode on /api/v1/chat/completions attaches exact outbound query alongside answer.
    let res_live = live
        .post(
            "/api/v1/chat/completions",
            &token,
            serde_json::json!({
                "model": "auto",
                "messages": [{"role": "user", "content": "Verify Aadhaar 2345 6789 0123 and PAN ABCDE1234F"}]
            }),
            &[("x-aegis-inspect", "live")],
        )
        .await;
    assert_eq!(res_live.status(), StatusCode::OK);
    let live_bytes = axum::body::to_bytes(res_live.into_body(), usize::MAX)
        .await
        .unwrap();
    let live_json: serde_json::Value = serde_json::from_slice(&live_bytes).unwrap();
    assert!(live_json.get("choices").is_some(), "{live_json}");
    assert_eq!(live_json["aegis_inspect"]["mode"], "live");
    assert_eq!(live_json["aegis_inspect"]["provider_called"], true);
    let live_outbound = live_json["aegis_inspect"]["outbound_query"].to_string();
    assert!(
        live_outbound.contains("[REDACTED:AADHAAR]"),
        "{live_outbound}"
    );
    assert!(live_outbound.contains("[REDACTED:PAN]"), "{live_outbound}");
    assert!(!live_outbound.contains("2345 6789 0123"), "{live_outbound}");
    assert!(!live_outbound.contains("ABCDE1234F"), "{live_outbound}");

    let calls = live.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.sent_text.contains("[REDACTED:AADHAAR]"));
    assert!(calls[0].1.sent_text.contains("[REDACTED:PAN]"));
    assert!(!calls[0].1.sent_text.contains("2345 6789 0123"));
    assert!(!calls[0].1.sent_text.contains("ABCDE1234F"));
}

#[tokio::test]
async fn inspect_reports_passthrough_mode_and_matches_virtual_routing_mode_policies() {
    let live = Live::new(PriceSheet::Production20261025).with_inspect_prompt(true);
    let (token, org_id) = live.key_with("enterprise", None, false);

    // 1. Policy matching `when.routing_mode: "economy"` must match `"model": "economy"`
    //    even without an `X-Aegis-Routing-Hint` header.
    live.state
        .store
        .set_ex(
            &format!("aegis:policy:{org_id}"),
            r#"[
                {"when": {"routing_mode": "economy"}, "then": {"redact_pii": true, "pin_model": "openai/gpt-4o-mini"}}
            ]"#,
            Duration::from_secs(300),
        )
        .await
        .expect("economy policy seeded");

    let res_econ = live
        .post(
            "/api/v1/inspect",
            &token,
            serde_json::json!({
                "model": "economy",
                "messages": [{"role": "user", "content": "PAN ABCDE1234F"}]
            }),
            &[],
        )
        .await;
    assert_eq!(res_econ.status(), StatusCode::OK);
    let econ_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(res_econ.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        econ_body["routed_model"], "openai/gpt-4o-mini",
        "{econ_body}"
    );
    assert_eq!(
        econ_body["policy"]["routing_action"], "pin_model:openai/gpt-4o-mini",
        "{econ_body}"
    );
    assert_eq!(
        econ_body["policy"]["redact_pii_applied"], true,
        "{econ_body}"
    );
    assert!(
        econ_body["outbound_query"]
            .to_string()
            .contains("[REDACTED:PAN]"),
        "{econ_body}"
    );

    // 2. Named model + `X-Aegis-Routing-Hint: passthrough` reports `routing_mode: "passthrough"`.
    let res_pass = live
        .post(
            "/api/v1/inspect",
            &token,
            serde_json::json!({
                "model": "openai/gpt-4o",
                "messages": [{"role": "user", "content": "hello"}]
            }),
            &[("x-aegis-routing-hint", "passthrough")],
        )
        .await;
    assert_eq!(res_pass.status(), StatusCode::OK);
    let pass_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(res_pass.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pass_body["routing_mode"], "passthrough", "{pass_body}");
    assert_eq!(pass_body["routed_model"], "openai/gpt-4o", "{pass_body}");

    // 3. Policy `passthrough: true` also reports `routing_mode: "passthrough"`.
    live.state
        .store
        .set_ex(
            &format!("aegis:policy:{org_id}"),
            r#"[{"when": {}, "then": {"redact_pii": true, "passthrough": true}}]"#,
            Duration::from_secs(300),
        )
        .await
        .expect("passthrough policy seeded");
    let res_pol_pass = live
        .post(
            "/api/v1/inspect",
            &token,
            serde_json::json!({
                "model": "openai/gpt-4o-mini",
                "messages": [{"role": "user", "content": "PAN ABCDE1234F"}]
            }),
            &[],
        )
        .await;
    assert_eq!(res_pol_pass.status(), StatusCode::OK);
    let pol_pass_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(res_pol_pass.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        pol_pass_body["routing_mode"], "passthrough",
        "{pol_pass_body}"
    );
    assert_eq!(
        pol_pass_body["policy"]["routing_action"], "passthrough",
        "{pol_pass_body}"
    );
}
