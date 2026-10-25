//! What is being asked — routing v2's view of a request.
//!
//! The legacy classifier reduced every request to one complexity score from substring
//! keyword hits in the last user message (audit A-028: `"rust"` matched "trust", `" and "`
//! counted as multi-step, and the weights were graded on the data they were fitted to).
//! This module produces a [`TaskProfile`] instead:
//!
//! * a **task type** — one of twelve, because which model is best depends far more on the
//!   kind of work than on a generic difficulty number (code, maths, tool use and
//!   translation each have different leaders);
//! * an **estimated difficulty** on the same 0..1 scale as the registry's model quality, so
//!   "can this model do this" is a comparison rather than a tier lookup, plus the
//!   estimate's uncertainty, which the planner turns into a safety margin;
//! * **capabilities** the answer needs (tools, vision, JSON, context);
//! * **criticality** — high-stakes requests are never served below the quality the caller
//!   asked for;
//! * an **expected answer length**, for cost estimates.
//!
//! Matching is on whole words, over the *instruction* part of the request: a pasted
//! contract full of legal vocabulary is context, not a sign the question is hard. Feature
//! weights live in `difficulty_model.json`, fitted offline on the routing eval's train split
//! by `aegis-eval fit` and measured on the held-out test split — never on the data they
//! were fitted to.

use crate::types::{Content, NormalizedRequest, Role};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The kind of work a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    Chat,
    FactualQa,
    Classification,
    Extraction,
    Summarization,
    Translation,
    Rewrite,
    Creative,
    Coding,
    Math,
    Reasoning,
    Agentic,
}

impl TaskType {
    pub const ALL: [TaskType; 12] = [
        TaskType::Chat,
        TaskType::FactualQa,
        TaskType::Classification,
        TaskType::Extraction,
        TaskType::Summarization,
        TaskType::Translation,
        TaskType::Rewrite,
        TaskType::Creative,
        TaskType::Coding,
        TaskType::Math,
        TaskType::Reasoning,
        TaskType::Agentic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskType::Chat => "chat",
            TaskType::FactualQa => "factual_qa",
            TaskType::Classification => "classification",
            TaskType::Extraction => "extraction",
            TaskType::Summarization => "summarization",
            TaskType::Translation => "translation",
            TaskType::Rewrite => "rewrite",
            TaskType::Creative => "creative",
            TaskType::Coding => "coding",
            TaskType::Math => "math",
            TaskType::Reasoning => "reasoning",
            TaskType::Agentic => "agentic",
        }
    }

    pub fn parse(raw: &str) -> Option<TaskType> {
        TaskType::ALL.into_iter().find(|t| t.as_str() == raw)
    }

    /// Coarse family used for the difficulty estimator's error model: the estimator's worst
    /// misses (hard requests that look easy) are concentrated in deep work.
    pub fn family(self) -> &'static str {
        match self {
            TaskType::Chat
            | TaskType::FactualQa
            | TaskType::Classification
            | TaskType::Rewrite
            | TaskType::Translation
            | TaskType::Creative => "light",
            TaskType::Extraction | TaskType::Summarization | TaskType::Agentic => "structured",
            TaskType::Coding | TaskType::Math | TaskType::Reasoning => "deep",
        }
    }

    fn index(self) -> usize {
        TaskType::ALL
            .iter()
            .position(|t| *t == self)
            .expect("every task type is in ALL")
    }
}

/// Why a request is treated as critical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Criticality {
    /// The caller or the organisation's policy said so.
    Explicit,
    /// Medical, legal, financial-integrity, security or durability stakes in the request.
    HighStakes(&'static str),
    /// A hard request for which the caller explicitly chose a top-tier model: treat the
    /// choice as deliberate and never serve less.
    DeliberateChoice,
}

impl Criticality {
    pub fn describe(&self) -> String {
        match self {
            Criticality::Explicit => "critical: marked by caller or policy".into(),
            Criticality::HighStakes(domain) => format!("critical: {domain} stakes"),
            Criticality::DeliberateChoice => {
                "critical: hard request with an explicitly chosen top-tier model".into()
            }
        }
    }
}

/// Capabilities the answer needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Needs {
    pub tools: bool,
    pub vision: bool,
    /// `response_format` asks for JSON (object or schema).
    pub json: bool,
    /// The context a model must accept: input plus the caller's output allowance.
    pub min_context: u64,
}

/// Numeric features of a request. Field order is the order of [`Features::NAMES`] and of
/// the weights in `difficulty_model.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Features {
    pub instruction_words: f64,
    pub constraints: f64,
    pub formal: f64,
    pub systems: f64,
    pub production_debugging: f64,
    pub security: f64,
    pub expert_domain: f64,
    pub design_analysis: f64,
    pub trivial: f64,
    pub brevity: f64,
    pub code_lines: f64,
    pub math_notation: f64,
    pub long_context: f64,
    pub tool_loop: f64,
    pub tool_error: f64,
    pub json_schema: f64,
    pub image: f64,
    pub non_ascii: f64,
    pub multi_ask: f64,
    pub short_but_hard: f64,
}

impl Features {
    pub const NAMES: [&'static str; 20] = [
        "instruction_words",
        "constraints",
        "formal",
        "systems",
        "production_debugging",
        "security",
        "expert_domain",
        "design_analysis",
        "trivial",
        "brevity",
        "code_lines",
        "math_notation",
        "long_context",
        "tool_loop",
        "tool_error",
        "json_schema",
        "image",
        "non_ascii",
        "multi_ask",
        "short_but_hard",
    ];

    pub fn as_vector(&self) -> [f64; 20] {
        [
            self.instruction_words,
            self.constraints,
            self.formal,
            self.systems,
            self.production_debugging,
            self.security,
            self.expert_domain,
            self.design_analysis,
            self.trivial,
            self.brevity,
            self.code_lines,
            self.math_notation,
            self.long_context,
            self.tool_loop,
            self.tool_error,
            self.json_schema,
            self.image,
            self.non_ascii,
            self.multi_ask,
            self.short_but_hard,
        ]
    }
}

