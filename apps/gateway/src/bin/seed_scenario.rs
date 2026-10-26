//! Full-stack acceptance scenario: 3 organisations × 2 projects × 3 developers, each
//! driving a set of crafted requests through the **real** pipeline.
//!
//! # What this proves, and what it does not
//!
//! Every request below goes through `routes::openai_compat::execute_with_headroom` — the
//! same function the live HTTP handler calls. So this genuinely exercises: authentication
//! context resolution, the free-tier allowance, the L1/Redis/durable cache tiers, the
//! complexity classifier, the router (tier ladder, capability filters, budget pressure,
//! bandit), the compressor (every technique), savings arithmetic, and the usage record
//! that every dashboard figure is computed from.
//!
//! What it does **not** prove: that a real provider's HTTP adapter works. There are no
//! provider credentials in this environment, so the upstream is `MockProvider` and the
//! pricing table contains only mock models. Routing decisions are therefore real decisions
//! between real *tiers*, made by the real router — but the model names are simulated, and
//! no packet leaves this machine. Swapping in a real key and the real pricing table is the
//! remaining step before production sign-off.
//!
//! Run it:
//!
//! ```text
//! AEGIS_ENV=dev \
//! DATABASE_URL=postgres://aegis:aegis_dev_password@localhost:5432/aegis \
//! REDIS_URL=redis://localhost:6379 \
//! cargo run --bin seed_scenario
//! ```
//!
//! `AEGIS_ENV=dev` is required: anything else, or nothing, is refused (see `main`).
//!
//! It is idempotent in the sense that every run creates a *fresh* set of organisations
//! with unique slugs; it never edits or deletes anything already there.

use aegis_gateway::db::repo::KeyContext;
use aegis_gateway::db::{pool, repo};
use aegis_gateway::engine::fallback::ProviderHealth;
use aegis_gateway::metering::pricing::{ModelPricing, PricingSnapshot, PricingTable};
use aegis_gateway::middleware::auth::AuthContext;
use aegis_gateway::money::MicroCents;
use aegis_gateway::providers::mock::{MockBehavior, MockProvider};
use aegis_gateway::providers::{Provider, ProviderRegistry};
use aegis_gateway::routes::openai_compat::execute_with_headroom;
use aegis_gateway::store::{KvStore, MemoryStore, RedisStore};
use aegis_gateway::types::{Message, ModelTier, NormalizedRequest, Role, RoutingHint};
use aegis_gateway::AppState;
use std::sync::Arc;
use uuid::Uuid;

/// The password every seeded developer gets, so the founder can actually sign in as one
/// and see the dashboard through their eyes. Development data only — this binary refuses
/// to run against a production-looking environment below.
const DEV_PASSWORD: &str = "aegis-scenario-password";

struct OrgSpec {
    label: &'static str,
    plan: &'static str,
    /// Basis points of verified savings Aegis charges — mirrors the plan table.
    savings_share_bp: u32,
    projects: [ProjectSpec; 2],
}

struct ProjectSpec {
    name: &'static str,
    /// Project-level monthly cap, in micro-cents. `None` leaves it uncapped.
    budget_mc: Option<i64>,
    routing_mode: Option<&'static str>,
    /// Per-developer token allocation inside this project (ADR-013).
    allocation_tokens: Option<i64>,
}

