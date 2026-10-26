//! Context compression — pipeline stage [6c].
//!
//! Long conversations carry a lot of tokens that buy nothing: the same system prompt
//! repeated by a framework on every turn, runs of whitespace from templated blocks, and
//! history so old the model will not use it. Removing that is the one saving that
//! requires no model substitution at all — the customer gets the same model, on a shorter
//! prompt, for less money.
//!
//! # The constraint that shapes every rule here
//!
//! Compression must be **lossless in effect**. We are editing someone's prompt, and a
//! model that answers differently because we quietly dropped a line is a far worse outcome
//! than a slightly larger bill. So each transformation below is conservative:
//!
//! * Only *exactly duplicated* system messages are removed, never merely similar ones.
//! * Whitespace is collapsed only where it cannot be significant — never inside a fenced
//!   code block, where indentation is the meaning.
//! * History is truncated only past a generous threshold, always keeps the system prompt
//!   and the most recent turns, and leaves an explicit marker so the model knows the
//!   history is partial rather than believing it is complete.

use crate::types::{Content, Message, NormalizedRequest, Role};

/// Conversations longer than this are candidates for truncation.
pub const TRUNCATE_THRESHOLD: usize = 40;
/// Recent turns always preserved when truncating.
pub const KEEP_RECENT: usize = 20;
/// A block must be at least this many characters before duplicate-referencing or
/// stale-trimming will touch it. Below this the marker costs more than the saving.
pub const LARGE_BLOCK_CHARS: usize = 400;
/// Tool results older than this many messages from the end are candidates for trimming.
pub const STALE_TOOL_RESULT_AGE: usize = 6;
/// Head and tail retained on each side when a stale tool result is trimmed.
pub const TOOL_RESULT_KEEP_EDGE: usize = 300;
/// Marker inserted where history was removed.
pub const TRUNCATION_MARKER: &str =
    "[Earlier conversation history was omitted to fit the context window.]";

/// What compression achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompressionResult {
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub duplicate_system_messages_removed: usize,
    pub messages_truncated: usize,
    pub whitespace_chars_removed: usize,
    /// Pretty-printed JSON re-serialised compactly. Provably lossless: the value
    /// parses to exactly the same thing, only the formatting bytes are gone.
    pub json_blocks_minified: usize,
    /// Large blocks that exactly repeated an earlier one, replaced by a short pointer
    /// to it rather than deleted, so the turn structure the model reasons over survives.
    pub duplicate_blocks_referenced: usize,
    /// Stale tool results whose middle was elided, keeping head and tail.
    pub stale_tool_results_trimmed: usize,
    /// Stripped ANSI terminal escape codes from tool results / logs.
    pub ansi_escapes_removed: usize,
    /// Compacted terminal progress updates / carriage returns.
    pub terminal_logs_compacted: usize,
    /// Minified tool definition schemas.
    pub tools_minified: usize,
}

// Note (review): an earlier cut of this change also declared a `preserve_prefix_cache`
// flag on `CompressorConfig` — never read anywhere — which would have been a knob that
// did nothing. Removed rather than wired speculatively: rewriting older messages does
// change the provider's prefix-cache key, but it also compounds token savings on every
// subsequent turn, and that trade belongs to a deliberate design with evidence, not a
// dead boolean.

impl CompressionResult {
    /// Tokens saved.
    pub fn tokens_saved(&self) -> u64 {
        self.tokens_before.saturating_sub(self.tokens_after)
    }

    /// True when anything changed.
    pub fn is_noop(&self) -> bool {
        self.tokens_saved() == 0
            && self.duplicate_system_messages_removed == 0
            && self.messages_truncated == 0
            && self.json_blocks_minified == 0
            && self.duplicate_blocks_referenced == 0
            && self.stale_tool_results_trimmed == 0
            && self.ansi_escapes_removed == 0
            && self.terminal_logs_compacted == 0
            && self.tools_minified == 0
    }

    /// Proportion of tokens removed.
    pub fn savings_percent(&self) -> f64 {
        if self.tokens_before == 0 {
            return 0.0;
        }
        (self.tokens_saved() as f64 / self.tokens_before as f64) * 100.0
    }
}

/// Compression settings.
#[derive(Debug, Clone, Copy)]
pub struct CompressorConfig {
    pub dedupe_system: bool,
    pub collapse_whitespace: bool,
    pub truncate_history: bool,
    pub minify_json: bool,
    pub reference_duplicate_blocks: bool,
    pub trim_stale_tool_results: bool,
    pub strip_ansi: bool,
    pub compact_terminal_logs: bool,
    pub minify_tools: bool,
    pub truncate_threshold: usize,
    pub keep_recent: usize,
    /// Maximum target tokens before history truncation triggers, regardless of turn count.
    pub token_budget: Option<u64>,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        CompressorConfig {
            dedupe_system: true,
            collapse_whitespace: true,
            truncate_history: true,
            minify_json: true,
            reference_duplicate_blocks: true,
            trim_stale_tool_results: true,
            strip_ansi: true,
            compact_terminal_logs: true,
            minify_tools: true,
            truncate_threshold: TRUNCATE_THRESHOLD,
            keep_recent: KEEP_RECENT,
            token_budget: Some(32_000),
        }
    }
}

impl CompressorConfig {
    /// Every transformation disabled. Used for zero-retention organisations and for
    /// requests where fidelity matters more than cost.
    pub fn disabled() -> CompressorConfig {
        CompressorConfig {
            dedupe_system: false,
            collapse_whitespace: false,
            truncate_history: false,
            minify_json: false,
            reference_duplicate_blocks: false,
            trim_stale_tool_results: false,
            strip_ansi: false,
            compact_terminal_logs: false,
            minify_tools: false,
            truncate_threshold: usize::MAX,
            keep_recent: usize::MAX,
            token_budget: None,
        }
    }
}