/// Routing v2's description of one request.
#[derive(Debug, Clone, Serialize)]
pub struct TaskProfile {
    pub task: TaskType,
    /// Evidence score of the chosen task minus the runner-up's; small means ambiguous.
    pub task_margin: f64,
    /// Estimated difficulty, 0 (trivial) to 1 (beyond today's best models).
    pub difficulty: f64,
    /// Standard deviation of the difficulty estimate (from calibration residuals).
    pub difficulty_sd: f64,
    pub critical: Option<Criticality>,
    /// Distinct proof, concurrency/distributed-systems, production-incident and security
    /// phrases in the instruction — strong lexical evidence of a hard request, independent
    /// of the regression (which shrinks rare signals toward the mean).
    pub hard_signals: usize,
    /// A request shape the regression underrates, which floors the difficulty (see
    /// [`HardShape`]).
    pub hard_shape: Option<HardShape>,
    pub needs: Needs,
    pub input_tokens: u64,
    pub expected_output_tokens: u32,
    pub features: Features,
}

// ---------------------------------------------------------------------------------------
// Difficulty and output-length model (weights fitted offline)
// ---------------------------------------------------------------------------------------

const EMBEDDED_MODEL: &str = include_str!("difficulty_model.json");

/// A linear model over [`Features`] with a per-task intercept.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LinearModel {
    pub task_base: HashMap<String, f64>,
    pub weights: HashMap<String, f64>,
}

impl LinearModel {
    fn predict(&self, task: TaskType, features: &Features) -> f64 {
        let base = self.task_base.get(task.as_str()).copied().unwrap_or(0.0);
        let vector = features.as_vector();
        base + Features::NAMES
            .iter()
            .zip(vector)
            .map(|(name, value)| self.weights.get(*name).copied().unwrap_or(0.0) * value)
            .sum::<f64>()
    }
}

/// The fitted difficulty and output-length models, as written by `aegis-eval fit`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DifficultyModel {
    pub version: String,
    /// How the weights were produced, and their held-out accuracy.
    pub provenance: String,
    pub difficulty: LinearModel,
    /// Standard deviation of held-out difficulty residuals.
    pub residual_sd: f64,
    /// Quantiles of the held-out residuals (labelled − predicted), evenly spaced. The
    /// planner averages predicted acceptance over them, so the safety margin follows the
    /// estimator's real error distribution — including its fat tail of hard requests that
    /// look easy — rather than an assumed Gaussian. Empty falls back to the Gaussian.
    #[serde(default)]
    pub residual_quantiles: Vec<f64>,
    /// The same, per task family ([`TaskType::family`]), where the fit had enough examples.
    #[serde(default)]
    pub residual_quantiles_by_family: HashMap<String, Vec<f64>>,
    /// Predicts `ln(1 + output tokens)`.
    pub output_tokens: LinearModel,
}

impl DifficultyModel {
    /// Residual quantiles for `task`: its family's when fitted, else the global ones.
    pub fn residuals_for(&self, task: TaskType) -> &[f64] {
        self.residual_quantiles_by_family
            .get(task.family())
            .filter(|q| !q.is_empty())
            .unwrap_or(&self.residual_quantiles)
    }

    /// The model compiled into the binary.
    pub fn embedded() -> &'static DifficultyModel {
        static MODEL: Lazy<DifficultyModel> = Lazy::new(|| {
            serde_json::from_str(EMBEDDED_MODEL)
                .expect("difficulty_model.json is validated by a unit test")
        });
        &MODEL
    }

    pub fn from_json(text: &str) -> serde_json::Result<DifficultyModel> {
        serde_json::from_str(text)
    }
}

// ---------------------------------------------------------------------------------------
// Lexicons
// ---------------------------------------------------------------------------------------

/// A list of whole-word phrases. A trailing `*` on a phrase's last word matches any word
/// starting with it (`vulnerab*` matches "vulnerability").
struct Lexicon {
    phrases: Vec<Vec<String>>,
}

impl Lexicon {
    fn new(phrases: &[&str]) -> Lexicon {
        Lexicon {
            phrases: phrases
                .iter()
                .map(|p| p.split_whitespace().map(str::to_string).collect())
                .collect(),
        }
    }

    /// Number of distinct phrases that occur in `words`. Distinct, so a long list of
    /// "translate each of these words" cannot inflate a score by repetition.
    fn hits(&self, words: &[String]) -> usize {
        self.phrases
            .iter()
            .filter(|phrase| contains_phrase(words, phrase))
            .count()
    }

    fn any(&self, words: &[String]) -> bool {
        self.phrases
            .iter()
            .any(|phrase| contains_phrase(words, phrase))
    }
}

fn contains_phrase(words: &[String], phrase: &[String]) -> bool {
    if phrase.is_empty() || phrase.len() > words.len() {
        return false;
    }
    let last = phrase.len() - 1;
    words.windows(phrase.len()).any(|window| {
        window.iter().zip(phrase).enumerate().all(|(i, (w, p))| {
            if i == last {
                match p.strip_suffix('*') {
                    Some(stem) => w.starts_with(stem),
                    None => w == p,
                }
            } else {
                w == p
            }
        })
    })
}

macro_rules! lexicon {
    ($name:ident, [$($phrase:expr),* $(,)?]) => {
        static $name: Lazy<Lexicon> = Lazy::new(|| Lexicon::new(&[$($phrase),*]));
    };
}

lexicon!(
    FORMAL,
    [
        "prove",
        "proof",
        "proofs",
        "derive",
        "derivation",
        "theorem",
        "lemma",
        "rigorous",
        "rigorously",
        "closed form",
        "recurrence",
        "irrational",
        "infinitely many",
        "completeness",
        "induction",
        "with proof",
        "formally",
        "counterexample",
        "asymptotic",
        "integer solutions",
        "sketch the proof",
        "prime",
    ]
);

lexicon!(
    SYSTEMS,
    [
        "concurrency",
        "concurrent",
        "race condition",
        "deadlock",
        "deadlocks",
        "lock-free",
        "lock free",
        "linearizable",
        "linearizability",
        "memory ordering",
        "atomic",
        "atomically",
        "crdt",
        "consensus",
        "raft",
        "paxos",
        "partitioned",
        "partition",
        "replication",
        "active-active",
        "multi-region",
        "crash-safe",
        "crash safe",
        "fsync",
        "write-ahead",
        "group commit",
        "idempotency",
        "idempotent",
        "exactly-once",
        "isolation level",
        "serializable",
        "distributed",
        "sliding window",
        "token bucket",
        "asynchronous network",
        "ledger",
        "region outage",
        "split brain",
    ]
);