fn scenario() -> Vec<OrgSpec> {
    vec![
        OrgSpec {
            label: "northwind",
            plan: "enterprise",
            savings_share_bp: 1_000,
            projects: [
                ProjectSpec {
                    name: "Checkout",
                    budget_mc: Some(50_000_000),
                    routing_mode: Some("balanced"),
                    allocation_tokens: Some(4_000_000),
                },
                ProjectSpec {
                    name: "Fraud Detection",
                    budget_mc: Some(30_000_000),
                    routing_mode: Some("quality"),
                    allocation_tokens: Some(2_500_000),
                },
            ],
        },
        OrgSpec {
            label: "brightloom",
            plan: "team",
            savings_share_bp: 1_500,
            projects: [
                ProjectSpec {
                    name: "Support Copilot",
                    budget_mc: Some(20_000_000),
                    routing_mode: Some("economy"),
                    allocation_tokens: Some(1_500_000),
                },
                ProjectSpec {
                    name: "Docs Search",
                    budget_mc: None,
                    routing_mode: None,
                    allocation_tokens: None,
                },
            ],
        },
        OrgSpec {
            label: "hexafold",
            plan: "pro",
            savings_share_bp: 2_000,
            projects: [
                ProjectSpec {
                    name: "Data Platform",
                    budget_mc: Some(12_000_000),
                    routing_mode: Some("balanced"),
                    allocation_tokens: Some(900_000),
                },
                ProjectSpec {
                    name: "Mobile App",
                    budget_mc: Some(8_000_000),
                    routing_mode: None,
                    allocation_tokens: Some(600_000),
                },
            ],
        },
    ]
}

/// The three people on every project. Distinct roles so the roster is not uniform.
const DEVELOPERS: [(&str, &str); 3] = [
    ("lead", "Priya Raman"),
    ("member", "Marcus Webb"),
    ("member", "Ines Kovač"),
];

/// What a probe is asserted to demonstrate. Checked on every run so the scenario is a
/// test, not just a data generator — a capability that silently stops working shows up
/// as a FAIL line rather than as plausible-looking numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Expect {
    /// Served by a cheaper model than the one requested.
    Downgraded,
    /// Served on the requested model — the quality guarantee.
    NotDowngraded,
    /// Served from a cache tier at zero cost.
    CacheHit,
    /// Reached the provider (not a cache hit), whatever else happened.
    ProviderCall,
    /// The compressor removed tokens before the request was sent.
    Compressed,
}

/// One crafted request, and what capability it is meant to exercise.
struct Probe {
    /// What this probe is testing, printed in the run summary.
    label: &'static str,
    request: NormalizedRequest,
    /// Run it twice, so the second one must be served from cache.
    repeat: bool,
    /// What the first run must demonstrate.
    expect: Expect,
    /// What the second run must demonstrate, when `repeat` is set.
    expect_repeat: Option<Expect>,
}

/// A long, deliberately bloated tool result — ANSI colour codes, a carriage-return
/// progress bar, and pretty-printed JSON. Everything the compressor's newer techniques
/// exist to strip, in the shape an agent's bash tool actually produces.
fn noisy_tool_output() -> String {
    let mut s = String::new();
    s.push_str("\u{1b}[32m✓\u{1b}[0m building workspace\n");
    s.push_str("Downloading: 10%\rDownloading: 45%\rDownloading: 88%\rDownloading: 100%\n");
    s.push_str(
        "\u{1b}[1;31mERROR\u{1b}[0m 3 tests failed in \u{1b}[33mpayments::refund\u{1b}[0m\n",
    );
    s.push_str(
        "{\n    \"failures\": [\n        {\n            \"test\": \"refund_is_idempotent\",\n",
    );
    s.push_str("            \"message\": \"expected 1 charge, found 2\"\n        }\n    ]\n}\n");
    // Padding that is pure whitespace runs — the oldest technique in the compressor.
    for i in 0..40 {
        s.push_str(&format!("    line {i}     continues        here\n"));
    }
    s
}