/// Compress a request in place, returning what was achieved.
pub fn compress(request: &mut NormalizedRequest, config: &CompressorConfig) -> CompressionResult {
    let mut result = CompressionResult {
        tokens_before: request.estimated_input_tokens(),
        ..Default::default()
    };

    if config.dedupe_system {
        result.duplicate_system_messages_removed = dedupe_system_messages(&mut request.messages);
    }

    // Strip ANSI terminal escapes from tool outputs and agent responses
    if config.strip_ansi {
        result.ansi_escapes_removed = strip_ansi_escapes(&mut request.messages);
    }

    // Compact terminal progress bars (carriage returns) in tool results
    if config.compact_terminal_logs {
        result.terminal_logs_compacted = compact_terminal_logs(&mut request.messages);
    }

    // Minify tool schemas (empty descriptions, stripped whitespace)
    if config.minify_tools && !request.tools.is_empty() {
        result.tools_minified = minify_tool_schemas(&mut request.tools);
    }

    // JSON first: minifying before the duplicate check means two payloads that differ
    // only in indentation are recognised as the identical value they are.
    if config.minify_json {
        result.json_blocks_minified = minify_json_blocks(&mut request.messages);
    }

    if config.reference_duplicate_blocks {
        result.duplicate_blocks_referenced = reference_duplicate_blocks(&mut request.messages);
    }

    if config.trim_stale_tool_results {
        result.stale_tool_results_trimmed = trim_stale_tool_results(
            &mut request.messages,
            STALE_TOOL_RESULT_AGE,
            TOOL_RESULT_KEEP_EDGE,
        );
    }

    if config.collapse_whitespace {
        result.whitespace_chars_removed = collapse_whitespace(&mut request.messages);
    }

    if config.truncate_history {
        result.messages_truncated = truncate_history(
            &mut request.messages,
            config.truncate_threshold,
            config.keep_recent,
            config.token_budget,
            result.tokens_before,
        );
    }

    result.tokens_after = request.estimated_input_tokens();
    result
}

/// Rewrite every piece of text in `content` in place — the whole string, or each text
/// part's `text` — with `edit`, which returns `None` to leave a piece alone.
///
/// The one way the transformations below touch content. They used to replace the whole
/// content with `Content::Text(content.as_text())`, which turned multi-part content into
/// its text and deleted images, `tool_use`/`tool_result` blocks and `cache_control` (audit
/// A-012). Here the shape never changes: only text is edited, part by part.
fn edit_text(content: &mut Content, mut edit: impl FnMut(&str) -> Option<String>) {
    match content {
        Content::Text(text) => {
            if let Some(edited) = edit(text) {
                *text = edited;
            }
        }
        Content::Parts(parts) => {
            for part in parts.iter_mut() {
                if part.get("type").and_then(|t| t.as_str()) != Some("text") {
                    continue;
                }
                let Some(text) = part.get("text").and_then(|t| t.as_str()) else {
                    continue;
                };
                if let Some(edited) = edit(text) {
                    part["text"] = serde_json::Value::String(edited);
                }
            }
        }
    }
}

/// Remove system messages whose content exactly duplicates an earlier one.
///
/// Agent frameworks routinely re-send the whole system prompt on every turn. On a long
/// conversation with a 2000-token system prompt, that is the single largest waste in the
/// request. Only exact duplicates go — a modified system message is a deliberate change —
/// and "exact" covers every part, not just the text, so two system messages that differ
/// only in an attached image are both kept.
fn dedupe_system_messages(messages: &mut Vec<Message>) -> usize {
    let mut seen: Vec<Content> = Vec::new();
    let mut removed = 0;

    messages.retain(|message| {
        if !matches!(message.role, Role::System | Role::Developer) {
            return true;
        }
        let Some(content) = &message.content else {
            return true;
        };
        if message.text_content().is_empty() {
            return true;
        }
        if seen.contains(content) {
            removed += 1;
            false
        } else {
            seen.push(content.clone());
            true
        }
    });

    removed
}

/// Strip ANSI terminal escape codes (e.g. \x1b[31m, \x1b[0m, cursor movements) from
/// tool-result messages.
///
/// Agent bash tool results and build logs are filled with ANSI coloring and cursor
/// controls that waste input tokens without providing semantic value to LLMs.
///
/// Two deliberate limits, both found reviewing the first cut of this function (which
/// re-assembled UTF-8 *bytes* as chars and so corrupted any message containing both ANSI
/// codes and non-ASCII text — "café" became "cafÃ©"):
///
/// * This walks `char`s, never bytes, so multi-byte UTF-8 survives intact.
/// * Only `Tool` messages are touched. A *user* asking a question about ANSI escape
///   codes must have their prompt delivered exactly as written; stripping there would
///   silently change the question being asked.
///
/// Only CSI sequences (`ESC [` … alphabetic final byte) are stripped. A lone `ESC` or a
/// two-character escape is preserved as-is.
fn strip_ansi_escapes(messages: &mut [Message]) -> usize {
    let mut removed = 0;
    for message in messages.iter_mut() {
        if !matches!(message.role, Role::Tool) {
            continue;
        }
        let Some(content) = message.content.as_mut() else {
            continue;
        };
        edit_text(content, |original| {
            if !original.contains('\x1b') {
                return None;
            }
            let mut cleaned = String::with_capacity(original.len());
            let mut sequences = 0usize;
            let mut chars = original.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\x1b' && chars.peek() == Some(&'[') {
                    // Consume the CSI sequence: everything up to and including the first
                    // alphabetic final byte. A malformed sequence that never terminates
                    // consumes the rest of the message — dropping garbage, not meaning.
                    chars.next();
                    for final_byte in chars.by_ref() {
                        if final_byte.is_ascii_alphabetic() {
                            break;
                        }
                    }
                    sequences += 1;
                } else {
                    cleaned.push(c);
                }
            }
            removed += sequences;
            (sequences > 0).then_some(cleaned)
        });
    }
    removed
}