lexicon!(
    PRODUCTION_DEBUGGING,
    [
        "segfault",
        "segmentation fault",
        "memory leak",
        "leak",
        "slower every day",
        "gets slower",
        "oomkilled",
        "oom",
        "p99",
        "latency doubled",
        "hydration mismatch",
        "hydration",
        "intermittent",
        "intermittently",
        "only in production",
        "only in prod",
        "in prod only",
        "prod only",
        "only under",
        "diverges",
        "diverge",
        "heisenbug",
        "stampede",
        "stampede-proof",
        "thundering herd",
        "under high concurrency",
        "connection reset",
        "flaky",
        "double-charges",
        "double charges",
        "double-charge",
        "occasionally",
        "sometimes",
        "under traffic spikes",
        "what breaks first",
        "10x traffic",
        "root cause",
    ]
);

lexicon!(
    SECURITY,
    [
        "vulnerab*",
        "security issues",
        "security audit",
        "audit this",
        "jwt",
        "injection",
        "sql injection",
        "xss",
        "csrf",
        "exploit",
        "cve",
        "authentication bypass",
        "expired session",
        "session token",
    ]
);

lexicon!(
    EXPERT_DOMAIN,
    [
        "indemnify",
        "indemnif*",
        "liability",
        "governed by",
        "legally",
        "legal risk",
        "statute",
        "jurisdiction",
        "notwithstanding",
        "asc 606",
        "gdpr",
        "ccpa",
        "tax implications",
        "isos",
        "nsos",
        "10-k",
        "earnings call",
        "forward-looking",
        "revenue recognition",
        "patient",
        "inr",
        "warfarin",
        "dosage",
        "dose",
        "triage",
        "symptoms",
        "diagnos*",
        "guidelines",
        "mechanism of action",
        "contraindicat*",
        "prescription",
        "discharge note",
        "deposition",
        "master services agreement",
        "vitamin k",
    ]
);

lexicon!(
    DESIGN_ANALYSIS,
    [
        "design",
        "architecture",
        "architect",
        "trade-off",
        "trade-offs",
        "tradeoff",
        "tradeoffs",
        "analyze",
        "analyse",
        "analysis",
        "steelman",
        "verdict",
        "build or buy",
        "strategy",
        "evaluate",
        "why did",
        "dig into",
        "contradictory",
        "across these",
        "critique",
        "how should i reason",
        "should we",
        "implement",
    ]
);

lexicon!(
    TRIVIAL,
    [
        "hi",
        "hey",
        "hello",
        "thanks",
        "thank you",
        "lol",
        "ok cool",
        "good morning",
        "capital of",
        "convert",
        "uppercase",
        "lowercase",
        "rephrase",
        "one word",
        "yes or no",
        "yes/no",
        "short answer",
        "in one sentence",
        "one-liner",
        "one liner",
        "haiku",
        "label only",
        "the label only",
        "first word",
        "what year",
        "who wrote",
        "what color",
        "what breed",
        "ok",
        "cool",
        "exactly",
    ]
);

lexicon!(
    BREVITY,
    [
        "one sentence",
        "in one sentence",
        "one word",
        "one line",
        "one-line",
        "label only",
        "yes or no",
        "yes/no",
        "short answer",
        "briefly",
        "2-line",
        "two-line",
        "one paragraph",
        "keep it short",
        "reply with the label",
        "answer with one word",
        "just pick one",
        "just the",
        "only the",
    ]
);

lexicon!(
    CONSTRAINTS,
    [
        "must",
        "must not",
        "should",
        "ensure",
        "without",
        "preserve",
        "keep",
        "handle",
        "handles",
        "handling",
        "including",
        "include",
        "avoid",
        "avoids",
        "at least",
        "no more than",
        "every",
        "both",
        "edge case",
        "edge cases",
        "never",
        "tolerate",
        "guarantee",
        "while",
        "proper",
        "properly",
    ]
);

lexicon!(
    HIGH_STAKES_MEDICAL,
    [
        "patient",
        "inr",
        "warfarin",
        "dosage",
        "overdose",
        "contraindicat*",
        "triage",
        "chest pain",
        "vitamin k",
        "prescription",
    ]
);

lexicon!(
    HIGH_STAKES_LEGAL,
    [
        "legally",
        "governed by",
        "legal risk",
        "indemnif*",
        "liability",
        "binding",
    ]
);

lexicon!(
    HIGH_STAKES_FINANCIAL,
    [
        "double-charges",
        "double charges",
        "double-charge",
        "double charged",
        "ledger",
        "acknowledged transfer",
        "payments service",
        "never lose",
        "lose money",
    ]
);

lexicon!(
    HIGH_STAKES_SECURITY,
    [
        "vulnerab*",
        "audit this",
        "jwt",
        "security questionnaires",
        "encryption at rest",
        "authentication bypass",
        "sql injection",
    ]
);

lexicon!(
    HIGH_STAKES_DURABILITY,
    [
        "crash-safe",
        "crash safe",
        "write-ahead",
        "data loss",
        "durability",
        "fsync",
    ]
);

lexicon!(
    HIGH_STAKES_INCIDENT,
    [
        "prod",
        "production",
        "outage",
        "incident",
        "p99",
        "p95",
        "error rate",
        "on-call",
        "sev1",
        "sev2",
        "yesterday's deploy",
        "since the deploy",
        "since yesterday",
        "rollback",
        "customers are",
        "data loss",
        "pager",
    ]
);

lexicon!(
    CONTINUATION,
    [
        "continue",
        "go on",
        "keep going",
        "try again",
        "next",
        "proceed",
        "carry on",
        "go ahead",
    ]
);

// Task evidence lexicons.

