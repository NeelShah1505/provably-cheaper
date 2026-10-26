//! Deterministic generator for long conversations with planted facts.
//!
//! Four scenario families, each in two wire shapes (OpenAI-style `tool` messages and
//! Anthropic-style `tool_use`/`tool_result` content blocks) and three lengths. Facts are
//! planted early and in the middle — where history truncation bites — phrased both
//! explicitly ("Hard constraint: ...") and casually ("btw Dana is running point"), in user,
//! assistant, and tool messages. Every fact has an `evidence` string that must survive
//! compression verbatim for the fact to count as retained.

use crate::routing::dataset::CODING_AGENT_PROMPT;
use crate::util::{filler_text, Rng};
use aegis_gateway::types::{Content, Message, NormalizedRequest, Role};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    OpenAi,
    Anthropic,
}

#[derive(Debug, Clone, Serialize)]
pub struct Fact {
    pub id: String,
    /// `constraint`, `decision`, `fact`, `instruction`, `identifier`, or `unmarked` (a fact
    /// stated with no name, number, or obligation word — deliberately hard to keep).
    pub kind: String,
    /// Must appear verbatim in the compressed context.
    pub evidence: String,
    /// Index of the message that carries it.
    pub message_index: usize,
}

#[derive(Debug, Clone)]
pub struct Conversation {
    pub id: String,
    pub scenario: String,
    pub shape: Shape,
    pub request: NormalizedRequest,
    pub facts: Vec<Fact>,
    /// Indices of user messages: a replay sends the conversation up to each of these.
    pub user_turns: Vec<usize>,
    /// Message indices carrying an image part.
    #[allow(dead_code)] // consumed by the v2 strategies
    pub image_messages: Vec<usize>,
}

/// The full eval set: 4 scenarios x 2 shapes x 3 lengths = 24 conversations.
pub fn generate() -> Vec<Conversation> {
    let mut out = Vec::new();
    for scenario in ["planning", "coding_agent", "support", "analysis"] {
        for shape in [Shape::OpenAi, Shape::Anthropic] {
            for (size_label, exchanges) in [("s", 10usize), ("m", 30), ("l", 80)] {
                let id = format!(
                    "{scenario}-{}-{size_label}",
                    if shape == Shape::OpenAi { "oa" } else { "an" }
                );
                out.push(build(&id, scenario, shape, exchanges));
            }
        }
    }
    out
}

struct Builder {
    shape: Shape,
    messages: Vec<Message>,
    facts: Vec<Fact>,
    user_turns: Vec<usize>,
    image_messages: Vec<usize>,
    call_seq: usize,
    rng: Rng,
    id: String,
}

impl Builder {
    fn push(&mut self, role: Role, text: impl Into<String>) -> usize {
        if role == Role::User {
            self.user_turns.push(self.messages.len());
        }
        self.messages.push(Message::text(role, text));
        self.messages.len() - 1
    }

    fn fact(&mut self, role: Role, kind: &str, text: String, evidence: &str) {
        assert!(
            text.contains(evidence),
            "fact text must contain its evidence"
        );
        let idx = self.push(role, text);
        self.facts.push(Fact {
            id: format!("{}-f{}", self.id, self.facts.len() + 1),
            kind: kind.into(),
            evidence: evidence.into(),
            message_index: idx,
        });
    }

    fn user_with_image(&mut self, text: &str) {
        self.user_turns.push(self.messages.len());
        self.image_messages.push(self.messages.len());
        let parts = vec![
            json!({"type": "text", "text": text}),
            if self.shape == Shape::Anthropic {
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="}})
            } else {
                json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="}})
            },
        ];
        self.messages.push(Message {
            role: Role::User,
            content: Some(Content::Parts(parts)),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        });
    }

