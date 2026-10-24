//! The salient-token guard: the second opinion a semantic match needs.
//!
//! Embedding similarity measures topic, not meaning. "Convert 5 USD to EUR" and "Convert 5
//! EUR to USD", "15% of 200" and "15% of 300", "the capital of Australia" and "the capital
//! of Austria", "enable 2FA" and "disable 2FA" are each other's nearest neighbours with
//! similarity well above any usable threshold — the legacy cache served the wrong answer to
//! 36 of 42 such traps in the eval (audit A-010). A match is therefore accepted only if the
//! two questions also agree on the tokens that carry their meaning:
//!
//! * **numbers and arithmetic** — numbers, number-bearing terms ("3x"), currencies, units
//!   next to a number, operators — in order;
//! * **negation** (`not`, `never`, `without`, `don't`, …): same count on both sides;
//! * **opposites** (enable/disable, before/after, …) and **reversed relations** ("integer
//!   to string" vs "string to integer");
//! * **names and acronyms** (Australia, HTTP, GET, II): each must appear, in any case, in
//!   both questions or in neither;
//! * **swaps**: words only one question uses on *both* sides ("ibuprofen" for
//!   "acetaminophen") mean a different question, unless they are listed equivalents
//!   (subscription/plan, change/update, …). A word *added* on one side is elaboration.
//!
//! The guard errs toward missing: a false miss costs one model call, a false hit serves a
//! wrong answer.

use once_cell::sync::Lazy;
use std::collections::BTreeSet;

/// Why the guard rejected a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mismatch {
    Numbers,
    Negation,
    Opposites,
    Entities,
    Substitution,
}

const NEGATIONS: &[&str] = &[
    "not",
    "no",
    "never",
    "without",
    "don't",
    "dont",
    "doesn't",
    "doesnt",
    "isn't",
    "isnt",
    "can't",
    "cant",
    "cannot",
    "won't",
    "wont",
    "shouldn't",
    "aren't",
    "wasn't",
    "didn't",
    "none",
    "nor",
];

const OPPOSITES: &[(&str, &str)] = &[
    ("enable", "disable"),
    ("enabled", "disabled"),
    ("on", "off"),
    ("in", "out"),
    ("login", "logout"),
    ("before", "after"),
    ("above", "below"),
    ("increase", "decrease"),
    ("more", "less"),
    ("higher", "lower"),
    ("max", "min"),
    ("maximum", "minimum"),
    ("buy", "sell"),
    ("add", "remove"),
    ("import", "export"),
    ("upload", "download"),
    ("open", "close"),
    ("start", "stop"),
    ("allow", "deny"),
    ("accept", "reject"),
    ("encrypt", "decrypt"),
    ("inside", "outside"),
    ("first", "last"),
    ("earliest", "latest"),
    ("oldest", "newest"),
    ("push", "pull"),
    ("input", "output"),
    ("left", "right"),
    ("up", "down"),
    ("asc", "desc"),
    ("ascending", "descending"),
    ("true", "false"),
    ("win", "lose"),
    ("profit", "loss"),
    ("credit", "debit"),
    ("send", "receive"),
    ("incoming", "outgoing"),
];

/// Words that may be swapped without changing what is asked. Deliberately short: each
/// group is a set questions use interchangeably.
const EQUIVALENTS: &[&[&str]] = &[
    &["subscription", "plan", "membership"],
    &["cancel", "end", "stop"],
    &["reset", "change", "recover", "update", "modify", "edit"],
    &["password", "passcode"],
    &["download", "export", "save"],
    &["app", "application"],
    &["phone", "mobile", "device"],
    &["offline", "internet"],
    &["refund", "money"],
    &["account", "profile"],
    &["delete", "remove"],
    &["bill", "invoice", "charge"],
    &["email", "e-mail"],
    &["setting", "settings", "option", "options"],
    &["help", "assist"],
    &["contact", "reach"],
    &["author", "wrote", "writer", "written"],
    &["begin", "start"],
    &["fast", "quick"],
    &["fix", "solve", "resolve"],
    &["error", "issue", "problem"],
    &["mean", "meaning", "means"],
    &["explain", "describe"],
    &["difference", "differ"],
];