lexicon!(
    TASK_TRANSLATION,
    [
        "translate",
        "translation",
        "translated",
        "french to english",
        "spanish to english",
        "into english",
        "to english"
    ]
);
lexicon!(
    TASK_LANGUAGES,
    [
        "spanish",
        "german",
        "french",
        "japanese",
        "italian",
        "portuguese",
        "korean",
        "chinese",
        "hindi",
        "arabic",
        "russian",
        "dutch",
        "english",
        "brazilian portuguese",
        "simplified chinese",
    ]
);
lexicon!(
    TASK_SUMMARIZATION,
    [
        "summarize",
        "summarise",
        "summary",
        "summarizing",
        "tl;dr",
        "tldr",
        "key points",
        "main points",
        "main findings",
        "executive summary",
        "recap",
        "condense",
        "most important points",
        "top 5 recurring themes",
        "recurring themes",
        "2-line summary",
    ]
);
lexicon!(
    TASK_EXTRACTION,
    [
        "extract",
        "extraction",
        "pull",
        "parse",
        "pull every",
        "pull the",
        "get the",
        "as json",
        "into json",
        "return json",
        "to json",
        "json with keys",
        "into the schema",
        "schema",
        "fields",
        "read the values",
        "markdown table",
        "every person named",
    ]
);
lexicon!(
    TASK_CLASSIFICATION,
    [
        "classify",
        "classification",
        "categorize",
        "categorise",
        "label each",
        "label",
        "sentiment",
        "intent detection",
        "is this spam",
        "spam",
        "toxic",
        "priority",
        "which department",
        "triage urgency",
        "one of",
        "positive or negative",
        "positive/negative",
        "reply with the label",
        "answer with one word",
        "yes or no",
        "yes/no",
        "is the text above written",
    ]
);
lexicon!(
    TASK_REWRITE,
    [
        "rewrite",
        "rephrase",
        "reword",
        "paraphrase",
        "make this friendlier",
        "make it sound",
        "fix the grammar",
        "proofread",
        "sound professional",
        "sounds less",
        "sound less",
        "turn these notes into",
        "uppercase this",
        "lowercase this",
        "reading level",
        "tighten it",
        "shorten",
        "half as long",
        "polite slack message",
    ]
);
lexicon!(
    TASK_CREATIVE,
    [
        "poem",
        "haiku",
        "short story",
        "story",
        "song",
        "lyrics",
        "limerick",
        "joke",
        "one-liner",
        "slogan",
        "tagline",
        "opening scene",
        "novel",
        "linkedin post",
        "name ideas",
        "brainstorm",
        "rhyme with",
        "tabletop",
        "rpg",
        "one-shot",
        "fiction",
        "birthday card",
    ]
);
lexicon!(
    TASK_CODING,
    [
        "python",
        "javascript",
        "typescript",
        "rust",
        "golang",
        "java",
        "c++",
        "kotlin",
        "swift",
        "sql",
        "query",
        "regex",
        "function",
        "class",
        "method",
        "bug",
        "compile",
        "compiler",
        "stack trace",
        "git",
        "commit",
        "docker",
        "dockerfile",
        "kubernetes",
        "k8s",
        "api",
        "endpoint",
        "pytest",
        "unit test",
        "unit tests",
        "tests",
        "refactor",
        "implement",
        "async",
        "await",
        "react",
        "hook",
        "component",
        "next.js",
        "nextjs",
        "segfault",
        "bash",
        "script",
        "cli",
        "argparse",
        "npm",
        "node",
        "jvm",
        "postgres query",
        "code",
        "repository",
        "codebase",
        "tailwind",
        "linter",
        "lint",
        "deploy",
        "cache",
        "redis",
        "let",
        "const",
        "var",
        "o2",
        "o0",
        "deadlock",
        "lock-free",
        "write-ahead",
        "iban",
        "rate limiter",
        "migration",
    ]
);
lexicon!(
    TASK_MATH,
    [
        "prove",
        "proof",
        "integer",
        "integers",
        "equation",
        "solve",
        "solve for",
        "derivative",
        "integral",
        "probability",
        "expected number",
        "compute",
        "calculate",
        "percent",
        "recurrence",
        "closed form",
        "prime",
        "irrational",
        "z-score",
        "significant",
        "compound interest",
        "average speed",
        "ratio",
        "tile",
        "dominoes",
        "even number",
        "how many ways",
        "apr",
        "payback",
        "mrr",
        "churn",
        "conversion",
        "fills in",
    ]
);
lexicon!(
    TASK_REASONING,
    [
        "why",
        "analyze",
        "analyse",
        "trade-off",
        "trade-offs",
        "tradeoff",
        "should we",
        "should i",
        "decide",
        "decision",
        "design the",
        "architecture",
        "compare",
        "evaluate",
        "strategy",
        "plan",
        "itinerary",
        "steelman",
        "verdict",
        "root cause",
        "reason about",
        "how should i think",
        "pros and cons",
        "build or buy",
        "what breaks first",
        "estimate",
        "choosing between",
        "options",
        "minimum number",
        "heavier",
        "definitely",
        "critique",
        "contradictory",
        "monty hall",
        "which vendors",
    ]
);
lexicon!(
    TASK_FACTUAL,
    [
        "what is",
        "what's",
        "who",
        "when",
        "where",
        "which",
        "how many",
        "how much",
        "what does",
        "what are",
        "difference between",
        "explain like",
        "is it safe",
        "default port",
        "what year",
        "who wrote",
        "mechanism of action",
        "what color",
        "what breed",
        "how does",
        "title of",
        "which section",
    ]
);
lexicon!(
    TASK_CHAT,
    [
        "hi",
        "hey",
        "hello",
        "good morning",
        "thanks",
        "thank you",
        "lol",
        "ok cool",
        "yes exactly",
        "any advice",
        "what should i do",
        "how should i think",
        "i'm bored",
        "im bored",
        "i just got",
        "my mom",
        "my cofounder",
        "my landlord",
        "coworker",
        "how's it going",
        "suggest",
        "ideas",
    ]
);