/// Compact terminal progress lines (carriage returns \r).
///
/// When CLI tools run progress bars, they overwrite lines with \r. Keeping every intermediate
/// update inflates context size needlessly. Only the final state of each \r-separated line is kept.
fn compact_terminal_logs(messages: &mut [Message]) -> usize {
    let mut chars_saved = 0;
    for message in messages.iter_mut() {
        if !matches!(message.role, Role::Tool) {
            continue;
        }
        let Some(content) = message.content.as_mut() else {
            continue;
        };
        edit_text(content, |original| {
            if !original.contains('\r') {
                return None;
            }
            let mut compacted_lines = Vec::new();
            for line in original.split('\n') {
                if line.contains('\r') {
                    let segments: Vec<&str> = line.split('\r').filter(|s| !s.is_empty()).collect();
                    if let Some(last) = segments.last() {
                        compacted_lines.push(*last);
                    }
                } else {
                    compacted_lines.push(line);
                }
            }
            let result = compacted_lines.join("\n");
            if result.len() < original.len() {
                chars_saved += original.len() - result.len();
                Some(result)
            } else {
                None
            }
        });
    }
    chars_saved
}

/// Minify tool schemas by stripping redundant empty descriptions.
fn minify_tool_schemas(tools: &mut [serde_json::Value]) -> usize {
    let mut minified = 0;
    for tool in tools.iter_mut() {
        if let Some(function) = tool.get_mut("function") {
            if let Some(desc) = function.get("description") {
                if desc.as_str().map(|s| s.trim().is_empty()).unwrap_or(false) {
                    if let Some(obj) = function.as_object_mut() {
                        obj.remove("description");
                        minified += 1;
                    }
                }
            }
        }
    }
    minified
}

/// Collapse runs of whitespace outside fenced code blocks.
///
/// Never in a tool result: tool output is data — a file's source, YAML, a Makefile —
/// where whitespace is meaning, and an agent that edits by exact match needs the file as
/// it is (audit A-013).
fn collapse_whitespace(messages: &mut [Message]) -> usize {
    let mut removed = 0;
    for message in messages.iter_mut() {
        if message.role == Role::Tool {
            continue;
        }
        let Some(content) = message.content.as_mut() else {
            continue;
        };
        edit_text(content, |original| {
            if original.is_empty() {
                return None;
            }
            let collapsed = collapse_outside_code_fences(original);
            if collapsed.len() < original.len() {
                removed += original.len() - collapsed.len();
                Some(collapsed)
            } else {
                None
            }
        });
    }
    removed
}

/// Collapse whitespace runs, leaving fenced code blocks untouched.
///
/// Indentation inside a code fence is semantic — in Python it *is* the program — so the
/// fence state is tracked and content inside is copied verbatim. A line's leading
/// indentation is kept outside fences too: code pasted without a fence is still code
/// (audit A-013); only runs after the first non-blank character collapse.
fn collapse_outside_code_fences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_fence = false;

    for (index, line) in input.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }

        // Keep the indentation, collapse internal runs of spaces and tabs, and drop
        // trailing whitespace.
        let body = line.trim_start_matches([' ', '\t']);
        out.push_str(&line[..line.len() - body.len()]);
        let mut last_was_space = false;
        let mut collapsed = String::with_capacity(body.len());
        for ch in body.chars() {
            if ch == ' ' || ch == '\t' {
                if !last_was_space {
                    collapsed.push(' ');
                }
                last_was_space = true;
            } else {
                collapsed.push(ch);
                last_was_space = false;
            }
        }
        out.push_str(collapsed.trim_end());
    }

    // Collapse runs of three or more blank lines down to two.
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out
}

/// Whether a message is a tool result: a canonical tool message, or (in a request built
/// from Anthropic blocks directly) a user turn carrying `tool_result` blocks.
fn is_tool_result(message: &Message) -> bool {
    message.role == Role::Tool
        || matches!(&message.content, Some(Content::Parts(parts))
            if parts.iter().any(|p| p.get("type").and_then(|t| t.as_str()) == Some("tool_result")))
}

/// Drop the middle of an over-long conversation, keeping system messages and recent turns.
///
/// The kept window never starts on a tool result: it reaches back to the assistant turn
/// that made the call. Cutting between them orphaned the result, which every provider
/// rejects with a 400 — and a 400 ends the fallback chain (audit A-014).
///
/// Returns the number of messages removed.
fn truncate_history(
    messages: &mut Vec<Message>,
    threshold: usize,
    keep_recent: usize,
    token_budget: Option<u64>,
    estimated_tokens: u64,
) -> usize {
    let exceeds_turns = messages.len() > threshold;
    let exceeds_budget = token_budget.map(|b| estimated_tokens > b).unwrap_or(false);
    if (!exceeds_turns && !exceeds_budget) || keep_recent >= messages.len() {
        return 0;
    }

    // System messages are instructions, not history — they are never candidates.
    let system: Vec<Message> = messages
        .iter()
        .filter(|m| matches!(m.role, Role::System | Role::Developer))
        .cloned()
        .collect();
    let conversation: Vec<Message> = messages
        .iter()
        .filter(|m| !matches!(m.role, Role::System | Role::Developer))
        .cloned()
        .collect();

    if conversation.len() <= keep_recent {
        return 0;
    }

    let window = conversation.len() - keep_recent;
    // The kept window begins on a real user turn wherever one can be reached. Two ways it
    // used not to:
    //
    // - on a tool result, orphaned from the assistant turn that made the call, which every
    //   provider answers 400 — and a 400 ends the fallback chain (audit A-014);
    // - on an assistant turn, which Anthropic and Gemini answer 400 because they require
    //   the first non-system message to be the user's. This is the dominant validity
    //   failure in the compression eval ("first non-system message is Assistant").
    //
    // Reaching further back only ever keeps *more* context, the fail-safe direction. A
    // conversation with no earlier user turn to reach (a pure agentic loop of calls and
    // results) still has to be truncated under budget pressure, so it falls back to the
    // A-014 rule alone rather than giving up on truncation altogether.
    let on_a_user_turn = |index: usize| {
        conversation[index].role == Role::User && !is_tool_result(&conversation[index])
    };
    let mut start = match (0..=window).rev().find(|&i| on_a_user_turn(i)) {
        Some(index) if index > 0 => index,
        _ => window,
    };
    while start > 0 && is_tool_result(&conversation[start]) {
        start -= 1;
    }
    if start == 0 {
        return 0;
    }
    // A user turn that carries something other than text — a screenshot, a document — is
    // kept the way a system message is kept. An image is routinely what the whole thread
    // is *about*, and unlike prose it is not restated by the turns that follow it: drop
    // the 4th user turn's screenshot out of the middle of a 50-turn conversation and the
    // model answers with confidence about something it was never shown. That is audit
    // A-012's class of silent quality loss arriving by truncation rather than by
    // flattening, and it was the whole of the remaining `images kept` gap in the
    // compression eval.
    //
    // Only the caller's own user turns are carried: hoisting an assistant turn would make
    // the first non-system message an assistant one, which Anthropic and Gemini answer
    // 400 to, and hoisting a `tool_result` orphans it from its call, which is the A-014
    // 400. Both would end the fallback chain.
    let carried: Vec<Message> = conversation[..start]
        .iter()
        .filter(|message| {
            message.role == Role::User
                && !is_tool_result(message)
                && message
                    .content
                    .as_ref()
                    .is_some_and(carries_a_non_text_part)
        })
        .cloned()
        .collect();
    let removed = start - carried.len();
    if removed == 0 {
        // Everything the window would have dropped is content that cannot be dropped, so
        // there is nothing to truncate and no reason to tell the model its history is
        // partial.
        return 0;
    }
    let recent = &conversation[start..];

    let mut rebuilt = system;
    // Tell the model its history is partial. Without this it may assume the conversation
    // began at the first message it can see and answer with false confidence about what
    // was already discussed.
    rebuilt.push(Message::text(Role::System, TRUNCATION_MARKER));
    rebuilt.extend(carried);
    rebuilt.extend_from_slice(recent);

    *messages = rebuilt;
    removed
}