/// Build one developer's probes.
///
/// `seed` makes most prompts unique to this developer, because the cache fingerprint is
/// scoped by **organisation**, not by person — two colleagues asking the identical
/// question is a cache hit by design, which is exactly where the savings come from. Only
/// the deliberately-shared probe below leaves its prompt identical across the org, so that
/// behaviour is demonstrated rather than accidentally masking every other probe.
///
/// `first_in_org` says whether this developer is the first to run in their organisation;
/// the shared probe expects a provider call for them and a cache hit for everyone after.
fn probes_for(seed: &str, first_in_org: bool, premium: &str) -> Vec<Probe> {
    let long_context = format!(
        "Here is {seed}'s service incident log for the last quarter. {}\n\nSummarise the three \
         most frequent root causes and tell me which one to fix first.",
        "An outage occurred in the payments service, traced to a connection pool exhaustion \
         under retry storms. "
            .repeat(60)
    );

    vec![
        // 1. A question every developer in the organisation asks, worded identically.
        //    The first person to ask pays for it; everyone after is served free from the
        //    tenant's cache. This is the single most valuable behaviour in the product,
        //    so it is asserted in both directions.
        Probe {
            label: "caching · a colleague's identical question is served free from the org cache",
            request: NormalizedRequest::simple(
                premium,
                "What port does PostgreSQL listen on by default?",
            ),
            repeat: false,
            expect: if first_in_org {
                Expect::ProviderCall
            } else {
                Expect::CacheHit
            },
            expect_repeat: None,
        },
        // 2. This developer's own question, asked twice. Regardless of what colleagues
        //    have asked, the second identical ask must be free.
        Probe {
            label: "smart routing + caching · simple question downgrades, then repeats free",
            request: NormalizedRequest::simple(
                premium,
                &format!("In one line, what does the {seed} service do?"),
            ),
            repeat: true,
            expect: Expect::Downgraded,
            expect_repeat: Some(Expect::CacheHit),
        },
        // 3. Genuinely complex reasoning. The quality guarantee says this must NOT be
        //    downgraded, whatever the routing mode asks for.
        Probe {
            label: "quality guarantee · complex reasoning must never be downgraded",
            request: NormalizedRequest::simple(
                premium,
                &format!(
                    "Derive the time complexity of {seed}'s sharded rate limiter under \
                     adversarial key distribution, prove the worst case, then architect a fix \
                     that keeps P99 under 2ms and explain the trade-offs against the current \
                     design."
                ),
            ),
            repeat: false,
            expect: Expect::NotDowngraded,
            expect_repeat: None,
        },
        // 4. A bloated agent tool result. Every compression technique should fire.
        Probe {
            label: "context compression · ANSI, carriage returns, JSON and whitespace stripped",
            request: NormalizedRequest {
                messages: vec![
                    Message::text(
                        Role::System,
                        "You are a build assistant.   \n\n\n   Be terse.",
                    ),
                    Message::text(Role::User, format!("Why did {seed}'s build fail?")),
                    Message::text(Role::Tool, noisy_tool_output()),
                ],
                ..NormalizedRequest::simple(premium, "")
            },
            repeat: false,
            expect: Expect::Compressed,
            expect_repeat: None,
        },
        // 5. A large prompt that must still fit the context window — exercises the
        //    router's capability filter, which counts prompt + max_tokens.
        Probe {
            label: "routing · long context still routed within the context window",
            request: NormalizedRequest {
                max_tokens: Some(1_024),
                ..NormalizedRequest::simple(premium, &long_context)
            },
            repeat: false,
            expect: Expect::ProviderCall,
            expect_repeat: None,
        },
        // 6. Tool use. Tools are hashed into the fingerprint now (ADR-011), so this is
        //    cacheable and must not collide with the same prompt carrying other tools.
        Probe {
            label: "tool calling · tools hashed into the fingerprint, request cacheable",
            request: NormalizedRequest {
                tools: vec![serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": "get_order_status",
                        "description": "",
                        "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}}}
                    }
                })],
                ..NormalizedRequest::simple(premium, &format!("Where is {seed}'s order A-4471?"))
            },
            repeat: true,
            expect: Expect::ProviderCall,
            expect_repeat: Some(Expect::CacheHit),
        },
        // 7. High temperature. The caller explicitly asked for variety, so this must
        //    never be served from cache no matter how often it repeats.
        Probe {
            label: "cache correctness · temperature 0.9 must never be replayed",
            request: NormalizedRequest {
                temperature: Some(0.9),
                ..NormalizedRequest::simple(
                    premium,
                    &format!("Write a short release note in {seed}'s voice."),
                )
            },
            repeat: true,
            expect: Expect::ProviderCall,
            // The whole point: a second identical high-temperature request must STILL
            // reach the provider. A cache hit here would be a correctness bug.
            expect_repeat: Some(Expect::ProviderCall),
        },
    ]
}