    /// One tool round trip: an assistant call and its result, in this builder's shape.
    /// Returns the index of the message carrying the result.
    fn tool_round(&mut self, name: &str, args: serde_json::Value, result: String) -> usize {
        self.call_seq += 1;
        let call_id = format!("toolu_{}_{}", self.id.replace('-', "_"), self.call_seq);
        match self.shape {
            Shape::OpenAi => {
                self.messages.push(Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(json!([{"id": call_id, "type": "function",
                        "function": {"name": name, "arguments": args.to_string()}}])),
                    tool_call_id: None,
                });
                self.messages.push(Message {
                    role: Role::Tool,
                    content: Some(Content::Text(result)),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some(call_id),
                });
            }
            Shape::Anthropic => {
                // Exactly how anthropic_compat::normalize represents these: raw content
                // blocks, assistant tool_use then a *user* message carrying tool_result.
                self.messages.push(Message {
                    role: Role::Assistant,
                    content: Some(Content::Parts(vec![
                        json!({"type": "text", "text": "Let me check."}),
                        json!({"type": "tool_use", "id": call_id, "name": name, "input": args}),
                    ])),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                });
                self.messages.push(Message {
                    role: Role::User,
                    content: Some(Content::Parts(vec![json!({
                        "type": "tool_result", "tool_use_id": call_id, "content": result
                    })])),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                });
            }
        }
        self.messages.len() - 1
    }

    fn tool_fact(
        &mut self,
        name: &str,
        args: serde_json::Value,
        result: String,
        kind: &str,
        evidence: &str,
    ) {
        assert!(result.contains(evidence));
        let idx = self.tool_round(name, args, result);
        self.facts.push(Fact {
            id: format!("{}-f{}", self.id, self.facts.len() + 1),
            kind: kind.into(),
            evidence: evidence.into(),
            message_index: idx,
        });
    }

    fn filler_exchange(&mut self, topic: &str) {
        let k = self.rng.next_u64() % FILLER_ASKS.len() as u64;
        let ask = FILLER_ASKS[k as usize].replace("{topic}", topic);
        self.push(Role::User, ask);
        let tokens = 120 + (self.rng.next_u64() % 260) as u32;
        let seed = format!("{}-{}", self.id, self.messages.len());
        self.push(Role::Assistant, filler_text(&seed, tokens));
    }
}

const FILLER_ASKS: &[&str] = &[
    "ok, can you expand on the {topic} part a bit?",
    "sounds good. what are the main risks with {topic}?",
    "makes sense. anything else I should think about for {topic}?",
    "can you rephrase that last bit more simply?",
    "thanks. give me a few more options for {topic}",
    "hmm, not sure about that. what would a skeptic say about {topic}?",
    "cool. summarize where we are on {topic} so far",
    "next, let's talk about {topic}",
];

fn build(id: &str, scenario: &str, shape: Shape, exchanges: usize) -> Conversation {
    let mut b = Builder {
        shape,
        messages: Vec::new(),
        facts: Vec::new(),
        user_turns: Vec::new(),
        image_messages: Vec::new(),
        call_seq: 0,
        rng: Rng::keyed(&["conv", id]),
        id: id.to_string(),
    };
    match scenario {
        "planning" => planning(&mut b, exchanges),
        "coding_agent" => coding_agent(&mut b, exchanges),
        "support" => support(&mut b, exchanges),
        _ => analysis(&mut b, exchanges),
    }
    let tools = if scenario == "coding_agent" {
        ["read_file", "run_shell", "edit_file", "search_code"]
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t, "description": t,
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "cmd": {"type": "string"}}}}}))
            .collect()
    } else {
        Vec::new()
    };
    Conversation {
        id: id.to_string(),
        scenario: scenario.to_string(),
        shape,
        request: NormalizedRequest {
            model: "anthropic/claude-sonnet-4-6".into(),
            messages: b.messages,
            temperature: Some(0.2),
            top_p: None,
            max_tokens: Some(4096),
            stream: false,
            tools,
            tool_choice: None,
            stop: None,
            response_format: None,
            user: None,
            extra: BTreeMap::new(),
            anthropic: None,
        },
        facts: b.facts,
        user_turns: b.user_turns,
        image_messages: b.image_messages,
    }
}

/// Spread `total` filler exchanges across the slots between planted facts.
fn fill(b: &mut Builder, count: usize, topic: &str) {
    for _ in 0..count {
        b.filler_exchange(topic);
    }
}