/// Whether `content` carries a part no text transformation can preserve — an image, a
/// document, audio. Text parts are excluded: those survive truncation as prose anyway.
fn carries_a_non_text_part(content: &Content) -> bool {
    match content {
        Content::Text(_) => false,
        Content::Parts(parts) => parts
            .iter()
            .any(|part| part.get("type").and_then(|t| t.as_str()) != Some("text")),
    }
}

/// Whether a conversation is long enough to warrant an LLM-generated summary of the
/// dropped history (Phase 5, `P5.4`).
///
/// Summarization costs a model call, so it only pays off on genuinely long conversations,
/// and it never runs on the hot path — [`crate::workers`] produces the summary
/// asynchronously and the next request picks it up.
pub fn warrants_summarization(request: &NormalizedRequest) -> bool {
    request.messages.len() > 100 && request.estimated_input_tokens() > 20_000
}

/// Re-serialise pretty-printed JSON compactly.
///
/// The strongest guarantee in this module: a JSON value that round-trips through
/// `serde_json` is *the same value*. Only insignificant formatting bytes — indentation,
/// the space after `:` and `,`, trailing newlines — are removed. A model parsing the
/// result gets identical data.
///
/// This matters because tool results are overwhelmingly pretty-printed JSON, and
/// indentation is routinely 20-40% of such a payload. It is the largest safe saving
/// available on agentic traffic, and unlike every other transformation here it cannot
/// change meaning even in principle. Applied to each text piece on its own, so a
/// multi-part message keeps its other parts.
fn minify_json_blocks(messages: &mut [Message]) -> usize {
    let mut minified = 0;
    for message in messages.iter_mut() {
        let Some(content) = message.content.as_mut() else {
            continue;
        };
        edit_text(content, |original| {
            let trimmed = original.trim();
            // Cheap gate before attempting a parse: only `{`/`[` can start a JSON document
            // worth minifying, and a short one has nothing to gain.
            if trimmed.len() < 64 || !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
                return None;
            }
            let value = serde_json::from_str::<serde_json::Value>(trimmed).ok()?;
            let compact = serde_json::to_string(&value).ok()?;
            if compact.len() < trimmed.len() {
                minified += 1;
                Some(compact)
            } else {
                None
            }
        });
    }
    minified
}

/// Replace a large block that exactly repeats an earlier one with a pointer to it.
///
/// A retrieval pipeline re-injecting the same document, or an agent re-reading a file it
/// already read, sends the identical payload several times in one conversation. Deleting
/// the later copy would change the turn structure the model reasons over; replacing its
/// body with a one-line reference keeps the structure and drops the tokens.
///
/// Only *byte-identical* bodies are referenced — never merely similar ones — and only
/// above [`LARGE_BLOCK_CHARS`], below which the marker would cost more than it saves.
/// System messages are excluded because [`dedupe_system_messages`] already handles them,
/// and so is multi-part content: two messages with the same text and different images are
/// not duplicates, and replacing one with a marker would delete its image (audit A-012).
/// A message's tool calls are never touched; only its text is replaced.
fn reference_duplicate_blocks(messages: &mut [Message]) -> usize {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut referenced = 0;

    for (index, message) in messages.iter_mut().enumerate() {
        if matches!(message.role, Role::System | Role::Developer) {
            continue;
        }
        let Some(Content::Text(text)) = &message.content else {
            continue;
        };
        if text.len() < LARGE_BLOCK_CHARS {
            continue;
        }
        match seen.get(text) {
            Some(first) => {
                let marker = format!(
                    "[Identical to the content already provided in message {} of this \
                     conversation; omitted here to save context.]",
                    first + 1
                );
                message.content = Some(Content::Text(marker));
                referenced += 1;
            }
            None => {
                seen.insert(text.clone(), index);
            }
        }
    }

    referenced
}

