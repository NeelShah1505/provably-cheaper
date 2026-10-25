//! Context compression v2: lossless always, compaction only when the routed model's
//! context window demands it.
//!
//! The legacy compressor (`engine::compressor`) ran nine rewriting passes on every request.
//! The eval showed what that costs: 35% fact retention, 42% of requests a provider would
//! reject (orphaned tool results), half of all code blocks corrupted, two thirds of images
//! dropped — and, once provider prompt caching is priced in, an 87% *higher* bill than not
//! compressing, because rewriting the prompt prefix every turn forfeits the provider's
//! cache discount (audit A-012, A-013, A-014, A-030, §7.3).
//!
//! The rebuild follows from those measurements:
//!
//! 1. **Lossless first, always** ([`lossless`]): ANSI codes, carriage-return progress bars and
//!    JSON whitespace in tool output. Byte-stable per message, so prefixes still cache.
//! 2. **Compaction only to fit.** If the request fits the window of the model it was routed
//!    to (input plus the caller's output allowance plus a margin), nothing else happens. Most
//!    traffic fits; for that traffic the cheapest thing is the provider's prompt cache, and
//!    the best thing a compressor can do is stay out of its way.
//! 3. **Atomic turns.** A tool call and its results move together, in both wire shapes, so a
//!    compacted request is always one a provider accepts.
//! 4. **Keep the task and the recent past verbatim.** System prompts and the first user turn
//!    (where the task and its constraints are usually stated) are never removed, nor is the
//!    latest turn. Removal takes the oldest middle turns first.
//! 5. **What is removed leaves a trace** ([`state`]): an extractive block of verbatim lines —
//!    constraints, decisions, identifiers, figures — in a *user*-role message. Never the
//!    system role: text that arrived as conversation must not gain system authority by being
//!    summarised (a prompt-injection escalation path).
//! 6. **Cache-aligned cuts.** The number of removed turns moves in strides, so the compacted
//!    prefix is byte-identical from one turn to the next until the next stride, and the
//!    provider cache keeps working on compacted conversations too.
//! 7. **Refuse rather than mangle.** If even the minimal request (system, first turn, state,
//!    latest turn) does not fit, compaction reports it and leaves the request unchanged, so
//!    the caller can route to a larger window instead of silently dropping what matters.
//!
//! Stateless: everything is a function of the request, so it needs no storage and honours
//! zero-retention organisations by construction.

pub mod lossless;
pub mod state;

use crate::engine::routing::profile::estimate_input_tokens;
use crate::types::{Content, Message, NormalizedRequest, Role};
use serde::Serialize;

/// How aggressively to compress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Pass the request through untouched.
    Off,
    /// Lossless rewrites only.
    Lossless,
    /// Lossless rewrites, plus compaction when the request does not fit. The default.
    Fit,
}

/// Compaction tunables.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub mode: Mode,
    /// Removed turns are counted in multiples of this, so cuts move rarely.
    pub stride_turns: usize,
    /// Share of the input budget the state block may use.
    pub state_share: f64,
    /// Upper bound on the state block, tokens.
    pub state_max_tokens: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            mode: Mode::Fit,
            stride_turns: 8,
            state_share: 0.15,
            state_max_tokens: 6_000,
        }
    }
}

/// What compression did, for the response headers and usage records.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Report {
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// Lossless rewrites applied to this many tool outputs.
    pub lossless_rewrites: usize,
    /// Turns replaced by the state block.
    pub turns_compacted: usize,
    pub state_lines: usize,
    /// The request could not be made to fit; it was left as it was.
    pub does_not_fit: bool,
}

/// One atomic unit of conversation: messages that must stay together.
#[derive(Debug, Clone)]
struct Turn {
    start: usize,
    end: usize, // exclusive
    tokens: u64,
}

fn is_tool_result_message(m: &Message) -> bool {
    m.role == Role::Tool
        || matches!(&m.content, Some(Content::Parts(parts))
            if parts.iter().any(|p| p.get("type").and_then(|t| t.as_str()) == Some("tool_result")))
}

/// Group messages into turns: a tool result (OpenAI `tool` message, Anthropic user message
/// carrying `tool_result` blocks) always joins the turn before it, which holds its call.
fn turns(messages: &[Message]) -> Vec<Turn> {
    let mut out: Vec<Turn> = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        let tokens = message_tokens(m);
        match out.last_mut() {
            Some(turn) if is_tool_result_message(m) => {
                turn.end = i + 1;
                turn.tokens += tokens;
            }
            _ => out.push(Turn {
                start: i,
                end: i + 1,
                tokens,
            }),
        }
    }
    out
}

fn message_tokens(m: &Message) -> u64 {
    let mut probe = NormalizedRequest::simple("", "");
    probe.messages = vec![m.clone()];
    estimate_input_tokens(&probe)
}

