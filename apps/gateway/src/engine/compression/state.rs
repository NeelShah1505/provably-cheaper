//! The extractive state block: what survives of the turns compaction removes.
//!
//! When a conversation no longer fits, the oldest middle turns are replaced by a block of
//! lines quoted **verbatim** from them — the constraints, decisions, instructions,
//! identifiers and figures the rest of the conversation depends on. Extractive on purpose:
//! nothing in the block was written by Aegis, so it cannot invent a fact or soften a
//! constraint, and every quoted line can be found in the original.
//!
//! Lines are scored on general signals only — obligation and decision language, and the
//! shapes of identifiers (ticket and order numbers, money, percentages, versions, paths,
//! hostnames, `snake_case` names, `"key": value` pairs) and proper names — then the best are
//! kept within a token budget, in their original order. A line with none of these signals
//! is chatter and never makes the block.

use once_cell::sync::Lazy;
use regex::Regex;

/// Who wrote a line, for weighting: the user's own words carry the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    User,
    Assistant,
    Tool,
}

/// One candidate line from a removed turn.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub text: String,
    pub source: Source,
    /// Position in the conversation, for keeping the original order.
    pub order: usize,
}

static OBLIGATION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(must|must not|never|always|don't|do not|only use|required?|requirement|constraint|deadline|budget|decided|agreed|to confirm|going with|instead of|rather than|please don't|avoid|make sure|remember|no outside|hard limit|not allowed|compatible)\b",
    )
    .expect("static regex")
});

static IDENTIFIER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"(#[A-Za-z0-9-]+)",                                       // #A-99812
        r"|(\b[A-Z]{2,}-\d+\b)",                                   // SUP-4471
        r"|(\$\d[\d,]*(\.\d+)?[KMB]?)",                            // $40,000 $18.4M
        r"|(\b\d+(\.\d+)?%)",                                      // 2.9%
        r"|(\b\d+\.\d+(\.\d+)?\b)",                                // 19.1, 3.9
        r"|(\b[\w.-]+/[\w./-]+\b)",                                // billing/money.py
        r"|(\b[a-z0-9-]+\.(internal|local|com|io|dev|net|org)\b)", // staging-db-7.internal
        r"|(\b[a-z]+_[a-z0-9_]+\b)",                               // test_refund_partial
        r#"|("[\w-]+":\s*[\w."-]+)"#,                              // "pool_size": 40
        r"|(\b[\w.+-]+@[\w-]+\.[\w.]+\b)",                         // email
        r"|(https?://\S+)",
        r"|(\b\d{2,}\b)", // other numbers of two+ digits
    ))
    .expect("static regex")
});

static PROPER_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Z][a-z]+(\s+[A-Z][a-z]+)+\b").expect("static regex"));

/// Score one line; zero means "chatter, never keep".
pub fn score(text: &str, source: Source) -> f64 {
    let words = text.split_whitespace().count();
    if words == 0 {
        return 0.0;
    }
    let obligation = OBLIGATION.find_iter(text).count().min(2) as f64;
    let identifiers = IDENTIFIER.find_iter(text).count().min(4) as f64;
    let names = PROPER_NAME.find_iter(text).count().min(2) as f64;
    let signal = 3.0 * obligation + 1.5 * identifiers + 1.0 * names;
    if signal == 0.0 {
        // The user's own words are evidence of intent even without a marker ("the venue is
        // the old boathouse"): they are kept when the budget has room after every marked
        // line. Unmarked assistant and tool prose is chatter.
        return if source == Source::User && words >= 4 {
            USER_BASELINE
        } else {
            0.0
        };
    }
    let weight = match source {
        Source::User => 1.0,
        Source::Assistant => 0.8,
        Source::Tool => 0.6,
    };
    let length = if words > 80 { 0.6 } else { 1.0 };
    signal * weight * length
}

/// Score of an unmarked user line: below every marked line, above nothing.
const USER_BASELINE: f64 = 0.5;