/// Elide the middle of large, stale tool results.
///
/// In an agentic loop the context fills with tool output that has already served its
/// purpose — a file read fifteen steps ago, a search result long since acted on. The
/// recent ones are load-bearing and are never touched; older large ones keep their head
/// and tail (where identifying detail and conclusions live) and lose the middle, with a
/// marker stating exactly how much was removed so the model knows the payload is partial.
///
/// Deliberately not applied to the most recent [`STALE_TOOL_RESULT_AGE`] messages: the
/// tool output a model is actively reasoning about must arrive whole. Each text piece is
/// trimmed on its own, so a result's images survive.
fn trim_stale_tool_results(messages: &mut [Message], stale_age: usize, keep_edge: usize) -> usize {
    let total = messages.len();
    if total <= stale_age {
        return 0;
    }
    let cutoff = total - stale_age;
    let mut trimmed = 0;

    for message in messages.iter_mut().take(cutoff) {
        if !matches!(message.role, Role::Tool) {
            continue;
        }
        let Some(content) = message.content.as_mut() else {
            continue;
        };
        edit_text(content, |text| {
            // Needs to be long enough that removing the middle beats the marker's own cost.
            if text.chars().count() < keep_edge * 2 + LARGE_BLOCK_CHARS {
                return None;
            }
            let chars: Vec<char> = text.chars().collect();
            let head: String = chars[..keep_edge].iter().collect();
            let tail: String = chars[chars.len() - keep_edge..].iter().collect();
            let removed = chars.len() - (keep_edge * 2);
            trimmed += 1;
            Some(format!(
                "{head}\n[... {removed} characters of earlier tool output omitted to save \
                 context ...]\n{tail}"
            ))
        });
    }

    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: Role, text: &str) -> Message {
        Message::text(role, text)
    }

    #[test]
    fn duplicate_system_prompts_are_removed() {
        // The single biggest real-world waste: a framework re-sending the system prompt.
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::System, "You are a helpful assistant with many rules."),
                message(Role::User, "hi"),
                message(Role::System, "You are a helpful assistant with many rules."),
                message(Role::Assistant, "hello"),
                message(Role::System, "You are a helpful assistant with many rules."),
                message(Role::User, "bye"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };

        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.duplicate_system_messages_removed, 2);
        assert_eq!(
            request
                .messages
                .iter()
                .filter(|m| m.role == Role::System)
                .count(),
            1
        );
        assert!(result.tokens_saved() > 0);
    }

    #[test]
    fn different_system_prompts_are_all_kept() {
        // Only exact duplicates go. A changed system message is a deliberate instruction.
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::System, "You are helpful."),
                message(Role::System, "You are helpful and terse."),
                message(Role::User, "hi"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.duplicate_system_messages_removed, 0);
        assert_eq!(request.messages.len(), 3);
    }

    #[test]
    fn code_block_indentation_is_never_touched() {
        // Collapsing whitespace inside a fence would silently corrupt Python.
        let python = "Here is code:\n```python\ndef f():\n    if x:\n        return 1\n```\nDone";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::User, python)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());

        let text = request.messages[0].text_content();
        assert!(text.contains("    if x:"), "indentation lost:\n{text}");
        assert!(
            text.contains("        return 1"),
            "indentation lost:\n{text}"
        );
    }

    #[test]
    fn whitespace_outside_code_is_collapsed() {
        let mut request = NormalizedRequest {
            messages: vec![message(
                Role::User,
                "This    has     lots   of     spaces   and trailing ones.   ",
            )],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        let text = request.messages[0].text_content();
        assert!(!text.contains("  "), "runs remain: {text:?}");
        assert!(
            text.ends_with("ones."),
            "trailing whitespace remains: {text:?}"
        );
        assert!(result.whitespace_chars_removed > 0);
    }

    #[test]
    fn excessive_blank_lines_are_reduced() {
        let mut request = NormalizedRequest {
            messages: vec![message(Role::User, "a\n\n\n\n\n\nb")],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        assert_eq!(request.messages[0].text_content(), "a\n\nb");
    }

    #[test]
    fn short_conversations_are_not_truncated() {
        let mut request = NormalizedRequest {
            messages: (0..10)
                .map(|i| message(Role::User, &format!("turn {i}")))
                .collect(),
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.messages_truncated, 0);
        assert_eq!(request.messages.len(), 10);
    }

    #[test]
    fn long_conversations_keep_the_system_prompt_and_recent_turns() {
        let mut messages = vec![message(Role::System, "You are helpful.")];
        for i in 0..60 {
            messages.push(message(Role::User, &format!("question {i}")));
        }
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };

        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.messages_truncated, 40);

        // The system prompt survives.
        assert_eq!(request.messages[0].text_content(), "You are helpful.");
        // The model is told the history is partial.
        assert!(request
            .messages
            .iter()
            .any(|m| m.text_content() == TRUNCATION_MARKER));
        // The most recent turn survives.
        assert_eq!(
            request.messages.last().unwrap().text_content(),
            "question 59"
        );
        // And the oldest is gone.
        assert!(!request
            .messages
            .iter()
            .any(|m| m.text_content() == "question 0"));
    }

    #[test]
    fn truncation_marker_prevents_false_confidence() {
        // Without the marker the model believes it can see the whole conversation.
        let mut request = NormalizedRequest {
            messages: (0..60)
                .map(|i| message(Role::User, &format!("t{i}")))
                .collect(),
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        assert!(request
            .messages
            .iter()
            .any(|m| m.text_content() == TRUNCATION_MARKER));
    }

    #[test]
    fn disabled_config_changes_nothing() {
        // Zero-retention organisations get their prompt delivered exactly as written.
        let original = NormalizedRequest {
            messages: vec![
                message(Role::System, "dup"),
                message(Role::System, "dup"),
                message(Role::User, "lots     of    space"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let mut request = original.clone();
        let result = compress(&mut request, &CompressorConfig::disabled());
        assert_eq!(request, original);
        assert!(result.is_noop());
    }

    #[test]
    fn compression_reports_accurate_token_deltas() {
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::System, &"a very long system prompt ".repeat(50)),
                message(Role::User, "hi"),
                message(Role::System, &"a very long system prompt ".repeat(50)),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let before = request.estimated_input_tokens();
        let result = compress(&mut request, &CompressorConfig::default());

        assert_eq!(result.tokens_before, before);
        assert_eq!(result.tokens_after, request.estimated_input_tokens());
        assert!(result.tokens_after < result.tokens_before);
        assert!(
            result.savings_percent() > 30.0,
            "{}%",
            result.savings_percent()
        );
    }

    #[test]
    fn compression_never_increases_token_count() {
        // The property that matters: compression must never make a request more expensive.
        let cases = vec![
            vec![message(Role::User, "short")],
            vec![message(Role::User, "```\ncode\n```")],
            vec![message(Role::System, "s"), message(Role::User, "u")],
            (0..80)
                .map(|i| message(Role::User, &format!("m{i}")))
                .collect(),
            vec![message(Role::User, "")],
        ];
        for messages in cases {
            let mut request = NormalizedRequest {
                messages,
                ..NormalizedRequest::simple("gpt-4o", "")
            };
            let result = compress(&mut request, &CompressorConfig::default());
            assert!(
                result.tokens_after <= result.tokens_before,
                "compression grew the request: {} -> {}",
                result.tokens_before,
                result.tokens_after
            );
        }
    }

    #[test]
    fn empty_and_degenerate_inputs_do_not_panic() {
        let mut empty = NormalizedRequest {
            messages: vec![],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut empty, &CompressorConfig::default());
        assert!(result.is_noop());
        assert_eq!(result.savings_percent(), 0.0);
    }

    #[test]
    fn unterminated_code_fence_is_handled_safely() {
        // A malformed fence must not cause the rest of the message to be mangled or lost.
        let mut request = NormalizedRequest {
            messages: vec![message(Role::User, "text\n```\ncode    here\nmore   code")],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        let text = request.messages[0].text_content();
        assert!(
            text.contains("code    here"),
            "content inside the fence was altered: {text:?}"
        );
        assert!(text.contains("more   code"));
    }

    #[test]
    fn summarization_is_reserved_for_very_long_conversations() {
        let short = NormalizedRequest::simple("gpt-4o", "hi");
        assert!(!warrants_summarization(&short));

        // Long in turns but not in tokens: summarization would cost a model call to save
        // very little, so it must not fire.
        let chatty = NormalizedRequest {
            messages: (0..150)
                .map(|i| message(Role::User, &format!("turn {i}")))
                .collect(),
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(!warrants_summarization(&chatty));

        // Both thresholds crossed: >100 turns and >20k estimated tokens.
        let long = NormalizedRequest {
            messages: (0..150)
                .map(|i| message(Role::User, &format!("{} {}", "word ".repeat(120), i)))
                .collect(),
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(
            long.estimated_input_tokens() > 20_000,
            "{}",
            long.estimated_input_tokens()
        );
        assert!(warrants_summarization(&long));
    }

    // ---------------------------------------------------------------------------
    // JSON minification — the provably-lossless transformation.
    // ---------------------------------------------------------------------------

    #[test]
    fn pretty_printed_json_is_minified_to_the_same_value() {
        let pretty = serde_json::to_string_pretty(&serde_json::json!({
            "results": [
                {"file": "src/main.rs", "line": 42, "match": "fn main"},
                {"file": "src/lib.rs", "line": 7, "match": "pub mod"}
            ],
            "truncated": false
        }))
        .unwrap();

        let mut request = NormalizedRequest {
            messages: vec![message(Role::Tool, &pretty)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());

        assert_eq!(result.json_blocks_minified, 1);
        let after = request.messages[0].text_content();
        assert!(after.len() < pretty.len(), "minified form must be shorter");

        let before_value: serde_json::Value = serde_json::from_str(&pretty).unwrap();
        let after_value: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!(
            before_value, after_value,
            "minification must never change the parsed value"
        );
    }

    #[test]
    fn text_that_merely_starts_with_a_brace_is_left_alone() {
        let prose = "{ this is not JSON, it is a sentence that happens to open with a brace \
                     and continues for a while so it clears the length gate comfortably. }";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::User, prose)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.json_blocks_minified, 0);
        assert_eq!(request.messages[0].text_content(), prose);
    }

    // ---------------------------------------------------------------------------
    // Duplicate large blocks.
    // ---------------------------------------------------------------------------

    #[test]
    fn a_repeated_large_block_is_replaced_by_a_reference_not_deleted() {
        let document = "SECTION ".repeat(80);
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::User, &document),
                message(Role::Assistant, "Understood."),
                message(Role::User, &document),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());

        assert_eq!(result.duplicate_blocks_referenced, 1);
        assert_eq!(request.messages.len(), 3);
        assert!(request.messages[2].text_content().contains("Identical to"));
        assert!(result.tokens_saved() > 0);
    }

    #[test]
    fn a_small_repeated_block_is_left_alone() {
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::User, "hello there"),
                message(Role::Assistant, "hi"),
                message(Role::User, "hello there"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.duplicate_blocks_referenced, 0);
        assert_eq!(request.messages[2].text_content(), "hello there");
    }

    // ---------------------------------------------------------------------------
    // Stale tool results.
    // ---------------------------------------------------------------------------

    #[test]
    fn a_stale_tool_result_keeps_its_head_and_tail() {
        let payload = format!("HEAD-MARKER{}TAIL-MARKER", "x".repeat(4000));
        let mut messages = vec![message(Role::Tool, &payload)];
        for i in 0..10 {
            messages.push(message(Role::User, &format!("follow up {i}")));
        }
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());

        assert_eq!(result.stale_tool_results_trimmed, 1);
        let trimmed = request.messages[0].text_content();
        assert!(trimmed.contains("HEAD-MARKER"), "head must survive");
        assert!(trimmed.contains("TAIL-MARKER"), "tail must survive");
        assert!(trimmed.contains("omitted to save context"));
        assert!(trimmed.len() < payload.len());
    }

    #[test]
    fn recent_tool_results_are_never_trimmed() {
        let payload = "y".repeat(5000);
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::User, "run the search"),
                message(Role::Tool, &payload),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.stale_tool_results_trimmed, 0);
        assert_eq!(request.messages[1].text_content(), payload);
    }

    #[test]
    fn every_new_technique_is_off_when_compression_is_disabled() {
        let pretty =
            serde_json::to_string_pretty(&serde_json::json!({"a": [1, 2, 3, 4, 5]})).unwrap();
        let document = "SECTION ".repeat(80);
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::Tool, &pretty),
                message(Role::User, &document),
                message(Role::User, &document),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let before = request.messages.clone();
        let result = compress(&mut request, &CompressorConfig::disabled());

        assert!(result.is_noop());
        assert_eq!(result.json_blocks_minified, 0);
        assert_eq!(result.duplicate_blocks_referenced, 0);
        assert_eq!(result.stale_tool_results_trimmed, 0);
        assert_eq!(request.messages, before, "prompt must be byte-identical");
    }

    #[test]
    fn code_fences_survive_every_technique_together() {
        let code = "Here is the fix:\n```python\ndef f():\n    if x:\n        return 1\n```\n";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::Assistant, code)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        let after = request.messages[0].text_content();
        assert!(
            after.contains("    if x:"),
            "4-space indent must survive: {after}"
        );
        assert!(
            after.contains("        return 1"),
            "8-space indent must survive"
        );
    }

    #[test]
    fn truncation_triggers_on_token_budget_exceeded() {
        // A conversation with only 8 messages (< TRUNCATE_THRESHOLD = 40)
        // but 50,000 tokens (> token_budget = 10,000)
        let large_msg = "word ".repeat(3000); // ~3750 tokens each
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::System, "You are an assistant."),
                message(Role::User, &large_msg),
                message(Role::Assistant, &large_msg),
                message(Role::User, &large_msg),
                message(Role::Assistant, &large_msg),
                message(Role::User, &large_msg),
                message(Role::Assistant, &large_msg),
                message(Role::User, "final question"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };

        let config = CompressorConfig {
            token_budget: Some(10_000),
            truncate_threshold: 40,
            keep_recent: 3,
            ..CompressorConfig::default()
        };

        let result = compress(&mut request, &config);
        assert!(result.messages_truncated > 0);
        assert!(result.tokens_saved() > 0);
        assert!(request
            .messages
            .iter()
            .any(|m| m.text_content() == TRUNCATION_MARKER));
    }

    #[test]
    fn ansi_escapes_are_stripped_cleanly() {
        let text_with_ansi = "Running \x1b[32mtests\x1b[0m... \x1b[1;31mFAILED\x1b[0m";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::Tool, text_with_ansi)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert!(result.ansi_escapes_removed > 0);
        assert_eq!(
            request.messages[0].text_content(),
            "Running tests... FAILED"
        );
    }

    #[test]
    fn ansi_stripping_never_corrupts_utf8() {
        // Regression: the first cut of strip_ansi_escapes walked bytes and re-assembled
        // them as chars, turning "café" into "cafÃ©" in any tool result that contained
        // both ANSI codes and non-ASCII text.
        let text_with_ansi = "Running \x1b[32mtests\x1b[0m for café naïve 中文 ✓";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::Tool, text_with_ansi)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        assert_eq!(
            request.messages[0].text_content(),
            "Running tests for café naïve 中文 ✓"
        );
    }

    #[test]
    fn user_messages_with_ansi_are_left_alone() {
        // A user asking about ANSI codes must have their prompt delivered as written;
        // stripping here would silently change the question being asked.
        let question = "How do I print \x1b[31mred\x1b[0m text in C?";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::User, question)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.ansi_escapes_removed, 0);
        assert_eq!(request.messages[0].text_content(), question);
    }

    #[test]
    fn terminal_carriage_returns_are_compacted() {
        let progress = "Downloading: 10%\rDownloading: 50%\rDownloading: 100%\nDone!";
        let mut request = NormalizedRequest {
            messages: vec![message(Role::Tool, progress)],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert!(result.terminal_logs_compacted > 0);
        assert_eq!(
            request.messages[0].text_content(),
            "Downloading: 100%\nDone!"
        );
    }

    #[test]
    fn tool_schemas_empty_descriptions_are_minified() {
        let tool = serde_json::json!({
            "type": "function",
            "function": {
                "name": "lookup",
                "description": "   ",
                "parameters": {"type": "object"}
            }
        });
        let mut request = NormalizedRequest {
            tools: vec![tool],
            ..NormalizedRequest::simple("gpt-4o", "find something")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.tools_minified, 1);
        assert!(request.tools[0]["function"].get("description").is_none());
    }
    // -----------------------------------------------------------------------------------
    // Multi-part content and tool turns (audit A-012, A-013, A-014)
    // -----------------------------------------------------------------------------------

    fn parts(items: Vec<serde_json::Value>) -> Content {
        Content::Parts(items)
    }

    #[test]
    fn a012_multi_part_content_keeps_every_part_while_its_text_is_compressed() {
        let image = serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}});
        let pretty = serde_json::to_string_pretty(
            &serde_json::json!({"rows": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]}),
        )
        .unwrap();
        let mut request = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(parts(vec![
                    serde_json::json!({"type": "text", "text": "What    does   this   show?"}),
                    image.clone(),
                    serde_json::json!({"type": "text", "text": pretty}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        let Some(Content::Parts(after)) = &request.messages[0].content else {
            panic!(
                "multi-part content was flattened: {:?}",
                request.messages[0].content
            );
        };
        assert_eq!(after.len(), 3);
        assert_eq!(after[0]["text"], "What does this show?");
        assert_eq!(after[1], image, "the image survives untouched");
        assert_eq!(after[2]["text"], "{\"rows\":[1,2,3,4,5,6,7,8,9,10]}");
        assert!(result.whitespace_chars_removed > 0 && result.json_blocks_minified == 1);
    }

    #[test]
    fn a012_tool_calls_tool_messages_and_tool_result_images_are_never_dropped() {
        let calls = serde_json::json!([{"id": "c1", "type": "function",
            "function": {"name": "screenshot", "arguments": "{}"}}]);
        let shot = serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,BBBB"}});
        let mut messages = vec![
            message(Role::User, "take a screenshot"),
            Message {
                role: Role::Assistant,
                content: Some(Content::Text("Taking   it   now.".into())),
                name: None,
                tool_calls: Some(calls.clone()),
                tool_call_id: None,
            },
            Message {
                role: Role::Tool,
                content: Some(parts(vec![
                    serde_json::json!({"type": "text", "text": format!("\x1b[32mok\x1b[0m {}", "x".repeat(2_000))}),
                    shot.clone(),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: Some("c1".into()),
            },
        ];
        for i in 0..8 {
            messages.push(message(Role::User, &format!("follow-up {i}")));
        }
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        assert_eq!(request.messages[1].tool_calls, Some(calls));
        assert_eq!(request.messages[2].tool_call_id.as_deref(), Some("c1"));
        let Some(Content::Parts(result)) = &request.messages[2].content else {
            panic!("tool result flattened");
        };
        assert_eq!(result[1], shot);
        let text = result[0]["text"].as_str().unwrap();
        assert!(!text.contains('\x1b'), "ANSI stripped inside the text part");
        assert!(
            text.contains("omitted to save context"),
            "stale result trimmed in place"
        );
    }

    #[test]
    fn a013_tool_output_and_unfenced_code_keep_their_indentation() {
        let source =
            "def average(xs):\n    if not xs:\n        return 0\n    return sum(xs)  /  len(xs)\n";
        let mut request = NormalizedRequest {
            messages: vec![
                message(Role::User, "Here is my code:\ndef f():\n    return   1"),
                Message {
                    role: Role::Tool,
                    content: Some(Content::Text(source.into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("read".into()),
                },
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        compress(&mut request, &CompressorConfig::default());
        assert_eq!(
            request.messages[1].text_content(),
            source,
            "tool output is data"
        );
        assert_eq!(
            request.messages[0].text_content(),
            "Here is my code:\ndef f():\n    return 1",
            "leading indentation kept, internal runs collapsed"
        );
    }

    /// Anthropic and Gemini answer 400 when the first non-system message is not the
    /// user's, which is the dominant validity failure the compression eval reports. The
    /// window reaches back to a user turn when one is there to reach.
    #[test]
    fn a_truncated_window_begins_on_a_user_turn_when_one_can_be_reached() {
        let mut messages = vec![message(Role::System, "agent")];
        for i in 0..24 {
            messages.push(message(Role::User, &format!("ask {i}")));
            messages.push(Message {
                role: Role::Assistant,
                content: None,
                name: None,
                tool_calls: Some(
                    serde_json::json!([{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "step", "arguments": "{}"}}]),
                ),
                tool_call_id: None,
            });
            messages.push(Message {
                role: Role::Tool,
                content: Some(Content::Text(format!("result {i}"))),
                name: None,
                tool_calls: None,
                tool_call_id: Some(format!("c{i}")),
            });
        }
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        // 72 conversation messages; keeping 20 would start the window on an assistant turn.
        let config = CompressorConfig {
            keep_recent: 20,
            ..CompressorConfig::default()
        };
        let result = compress(&mut request, &config);
        assert!(result.messages_truncated > 0, "still truncates");
        let first_turn = request
            .messages
            .iter()
            .find(|m| !matches!(m.role, Role::System))
            .unwrap();
        assert_eq!(first_turn.role, Role::User);
        assert!(!is_tool_result(first_turn), "and not a tool result");
    }

    /// A-012, by truncation rather than by flattening: the screenshot the whole thread is
    /// about sat in an early user turn, truncation dropped it out of the middle of the
    /// window, and the model answered confidently about an image it was never shown.
    #[test]
    fn a012_truncation_keeps_a_user_turn_that_carries_an_image() {
        let image = || Message {
            role: Role::User,
            content: Some(Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "what is wrong in this screenshot?"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}),
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        };
        let mut messages = vec![message(Role::System, "agent")];
        for i in 0..25 {
            // The 4th user turn carries the image the conversation is about.
            messages.push(if i == 3 {
                image()
            } else {
                message(Role::User, &format!("ask {i}"))
            });
            messages.push(message(Role::Assistant, &format!("answer {i}")));
        }
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let config = CompressorConfig {
            keep_recent: 10,
            ..CompressorConfig::default()
        };
        let result = compress(&mut request, &config);
        assert!(result.messages_truncated > 0, "still truncates");
        assert!(
            request
                .messages
                .iter()
                .any(|m| m.content.as_ref().is_some_and(carries_a_non_text_part)),
            "the image survived: {:?}",
            request.messages
        );
        // And it is carried ahead of the window, so the first turn the model sees is
        // still a user turn (Anthropic and Gemini answer 400 to anything else).
        let first_turn = request
            .messages
            .iter()
            .find(|m| !matches!(m.role, Role::System))
            .unwrap();
        assert_eq!(first_turn.role, Role::User);
        assert!(first_turn
            .content
            .as_ref()
            .is_some_and(carries_a_non_text_part));
    }

    #[test]
    fn a014_truncation_never_leaves_a_tool_result_without_its_call() {
        let mut messages = vec![message(Role::System, "agent")];
        for i in 0..30 {
            messages.push(Message {
                role: Role::Assistant,
                content: None,
                name: None,
                tool_calls: Some(
                    serde_json::json!([{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "step", "arguments": "{}"}}]),
                ),
                tool_call_id: None,
            });
            messages.push(Message {
                role: Role::Tool,
                content: Some(Content::Text(format!("result {i}"))),
                name: None,
                tool_calls: None,
                tool_call_id: Some(format!("c{i}")),
            });
        }
        // 61 messages: truncation keeps 20 of the 60 conversation messages, whose window
        // would otherwise start on a tool result.
        let mut request = NormalizedRequest {
            messages,
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let config = CompressorConfig {
            keep_recent: 21,
            ..CompressorConfig::default()
        };
        let result = compress(&mut request, &config);
        assert!(result.messages_truncated > 0);
        let first_turn = request
            .messages
            .iter()
            .find(|m| !matches!(m.role, Role::System))
            .unwrap();
        assert_eq!(
            first_turn.role,
            Role::Assistant,
            "the window starts on the call"
        );
        let calls: std::collections::HashSet<String> = request
            .messages
            .iter()
            .flat_map(|m| {
                m.tool_call_list()
                    .iter()
                    .filter_map(|c| c["id"].as_str().map(str::to_string))
            })
            .collect();
        for message in request.messages.iter().filter(|m| m.role == Role::Tool) {
            assert!(
                calls.contains(message.tool_call_id.as_deref().unwrap()),
                "orphaned result"
            );
        }
    }

    #[test]
    fn a012_two_system_messages_differing_only_in_an_image_are_both_kept() {
        let with_image = |data: &str| Message {
            role: Role::System,
            content: Some(parts(vec![
                serde_json::json!({"type": "text", "text": "Reference diagram"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{data}")}}),
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        };
        let mut request = NormalizedRequest {
            messages: vec![
                with_image("AAAA"),
                with_image("BBBB"),
                message(Role::User, "compare"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let result = compress(&mut request, &CompressorConfig::default());
        assert_eq!(result.duplicate_system_messages_removed, 0);
        assert_eq!(request.messages.len(), 3);
    }
}