/// A pricing table of simulated models only.
///
/// Deliberately not the real seeded table: with real prices in place the router would
/// correctly conclude that a real provider is cheaper and try to call it, and there are no
/// credentials here to do that with. Three tiers give the router a real ladder to choose
/// on while keeping every request inside the mock provider.
fn simulated_pricing() -> PricingTable {
    let mut pricing = PricingTable::new();
    let model = |id: &str, tier: ModelTier, input: f64, output: f64| ModelPricing {
        model_id: id.to_string(),
        provider: "mock".into(),
        display_name: id.to_string(),
        tier,
        input_per_mtok: MicroCents::from_usd_per_mtok(input),
        output_per_mtok: MicroCents::from_usd_per_mtok(output),
        context_window: 128_000,
        supports_tools: true,
        supports_vision: true,
        supports_chat: true,
        is_active: true,
        source: "scenario-simulation".into(),
        cache: Default::default(),
        long_context: None,
    };
    pricing.insert(model("mock/mock-premium", ModelTier::Premium, 10.0, 30.0));
    pricing.insert(model("mock/mock-model", ModelTier::Mid, 1.0, 3.0));
    pricing.insert(model("mock/mock-cheap", ModelTier::Cheap, 0.10, 0.40));
    pricing
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A refusal, not a warning: this binary writes fabricated usage records and creates
    // accounts with a shared known password. Neither belongs anywhere near real tenants,
    // so it runs only where AEGIS_ENV explicitly says development. It used to refuse the
    // literal "production" and nothing else — `prod`, the value the Dockerfile and the
    // deploy runbook set, went straight through — so it now reads AEGIS_ENV with the
    // gateway's own fail-closed parser (audit A-006).
    match aegis_gateway::config::Environment::from_env() {
        Ok(aegis_gateway::config::Environment::Dev) => {}
        Ok(other) => {
            return Err(format!(
                "refusing to seed scenario data outside development (AEGIS_ENV is {other:?})"
            )
            .into())
        }
        Err(e) => return Err(format!("refusing to seed scenario data: {e}").into()),
    }

    // Two modes, deliberately. With a database this seeds real tenants and writes real
    // usage records, so the dashboard has something to show. Without one it still drives
    // every request through the same pipeline and asserts the same expectations — the
    // engine is verified either way; only the persisted half needs Postgres.
    let db: Option<sqlx::PgPool> = match std::env::var("DATABASE_URL") {
        Ok(url) => {
            println!("connecting to {}", redact(&url));
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(8)
                .connect(&url)
                .await?;
            pool::migrate(&pool).await?;
            pool::maintain_partitions(&pool).await?;
            println!("migrations applied, usage partitions ready");
            Some(pool)
        }
        Err(_) => {
            println!(
                "NO DATABASE_URL — running in engine-verification mode.\n\
                 Every probe still goes through the real pipeline and is asserted, but no\n\
                 tenants and no usage records are persisted, so the dashboard will show\n\
                 nothing. Set DATABASE_URL to seed browsable data."
            );
            None
        }
    };

    // Real Redis when it is offered, so the cache tiers and rate limiter are exercised
    // against the thing production actually runs on rather than an in-process map.
    let store: Arc<dyn KvStore> = match std::env::var("REDIS_URL") {
        Ok(url) => match RedisStore::connect(&url).await {
            Ok(redis) => {
                println!("cache + counters: real Redis at {}", redact(&url));
                Arc::new(redis)
            }
            Err(e) => {
                println!("WARNING: REDIS_URL set but unreachable ({e}); falling back to in-memory");
                Arc::new(MemoryStore::new())
            }
        },
        Err(_) => {
            println!("cache + counters: in-memory (set REDIS_URL to exercise real Redis)");
            Arc::new(MemoryStore::new())
        }
    };

    let mock = Arc::new(MockProvider::new());
    let mut registry = ProviderRegistry::with_builtins();
    registry.register(Arc::clone(&mock) as Arc<dyn Provider>);

    let mut config = aegis_gateway::config::Config::for_tests();
    config
        .shared_provider_keys
        .insert("mock".into(), vec!["scenario-pooled-key".into()]);

    let state = AppState {
        db: db.clone(),
        store,
        config: Arc::new(config),
        providers: Arc::new(registry),
        pricing: Arc::new(std::sync::RwLock::new(PricingSnapshot::from_table(
            simulated_pricing(),
        ))),
        health: Arc::new(ProviderHealth::new()),
        ..AppState::for_tests()
    };

    let password_hash = aegis_gateway::crypto::hash_password(DEV_PASSWORD)?;
    let run_id = Uuid::new_v4().simple().to_string();
    let suffix = &run_id[..6];

    let mut totals = Totals::default();
    let mut logins: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for org_spec in scenario() {
        println!(
            "\n=== organisation: {} ({}) ===",
            org_spec.label, org_spec.plan
        );

        // The owner. Every org needs one before anything else can hang off it.
        let owner_email = format!("owner@{}-{suffix}.test", org_spec.label);
        let owner_id = match &db {
            Some(pool) => {
                let owner =
                    repo::create_user(pool, &owner_email, Some(&password_hash), Some("Org Owner"))
                        .await?;
                let org = repo::create_org_with_owner(
                    pool,
                    &format!("{} Ltd", capitalise(org_spec.label)),
                    &format!("{}-{suffix}", org_spec.label),
                    org_spec.plan,
                    owner.id,
                )
                .await?;
                repo::update_org_plan(
                    pool,
                    org.id,
                    org_spec.plan,
                    org_spec.savings_share_bp as i32,
                )
                .await?;
                logins.push(owner_email.clone());
                println!("  owner {owner_email}");
                Some((owner.id, org.id))
            }
            None => None,
        };
        // Without a database the identifiers are synthetic, which is all the pipeline
        // needs — every tenant boundary it enforces is keyed on these ids, not on rows.
        let org_id = owner_id.map(|(_, o)| o).unwrap_or_else(Uuid::new_v4);
        // The cache is org-scoped, so "is this the first person in this organisation to
        // run" decides whether the shared probe is a miss or a hit. Counted across
        // projects, because the cache does not stop at a project boundary either.
        let mut developers_seen_in_org = 0usize;

        for project_spec in &org_spec.projects {
            let team_id = match &db {
                Some(pool) => {
                    let team = repo::create_team(
                        pool,
                        org_id,
                        project_spec.name,
                        project_spec.budget_mc,
                        project_spec.routing_mode,
                    )
                    .await?;
                    println!("  project {} ({})", team.name, team.id);
                    team.id
                }
                None => {
                    println!("  project {}", project_spec.name);
                    Uuid::new_v4()
                }
            };

            for (index, (project_role, display_name)) in DEVELOPERS.iter().enumerate() {
                let email = format!(
                    "{}.{}@{}-{suffix}.test",
                    slug(display_name),
                    slug(project_spec.name),
                    org_spec.label
                );

                let dev_id = match (&db, owner_id) {
                    (Some(pool), Some((owner, _))) => {
                        let dev = repo::create_user(
                            pool,
                            &email,
                            Some(&password_hash),
                            Some(display_name),
                        )
                        .await?;
                        // Org-level role: a project lead is an ordinary org *member*,
                        // which is the whole point of project standing being a separate
                        // axis (docs/rbac.md).
                        repo::add_member(pool, org_id, dev.id, "member", Some(owner)).await?;
                        repo::add_team_member(pool, team_id, dev.id, project_role).await?;

                        // Each developer's own enforced allocation inside this project.
                        if let Some(tokens) = project_spec.allocation_tokens {
                            repo::create_budget(
                                pool,
                                repo::NewBudget {
                                    org_id,
                                    team_id: Some(team_id),
                                    api_key_id: None,
                                    user_id: Some(dev.id),
                                    region: None,
                                    period: "monthly",
                                    limit_mc: i64::MAX,
                                    limit_tokens: Some(tokens),
                                    hard_limit: true,
                                },
                            )
                            .await?;
                        }

                        // A key issued *to this person*, so every request they make
                        // attributes to them — this is what makes the per-member figures
                        // real rather than synthetic.
                        let generated = aegis_gateway::crypto::generate_api_key();
                        repo::create_api_key(
                            pool,
                            org_id,
                            Some(owner),
                            &format!("{display_name} · {}", project_spec.name),
                            &generated.prefix,
                            &generated.hash,
                            Some(team_id),
                            600,
                            None,
                            None,
                            None, // expires_at — scenario keys do not expire
                            Some(dev.id),
                            None,
                        )
                        .await?;
                        dev.id
                    }
                    _ => Uuid::new_v4(),
                };

                let auth = AuthContext::from_key(KeyContext {
                    api_key_id: Uuid::new_v4(),
                    org_id,
                    team_id: Some(team_id),
                    assigned_to_user_id: Some(dev_id),
                    rate_limit_per_minute: 600,
                    monthly_budget_mc: None,
                    allowed_models: None,
                    plan: org_spec.plan.to_string(),
                    savings_share_bp: org_spec.savings_share_bp as i32,
                    zero_retention: false,
                    org_region: "test".into(),
                    team_name: Some(project_spec.name.to_string()),
                    user_email: Some(email.clone()),
                    key_default_routing_mode: None,
                    team_default_routing_mode: project_spec.routing_mode.map(str::to_string),
                    org_default_routing_mode: None,
                });

                // Vary the upstream answer per developer so cache hits are provably hits
                // rather than two identical answers that happened to match.
                mock.set_behavior(MockBehavior::Succeed {
                    content: format!("Simulated answer for {display_name} ({index})."),
                    input_tokens: 900,
                    output_tokens: 180,
                });

                // Unique per person *and* per project, so one developer's probes never
                // accidentally answer another's — except the deliberately shared one.
                let seed = format!("{}-{}", slug(project_spec.name), slug(display_name));
                let (stats, probe_failures) = run_probes(
                    &state,
                    &auth,
                    db.as_ref(),
                    &seed,
                    developers_seen_in_org == 0,
                )
                .await?;
                developers_seen_in_org += 1;
                totals.absorb(&stats);
                for failure in &probe_failures {
                    failures.push(format!("{} / {display_name}: {failure}", project_spec.name));
                }
                println!(
                    "    {display_name:<14} [{project_role:^6}] {:>2} requests · {} cache hits · {} downgraded · {} compressed · saved {}{}",
                    stats.requests,
                    stats.cache_hits,
                    stats.downgraded,
                    stats.compressed,
                    stats.saved,
                    if probe_failures.is_empty() { "" } else { "  <-- FAILURES" }
                );
                if index == 0 && db.is_some() {
                    logins.push(email);
                }
            }
        }
    }

    println!("\n=== scenario complete ===");
    println!(
        "{} requests · {} cache hits · {} downgraded · {} compressed · gross savings {}",
        totals.requests, totals.cache_hits, totals.downgraded, totals.compressed, totals.saved
    );

    if failures.is_empty() {
        println!(
            "\nALL CAPABILITY ASSERTIONS PASSED across every organisation, project and developer:"
        );
        println!("  · simple questions downgraded to a cheaper tier");
        println!("  · complex reasoning never downgraded (the quality guarantee)");
        println!("  · identical repeats served from cache at zero cost");
        println!("  · tool-carrying requests cached, with tools in the fingerprint");
        println!("  · temperature 0.9 never replayed from cache");
        println!("  · noisy tool output compressed before dispatch");
    } else {
        println!("\n{} ASSERTION FAILURES:", failures.len());
        for failure in &failures {
            println!("  FAIL {failure}");
        }
    }

    if db.is_some() {
        println!("\nSign in at the dashboard with any of these (password: {DEV_PASSWORD}):");
        for login in logins.iter().take(8) {
            println!("  {login}");
        }
    } else {
        println!(
            "\nNo data was persisted (engine-verification mode). Set DATABASE_URL and re-run \
             to seed browsable tenants, logs and analytics."
        );
    }

    // A failing capability must fail the process, so this can be wired into CI or a
    // pre-deploy gate rather than relying on somebody reading the output.
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("{} capability assertions failed", failures.len()).into())
    }
}

