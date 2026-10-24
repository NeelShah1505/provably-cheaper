//! Lossless, byte-stable rewrites of tool output.
//!
//! Three things in agent traffic carry tokens and no information:
//!
//! * ANSI escape sequences (colours, bold, cursor movement) in terminal output;
//! * carriage-return progress bars, where a terminal only ever shows the last segment of
//!   each line (`[##   ] 20%\r[#### ] 40%\r[#####] 100%` displays as the last one);
//! * insignificant whitespace in JSON tool results (pretty-printed API responses and
//!   config files).
//!
//! Each rewrite is a pure function of one message's content, so the same message rewrites
//! to the same bytes on every turn and a provider's prompt cache still matches the prefix.
//! Nothing here touches user or assistant prose, code indentation, string contents inside
//! JSON, or images.
//!
//! The legacy compressor's equivalent passes re-serialised JSON through `serde_json`, which
//! reorders keys and rewrites numbers (audit A-030), and collapsed whitespace everywhere
//! outside Markdown fences, which destroyed indentation in Python and YAML tool output
//! (A-013). The JSON pass here works on bytes: it removes whitespace *between* tokens and
//! copies every token — key, string, number — exactly as it was.

/// Strip ANSI escape sequences: CSI (`ESC [ … final`), OSC (`ESC ] … BEL|ST`), and
/// two-byte escapes.
pub fn strip_ansi(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                // Parameters and intermediates, then one final byte in 0x40..=0x7e.
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{07}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// Keep only what a terminal would show of each `\r`-overwritten line: the last non-empty
/// segment. A `\r\n` line ending is a line ending, not an overwrite.
pub fn collapse_carriage_returns(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    text.split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.contains('\r') {
                line.rsplit('\r')
                    .find(|segment| !segment.is_empty())
                    .unwrap_or("")
                    .to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Remove insignificant whitespace from `text` if, and only if, it is one complete JSON
/// value. Tokens are copied byte for byte: key order, number spelling and string contents
/// are untouched. Returns `None` when the text is not JSON or is already minimal.
pub fn minify_json(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    // Validation only; the output is built from the original bytes below.
    serde_json::from_str::<serde::de::IgnoredAny>(trimmed).ok()?;
    let mut out = String::with_capacity(trimmed.len());
    let mut in_string = false;
    let mut escaped = false;
    for c in trimmed.chars() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            ' ' | '\n' | '\r' | '\t' => {}
            _ => out.push(c),
        }
    }
    (out.len() < text.len()).then_some(out)
}

/// All three rewrites, in order, for one tool output.
pub fn clean_tool_output(text: &str) -> String {
    let cleaned = collapse_carriage_returns(&strip_ansi(text));
    minify_json(&cleaned).unwrap_or(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_sequences_are_removed_and_text_kept() {
        let log = "\u{1b}[1m=== tests ===\u{1b}[0m\ntest_a \u{1b}[32mPASSED\u{1b}[0m\n";
        assert_eq!(strip_ansi(log), "=== tests ===\ntest_a PASSED\n");
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{07}after"), "after");
    }

    #[test]
    fn progress_bars_keep_their_final_state() {
        let text = "start\n\r[##    ] 30%\r[####  ] 60%\r[######] 100%\nE   AssertionError\r\nend";
        assert_eq!(
            collapse_carriage_returns(text),
            "start\n[######] 100%\nE   AssertionError\nend"
        );
    }

    #[test]
    fn json_minification_keeps_order_numbers_and_strings_exactly() {
        let pretty = "{\n  \"zeta\": 1.50,\n  \"alpha\": {\n    \"note\": \"two  spaces\\n kept\",\n    \"big\": 12345678901234567890\n  }\n}";
        assert_eq!(
            minify_json(pretty).unwrap(),
            "{\"zeta\":1.50,\"alpha\":{\"note\":\"two  spaces\\n kept\",\"big\":12345678901234567890}}"
        );
        // Audit A-030: serde_json round-tripping would sort keys and turn 1.50 into 1.5.
    }

    #[test]
    fn non_json_and_code_are_left_alone() {
        assert_eq!(minify_json("def f():\n    return {1: 2}"), None);
        assert_eq!(minify_json("{not json"), None);
        let code = "    if tax < 0:\n        raise ValueError(\"negative tax\")\n";
        assert_eq!(
            clean_tool_output(code),
            code,
            "indentation is never touched"
        );
    }

    #[test]
    fn rewrites_are_deterministic_so_cached_prefixes_still_match() {
        let text = "\u{1b}[2mDEBUG\u{1b}[0m x\r[###] 30%\r[######] 100%\n{\n \"a\": 1\n}";
        assert_eq!(clean_tool_output(text), clean_tool_output(text));
    }
}