/// Apply [`lossless::clean_tool_output`] to every tool output in place.
fn lossless_pass(request: &mut NormalizedRequest) -> usize {
    let mut rewrites = 0;
    for m in &mut request.messages {
        if m.role == Role::Tool {
            if let Some(Content::Text(text)) = &mut m.content {
                let cleaned = lossless::clean_tool_output(text);
                if cleaned != *text {
                    *text = cleaned;
                    rewrites += 1;
                }
            }
            continue;
        }
        if let Some(Content::Parts(parts)) = &mut m.content {
            for part in parts.iter_mut() {
                if part.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                    continue;
                }
                match part.get_mut("content") {
                    Some(serde_json::Value::String(text)) => {
                        let cleaned = lossless::clean_tool_output(text);
                        if cleaned != *text {
                            *text = cleaned;
                            rewrites += 1;
                        }
                    }
                    Some(serde_json::Value::Array(blocks)) => {
                        for block in blocks.iter_mut() {
                            if let Some(serde_json::Value::String(text)) = block.get_mut("text") {
                                let cleaned = lossless::clean_tool_output(text);
                                if cleaned != *text {
                                    *text = cleaned;
                                    rewrites += 1;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    rewrites
}

/// The text of a message for state extraction, with images noted.
fn candidates_from(m: &Message, order: usize, out: &mut Vec<state::Candidate>, images: &mut usize) {
    let source = match m.role {
        Role::User if !is_tool_result_message(m) => state::Source::User,
        Role::Assistant => state::Source::Assistant,
        _ => state::Source::Tool,
    };
    match &m.content {
        Some(Content::Text(text)) => state::split(text, source, order, out),
        Some(Content::Parts(parts)) => {
            for p in parts {
                let kind = p.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if kind.contains("image") {
                    *images += 1;
                } else if let Some(text) = p.get("text").and_then(|t| t.as_str()) {
                    state::split(text, source, order, out);
                } else if kind == "tool_result" {
                    match p.get("content") {
                        Some(serde_json::Value::String(text)) => {
                            state::split(text, state::Source::Tool, order, out)
                        }
                        Some(serde_json::Value::Array(blocks)) => {
                            for b in blocks {
                                if let Some(text) = b.get("text").and_then(|t| t.as_str()) {
                                    state::split(text, state::Source::Tool, order, out);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        None => {}
    }
}

fn state_message(lines: &[&state::Candidate], turns: usize, images: usize) -> Message {
    let mut text = format!(
        "[Aegis condensed {turns} earlier turns of this conversation to fit the model's context \
         window. The lines below are quoted verbatim from them; anything not quoted was left out.]"
    );
    for line in lines {
        text.push_str("\n- ");
        text.push_str(&line.text);
    }
    if images > 0 {
        text.push_str(&format!(
            "\n- [{images} image(s) shared in those turns were omitted.]"
        ));
    }
    Message::text(Role::User, text)
}

/// The input tokens a model with `context_window` tokens can take once the caller's
/// output allowance and a safety margin (2% of the window, at least 256 tokens) are set
/// aside; `None` when the allowance alone does not fit.
pub fn input_budget(context_window: u64, max_tokens: Option<u32>) -> Option<u64> {
    let reserve = u64::from(max_tokens.unwrap_or(0));
    let margin = (context_window / 50).max(256);
    context_window.checked_sub(reserve + margin)
}

/// Whether `input_tokens` fit a model with `context_window` tokens: the test [`compress`]
/// applies before it compacts anything, exposed so the request path can prefer a model
/// whose window holds the whole conversation over compacting it.
pub fn fits(input_tokens: u64, max_tokens: Option<u32>, context_window: u64) -> bool {
    input_budget(context_window, max_tokens).is_some_and(|budget| input_tokens <= budget)
}

/// Compress `request` for a model with `context_window` tokens.
pub fn compress(
    request: &NormalizedRequest,
    context_window: u64,
    config: &Config,
) -> (NormalizedRequest, Report) {
    let tokens_before = estimate_input_tokens(request);
    let mut report = Report {
        tokens_before,
        tokens_after: tokens_before,
        ..Report::default()
    };
    if config.mode == Mode::Off {
        return (request.clone(), report);
    }
    let mut out = request.clone();
    report.lossless_rewrites = lossless_pass(&mut out);
    let after_lossless = estimate_input_tokens(&out);
    report.tokens_after = after_lossless;
    if config.mode == Mode::Lossless {
        return (out, report);
    }

    let Some(budget) = input_budget(context_window, out.max_tokens) else {
        report.does_not_fit = true;
        return (out, report);
    };
    if after_lossless <= budget {
        return (out, report);
    }

    let units = turns(&out.messages);
    // Head: leading system turns plus the first user turn. Later system turns are pinned.
    let first_user = units
        .iter()
        .position(|t| out.messages[t.start].role == Role::User);
    let Some(first_user) = first_user else {
        report.does_not_fit = true;
        return (out, report);
    };
    let head_end = first_user + 1;
    let last = units.len() - 1;
    if head_end > last {
        report.does_not_fit = true;
        return (out, report);
    }
    let middle: Vec<usize> = (head_end..last).collect();
    let pinned = |i: usize| {
        matches!(
            out.messages[units[i].start].role,
            Role::System | Role::Developer
        )
    };

    let head_tokens: u64 = units[..head_end].iter().map(|t| t.tokens).sum();
    let last_tokens = units[last].tokens;
    let tools_tokens = estimate_input_tokens(&NormalizedRequest {
        messages: Vec::new(),
        ..out.clone()
    });
    let state_budget = ((budget as f64 * config.state_share) as u64).min(config.state_max_tokens);

    // Removal order: oldest turns first, but turns carrying an image only after every
    // other removable turn — an image is often the one thing a later question refers to
    // ("what does this error mean?"), and a line of text cannot stand in for it.
    let has_image = |i: usize| {
        out.messages[units[i].start..units[i].end]
            .iter()
            .any(|m| m.content.as_ref().is_some_and(Content::has_image))
    };
    let removable: Vec<usize> = middle
        .iter()
        .copied()
        .filter(|i| !pinned(*i) && !has_image(*i))
        .chain(
            middle
                .iter()
                .copied()
                .filter(|i| !pinned(*i) && has_image(*i)),
        )
        .collect();
    // Smallest number of turns to remove (in that order) so the rest fits with a full-size
    // state block, then rounded up to the stride so the cut moves rarely.
    let kept_after = |removed: usize| -> u64 {
        let removed_set: std::collections::HashSet<usize> =
            removable.iter().take(removed).copied().collect();
        middle
            .iter()
            .filter(|i| !removed_set.contains(i))
            .map(|i| units[*i].tokens)
            .sum::<u64>()
    };
    let fixed = head_tokens + last_tokens + tools_tokens + state_budget;
    let Some(min_removed) = (0..=removable.len()).find(|r| fixed + kept_after(*r) <= budget) else {
        report.does_not_fit = true;
        return (out, report);
    };
    let stride = config.stride_turns.max(1);
    let removed = min_removed
        .div_ceil(stride)
        .saturating_mul(stride)
        .min(removable.len());
    let removed_set: std::collections::HashSet<usize> =
        removable.iter().take(removed).copied().collect();

    let mut candidates = Vec::new();
    let mut images = 0usize;
    for i in removable.iter().take(removed) {
        let unit = &units[*i];
        for (offset, m) in out.messages[unit.start..unit.end].iter().enumerate() {
            candidates_from(m, unit.start + offset, &mut candidates, &mut images);
        }
    }
    let chosen = state::select(&candidates, state_budget);

    let mut messages: Vec<Message> = Vec::new();
    for unit in &units[..head_end] {
        messages.extend_from_slice(&out.messages[unit.start..unit.end]);
    }
    messages.push(state_message(&chosen, removed, images));
    for (i, unit) in units.iter().enumerate().skip(head_end) {
        if removed_set.contains(&i) {
            continue;
        }
        messages.extend_from_slice(&out.messages[unit.start..unit.end]);
    }
    out.messages = messages;
    report.turns_compacted = removed;
    report.state_lines = chosen.len();
    report.tokens_after = estimate_input_tokens(&out);
    (out, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn long_conversation(turns: usize) -> NormalizedRequest {
        let mut request = NormalizedRequest::simple(
            "auto",
            "Fix the build. Hard constraint: keep it Python 3.9 compatible.",
        );
        request
            .messages
            .insert(0, Message::text(Role::System, "You are a coding agent."));
        request.max_tokens = Some(1_000);
        for i in 0..turns {
            request.messages.push(Message {
                role: Role::Assistant,
                content: None,
                name: None,
                tool_calls: Some(json!([{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "run_shell", "arguments": "{}"}}])),
                tool_call_id: None,
            });
            request.messages.push(Message {
                role: Role::Tool,
                content: Some(Content::Text(format!(
                    "\u{1b}[2mDEBUG\u{1b}[0m step {i} {}",
                    "log output line. ".repeat(60)
                ))),
                name: None,
                tool_calls: None,
                tool_call_id: Some(format!("c{i}")),
            });
            request.messages.push(Message::text(
                Role::User,
                format!("ok, ticket SUP-{i} next"),
            ));
        }
        request
    }

    fn tool_pairs_intact(request: &NormalizedRequest) -> bool {
        let mut calls = std::collections::HashSet::new();
        for m in &request.messages {
            if let Some(c) = m.tool_calls.as_ref().and_then(|c| c.as_array()) {
                for call in c {
                    calls.insert(call["id"].as_str().unwrap_or("").to_string());
                }
            }
            if m.role == Role::Tool && !calls.contains(m.tool_call_id.as_deref().unwrap_or("")) {
                return false;
            }
        }
        true
    }

    #[test]
    fn a_request_that_fits_is_only_rewritten_losslessly() {
        let request = long_conversation(3);
        let (out, report) = compress(&request, 200_000, &Config::default());
        assert_eq!(out.messages.len(), request.messages.len());
        assert_eq!(report.turns_compacted, 0);
        assert!(report.lossless_rewrites > 0, "ANSI codes were stripped");
    }

    #[test]
    fn compaction_fits_the_window_keeps_task_latest_turn_and_tool_pairs() {
        let request = long_conversation(60);
        let window = 8_000;
        let (out, report) = compress(&request, window, &Config::default());
        assert!(!report.does_not_fit);
        assert!(report.turns_compacted > 0);
        assert!(estimate_input_tokens(&out) + 1_000 <= window);
        assert!(
            tool_pairs_intact(&out),
            "no orphaned tool results (audit A-014)"
        );
        assert_eq!(out.messages[0].role, Role::System);
        assert!(out.messages[1]
            .text_content()
            .contains("Python 3.9 compatible"));
        assert_eq!(
            out.messages.last().unwrap().text_content(),
            request.messages.last().unwrap().text_content()
        );
        // The state block is a user message, never a system message.
        assert_eq!(out.messages[2].role, Role::User);
        assert!(out.messages[2]
            .text_content()
            .starts_with("[Aegis condensed"));
    }

    #[test]
    fn the_compacted_prefix_is_stable_between_strides() {
        // Two consecutive turns of the same conversation compact to the same prefix, so the
        // provider's prompt cache still applies.
        let window = 8_000;
        let config = Config::default();
        let earlier = long_conversation(60);
        let mut later = earlier.clone();
        later.messages.push(Message::text(Role::Assistant, "done"));
        later.messages.push(Message::text(Role::User, "next"));
        let (a, _) = compress(&earlier, window, &config);
        let (b, _) = compress(&later, window, &config);
        let shared = a
            .messages
            .iter()
            .zip(&b.messages)
            .take_while(|(x, y)| x == y)
            .count();
        assert!(
            shared >= a.messages.len() - 1,
            "{shared} of {}",
            a.messages.len()
        );
    }

    #[test]
    fn images_are_removed_last() {
        let mut request = long_conversation(40);
        request.messages.insert(
            5,
            Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    json!({"type": "text", "text": "here's the screenshot"}),
                    json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
        );
        let (out, report) = compress(&request, 9_000, &Config::default());
        assert!(report.turns_compacted > 0);
        assert!(out
            .messages
            .iter()
            .any(|m| m.content.as_ref().is_some_and(Content::has_image)));
    }

    #[test]
    fn a_request_that_cannot_fit_is_left_alone_and_reported() {
        let mut request = NormalizedRequest::simple("auto", &"word ".repeat(20_000));
        request.max_tokens = Some(1_000);
        let (out, report) = compress(&request, 4_000, &Config::default());
        assert!(report.does_not_fit);
        assert_eq!(out.messages, request.messages);
    }

    #[test]
    fn anthropic_tool_results_stay_with_their_tool_use() {
        let mut request =
            NormalizedRequest::simple("auto", "Investigate the outage on host db-7.internal.");
        request.max_tokens = Some(500);
        for i in 0..40 {
            request.messages.push(Message {
                role: Role::Assistant,
                content: Some(Content::Parts(vec![
                    json!({"type": "tool_use", "id": format!("t{i}"),
                    "name": "run_shell", "input": {"cmd": "ls"}}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            });
            request.messages.push(Message {
                role: Role::User,
                content: Some(Content::Parts(vec![json!({"type": "tool_result",
                    "tool_use_id": format!("t{i}"), "content": "file ".repeat(150)})])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            });
        }
        let (out, report) = compress(&request, 6_000, &Config::default());
        assert!(report.turns_compacted > 0);
        for (i, m) in out.messages.iter().enumerate() {
            if let Some(Content::Parts(parts)) = &m.content {
                for p in parts {
                    if p["type"] == "tool_result" {
                        let previous = &out.messages[i - 1];
                        let Some(Content::Parts(prev)) = &previous.content else {
                            panic!("tool_result at {i} does not follow a tool_use");
                        };
                        assert!(prev.iter().any(|q| q["id"] == p["tool_use_id"]));
                    }
                }
            }
        }
    }
}