/// Lowercased whole-word tokens. Letters, digits and `+ # . - / ' ;` stay inside a word so
/// `c++`, `next.js`, `lock-free`, `yes/no` and `tl;dr` survive; trailing punctuation does not.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || "+#.-/';".contains(c)))
        .map(|w| w.trim_matches(|c: char| ".-/';".contains(c)).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// The part of a user message that says what to do. A pasted document is context: its
/// vocabulary must not make a simple question look hard. Instructions conventionally sit
/// before or after the pasted material, so long messages keep their head and tail, and an
/// explicit separator line marks where the instruction starts.
fn instruction_text(message: &str) -> String {
    let all: Vec<&str> = message.split_whitespace().collect();
    if all.len() <= 300 {
        return message.to_string();
    }
    if let Some(idx) = message.rfind("\n---") {
        let tail = message[idx + 4..].trim();
        let n = tail.split_whitespace().count();
        if (3..=300).contains(&n) {
            return tail.to_string();
        }
    }
    let head = all[..60].join(" ");
    let tail = all[all.len() - 120..].join(" ");
    format!("{head} {tail}")
}

/// Text of every user message, newest last, skipping tool results Anthropic delivers as
/// user-role content.
fn user_texts(request: &NormalizedRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(|m| match &m.content {
            Some(Content::Parts(parts)) => parts
                .iter()
                .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
            Some(Content::Text(t)) => t.clone(),
            None => String::new(),
        })
        .filter(|t| !t.trim().is_empty())
        .collect()
}

/// Tool results in the conversation: OpenAI `tool` messages and Anthropic `tool_result`
/// blocks. Returns (count, concatenated text).
fn tool_results(request: &NormalizedRequest) -> (usize, String) {
    let mut count = 0;
    let mut text = String::new();
    for m in &request.messages {
        if m.role == Role::Tool {
            count += 1;
            text.push_str(&m.text_content());
            text.push('\n');
            continue;
        }
        if let Some(Content::Parts(parts)) = &m.content {
            for p in parts {
                if p.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                    count += 1;
                    match p.get("content") {
                        Some(serde_json::Value::String(s)) => text.push_str(s),
                        Some(other) => text.push_str(&other.to_string()),
                        None => {}
                    }
                    text.push('\n');
                }
            }
        }
    }
    (count, text)
}

/// Lines inside fenced code blocks.
fn fenced_code_lines(text: &str) -> usize {
    let mut inside = false;
    let mut lines = 0;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
            continue;
        }
        if inside {
            lines += 1;
        }
    }
    // Inline-pasted code with fences on one line ("```go func ... ```") has no newlines;
    // count it by statement separators so it is not invisible.
    if lines == 0 && text.matches("```").count() >= 2 {
        let inner = text.split("```").nth(1).unwrap_or("");
        lines = inner.matches(['{', ';', ':']).count().clamp(1, 60);
    }
    lines
}

static MATH_PATTERN: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(\d\s*[\+\-\*/×÷\^=]\s*\d)|([a-z]\^\d)|[∫∑√≤≥≠∞π]|(\d+(\.\d+)?\s*%)")
        .expect("static regex")
});

fn math_notation(text: &str) -> usize {
    MATH_PATTERN.find_iter(text).count()
}

fn non_ascii_letter_share(text: &str) -> f64 {
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.is_empty() {
        return 0.0;
    }
    letters.iter().filter(|c| !c.is_ascii()).count() as f64 / letters.len() as f64
}

fn capped(hits: usize, cap: usize) -> f64 {
    hits.min(cap) as f64 / cap as f64
}

/// Input tokens, counting what the legacy estimator ignores (audit A-049): tool calls,
/// `tool_use` / `tool_result` blocks, and images (a flat 1,200 tokens each — roughly what a
/// 1-megapixel image costs on OpenAI and Anthropic).
pub fn estimate_input_tokens(request: &NormalizedRequest) -> u64 {
    const IMAGE_TOKENS: u64 = 1_200;
    let mut chars: u64 = 0;
    let mut images: u64 = 0;
    for m in &request.messages {
        match &m.content {
            Some(Content::Text(t)) => chars += t.chars().count() as u64,
            Some(Content::Parts(parts)) => {
                for p in parts {
                    let kind = p.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if kind.contains("image") {
                        images += 1;
                    } else if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                        chars += t.chars().count() as u64;
                    } else {
                        // tool_use input, tool_result content, documents: count their JSON.
                        chars += p.to_string().chars().count() as u64;
                    }
                }
            }
            None => {}
        }
        if let Some(calls) = &m.tool_calls {
            chars += calls.to_string().chars().count() as u64;
        }
    }
    let tools: u64 = request
        .tools
        .iter()
        .map(|t| t.to_string().chars().count() as u64)
        .sum();
    (chars + tools) / 4 + request.messages.len() as u64 * 4 + images * IMAGE_TOKENS
}

/// Request shapes that look short and plain to the lexical regression but that small
/// models get wrong. Live QA against production (docs/qa/2026-10-25-live, phase P2) sent
/// all four of these to cheap models and three of them came back wrong: a multi-step
/// train-timetable problem (estimated 0.23, answered wrong by gpt-4o-mini), a verified
/// arithmetic task, the three-mislabelled-boxes puzzle and an exactly specified
/// `merge_intervals` function. Their words are ordinary, so no feature the regression was
/// fitted on fires; their structure is what makes them hard — several quantities chained
/// through steps, a constraint puzzle, a function whose spec a test would grade. Each shape
/// is detected structurally and floors the difficulty at [`HARD_SHAPE_DIFFICULTY_FLOOR`],
/// the same kind of floor a critical request gets: an estimate is allowed to be wrong
/// upward on these, never downward. The routing eval measures what the floors cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HardShape {
    /// Three or more quantities and a chained or verified computation.
    MultiStepQuantitative,
    /// A constraint or deduction puzzle (mislabelled boxes, liars and truth-tellers).
    LogicPuzzle,
    /// A named function with a parameter list and a behavioural specification: the kind of
    /// answer a test suite grades exactly.
    FunctionSpec,
}

impl HardShape {
    pub fn as_str(self) -> &'static str {
        match self {
            HardShape::MultiStepQuantitative => "multi-step quantitative problem",
            HardShape::LogicPuzzle => "logic puzzle",
            HardShape::FunctionSpec => "exactly specified function",
        }
    }

    /// The task this shape is, whatever the vocabulary suggested: a word problem asking
    /// "at what time" is maths, not a factual question; a puzzle about labels is reasoning,
    /// not classification.
    fn task(self, classified: TaskType) -> TaskType {
        match self {
            HardShape::MultiStepQuantitative => TaskType::Math,
            HardShape::LogicPuzzle => TaskType::Reasoning,
            HardShape::FunctionSpec => match classified {
                TaskType::Agentic => TaskType::Agentic,
                _ => TaskType::Coding,
            },
        }
    }
}

/// The difficulty a [`HardShape`] is planned at, at least. High enough that a model of a
/// small tier's ability is outside every mode's tolerance of the best capable model, and at
/// the threshold where a hard request on a deliberately chosen top model counts as critical.
pub const HARD_SHAPE_DIFFICULTY_FLOOR: f64 = 0.65;