/// Function words and filler that never carry the meaning of a question.
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "were", "be", "been", "am", "do", "does", "did", "i",
    "me", "my", "we", "our", "you", "your", "it", "its", "this", "that", "these", "those", "of",
    "in", "at", "for", "with", "by", "as", "and", "or", "but", "if", "so", "to", "from", "what",
    "whats", "what's", "how", "why", "when", "where", "which", "who", "can", "could", "would",
    "should", "will", "shall", "may", "might", "must", "please", "tell", "show", "give", "need",
    "want", "like", "just", "there", "way", "any", "some", "about", "into", "get", "got", "have",
    "has", "had", "im", "i'm", "hi", "hey", "thanks", "thank", "ok", "okay", "again", "also",
    "really", "actually", "quick", "quickly", "briefly", "here", "now", "then", "than", "too",
    "very", "much", "many", "one", "between", "vs", "versus", "possible", "anyway", "kind", "sort",
];

/// Currency codes and symbols: meaningful wherever they appear.
static CURRENCIES: Lazy<BTreeSet<&'static str>> = Lazy::new(|| {
    [
        "usd", "eur", "gbp", "jpy", "inr", "cad", "aud", "chf", "cny", "btc", "eth", "$", "€", "£",
        "¥",
    ]
    .into_iter()
    .collect()
});

/// Units: meaningful only next to a number ("10 miles"), because many are also ordinary
/// words ("in", "m", "min").
static UNITS: Lazy<BTreeSet<&'static str>> = Lazy::new(|| {
    [
        "km",
        "kilometer",
        "kilometers",
        "kilometre",
        "kilometres",
        "mile",
        "miles",
        "kg",
        "kilogram",
        "kilograms",
        "lb",
        "lbs",
        "pound",
        "pounds",
        "g",
        "gram",
        "grams",
        "mg",
        "ml",
        "l",
        "liter",
        "liters",
        "litre",
        "litres",
        "m",
        "meter",
        "meters",
        "metre",
        "metres",
        "cm",
        "mm",
        "ft",
        "feet",
        "foot",
        "in",
        "inch",
        "inches",
        "°c",
        "°f",
        "c",
        "f",
        "celsius",
        "fahrenheit",
        "ms",
        "s",
        "sec",
        "second",
        "seconds",
        "min",
        "minute",
        "minutes",
        "h",
        "hr",
        "hour",
        "hours",
        "day",
        "days",
        "week",
        "weeks",
        "month",
        "months",
        "year",
        "years",
        "kb",
        "mb",
        "gb",
        "tb",
        "kib",
        "mib",
        "gib",
        "%",
        "x",
        "times",
        "percent",
    ]
    .into_iter()
    .collect()
});

const OPERATORS: &[&str] = &["+", "-", "*", "/", "=", "<", ">", "^", "×", "÷", "≤", "≥"];

/// Direction words that make "A to B" a different question from "B to A".
const DIRECTIONS: &[&str] = &["to", "into", "from", "than", "vs", "versus", "over"];

static THOUSANDS: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"(\d),(\d{3})\b").expect("static regex"));

fn tokens(text: &str) -> Vec<String> {
    // "1,200" is one number, not two: drop thousands separators before splitting on commas.
    let mut text = text.to_string();
    while THOUSANDS.is_match(&text) {
        text = THOUSANDS.replace_all(&text, "$1$2").into_owned();
    }
    let mut out = Vec::new();
    for raw in text.split(|c: char| c.is_whitespace() || ",;:!?()[]{}\"“”".contains(c)) {
        if OPERATORS.contains(&raw) {
            out.push(raw.to_string());
            continue;
        }
        let t = raw.trim_matches(|c: char| ".'-".contains(c));
        let t = t.strip_suffix("'s").unwrap_or(t);
        if t.is_empty() {
            continue;
        }
        // Split leading currency symbols and trailing percent signs into their own tokens,
        // so "$40" and "40 usd" both yield a number and a currency.
        let mut word = t.to_string();
        for symbol in ['$', '€', '£', '¥'] {
            if let Some(rest) = word.strip_prefix(symbol) {
                out.push(symbol.to_string());
                word = rest.to_string();
            }
        }
        if let Some(rest) = word.strip_suffix('%') {
            out.push(rest.to_string());
            out.push("%".into());
            continue;
        }
        if !word.is_empty() {
            out.push(word);
        }
    }
    out
}

fn has_digit(token: &str) -> bool {
    token.chars().any(|c| c.is_ascii_digit())
}

fn is_number(token: &str) -> bool {
    let t = token.replace(',', "");
    has_digit(&t) && t.parse::<f64>().is_ok()
}