#[derive(Default)]
struct Totals {
    requests: u64,
    cache_hits: u64,
    downgraded: u64,
    compressed: u64,
    saved: MicroCents,
}

impl Totals {
    fn absorb(&mut self, other: &Totals) {
        self.requests += other.requests;
        self.cache_hits += other.cache_hits;
        self.downgraded += other.downgraded;
        self.compressed += other.compressed;
        self.saved = MicroCents(self.saved.as_i64() + other.saved.as_i64());
    }
}

/// Drive one developer's probes through the real pipeline, assert what each is meant to
/// demonstrate, and persist the outcome when a database is configured.
///
/// Returns the tally and any assertion failures — a failure is a capability that has
/// stopped working, and is far more valuable than the numbers next to it.
async fn run_probes(
    state: &AppState,
    auth: &AuthContext,
    db: Option<&sqlx::PgPool>,
    seed: &str,
    first_in_org: bool,
) -> Result<(Totals, Vec<String>), Box<dyn std::error::Error>> {
    let mut stats = Totals::default();
    let mut failures = Vec::new();

    for probe in probes_for(seed, first_in_org, "mock/mock-premium") {
        let runs = if probe.repeat { 2 } else { 1 };
        for run in 0..runs {
            let expected = if run == 0 {
                probe.expect
            } else {
                probe.expect_repeat.unwrap_or(probe.expect)
            };

            let outcome = match execute_with_headroom(
                state,
                auth,
                probe.request.clone(),
                RoutingHint::Auto,
                None,
                aegis_gateway::cache::v2::CacheControl::default(),
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(e) => {
                    // A refusal is a legitimate outcome (a breached allocation, say) but
                    // never for these probes — report it rather than swallowing it.
                    failures.push(format!("{} — refused: {e}", probe.label));
                    continue;
                }
            };

            let hit = outcome.cache.is_hit();
            let downgraded = outcome.served_model != outcome.requested_model;
            let compressed = outcome.tokens_saved_by_compression > 0;

            let satisfied = match expected {
                Expect::Downgraded => downgraded,
                Expect::NotDowngraded => !downgraded,
                Expect::CacheHit => hit,
                Expect::ProviderCall => !hit,
                Expect::Compressed => compressed,
            };
            if !satisfied {
                failures.push(format!(
                    "{} — expected {expected:?}, got served={} cache={} compressed={}",
                    probe.label,
                    outcome.served_model,
                    outcome.cache.as_str(),
                    outcome.tokens_saved_by_compression
                ));
            }

            stats.requests += 1;
            if hit {
                stats.cache_hits += 1;
            }
            if downgraded {
                stats.downgraded += 1;
            }
            if compressed {
                stats.compressed += 1;
            }
            stats.saved = MicroCents(stats.saved.as_i64() + outcome.savings.gross_savings.as_i64());

            // Persist exactly what the HTTP handler would, so every dashboard figure is
            // computed from the same record shape production writes.
            if let Some(pool) = db {
                let mut event = outcome.usage_event(auth, 200, &state.config.region);
                event.user_id = auth.user_id;
                repo::insert_usage_record(pool, &event).await?;
            }
        }
    }

    Ok((stats, failures))
}

fn capitalise(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn slug(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Never print a connection string with its password intact.
fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(scheme_end), Some(at)) if at > scheme_end => {
            format!("{}://***{}", &url[..scheme_end], &url[at..])
        }
        _ => url.to_string(),
    }
}