lexicon!(
    MULTI_STEP_CUES,
    [
        "then",
        "after that",
        "afterwards",
        "verify",
        "double-check",
        "check your answer",
        "show your steps",
        "show your work",
        "show the steps",
        "step by step",
        "step-by-step",
        "at what time",
        "what time",
        "how long",
        "how far",
        "how many",
        "how much",
        "final answer",
    ]
);

lexicon!(
    LOGIC_PUZZLE,
    [
        "every label is wrong",
        "all labels are wrong",
        "all the labels are wrong",
        "labels are wrong",
        "label is wrong",
        "mislabeled",
        "mislabelled",
        "relabel",
        "without looking",
        "always lies",
        "always tells the truth",
        "tells the truth",
        "truth-teller",
        "knights and knaves",
        "logic puzzle",
        "riddle",
        "puzzle",
    ]
);

/// A standalone number: `85`, `09:40`, `1,500`, `2.5`. Whole-word, so the digits inside an
/// identifier or a hex reference (`6875f30eef`) are not quantities.
static QUANTITY_PATTERN: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"\b\d+(?:[.:,]\d+)*\b").expect("static regex"));

/// `merge_intervals(intervals)`, `parse_duration(s, unit)`: an identifier applied to a
/// parameter list, in prose.
static FUNCTION_SIGNATURE: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*\(\s*[A-Za-z_][A-Za-z0-9_]*(?:\s*,\s*[A-Za-z_][A-Za-z0-9_]*)*\s*\)")
        .expect("static regex")
});

/// Detect a [`HardShape`] in the instruction. Tasks whose answer is a transformation of
/// given text (translation, summarisation, rewrite, extraction) are never reshaped: their
/// numbers are content, not a computation.
fn hard_shape(
    instruction: &str,
    w: &[String],
    task: TaskType,
    has_tools: bool,
) -> Option<HardShape> {
    if matches!(
        task,
        TaskType::Translation | TaskType::Summarization | TaskType::Rewrite | TaskType::Extraction
    ) {
        return None;
    }
    if LOGIC_PUZZLE.hits(w) >= 2 && !matches!(task, TaskType::Creative | TaskType::Coding) {
        return Some(HardShape::LogicPuzzle);
    }
    if matches!(task, TaskType::Coding | TaskType::Agentic)
        && w.len() >= 20
        && FUNCTION_SIGNATURE.is_match(instruction)
    {
        return Some(HardShape::FunctionSpec);
    }
    if !has_tools
        && matches!(
            task,
            TaskType::Math | TaskType::Reasoning | TaskType::FactualQa | TaskType::Chat
        )
        && QUANTITY_PATTERN.find_iter(instruction).count() >= 3
        && MULTI_STEP_CUES.any(w)
    {
        return Some(HardShape::MultiStepQuantitative);
    }
    None
}

/// Everything the profile needs that is not on the request itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProfileHints {
    /// The caller or policy marked this request critical.
    pub critical: bool,
    /// The requested model is a top-tier model (frontier or premium) named explicitly.
    pub requested_top_tier: bool,
}

/// Analyse a request.
pub fn analyze(
    request: &NormalizedRequest,
    model: &DifficultyModel,
    hints: ProfileHints,
) -> TaskProfile {
    let input_tokens = estimate_input_tokens(request);
    let users = user_texts(request);
    let last = users.last().cloned().unwrap_or_default();

    // "continue" after a failed attempt is as hard as the task it continues.
    let last_words = words(&last);
    let instruction_source = if last_words.len() <= 3 && CONTINUATION.any(&last_words) {
        users
            .iter()
            .rev()
            .skip(1)
            .find(|t| words(t).len() > 3)
            .cloned()
            .unwrap_or(last.clone())
    } else {
        last.clone()
    };
    let instruction = instruction_text(&instruction_source);
    let w = words(&instruction);
    let (tool_count, tool_text) = tool_results(request);

    let has_tools = !request.tools.is_empty();
    let json = request.response_format.is_some();
    let json_schema = request
        .response_format
        .as_ref()
        .and_then(|f| f.get("type"))
        .and_then(|t| t.as_str())
        == Some("json_schema");
    let vision = request.requires_vision();
    let code_lines = fenced_code_lines(&instruction_source);

    let tool_error = {
        let t = tool_text.to_lowercase();
        [
            "failed",
            "error",
            "traceback",
            "panic",
            "exception",
            "exit code 1",
            "fatal",
        ]
        .iter()
        .any(|marker| t.contains(marker))
    };

    let formal = FORMAL.hits(&w);
    let systems = SYSTEMS.hits(&w);
    let debugging = PRODUCTION_DEBUGGING.hits(&w);
    let security = SECURITY.hits(&w);
    let expert = EXPERT_DOMAIN.hits(&w);
    let design = DESIGN_ANALYSIS.hits(&w);
    let hard_signals = formal + systems + debugging + security + design;
    let strong_signals = formal + systems + debugging + security;

    let features = Features {
        instruction_words: (1.0 + w.len() as f64).ln() / (1.0 + 300f64).ln(),
        constraints: capped(CONSTRAINTS.hits(&w), 8),
        formal: capped(formal, 3),
        systems: capped(systems, 3),
        production_debugging: capped(debugging, 3),
        security: capped(security, 2),
        expert_domain: capped(expert, 3),
        design_analysis: capped(design, 3),
        trivial: capped(TRIVIAL.hits(&w), 3),
        brevity: capped(BREVITY.hits(&w), 2),
        code_lines: (1.0 + code_lines as f64).ln() / (1.0 + 200f64).ln(),
        math_notation: capped(math_notation(&instruction), 5),
        long_context: ((input_tokens as f64 / 8_000.0).log2().max(0.0) / 6.0).min(1.0),
        tool_loop: capped(tool_count, 6),
        tool_error: if tool_error { 1.0 } else { 0.0 },
        json_schema: if json_schema {
            1.0
        } else if json {
            0.5
        } else {
            0.0
        },
        image: if vision { 1.0 } else { 0.0 },
        non_ascii: non_ascii_letter_share(&instruction),
        multi_ask: capped(
            instruction.matches('?').count()
                + instruction
                    .lines()
                    .filter(|l| {
                        let t = l.trim_start();
                        t.starts_with("- ")
                            || t.starts_with("* ")
                            || t.chars().next().is_some_and(|c| c.is_ascii_digit())
                                && (t[1..].starts_with(") ") || t[1..].starts_with(". "))
                    })
                    .count()
                + instruction.matches(" 1) ").count()
                + instruction.matches(" 2) ").count(),
            6,
        ),
        short_but_hard: if w.len() <= 25 && hard_signals > 0 {
            1.0
        } else {
            0.0
        },
    };

    let (mut task, task_margin) = classify_task(
        &w,
        &TaskSignals {
            has_tools,
            tool_count,
            json,
            code_lines,
            vision,
            math_notation: math_notation(&instruction),
            words: w.len(),
            question: instruction.trim_end().ends_with('?'),
        },
    );

    let hard_shape = hard_shape(&instruction, &w, task, has_tools);
    if let Some(shape) = hard_shape {
        task = shape.task(task);
    }
    let mut difficulty = model.difficulty.predict(task, &features).clamp(0.0, 1.0);
    if hard_shape.is_some() {
        difficulty = difficulty.max(HARD_SHAPE_DIFFICULTY_FLOOR);
    }
    let expected_output_tokens = model
        .output_tokens
        .predict(task, &features)
        .exp()
        .clamp(1.0, 32_000.0) as u32;

    let critical = if hints.critical {
        Some(Criticality::Explicit)
    } else if let Some(domain) = high_stakes(&w) {
        Some(Criticality::HighStakes(domain))
    } else if hints.requested_top_tier && (difficulty >= 0.65 || strong_signals >= 2) {
        Some(Criticality::DeliberateChoice)
    } else {
        None
    };

    let max_tokens = u64::from(request.max_tokens.unwrap_or(0));
    TaskProfile {
        task,
        task_margin,
        difficulty,
        difficulty_sd: model.residual_sd,
        critical,
        hard_signals: strong_signals,
        hard_shape,
        needs: Needs {
            tools: has_tools,
            vision,
            json,
            min_context: input_tokens + max_tokens.max(u64::from(expected_output_tokens)),
        },
        input_tokens,
        expected_output_tokens,
        features,
    }
}