/// Split a message's text into candidate lines: sentences for prose, lines for tool output.
/// Indented code lines are skipped — code is either kept whole in a turn or not at all.
pub fn split(text: &str, source: Source, order: usize, out: &mut Vec<Candidate>) {
    for line in text.lines() {
        let raw = line.trim_end();
        if raw.trim().is_empty() {
            continue;
        }
        if source == Source::Tool && (raw.starts_with("    ") || raw.starts_with('\t')) {
            continue;
        }
        let line = raw.trim();
        if source == Source::Tool || line.len() <= 240 {
            out.push(Candidate {
                text: line.to_string(),
                source,
                order,
            });
            continue;
        }
        // Long prose: split into sentences so one good sentence is not lost in a paragraph.
        let mut start = 0;
        let bytes = line.as_bytes();
        for i in 0..bytes.len() {
            let end_of_sentence = matches!(bytes[i], b'.' | b'!' | b'?')
                && bytes.get(i + 1).is_none_or(|b| *b == b' ');
            if end_of_sentence {
                let sentence = line[start..=i].trim();
                if !sentence.is_empty() {
                    out.push(Candidate {
                        text: sentence.to_string(),
                        source,
                        order,
                    });
                }
                start = i + 1;
            }
        }
        let rest = line[start..].trim();
        if !rest.is_empty() {
            out.push(Candidate {
                text: rest.to_string(),
                source,
                order,
            });
        }
    }
}

/// Choose lines for a block of at most `budget_tokens`, best first, returned in original
/// order. Duplicates (the same line said twice) are kept once.
pub fn select(candidates: &[Candidate], budget_tokens: u64) -> Vec<&Candidate> {
    let mut scored: Vec<(f64, usize, &Candidate)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (score(&c.text, c.source), i, c))
        .filter(|(s, _, _)| *s > 0.0)
        .collect();
    // Highest score first; ties by position so the result is deterministic.
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut chosen: Vec<(usize, &Candidate)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut used = 0u64;
    for (_, i, c) in scored {
        if !seen.insert(c.text.as_str()) {
            continue;
        }
        let cost = c.text.chars().count() as u64 / 4 + 2;
        if used + cost > budget_tokens {
            continue;
        }
        used += cost;
        chosen.push((i, c));
    }
    chosen.sort_by_key(|(i, _)| *i);
    chosen.into_iter().map(|(_, c)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraints_identifiers_and_names_score_and_chatter_does_not() {
        assert!(
            score(
                "Hard constraint: the total budget must stay under $40,000.",
                Source::User
            ) > 4.0
        );
        assert!(score("my order #A-99812 never synced", Source::User) > 0.0);
        assert!(score("btw Dana Ortiz is running point on this", Source::User) > 0.0);
        assert!(score("{\"database\":{\"pool_size\":40}}", Source::Tool) > 0.0);
        assert_eq!(
            score("ok, can you expand on that a bit?", Source::User),
            USER_BASELINE
        );
        assert_eq!(score("yes exactly", Source::User), 0.0);
        assert_eq!(
            score(
                "the agreement provider customer section term notice",
                Source::Assistant
            ),
            0.0
        );
    }

    #[test]
    fn selection_respects_the_budget_and_keeps_order() {
        let mut candidates = Vec::new();
        split(
            "Always write dates as DD/MM/YYYY.\nok cool",
            Source::User,
            1,
            &mut candidates,
        );
        split(
            "Legal says we must never mention Tokenator by name.",
            Source::User,
            2,
            &mut candidates,
        );
        split(
            "Legal says we must never mention Tokenator by name.",
            Source::User,
            3,
            &mut candidates,
        );
        let chosen = select(&candidates, 1_000);
        let texts: Vec<&str> = chosen.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "Always write dates as DD/MM/YYYY.",
                "Legal says we must never mention Tokenator by name."
            ]
        );
        assert!(select(&candidates, 5).len() <= 1);
    }

    #[test]
    fn indented_code_in_tool_output_is_never_quoted() {
        let mut candidates = Vec::new();
        split(
            "    if tax < 0:\n        raise ValueError(\"x\")\nE   AssertionError: 2.7497 != 2.75",
            Source::Tool,
            0,
            &mut candidates,
        );
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].text.starts_with("E   AssertionError"));
    }
}