/// Numbers, number-bearing terms ("3x", "v2"), currencies, units next to a number, and
/// arithmetic operators, in order.
fn quantities(tokens: &[String]) -> Vec<String> {
    let lower: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();
    let near_number = |j: Option<usize>| j.and_then(|j| lower.get(j)).is_some_and(|n| has_digit(n));
    let mut out = Vec::new();
    for (i, t) in lower.iter().enumerate() {
        if has_digit(t) || CURRENCIES.contains(t.as_str()) || OPERATORS.contains(&t.as_str()) {
            out.push(t.clone());
        } else if UNITS.contains(t.as_str())
            && (near_number(i.checked_sub(1)) || near_number(Some(i + 1)))
        {
            out.push(t.trim_end_matches('s').to_string());
        }
    }
    out
}

fn negations(tokens: &[String]) -> usize {
    tokens
        .iter()
        .filter(|t| NEGATIONS.contains(&t.to_lowercase().as_str()))
        .count()
}

/// Names and acronyms: capitalised words that do not start a sentence, and all-caps words
/// of two or more letters (HTTP, GET, II). Lowercased, possessives stripped.
fn entities(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut sentence_start = true;
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric());
        let word = trimmed.strip_suffix("'s").unwrap_or(trimmed);
        let letters: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() >= 2 {
            let acronym = letters.iter().all(|c| c.is_uppercase());
            let titled = letters[0].is_uppercase() && letters[1..].iter().any(|c| c.is_lowercase());
            if acronym || (titled && !sentence_start) {
                out.insert(word.to_lowercase());
            }
        }
        sentence_start = raw.ends_with(['.', '?', '!', ':']);
    }
    out
}

/// Every name either question uses must appear (in any case) in both, or in neither.
fn entities_agree(query: &str, q: &[String], candidate: &str, c: &[String]) -> bool {
    let q_words: BTreeSet<String> = q.iter().map(|t| t.to_lowercase()).collect();
    let c_words: BTreeSet<String> = c.iter().map(|t| t.to_lowercase()).collect();
    entities(query)
        .union(&entities(candidate))
        .all(|e| q_words.contains(e) == c_words.contains(e))
}

fn stem(word: &str) -> String {
    let w = word.to_lowercase();
    for suffix in ["ies", "es", "s"] {
        if w.len() > 4 {
            if let Some(stripped) = w.strip_suffix(suffix) {
                return if suffix == "ies" {
                    format!("{stripped}y")
                } else {
                    stripped.to_string()
                };
            }
        }
    }
    w
}

/// (word before, direction, word after) for each direction word, over content words.
fn relations(tokens: &[String]) -> BTreeSet<(String, String, String)> {
    let words: Vec<String> = tokens
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|w| DIRECTIONS.contains(&w.as_str()) || !STOPWORDS.contains(&w.as_str()))
        .collect();
    let mut out = BTreeSet::new();
    for i in 1..words.len().saturating_sub(1) {
        if DIRECTIONS.contains(&words[i].as_str()) {
            out.insert((stem(&words[i - 1]), words[i].clone(), stem(&words[i + 1])));
        }
    }
    out
}

/// Some relation in one question appears reversed in the other.
fn reversed(q: &[String], c: &[String]) -> bool {
    let a = relations(q);
    let b = relations(c);
    a.iter()
        .any(|(x, d, y)| x != y && b.contains(&(y.clone(), d.clone(), x.clone())))
}

fn content_words(tokens: &[String]) -> BTreeSet<String> {
    tokens
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| {
            !STOPWORDS.contains(&t.as_str()) && !is_number(t) && t.chars().any(char::is_alphabetic)
        })
        .map(|t| stem(&t))
        .collect()
}

fn equivalent(a: &str, b: &str) -> bool {
    EQUIVALENTS
        .iter()
        .any(|group| group.contains(&a) && group.contains(&b))
}