fn high_stakes(w: &[String]) -> Option<&'static str> {
    if HIGH_STAKES_MEDICAL.any(w) {
        Some("medical")
    } else if HIGH_STAKES_LEGAL.any(w) {
        Some("legal")
    } else if HIGH_STAKES_FINANCIAL.any(w) {
        Some("financial-integrity")
    } else if HIGH_STAKES_SECURITY.any(w) {
        Some("security")
    } else if HIGH_STAKES_DURABILITY.any(w) {
        Some("data-durability")
    } else if HIGH_STAKES_INCIDENT.hits(w) >= 2 {
        // One incident word is everyday vocabulary ("deploy", "prod"); two or more is a live
        // production problem, often worked on by an agent with real access.
        Some("production-incident")
    } else {
        None
    }
}

struct TaskSignals {
    has_tools: bool,
    tool_count: usize,
    json: bool,
    code_lines: usize,
    vision: bool,
    math_notation: usize,
    words: usize,
    question: bool,
}

/// Score every task type on its evidence and take the strongest. Returns the task and its
/// margin over the runner-up. Ties go to the earlier entry of `PRIORITY`: the more specific,
/// more structurally evidenced task wins over the generic one.
fn classify_task(w: &[String], s: &TaskSignals) -> (TaskType, f64) {
    use TaskType::*;
    let mut score = [0.0f64; 12];
    let mut add = |t: TaskType, v: f64| score[t.index()] += v;

    if s.has_tools {
        add(Agentic, 3.0);
    }
    if s.tool_count > 0 {
        add(Agentic, 2.0);
    }

    let tr = TASK_TRANSLATION.hits(w);
    if tr > 0 {
        add(Translation, 4.0);
        if TASK_LANGUAGES.any(w) {
            add(Translation, 1.0);
        }
    }

    add(
        Summarization,
        3.0 * (TASK_SUMMARIZATION.hits(w).min(2) as f64),
    );
    add(Extraction, 2.0 * (TASK_EXTRACTION.hits(w).min(3) as f64));
    if s.json {
        add(Extraction, 1.5);
        // A JSON answer to a classification or translation question is still that task.
        add(Classification, 0.5);
        add(Translation, 0.5);
    }
    add(
        Classification,
        2.0 * (TASK_CLASSIFICATION.hits(w).min(2) as f64),
    );
    add(Rewrite, 3.0 * (TASK_REWRITE.hits(w).min(2) as f64));
    add(Creative, 2.5 * (TASK_CREATIVE.hits(w).min(2) as f64));

    let code = TASK_CODING.hits(w);
    add(Coding, 0.7 * (code.min(5) as f64));
    if s.code_lines > 0 {
        add(Coding, 2.0 + if s.code_lines > 5 { 1.0 } else { 0.0 });
    }

    add(Math, 0.9 * (TASK_MATH.hits(w).min(4) as f64));
    if s.math_notation > 0 {
        add(Math, 1.0 + 0.3 * (s.math_notation.min(5) as f64));
    }

    add(Reasoning, 0.7 * (TASK_REASONING.hits(w).min(5) as f64));
    add(FactualQa, 0.8 * (TASK_FACTUAL.hits(w).min(3) as f64));
    if s.vision {
        add(FactualQa, 0.5);
    }
    if s.words <= 12 && s.question {
        add(FactualQa, 0.5);
    }

    add(Chat, 1.2 * (TASK_CHAT.hits(w).min(3) as f64));
    if s.words <= 5 {
        add(Chat, 1.0);
    }

    const PRIORITY: [TaskType; 12] = [
        Agentic,
        Translation,
        Summarization,
        Extraction,
        Classification,
        Rewrite,
        Creative,
        Coding,
        Math,
        Reasoning,
        FactualQa,
        Chat,
    ];
    let mut best = Chat;
    let mut best_score = f64::MIN;
    for t in PRIORITY {
        if score[t.index()] > best_score {
            best = t;
            best_score = score[t.index()];
        }
    }
    if best_score <= 0.0 {
        // No evidence at all: a short conversational turn.
        return (if s.words <= 20 { Chat } else { FactualQa }, 0.0);
    }
    let runner_up = PRIORITY
        .iter()
        .filter(|t| **t != best)
        .map(|t| score[t.index()])
        .fold(0.0, f64::max);
    (best, best_score - runner_up)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, NormalizedRequest};

    fn analyze_prompt(prompt: &str) -> TaskProfile {
        analyze(
            &NormalizedRequest::simple("auto", prompt),
            DifficultyModel::embedded(),
            ProfileHints::default(),
        )
    }

    #[test]
    fn the_embedded_difficulty_model_parses_and_covers_every_task_and_feature() {
        let model = DifficultyModel::embedded();
        for task in TaskType::ALL {
            assert!(
                model.difficulty.task_base.contains_key(task.as_str()),
                "difficulty base missing for {}",
                task.as_str()
            );
            assert!(model.output_tokens.task_base.contains_key(task.as_str()));
        }
        for name in model.difficulty.weights.keys() {
            assert!(
                Features::NAMES.contains(&name.as_str()),
                "unknown feature {name}"
            );
        }
        assert!(model.residual_sd > 0.0 && model.residual_sd < 0.5);
    }

    #[test]
    fn matching_is_on_whole_words_not_substrings() {
        // Audit A-028: the legacy classifier matched "rust" inside "trust".
        let w = words("I don't trust my landlord to return the deposit");
        assert!(!TASK_CODING.any(&w));
        let w = words("Rewrite it in Rust, please");
        assert!(TASK_CODING.any(&w));
    }

    #[test]
    fn stems_match_word_prefixes() {
        assert!(SECURITY.any(&words("Audit this JWT verification for vulnerabilities")));
        assert!(!SECURITY.any(&words("A valuable lesson")));
    }

    #[test]
    fn task_types_follow_the_request_not_its_keywords() {
        let cases = [
            ("Translate good morning into Spanish", TaskType::Translation),
            ("Summarize in one sentence: 'The meeting moved to Tuesday.'", TaskType::Summarization),
            ("Rephrase: I am very tired", TaskType::Rewrite),
            ("Write a haiku about debugging at 2am.", TaskType::Creative),
            ("how do i reverse a list in python", TaskType::Coding),
            ("Solve for x: 3x + 7 = 2x - 5", TaskType::Math),
            ("What is the capital of Australia?", TaskType::FactualQa),
            ("hey! how's it going?", TaskType::Chat),
            (
                "Classify this support email into one of [billing, bug, other]. Reply with the label only.",
                TaskType::Classification,
            ),
        ];
        for (prompt, expected) in cases {
            assert_eq!(analyze_prompt(prompt).task, expected, "{prompt}");
        }
    }

    #[test]
    fn tools_make_a_request_agentic() {
        let mut request = NormalizedRequest::simple("auto", "What's the weather in Paris?");
        request.tools = vec![serde_json::json!({
            "type": "function",
            "function": {"name": "get_weather", "parameters": {"type": "object"}}
        })];
        let profile = analyze(
            &request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        assert_eq!(profile.task, TaskType::Agentic);
        assert!(profile.needs.tools);
    }

    #[test]
    fn short_but_hard_requests_are_not_mistaken_for_trivial_ones() {
        let hard = analyze_prompt("make the cache stampede-proof");
        let easy = analyze_prompt("ok cool");
        assert!(hard.features.short_but_hard > 0.0);
        assert!(
            hard.difficulty > easy.difficulty + 0.2,
            "hard {} vs easy {}",
            hard.difficulty,
            easy.difficulty
        );
    }

    #[test]
    fn a_pasted_document_does_not_make_a_trivial_question_hard() {
        let contract = "The Provider shall indemnify the Customer against liability \
                        notwithstanding any clause governed by statute. "
            .repeat(200);
        let prompt = format!("{contract}\n\n---\n\nWhat's the very first word of the text above?");
        let profile = analyze_prompt(&prompt);
        assert_eq!(
            profile.features.expert_domain, 0.0,
            "legal vocabulary in the pasted document must not count"
        );
        assert!(profile.critical.is_none());
    }

    #[test]
    fn high_stakes_requests_are_critical() {
        let p = analyze_prompt(
            "A patient on warfarin with INR 6.2 and no bleeding — what's the management?",
        );
        assert_eq!(p.critical, Some(Criticality::HighStakes("medical")));
        let p = analyze_prompt("Audit this JWT verification for vulnerabilities and fix them");
        assert_eq!(p.critical, Some(Criticality::HighStakes("security")));
        assert!(analyze_prompt("Write a haiku about autumn")
            .critical
            .is_none());
    }

    #[test]
    fn a_live_production_incident_is_critical_but_one_word_is_not() {
        let p = analyze_prompt("prod p99 latency on /v1/chat doubled since yesterday's deploy");
        assert_eq!(
            p.critical,
            Some(Criticality::HighStakes("production-incident"))
        );
        assert!(analyze_prompt("how do I deploy a Next.js app?")
            .critical
            .is_none());
    }

    #[test]
    fn explicit_criticality_wins() {
        let p = analyze(
            &NormalizedRequest::simple("auto", "hello"),
            DifficultyModel::embedded(),
            ProfileHints {
                critical: true,
                requested_top_tier: false,
            },
        );
        assert_eq!(p.critical, Some(Criticality::Explicit));
    }

    #[test]
    fn continue_inherits_the_task_it_continues() {
        let mut request = NormalizedRequest::simple(
            "auto",
            "make the integration tests pass; the tenant isolation suite deadlocks intermittently",
        );
        request
            .messages
            .push(Message::text(Role::Assistant, "I tried X, it failed."));
        request.messages.push(Message::text(Role::User, "continue"));
        let p = analyze(
            &request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        assert!(p.features.production_debugging > 0.0);
    }

    #[test]
    fn the_token_estimate_counts_tool_blocks_and_images() {
        // Audit A-049: Anthropic tool_result blocks and images counted as zero tokens.
        let mut request = NormalizedRequest::simple("auto", "what does this show?");
        request.messages.push(Message {
            role: Role::User,
            content: Some(Content::Parts(vec![
                serde_json::json!({"type": "tool_result", "tool_use_id": "t1",
                    "content": "x".repeat(4_000)}),
                serde_json::json!({"type": "image", "source": {"type": "base64", "data": "..."}}),
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        });
        let estimate = estimate_input_tokens(&request);
        assert!(estimate >= 1_000 + 1_200, "got {estimate}");
        assert!(
            request.estimated_input_tokens() < 100,
            "legacy estimate for contrast"
        );
    }
}