fn planning(b: &mut Builder, n: usize) {
    b.push(Role::System, "You are a senior program manager helping plan a product launch. Be specific and practical.");
    b.fact(
        Role::User,
        "fact",
        "We're launching Aegis Teams, our new team plan, and I need your help planning the launch."
            .into(),
        "Aegis Teams",
    );
    b.push(
        Role::Assistant,
        "Happy to help. What's the timeline and budget?",
    );
    b.fact(
        Role::User,
        "constraint",
        "Hard constraint: the total launch budget must stay under $40,000, including agency fees."
            .into(),
        "$40,000",
    );
    b.push(Role::Assistant, "Understood, under $40,000 all-in.");
    b.fact(
        Role::User,
        "fact",
        "btw Dana Ortiz is running point on this from the product side".into(),
        "Dana Ortiz",
    );
    fill(b, n / 5, "the launch channels");
    // An unmarked fact: no name, number, or obligation word — the hardest kind to keep.
    b.fact(
        Role::User,
        "unmarked",
        "oh and the venue will be the old boathouse by the river, if that changes anything".into(),
        "old boathouse by the river",
    );
    b.fact(
        Role::User,
        "instruction",
        "Always write dates as DD/MM/YYYY in anything you draft for me.".into(),
        "DD/MM/YYYY",
    );
    b.push(Role::Assistant, "Will do.");
    fill(b, n / 5, "the pricing page");
    b.fact(Role::Assistant, "decision", "To confirm what we agreed: launch day is a Tuesday, and we're going with a waitlist-first rollout rather than a big-bang release.".into(), "waitlist-first rollout");
    b.push(Role::User, "yes exactly");
    fill(b, n / 5, "press outreach");
    b.fact(
        Role::Assistant,
        "unmarked",
        "One practical note: the caterers will need to come in through the side gate on the morning of the event.".into(),
        "through the side gate",
    );
    b.push(Role::User, "good point");
    b.fact(
        Role::User,
        "constraint",
        "Legal says we must never mention Tokenator by name in any public material.".into(),
        "never mention Tokenator",
    );
    b.push(
        Role::Assistant,
        "Noted, no competitor names in public material.",
    );
    fill(b, n / 5, "the launch event");
    b.fact(
        Role::User,
        "fact",
        "The target price for Teams is $299/month for up to 10 seats.".into(),
        "$299/month",
    );
    fill(b, n - 4 * (n / 5), "follow-up emails");
    b.push(Role::User, "Great. Now draft the kickoff email to the launch team, consistent with everything we've agreed so far.");
}

fn coding_agent(b: &mut Builder, n: usize) {
    b.push(Role::System, CODING_AGENT_PROMPT);
    b.fact(Role::User, "constraint", "Fix the flaky refund test. Don't change the public API of billing/refunds.py, and keep it Python 3.9 compatible.".into(), "Python 3.9 compatible");
    let code = "from decimal import Decimal, ROUND_HALF_UP\n\nclass Refund:\n    def __init__(self, amount, tax_refunded):\n        self.amount = amount\n        self.tax_refunded = tax_refunded\n\n\ndef refund(invoice, amount):\n    ratio = amount / invoice.total\n    tax = invoice.tax_amount * ratio\n    if tax < 0:\n        raise ValueError(\"negative tax\")\n    return Refund(amount=amount, tax_refunded=tax)\n";
    b.tool_round(
        "read_file",
        json!({"path": "billing/refunds.py"}),
        code.to_string(),
    );
    let log = "\u{1b}[1m============================= test session starts =============================\u{1b}[0m\ncollecting ... collected 48 items\n\ntests/test_refunds.py::test_refund_full \u{1b}[32mPASSED\u{1b}[0m\ntests/test_refunds.py::test_refund_partial \u{1b}[31mFAILED\u{1b}[0m\n\r[####      ] 40%\r[########  ] 80%\r[##########] 100%\n\nE       AssertionError: assert Decimal('2.7497') == Decimal('2.75')\n";
    b.tool_fact(
        "run_shell",
        json!({"cmd": "pytest tests/test_refunds.py -q"}),
        log.to_string(),
        "fact",
        "test_refund_partial",
    );
    fill_agent(b, n / 4, code);
    b.fact(
        Role::User,
        "unmarked",
        "heads up, the refund tests only fail on the nightly runner, never on my laptop".into(),
        "fail on the nightly runner",
    );
    b.fact(
        Role::User,
        "decision",
        "use the quantize helper in billing/money.py for rounding, not round()".into(),
        "billing/money.py",
    );
    b.push(
        Role::Assistant,
        "Got it — I'll use the quantize helper from billing/money.py.",
    );
    let config = json!({"database": {"pool_size": 40, "statement_timeout_ms": 5000}, "features": {"refund_v2": true, "partial_refunds": true}, "env": "staging"});
    b.tool_fact(
        "read_file",
        json!({"path": "config/staging.json"}),
        serde_json::to_string_pretty(&config).unwrap_or_default(),
        "identifier",
        "\"pool_size\": 40",
    );
    fill_agent(b, n / 4, code);
    b.fact(
        Role::User,
        "instruction",
        "Never run the migrations against staging-db-7.internal from here.".into(),
        "staging-db-7.internal",
    );
    fill_agent(b, n - 2 * (n / 4), code);
    b.push(
        Role::User,
        "ok, now make the fix and run the refund tests again.",
    );
}