/// Accept or reject a semantic match between two questions.
pub fn check(query: &str, candidate: &str) -> Result<(), Mismatch> {
    let q = tokens(query);
    let c = tokens(candidate);

    if quantities(&q) != quantities(&c) {
        return Err(Mismatch::Numbers);
    }
    if negations(&q) != negations(&c) {
        return Err(Mismatch::Negation);
    }
    let qs: BTreeSet<String> = q.iter().map(|t| t.to_lowercase()).collect();
    let cs: BTreeSet<String> = c.iter().map(|t| t.to_lowercase()).collect();
    for (x, y) in OPPOSITES {
        let (x, y) = (x.to_string(), y.to_string());
        if (qs.contains(&x) && cs.contains(&y) && !qs.contains(&y))
            || (qs.contains(&y) && cs.contains(&x) && !qs.contains(&x))
        {
            return Err(Mismatch::Opposites);
        }
    }
    if reversed(&q, &c) {
        return Err(Mismatch::Opposites);
    }
    if !entities_agree(query, &q, candidate, &c) {
        return Err(Mismatch::Entities);
    }

    let qw = content_words(&q);
    let cw = content_words(&c);
    let only_q: Vec<&String> = qw.difference(&cw).collect();
    let only_c: Vec<&String> = cw.difference(&qw).collect();
    let shared = qw.intersection(&cw).count();
    // A swap — words only one question uses, on *both* sides, with the rest shared — is a
    // different question ("ibuprofen" for "acetaminophen"), unless every swapped word has a
    // listed equivalent on the other side. Words added on one side only ("a CSV *file*")
    // are elaboration, not a swap.
    if shared >= 1 {
        let unexplained_q = only_q
            .iter()
            .filter(|a| !only_c.iter().any(|b| equivalent(a, b)))
            .count();
        let unexplained_c = only_c
            .iter()
            .filter(|b| !only_q.iter().any(|a| equivalent(a, b)))
            .count();
        if unexplained_q > 0 && unexplained_c > 0 {
            return Err(Mismatch::Substitution);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_traps_are_rejected() {
        assert_eq!(
            check("Convert 5 USD to EUR", "Convert 5 EUR to USD"),
            Err(Mismatch::Numbers)
        );
        assert_eq!(
            check("What is 15% of 200?", "What is 15% of 300?"),
            Err(Mismatch::Numbers)
        );
        assert_eq!(
            check(
                "What is the capital of Australia?",
                "What is the capital of Austria?"
            ),
            Err(Mismatch::Entities)
        );
        assert_eq!(
            check("How do I enable 2FA?", "How do I disable 2FA?"),
            Err(Mismatch::Opposites)
        );
        assert_eq!(
            check(
                "Is it safe to take ibuprofen with alcohol?",
                "Is it safe to take acetaminophen with alcohol?"
            ),
            Err(Mismatch::Substitution)
        );
        assert_eq!(
            check(
                "Can I use the app offline?",
                "Can I not use the app offline?"
            ),
            Err(Mismatch::Negation)
        );
    }

    #[test]
    fn swaps_of_direction_operators_and_acronyms_are_rejected() {
        assert!(check(
            "Convert 10 miles to kilometers",
            "Convert 10 kilometers to miles"
        )
        .is_err());
        assert!(check(
            "How do I convert an integer to a string in Python?",
            "How do I convert a string to an integer in Python?"
        )
        .is_err());
        assert!(check(
            "Solve for x: 3x - 7 = 2x + 5",
            "Solve for x: 3x + 7 = 2x - 5"
        )
        .is_err());
        assert!(check(
            "What year did World War II end?",
            "What year did World War I end?"
        )
        .is_err());
        assert!(check(
            "How do I make an HTTP POST request in Go?",
            "How do I make an HTTP GET request in Go?"
        )
        .is_err());
    }

    #[test]
    fn paraphrases_pass() {
        for (a, b) in [
            (
                "How do I reset my password?",
                "I forgot my password, how can I reset it?",
            ),
            (
                "How do I cancel my subscription?",
                "how can i cancel my plan",
            ),
            ("What does HTTP 429 mean?", "what does http 429 mean"),
            (
                "python: how to reverse a list",
                "how do i reverse a list in python",
            ),
            (
                "Which city is Australia's capital?",
                "What is the capital of Australia?",
            ),
            (
                "Is there a way to download my habit history as a CSV file?",
                "Can I export my habit history to CSV?",
            ),
        ] {
            assert_eq!(check(a, b), Ok(()), "{a} / {b}");
        }
    }

    #[test]
    fn numbers_compare_after_normalisation() {
        assert_eq!(
            check("Is 1,200 users a lot?", "is 1200 users a lot"),
            Ok(())
        );
        assert_eq!(check("Spend $40 on ads?", "spend $40 on ads"), Ok(()));
        assert_eq!(
            check("Spend $40 on ads?", "Spend $50 on ads?"),
            Err(Mismatch::Numbers)
        );
    }
}