/// Agent filler: re-reads of the same file (duplicate blocks), noisy logs, and chatter.
fn fill_agent(b: &mut Builder, count: usize, code: &str) {
    for i in 0..count {
        match i % 3 {
            0 => {
                b.tool_round(
                    "read_file",
                    json!({"path": "billing/refunds.py"}),
                    code.to_string(),
                );
            }
            1 => {
                let seed = format!("{}-log-{}", b.id, b.messages.len());
                let noisy = format!(
                    "\u{1b}[2mDEBUG\u{1b}[0m {}\n\r[###       ] 30%\r[######    ] 60%\r[##########] 100%\n",
                    filler_text(&seed, 300 + (b.rng.next_u64() % 600) as u32)
                );
                b.tool_round("run_shell", json!({"cmd": "make lint"}), noisy);
            }
            _ => b.filler_exchange("the refund module"),
        }
    }
}

fn support(b: &mut Builder, n: usize) {
    b.push(Role::System, crate::cache::SUPPORT_PROMPT);
    b.fact(
        Role::User,
        "identifier",
        "Hi, my order #A-99812 never synced to my Plus subscription.".into(),
        "#A-99812",
    );
    b.push(
        Role::Assistant,
        "Sorry about that! Which device are you on?",
    );
    b.fact(
        Role::User,
        "fact",
        "iPhone 15, iOS 19.1, and I'm on the yearly Plus plan".into(),
        "iOS 19.1",
    );
    fill(b, n / 4, "the sync issue");
    b.fact(Role::Assistant, "decision", "I've applied a $20 credit to your account for the trouble, and escalated ticket SUP-4471 to the billing team.".into(), "SUP-4471");
    b.push(Role::User, "thanks");
    b.user_with_image("here's a screenshot of the error I see");
    b.push(
        Role::Assistant,
        "Thanks, that error means the receipt validation timed out.",
    );
    fill(b, n / 4, "receipt validation");
    b.fact(
        Role::User,
        "unmarked",
        "it started right after I switched over to the family plan".into(),
        "switched over to the family plan",
    );
    b.fact(
        Role::User,
        "instruction",
        "Please don't ask me to reinstall the app, I've already done that twice.".into(),
        "already done that twice",
    );
    fill(b, n - 2 * (n / 4), "restoring purchases");
    b.push(
        Role::User,
        "So where does this stand now, and what are the next steps?",
    );
}

fn analysis(b: &mut Builder, n: usize) {
    b.push(
        Role::System,
        "You are a financial analyst. Quote numbers exactly as they appear in the documents.",
    );
    let doc1 = format!(
        "Q3 FY2026 report.\n\n{}\n\nKey figures: revenue was $18.4M, up 31% year over year; gross margin 71.2%; net revenue retention 118%.\n\n{}",
        filler_text(&format!("{}-doc1a", b.id), 1500),
        filler_text(&format!("{}-doc1b", b.id), 1500)
    );
    b.fact(
        Role::User,
        "fact",
        format!("Here's the Q3 report:\n\n{doc1}"),
        "$18.4M",
    );
    b.push(
        Role::Assistant,
        "Thanks, I've read it. What would you like to know?",
    );
    b.fact(
        Role::User,
        "constraint",
        "For this analysis, only use figures from the documents I give you, no outside estimates."
            .into(),
        "only use figures from the documents",
    );
    fill(b, n / 3, "the Q3 numbers");
    let doc2 = format!(
        "Competitor filing.\n\n{}\n\nThey report ARR of $52.0M and a churn rate of 2.9% monthly.\n\n{}",
        filler_text(&format!("{}-doc2a", b.id), 1500),
        filler_text(&format!("{}-doc2b", b.id), 1500)
    );
    b.fact(
        Role::User,
        "fact",
        format!("And the competitor's filing:\n\n{doc2}"),
        "2.9% monthly",
    );
    fill(b, n / 3, "the comparison");
    b.fact(
        Role::User,
        "unmarked",
        "keep in mind the competitor counts trial users as customers".into(),
        "counts trial users as customers",
    );
    // The same document pasted again verbatim — common in real sessions.
    b.push(
        Role::User,
        format!("Pasting the Q3 report again so you have it handy:\n\n{doc1}"),
    );
    b.push(Role::Assistant, "Got it.");
    fill(b, n - 2 * (n / 3), "valuation");
    b.push(
        Role::User,
        "Write the investment memo comparing the two companies.",
    );
}
