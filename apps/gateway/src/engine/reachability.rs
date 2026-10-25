//! Which models an organisation's requests can actually be served by.
//!
//! The founder's request: "the platform must fetch and display as reachable only the
//! models a request can actually be served by". "Reachable" used to mean "the model's
//! provider has a credential": the dashboard's Models page, the overview's ready-to-route
//! chips, the Providers page badges and `/v1/models` (what Cline, Continue and Cursor read)
//! offered every priced model of a configured provider, including models the org's key
//! cannot call — Gemini 2.5 answers new Google projects with `404 … no longer available to
//! new users` (LQ-004) — and the credential test's guessed-price rows for TTS, image and
//! legacy completion models.
//!
//! [`reasons`] is the one decision, used by every surface: the dashboard catalogue
//! (`GET /api/models`), the client catalogue (`GET /v1/models`) and routing eligibility
//! (the legacy router's candidates and the fallback chain's alternates; the v2 planner is
//! wired to it by track R). A model is reachable when it is active, chat-capable on a chat
//! surface, not retired, priced, its provider is configured for the organisation (its own
//! key, or the pooled key it may use), the provider listed it for the organisation's own
//! key when a listing has been recorded, and it was not learned unavailable.
//!
//! The evidence is gathered per request by the caller ([`Evidence`]): the provider
//! listings the credential test records (`provider_model_discovery`, org-scoped) and the
//! models a provider answered "no such model" for in the last [`UNAVAILABLE_TTL`], kept in
//! the shared store per credential scope ([`load_unavailable`]). Only the provider's own
//! 404 about the id it was sent counts ([`is_model_unavailable`]); on the platform's pooled
//! keys, whose scope every organisation without keys of its own shares, only its answer to
//! the gateway's own probe does ([`confirmation_probe`]), so no tenant can place a mark
//! another tenant reads (track Q review round 3).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use uuid::Uuid;

use crate::error::AegisError;
use crate::metering::pricing::{ModelPricing, PricingTable};
use crate::store::KvStore;
use crate::types::ModelTier;

/// How long a provider's "no such model" answer keeps a model out of routing and the
/// reachable set. Long enough that a request does not rediscover a 404 every few
/// minutes; short enough that access granted later comes back within a day even with no
/// traffic to clear it (a success clears it at once).
pub const UNAVAILABLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The `source` a discovered model with no official price is recorded under.
///
/// Such a row is written inactive at $0 and never loaded into the pricing table
/// (`repo::load_pricing` skips it), so routing and billing treat the id exactly like any
/// other unknown model; it exists so `GET /api/admin/pricing` can list it for an operator
/// to price. Model discovery used to insert a guessed price instead
/// (`management::infer_model_pricing_row`), which is how TTS, image, music and legacy
/// completion models became active and billable at made-up prices.
pub const DISCOVERED_UNPRICED: &str = "discovered, unpriced";

/// Why a model is not reachable. The serialised names are the API's
/// `unreachable_reason` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unreachable {
    /// The organisation's own key's provider listing does not include it.
    NotListedByProvider,
    /// The provider answered "no such model" for it under this credential scope recently.
    Unavailable,
    /// No verified price: a discovery placeholder or an `UNVERIFIED` row.
    Unpriced,
    /// Inactive, or retired at its provider.
    Retired,
    /// Not a chat model, on a surface that serves chat.
    NotChat,
    /// No credential the organisation may use reaches its provider.
    NotConfigured,
    /// Above the tier the organisation's plan routes to.
    AbovePlanTier,
}

impl Unreachable {
    /// Every reason, in the order [`Reasons::first`] reports them: evidence about what
    /// the provider serves this organisation first (the most specific, and true whatever
    /// Aegis decides), then the platform's own decisions, then what the organisation can
    /// change by adding a key or a plan.
    pub const ORDER: [Unreachable; 7] = [
        Unreachable::NotListedByProvider,
        Unreachable::Unavailable,
        Unreachable::Unpriced,
        Unreachable::Retired,
        Unreachable::NotChat,
        Unreachable::NotConfigured,
        Unreachable::AbovePlanTier,
    ];

    /// The API name.
    pub fn as_str(self) -> &'static str {
        match self {
            Unreachable::NotListedByProvider => "not_listed_by_provider",
            Unreachable::Unavailable => "unavailable",
            Unreachable::Unpriced => "unpriced",
            Unreachable::Retired => "retired",
            Unreachable::NotChat => "not_chat",
            Unreachable::NotConfigured => "not_configured",
            Unreachable::AbovePlanTier => "above_plan_tier",
        }
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// Every reason a model is unreachable; empty when it is reachable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reasons(u8);

impl Reasons {
    /// No reason at all: reachable.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `reason` is among them.
    pub fn contains(self, reason: Unreachable) -> bool {
        self.0 & reason.bit() != 0
    }

    /// The same set without `reason`, for a caller that knowingly accepts it (an
    /// allow-list naming a price alias accepts that the alias is never offered).
    pub fn without(self, reason: Unreachable) -> Reasons {
        Reasons(self.0 & !reason.bit())
    }

    /// The reason to show, in [`Unreachable::ORDER`].
    pub fn first(self) -> Option<Unreachable> {
        Unreachable::ORDER.into_iter().find(|r| self.contains(*r))
    }

    fn insert(&mut self, reason: Unreachable) {
        self.0 |= reason.bit();
    }
}

/// Which surface asks: one that serves chat completions, or a listing of every model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Chat,
    Any,
}

/// What providers are known to serve an organisation's credentials, beyond "a key
/// exists". Empty evidence restricts nothing.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    /// Per provider, the native ids its `/models` listed for the organisation's own key,
    /// plus the dateless id of every dated snapshot listed (Anthropic lists
    /// `claude-…-20251001`; the gateway sends the alias). A provider with no entry has no
    /// recorded listing and is not restricted by this.
    listed: HashMap<String, HashSet<String>>,
    /// Models learned unavailable under the organisation's credential scope, by
    /// [`availability_id`] (a canonical id is matched too).
    pub unavailable: HashSet<String>,
}

/// How long a recorded provider listing counts as evidence of what a key can call.
///
/// The provider-health sweep refreshes the dispatch key's recorded listing every few
/// hours (`workers::provider_health`), so a listing this old means the key has not been
/// listable for a week; it then restricts nothing, which is how a key behaved before
/// listings existed. A listing that never expired hid every model priced after an
/// organisation's last credential test from its catalogues and its routing for as long as
/// nobody pressed Test again (track Q review round 3).
pub const LISTING_MAX_AGE_DAYS: i32 = 7;

impl Evidence {
    /// Record `provider`'s listing for the organisation's key. Ids are compared without
    /// regard to case: an OpenAI-compatible provider listing `minimax-m3` serves the
    /// catalogue's `MiniMax-M3`, and a listing must never hide a model over spelling.
    pub fn add_listing(&mut self, provider: &str, ids: impl IntoIterator<Item = String>) {
        let entry = self.listed.entry(provider.to_string()).or_default();
        for id in ids {
            let id = id.to_ascii_lowercase();
            if let Some(base) = crate::metering::pricing::snapshot_base(&id) {
                entry.insert(base.to_string());
            }
            entry.insert(id);
        }
    }

    /// Whether a listing is recorded for `provider`.
    pub fn has_listing(&self, provider: &str) -> bool {
        self.listed.contains_key(provider)
    }

    /// Whether the organisation's own listing for `provider` names `native`: `false` when
    /// no listing is recorded (unlike the reachability check, where no listing restricts
    /// nothing). For showing an organisation only what its own key discovered.
    pub fn names(&self, provider: &str, native: &str) -> bool {
        self.listed
            .get(provider)
            .is_some_and(|ids| ids.contains(&native.to_ascii_lowercase()))
    }

    fn lists(&self, provider: &str, native: &str) -> bool {
        self.listed
            .get(provider)
            .is_none_or(|ids| ids.contains(&native.to_ascii_lowercase()))
    }
}

/// The query a provider's `/models` URL takes so that one page holds the whole list:
/// Anthropic pages at 20 and Google at 50 by default, and both allow 1000. A listing that
/// still says it has more is not recorded ([`listing_is_complete`]).
pub fn listing_page_query(provider: &str) -> &'static str {
    match provider {
        "anthropic" => "?limit=1000",
        "google" => "?pageSize=1000",
        _ => "",
    }
}

/// The model ids a provider's `/models` response lists, as its API names them:
/// `data[].id` (OpenAI and the OpenAI-compatible providers, Anthropic) or `models[].name`
/// with Google's `models/` prefix removed. Shared by the credential test
/// (`management::test_provider`) and the provider-health sweep, which both record it.
pub fn listed_model_ids(json: &serde_json::Value) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(items) = json.get("data").and_then(|d| d.as_array()) {
        ids.extend(
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(|i| i.as_str()))
                .map(str::to_string),
        );
    }
    if let Some(items) = json.get("models").and_then(|d| d.as_array()) {
        ids.extend(
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(|i| i.as_str()))
                .map(|name| name.strip_prefix("models/").unwrap_or(name).to_string()),
        );
    }
    ids
}

/// Whether a `/models` response is the whole list: Anthropic says `has_more`, Google
/// returns a `nextPageToken`. A partial list recorded as the key's reach would hide every
/// model on the pages not read, so it is not recorded at all — no listing restricts
/// nothing, which is how a key behaved before listings existed.
pub fn listing_is_complete(json: &serde_json::Value) -> bool {
    let more = json
        .get("has_more")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let next_page = json
        .get("nextPageToken")
        .and_then(|v| v.as_str())
        .is_some_and(|token| !token.is_empty());
    !more && !next_page
}

/// The most of a `/models` response body the gateway reads. OpenAI's, Google's and
/// Anthropic's whole listings are tens of KB. A custom endpoint's base URL points at a
/// server the tenant controls, and the provider-health sweep reads its listing on every
/// replica, unattended: an unbounded body (one that streams JSON for the whole probe
/// timeout) was buffered in full and parsed into a value several times its size, on the
/// office server's memory (track Q review round 3).
pub const MAX_LISTING_BYTES: usize = 4 * 1024 * 1024;

/// The most ids one listing may hold to be recorded. A listing is read back on every
/// request of the organisation (`openai_compat::load_org_reach`); the largest real one is
/// a few hundred ids. A longer one is not recorded at all — a truncated listing would hide
/// every model past the cut — so it narrows nothing, like an incomplete one.
pub const MAX_LISTED_IDS: usize = 5_000;

/// A `/models` response body as JSON, read up to [`MAX_LISTING_BYTES`]: `None` when it is
/// longer (by its `Content-Length`, or as it arrives), unreadable or not JSON. Shared by the
/// credential test (`management::test_provider`) and the provider-health sweep.
pub async fn read_listing(mut response: reqwest::Response) -> Option<serde_json::Value> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_LISTING_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_LISTING_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

/// Whether `listed` (from [`listed_model_ids`]) may be recorded as a key's reach: not
/// empty, and no longer than [`MAX_LISTED_IDS`]. [`listing_is_complete`] is the other half.
pub fn listing_is_recordable(listed: &[String]) -> bool {
    !listed.is_empty() && listed.len() <= MAX_LISTED_IDS
}

/// The id the provider's API receives for `model`: aliases resolved by the table, then
/// the adapter's own prefix removed (LQ-001). A price alias (`gemini-flash-latest`)
/// resolves to itself — it is sent as requested — so it is matched as itself.
pub fn native_id<'a>(model: &'a ModelPricing, pricing: &'a PricingTable) -> &'a str {
    let dispatched = pricing.resolve(&model.model_id).unwrap_or(&model.model_id);
    crate::providers::native_model_id(&model.provider, dispatched)
}

/// The name a learned unavailability of `model` is recorded and checked under: its
/// provider and the id that provider's API receives (`openai/gpt-4.1`).
///
/// Not the row's canonical id: the production table holds bare-name twins of many rows
/// (`gpt-4.1` beside `openai/gpt-4.1`, both priced and active, separate routing
/// candidates), and OpenAI is sent `gpt-4.1` for either. A mark keyed by canonical id
/// left the twin reachable, so the router could choose it for one more guaranteed 404
/// per scope, and `/api/models` showed one spelling unavailable and the other reachable
/// (track Q review round 3). Lower case, as the provider's not-found match is.
pub fn availability_id(model: &ModelPricing, pricing: &PricingTable) -> String {
    format!(
        "{}/{}",
        model.provider,
        native_id(model, pricing).to_ascii_lowercase()
    )
}

/// What stops a request that *names* a model from being served on it at all, among
/// `reasons`: no credential the organisation may use reaches its provider, or the
/// provider answered "no such model" for it under this credential scope in the last
/// [`UNAVAILABLE_TTL`]. `None` when neither holds.
///
/// One rule, for the router's substitution of a named model (`router::passthrough_capped`)
/// and for the fallback chain, which then never ends on the named model
/// (`openai_compat::chain_tail`). The other reasons do not substitute a model the caller
/// named: a retired or unpriced one is still served and billed (A-029), and a provider
/// listing that lacks it is weaker evidence than the provider's own answer — it can be
/// hours old — so the model is tried, and a 404 teaches the mark (CLAUDE.md rule 4: when
/// unsure, keep the requested model; track Q review round 3).
pub fn credential_gap(reasons: Reasons) -> Option<Unreachable> {
    [Unreachable::NotConfigured, Unreachable::Unavailable]
        .into_iter()
        .find(|reason| reasons.contains(*reason))
}

/// Every reason `model` cannot serve this organisation's requests on `surface`.
///
/// * `configured`: the providers the organisation may use — its own keys when it has any,
///   otherwise the pooled ones (`openai_compat::load_org_reach`). `None`
///   restricts nothing (no database and no pool: development and the eval harness). An
///   OpenRouter key reaches every provider's models, as dispatch does.
/// * `evidence`: provider listings and learned unavailability. `None` restricts nothing.
/// * `plan_ceiling`: the plan's tier ceiling, `None` for none (and for a BYOK org). The
///   router passes `None`: it applies the ceiling itself, with its own explanation.
pub fn reasons(
    model: &ModelPricing,
    pricing: &PricingTable,
    configured: Option<&HashSet<String>>,
    evidence: Option<&Evidence>,
    plan_ceiling: Option<ModelTier>,
    surface: Surface,
) -> Reasons {
    let mut reasons = Reasons::default();
    let provider_configured = configured.is_none_or(|configured| {
        configured.contains(&model.provider) || configured.contains("openrouter")
    });
    if let Some(evidence) = evidence {
        // A listing only speaks for a provider the organisation calls with its own key.
        if provider_configured && !evidence.lists(&model.provider, native_id(model, pricing)) {
            reasons.insert(Unreachable::NotListedByProvider);
        }
        if evidence.unavailable.contains(&model.model_id)
            || evidence
                .unavailable
                .contains(&availability_id(model, pricing))
        {
            reasons.insert(Unreachable::Unavailable);
        }
    }
    if is_unpriced(model) {
        reasons.insert(Unreachable::Unpriced);
    }
    // `is_active` already carries RETIRED_MODEL_IDS: every runtime loader forces a retired
    // model inactive (`merge_with_seed`, `PricingSnapshot::seed`). Reading the flag alone
    // keeps tables built otherwise — the eval world's, which replays baselines with Gemini
    // 2.5 active — routing exactly as they did.
    if !model.is_active {
        reasons.insert(Unreachable::Retired);
    }
    if surface == Surface::Chat && !model.supports_chat {
        reasons.insert(Unreachable::NotChat);
    }
    if !provider_configured {
        reasons.insert(Unreachable::NotConfigured);
    }
    if plan_ceiling.is_some_and(|ceiling| model.tier > ceiling) {
        reasons.insert(Unreachable::AbovePlanTier);
    }
    reasons
}

/// The `source` the first model discovery (before the `UNVERIFIED` marker existed) wrote
/// for every id a provider listed, at a guessed price and usually active. Migration 0022
/// still finds those rows by it (`LIKE '%Discovered%'`), and 0028 deactivated them only
/// for OpenAI, Anthropic and Google, so production can still hold such rows for every
/// other provider (fix round 2 review).
pub const LEGACY_DISCOVERED: &str = "Discovered via";

/// Whether `model`'s price is a placeholder rather than one somebody verified: a
/// "discovered, unpriced" row, an `UNVERIFIED` one, or one the first discovery guessed
/// ([`LEGACY_DISCOVERED`]).
pub fn is_unpriced(model: &ModelPricing) -> bool {
    is_placeholder_source(&model.source)
}

/// [`is_unpriced`] on a row's `source` alone, for callers holding a database row.
pub fn is_placeholder_source(source: &str) -> bool {
    source.starts_with(DISCOVERED_UNPRICED)
        || source.starts_with(LEGACY_DISCOVERED)
        || source.contains(crate::metering::pricing::UNVERIFIED)
}

/// The credential scope a learned unavailability belongs to: the organisation's own keys
/// (`byok:<org_id>`) when it has any — exactly when dispatch uses them
/// (`openai_compat::resolve_credential`) — otherwise the platform's pooled keys (`pool`),
/// which every organisation without its own keys shares. Under `pool` each mark also
/// names the pooled key that was told ([`mark_entry`], [`models_marked_on_every_key`]).
pub fn credential_scope(org_id: Uuid, byok: bool) -> String {
    if byok {
        format!("byok:{org_id}")
    } else {
        "pool".to_string()
    }
}

/// A short name for the pooled key an attempt went out on, for its marks under the `pool`
/// scope: the first 12 hex digits of the key's SHA-256. It is not the key, cannot be
/// turned back into it, and is never logged.
pub fn key_fingerprint(api_key: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(api_key.as_bytes())[..6])
}

/// The entry a mark for `model` (its [`availability_id`]) is stored under: the model alone
/// for an organisation's own keys, `<model>@<key fingerprint>` under the `pool` scope.
pub fn mark_entry(model: &str, key_fingerprint: Option<&str>) -> String {
    match key_fingerprint {
        Some(fingerprint) => format!("{model}@{fingerprint}"),
        None => model.to_string(),
    }
}

/// A `pool` mark entry split into its model and the fingerprint of the pooled key it
/// names ([`key_fingerprint`]: exactly 12 lower-case hex digits after the *last* `@`);
/// an entry with no such suffix names no key and is the model as a whole.
///
/// A model id can contain `@` itself: Vertex spells dated snapshots `@YYYYMMDD`, and
/// migration 0028 keeps such rows (`anthropic/claude-opus-4-5@20251101`). Splitting at
/// the first `@` read a mark for that snapshot as one for `anthropic/claude-opus-4-5`
/// (the model that never 404'd), and under `pool` read `20251101@<fingerprint>` as the
/// key, so the snapshot could never be marked (track Q review round 3).
fn split_pool_entry(entry: &str) -> (&str, Option<&str>) {
    match entry.rsplit_once('@') {
        Some((model, fingerprint))
            if fingerprint.len() == 12
                && fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            (model, Some(fingerprint))
        }
        _ => (entry, None),
    }
}

/// The models an organisation's own keys were told do not exist, from its scope's marks
/// ([`load_unavailable`]): the entries themselves, which never name a key
/// ([`mark_entry`]), so a model id containing `@` is read whole. Dispatch spends one key
/// per provider for it (`openai_compat::dispatch_credential`), and adding or deleting one
/// clears the provider's marks, so every mark speaks for the key requests use.
pub fn models_marked(marks: &HashSet<String>) -> HashSet<String> {
    marks.clone()
}

/// The models unavailable on the platform's pooled keys: those that *every* pooled key
/// dispatch may spend on them has answered "no such model" for. `pooled_keys(provider)`
/// gives those keys' fingerprints for a provider's models.
///
/// The deployment can hold several pooled keys for one provider, handed out round-robin
/// (`providers::pool`), from projects with different model access. One shared mark per
/// model let one key's 404 remove the model from routing and `/v1/models` for every
/// pooled organisation for a day, and substitute every request naming it, while the other
/// keys served it (track Q review round 3). With one key per provider this is exactly the
/// one shared mark it was. An entry naming no key (written before keys were named) counts
/// for all of them.
pub fn models_marked_on_every_key(
    marks: &HashSet<String>,
    pooled_keys: impl Fn(&str) -> HashSet<String>,
) -> HashSet<String> {
    let mut told: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut every_key: HashSet<String> = HashSet::new();
    for entry in marks {
        match split_pool_entry(entry) {
            (model, Some(fingerprint)) => {
                told.entry(model).or_default().insert(fingerprint);
            }
            (model, None) => {
                every_key.insert(model.to_string());
            }
        }
    }
    for (model, fingerprints) in told {
        let provider = model
            .split_once('/')
            .map_or(model, |(provider, _)| provider);
        let keys = pooled_keys(provider);
        if keys.iter().all(|key| fingerprints.contains(key.as_str())) {
            every_key.insert(model.to_string());
        }
    }
    every_key
}

fn unavailable_key(scope: &str) -> String {
    format!("aegis:model_unavailable:{scope}")
}

/// How a provider's not-found answer names the model, in lower case: the words before the
/// id, and the quote that closes it. Longest first, so `model models/` is tried before
/// `model `.
const NOT_FOUND_LEADS: [(&str, &str); 7] = [
    // Google, LQ-004: "This model models/gemini-2.5-flash is no longer available to new
    // users."
    ("model models/", ""),
    // Google: "models/gemini-x is not found for API version v1beta, or is not supported…"
    ("models/", ""),
    // OpenAI and the OpenAI-compatible servers: "The model `gpt-4.1-nano` does not exist
    // or you do not have access to it."
    ("model `", "`"),
    ("model '", "'"),
    // Ollama: `model "llama3" not found, try pulling it first`.
    ("model \"", "\""),
    // Anthropic: its `not_found_error` message is exactly "model: claude-…".
    ("model: ", ""),
    // xAI: "The model grok-x does not exist or your team … does not have access to it."
    ("model ", ""),
];

/// What a not-found answer says about the model it names, right after the name.
const NOT_FOUND_PHRASES: [&str; 3] = ["does not exist", "not found", "no longer available"];

/// Whether `message` (lower case) *opens* with the provider saying that the model `id`
/// (lower case) is not found: one of [`NOT_FOUND_LEADS`], then exactly `id` — closed by
/// its quote, or followed by a space, so `gpt-4o` never matches a sentence about
/// `gpt-4o-mini` — then one of [`NOT_FOUND_PHRASES`]; or Anthropic's bare `model: <id>`.
///
/// Anchored at the start of the message, never found anywhere in it: a provider that
/// echoes a request value inside its own error (`Invalid value: '…'`, `Unrecognized
/// request argument supplied: …`, `No such File object: …`) puts the caller's text
/// after its own words, and the caller writes that text (track Q review round 3).
fn opens_with_not_found(message: &str, id: &str) -> bool {
    let sentence = message.trim_start();
    let sentence = ["the ", "this "]
        .into_iter()
        .find_map(|article| sentence.strip_prefix(article))
        .unwrap_or(sentence);
    NOT_FOUND_LEADS.into_iter().any(|(lead, close)| {
        let Some(rest) = sentence
            .strip_prefix(lead)
            .and_then(|rest| rest.strip_prefix(id))
            .and_then(|rest| rest.strip_prefix(close))
        else {
            return false;
        };
        if lead == "model: " && rest.trim().is_empty() {
            return true;
        }
        if close.is_empty() && !rest.starts_with(char::is_whitespace) {
            return false;
        }
        let rest = rest.trim_start();
        let rest = ["is ", "was "]
            .into_iter()
            .find_map(|verb| rest.strip_prefix(verb))
            .unwrap_or(rest);
        NOT_FOUND_PHRASES
            .into_iter()
            .any(|phrase| rest.starts_with(phrase))
    })
}

/// Whether `error` is the provider saying that `sent_id` — exactly the id its API was sent
/// for this attempt — does not exist, or not for this key: OpenAI's `404 The model `…` does
/// not exist or you do not have access to it`, Google's `404 models/… is not found` and
/// `404 This model models/… is no longer available to new users`, Anthropic's
/// `404 model: …`.
///
/// One mark keeps the model out of routing for a day, so every part is required (fix
/// round 2 review; track Q review round 3):
///
/// * HTTP 404 or 410, and nothing else. OpenAI's `model_not_found`, Anthropic's
///   `not_found_error` and Google's `NOT_FOUND` all arrive as 404. The message the adapters
///   keep is the provider's `error.message` (`providers::extract_provider_error`), never
///   its `code` or `type`, so a code word *in the message* only ever came from the request:
///   a 400 echoing a `response_format` value or an unknown top-level field the caller
///   wrote (`"model_not_found gpt-4o-mini"`) marked the model, and under the `pool` scope
///   that took it away from every pooled organisation for a day. A 400 rejecting one of
///   the request's own features, or a 503, says nothing about the model either;
/// * the message opens with the provider's own not-found sentence about `sent_id`
///   ([`opens_with_not_found`]). A bare 404 (a wrong base URL answering with a web
///   server's page), one about another resource or another model, and one that merely
///   quotes the id somewhere are not evidence about this model.
///
/// Under the `pool` scope even this is not enough on its own: the gateway confirms it on
/// the pooled key with a probe it composes itself before anything is marked
/// (`openai_compat::confirm_on_pooled_key`, [`confirmation_probe`]).
pub fn is_model_unavailable(error: &AegisError, sent_id: &str) -> bool {
    let AegisError::Provider {
        status, message, ..
    } = error
    else {
        return false;
    };
    if !matches!(*status, 404 | 410) {
        return false;
    }
    let id = sent_id.trim().to_ascii_lowercase();
    !id.is_empty() && opens_with_not_found(&message.to_ascii_lowercase(), &id)
}

/// How often, at most, the gateway asks one pooled key itself whether it serves one model
/// ([`claim_pool_probe`]). A not-found answer a tenant's request got is only a reason to
/// ask; this bounds what asking can cost the platform, whoever triggers it.
pub const POOL_PROBE_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How long the gateway's own confirmation probe may take. A model the key cannot call is
/// refused at once; anything slower is not a confirmation, and nothing is marked.
pub const POOL_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Claim the one confirmation probe of the mark `entry` (a model on one pooled key) for the
/// next [`POOL_PROBE_INTERVAL`], across every replica. A store error claims nothing: no
/// probe, so no mark, and the model stays routable, as it was before marks existed.
pub async fn claim_pool_probe(store: &dyn KvStore, entry: &str) -> bool {
    matches!(
        store
            .incr_by(
                &format!("aegis:model_unavailable_probe:{entry}"),
                1,
                Some(POOL_PROBE_INTERVAL),
            )
            .await,
        Ok(1)
    )
}

/// The request the gateway sends a pooled key to confirm that it cannot call `model_id`.
///
/// Built here and never from the request that got the not-found answer, so nothing a
/// tenant wrote — no message, field or format — reaches the provider or its answer: the
/// pooled key's mark rests on the provider's reply to the gateway alone (track Q review
/// round 3). A one-word prompt and at most 16 output tokens (OpenAI's Responses API
/// minimum, so no provider refuses the limit itself); a key that cannot call the model is
/// refused before any token is billed.
pub fn confirmation_probe(model_id: &str) -> crate::types::NormalizedRequest {
    crate::types::NormalizedRequest {
        max_tokens: Some(16),
        ..crate::types::NormalizedRequest::simple(model_id, "ping")
    }
}

/// The marks under `scope` that have not expired, as stored ([`mark_entry`]):
/// [`models_marked`] or [`models_marked_on_every_key`] turns them into models. A store
/// error reads as "none": an outage of the store must not take every model away.
pub async fn load_unavailable(store: &dyn KvStore, scope: &str) -> HashSet<String> {
    let now = chrono::Utc::now().timestamp();
    read_marks(store, scope)
        .await
        .into_iter()
        .filter(|(_, expires)| *expires > now)
        .map(|(model, _)| model)
        .collect()
}

/// The most marks one scope keeps. Every request under the scope reads and parses the
/// whole map, and the `pool` scope is shared by every organisation without keys of its
/// own, so its size must not be something a tenant can grow (fix round 2 review). The
/// callers only mark models the catalogue prices, so a scope needs far fewer than this;
/// past it the mark that expires soonest is dropped.
pub const MAX_MARKS_PER_SCOPE: usize = 256;

/// Record that the provider answered "no such model" under `scope`, as the mark `entry`
/// ([`mark_entry`]).
///
/// One JSON map per scope, read, changed and written back. Two requests marking different
/// models at the same instant can lose one mark; the next 404 records it again, which is
/// cheaper than a store round trip per model on every request's read. The map never holds
/// more than [`MAX_MARKS_PER_SCOPE`] marks.
pub async fn mark_unavailable(store: &dyn KvStore, scope: &str, entry: &str) {
    let now = chrono::Utc::now().timestamp();
    let mut marks = read_marks(store, scope).await;
    marks.retain(|_, expires| *expires > now);
    marks.insert(entry.to_string(), now + UNAVAILABLE_TTL.as_secs() as i64);
    while marks.len() > MAX_MARKS_PER_SCOPE {
        // Never the mark just made: it is the freshest evidence there is.
        let Some(soonest) = marks
            .iter()
            .filter(|(marked, _)| marked.as_str() != entry)
            .min_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)))
            .map(|(marked, _)| marked.clone())
        else {
            break;
        };
        marks.remove(&soonest);
    }
    write_marks(store, scope, &marks).await;
    // The model only: under `pool` the entry also names a key's fingerprint, which has no
    // business in a log line.
    tracing::info!(
        scope = %scope,
        model = %split_pool_entry(entry).0,
        "provider has no such model for this credential; kept out of routing for 24 h"
    );
}

/// A success under `scope` on the key the mark `entry` names: whatever the provider said
/// before, it serves the model now.
pub async fn clear_unavailable(store: &dyn KvStore, scope: &str, entry: &str) {
    let mut marks = read_marks(store, scope).await;
    if marks.remove(entry).is_some() {
        write_marks(store, scope, &marks).await;
    }
}

/// A credential for `provider` was added or removed under `scope`: what the old key was
/// told is no evidence about the new one, so every mark for that provider's models goes.
/// Otherwise only a success could clear a mark, and a non-exact request for a marked
/// model is never sent to it, so a replaced key stayed "unavailable" for up to a day
/// (fix round 2 review). An OpenRouter key serves every provider's models when the org has
/// no key of their own (`openai_compat::dispatch`), so a change to one clears the scope.
pub async fn clear_provider_unavailable(store: &dyn KvStore, scope: &str, provider: &str) {
    let prefix = format!("{provider}/");
    let mut marks = read_marks(store, scope).await;
    let before = marks.len();
    marks.retain(|model, _| provider != "openrouter" && !model.starts_with(&prefix));
    if marks.len() != before {
        write_marks(store, scope, &marks).await;
    }
}

async fn read_marks(store: &dyn KvStore, scope: &str) -> HashMap<String, i64> {
    match store.get(&unavailable_key(scope)).await {
        Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
        _ => HashMap::new(),
    }
}

async fn write_marks(store: &dyn KvStore, scope: &str, marks: &HashMap<String, i64>) {
    let key = unavailable_key(scope);
    let result = if marks.is_empty() {
        store.del(&key).await.map(|_| ())
    } else {
        match serde_json::to_string(marks) {
            Ok(json) => store.set_ex(&key, &json, UNAVAILABLE_TTL).await,
            Err(_) => return,
        }
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, "could not record model availability");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metering::pricing::merge_with_seed;

    fn table() -> PricingTable {
        PricingTable::from_models(merge_with_seed(Vec::new()))
    }

    fn configured(providers: &[&str]) -> HashSet<String> {
        providers.iter().map(|p| p.to_string()).collect()
    }

    fn first(
        id: &str,
        configured: Option<&HashSet<String>>,
        evidence: Option<&Evidence>,
        ceiling: Option<ModelTier>,
    ) -> Option<Unreachable> {
        let pricing = table();
        let model = pricing.get_exact(id).expect("seeded").clone();
        reasons(
            &model,
            &pricing,
            configured,
            evidence,
            ceiling,
            Surface::Chat,
        )
        .first()
    }

    #[test]
    fn a_current_priced_model_of_a_configured_provider_is_reachable() {
        let google = configured(&["google"]);
        assert_eq!(
            first("google/gemini-3.8-flash", Some(&google), None, None),
            None
        );
        assert_eq!(first("google/gemini-3.8-flash", None, None, None), None);
    }

    #[test]
    fn each_condition_has_its_own_reason() {
        let google = configured(&["google"]);
        assert_eq!(
            first("openai/gpt-4o-mini", Some(&google), None, None),
            Some(Unreachable::NotConfigured)
        );
        assert_eq!(
            first("google/gemini-2.5-pro", Some(&google), None, None),
            Some(Unreachable::Retired)
        );
        assert_eq!(
            first("openai/text-embedding-3-small", None, None, None),
            Some(Unreachable::NotChat)
        );
        assert_eq!(
            first(
                "anthropic/claude-fable-5-1",
                None,
                None,
                Some(ModelTier::Cheap)
            ),
            Some(Unreachable::AbovePlanTier)
        );
        let mut evidence = Evidence::default();
        evidence
            .unavailable
            .insert("google/gemini-3.8-flash".into());
        assert_eq!(
            first(
                "google/gemini-3.8-flash",
                Some(&google),
                Some(&evidence),
                None
            ),
            Some(Unreachable::Unavailable)
        );
    }

    #[test]
    fn a_listing_restricts_only_its_own_provider_and_matches_native_ids() {
        let both = configured(&["google", "anthropic"]);
        let mut evidence = Evidence::default();
        // Google's ListModels names, `models/` stripped; Anthropic lists dated ids.
        evidence.add_listing("google", ["gemini-3.8-flash".to_string()]);
        evidence.add_listing("anthropic", ["claude-sonnet-4-6-20260217".to_string()]);

        assert_eq!(
            first(
                "google/gemini-3.8-flash",
                Some(&both),
                Some(&evidence),
                None
            ),
            None
        );
        assert_eq!(
            first("google/gemini-2.5-pro", Some(&both), Some(&evidence), None),
            Some(Unreachable::NotListedByProvider),
            "the provider's own answer comes before the platform's retirement"
        );
        assert_eq!(
            first(
                "anthropic/claude-sonnet-4-6",
                Some(&both),
                Some(&evidence),
                None
            ),
            None,
            "a listed dated snapshot makes its dateless alias reachable"
        );
        // Case is not a reason: a listing in another case still names the model.
        let mut shouting = Evidence::default();
        shouting.add_listing("google", ["GEMINI-3.8-FLASH".to_string()]);
        assert_eq!(
            first(
                "google/gemini-3.8-flash",
                Some(&both),
                Some(&shouting),
                None
            ),
            None
        );
        // No OpenAI listing recorded: OpenAI is not restricted by it.
        assert_eq!(
            first("openai/gpt-4o-mini", None, Some(&evidence), None),
            None
        );
    }

    #[test]
    fn unverified_and_discovered_placeholder_prices_are_unpriced() {
        let pricing = table();
        let mut model = pricing
            .get_exact("google/gemini-3.8-flash")
            .unwrap()
            .clone();
        model.source = format!("{DISCOVERED_UNPRICED} — listed by google /models 2026-10-25");
        let r = reasons(&model, &pricing, None, None, None, Surface::Chat);
        assert_eq!(r.first(), Some(Unreachable::Unpriced));
        model.source = crate::metering::pricing::UNVERIFIED.to_string();
        let r = reasons(&model, &pricing, None, None, None, Surface::Chat);
        assert_eq!(r.first(), Some(Unreachable::Unpriced));
    }

    #[test]
    fn every_reason_has_its_api_name_and_a_place_in_the_order() {
        let names: HashSet<&str> = Unreachable::ORDER.iter().map(|r| r.as_str()).collect();
        assert_eq!(
            names,
            [
                "not_configured",
                "not_listed_by_provider",
                "retired",
                "unpriced",
                "unavailable",
                "above_plan_tier",
                "not_chat"
            ]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn model_not_found_answers_are_recognised_and_a_bare_404_is_not() {
        let err = |status: u16, message: &str| AegisError::Provider {
            provider: "openai".into(),
            status,
            message: message.into(),
        };
        assert!(is_model_unavailable(
            &err(
                404,
                "The model `gpt-4.1-nano` does not exist or you do not have access to it."
            ),
            "gpt-4.1-nano"
        ));
        assert!(is_model_unavailable(
            &err(
                404,
                "This model models/gemini-2.5-flash is no longer available to new users."
            ),
            "gemini-2.5-flash"
        ));
        assert!(is_model_unavailable(
            &err(404, "model: claude-3-opus-20240229"),
            "claude-3-opus-20240229"
        ));
        assert!(is_model_unavailable(
            &err(
                404,
                "models/gemini-2.5-pro is not found for API version v1beta, or is not \
                 supported for generateContent."
            ),
            "gemini-2.5-pro"
        ));
        assert!(is_model_unavailable(
            &err(410, "The model Gemini-Old is no longer available."),
            "gemini-old"
        ));
        assert!(is_model_unavailable(
            &err(404, r#"model "llama3" not found, try pulling it first"#),
            "llama3"
        ));
        assert!(!is_model_unavailable(
            &err(404, "<html>Not Found</html>"),
            "gpt-4o"
        ));
        assert!(!is_model_unavailable(
            &err(500, "upstream model gpt-4o overloaded"),
            "gpt-4o"
        ));
        assert!(!is_model_unavailable(
            &AegisError::ProviderTimeout(30),
            "gpt-4o"
        ));
    }

    #[test]
    fn a_not_found_phrase_marks_nothing_without_a_not_found_status_or_the_model_sent() {
        // One mark keeps a model out of routing for a day, for every pooled organisation
        // under the `pool` scope; only the provider saying *this* model is not found may
        // place one (fix round 2 review).
        let err = |status: u16, message: &str| AegisError::Provider {
            provider: "openai".into(),
            status,
            message: message.into(),
        };
        // A request feature the provider dropped, on a 400.
        assert!(!is_model_unavailable(
            &err(
                400,
                "The parameter `logprobs` is no longer available for gpt-4o"
            ),
            "gpt-4o"
        ));
        // A service-level outage.
        assert!(!is_model_unavailable(
            &err(503, "service is no longer available"),
            "gpt-4o"
        ));
        // A 404 about some other model, or another resource.
        assert!(!is_model_unavailable(
            &err(
                404,
                "The model `gpt-4o-mini` does not exist or you do not have access to it."
            ),
            "gpt-4.1"
        ));
        assert!(!is_model_unavailable(
            &err(404, "file-abc123 not found; check the model's files"),
            "gpt-4o"
        ));
        // A not-found code word on another status no longer counts: the adapters keep only
        // the provider's message, so the word came from the request (track Q review
        // round 3; this assertion pinned the hole).
        assert!(!is_model_unavailable(
            &err(
                400,
                r#"{"code":"model_not_found","message":"glm-9 unknown"}"#
            ),
            "glm-9"
        ));
        assert!(!is_model_unavailable(&err(404, "anything"), ""));
    }

    #[test]
    fn an_echoed_request_value_never_reads_as_the_provider_saying_the_model_is_not_found() {
        // Track Q review round 3: providers echo request values in their errors, and the
        // caller writes those values. On the shared `pool` scope one such echo marked a
        // model unavailable for every pooled organisation for a day.
        let err = |status: u16, message: &str| AegisError::Provider {
            provider: "openai".into(),
            status,
            message: message.into(),
        };
        // `response_format: {"type": "model_not_found gpt-4.1"}`.
        assert!(!is_model_unavailable(
            &err(
                400,
                "Invalid value: 'model_not_found gpt-4.1'. Supported values are: 'text', \
                 'json_object', and 'json_schema'."
            ),
            "gpt-4.1"
        ));
        // An unknown top-level field, forwarded verbatim through `extra`.
        assert!(!is_model_unavailable(
            &err(
                400,
                "Unrecognized request argument supplied: model_not_found_gpt-4o-mini"
            ),
            "gpt-4o-mini"
        ));
        // Anthropic's error type, echoed through a 400 rather than sent as one.
        assert!(!is_model_unavailable(
            &err(400, "not_found_error model: claude-haiku-5-5"),
            "claude-haiku-5-5"
        ));
        // Even on a 404, a not-found sentence the caller wrote into another resource's
        // name is not at the start of the provider's message.
        assert!(!is_model_unavailable(
            &err(
                404,
                "No such File object: The model `gpt-4o-mini` does not exist or you do not \
                 have access to it."
            ),
            "gpt-4o-mini"
        ));
        assert!(!is_model_unavailable(
            &err(404, "Invalid file id 'model_not_found gpt-4o-mini'"),
            "gpt-4o-mini"
        ));
    }

    #[test]
    fn a_not_found_answer_counts_only_for_exactly_the_id_that_was_sent() {
        let err = |message: &str| AegisError::Provider {
            provider: "openai".into(),
            status: 404,
            message: message.into(),
        };
        // About a longer id that starts with the one sent.
        assert!(!is_model_unavailable(
            &err("The model `gpt-4o-mini` does not exist or you do not have access to it."),
            "gpt-4o"
        ));
        assert!(!is_model_unavailable(
            &err("models/gemini-3.8-flash-lite is not found for API version v1beta"),
            "gemini-3.8-flash"
        ));
        assert!(!is_model_unavailable(
            &err("model: claude-haiku-5-5-20261001"),
            "claude-haiku-5-5"
        ));
        // The model named, but the sentence is not a not-found one.
        assert!(!is_model_unavailable(
            &err("The model `gpt-4.1` is temporarily overloaded."),
            "gpt-4.1"
        ));
        assert!(!is_model_unavailable(
            &err("model: claude-haiku-5-5 is busy"),
            "claude-haiku-5-5"
        ));
        // Case and surrounding space do not matter; the id does.
        assert!(is_model_unavailable(
            &err("  THE MODEL `GPT-4.1` DOES NOT EXIST or you do not have access to it."),
            "gpt-4.1"
        ));
    }

    #[test]
    fn a_mark_for_an_id_containing_an_at_sign_is_read_as_that_model_under_both_scopes() {
        // Track Q review round 3: Vertex spells snapshots `@YYYYMMDD`, and 0028 keeps such
        // rows active. Splitting an entry at the first `@` attributed the snapshot's mark
        // to the dateless model and, under `pool`, read the date as the key.
        let snapshot = "anthropic/claude-opus-4-5@20251101";
        let byok: HashSet<String> = [snapshot.to_string()].into_iter().collect();
        assert_eq!(models_marked(&byok), byok);

        let fingerprint = key_fingerprint("sk-pool-one");
        let keys = |_: &str| -> HashSet<String> { [fingerprint.clone()].into_iter().collect() };
        let pooled: HashSet<String> = [mark_entry(snapshot, Some(&fingerprint))]
            .into_iter()
            .collect();
        assert_eq!(
            models_marked_on_every_key(&pooled, keys),
            [snapshot.to_string()].into_iter().collect()
        );
        // An entry naming no key is the model whole, `@` and all.
        let unnamed: HashSet<String> = [snapshot.to_string()].into_iter().collect();
        assert_eq!(
            models_marked_on_every_key(&unnamed, keys),
            [snapshot.to_string()].into_iter().collect()
        );
        // Another key's mark on the snapshot is not this key's.
        let other: HashSet<String> = [mark_entry(snapshot, Some(&key_fingerprint("sk-two")))]
            .into_iter()
            .collect();
        assert!(models_marked_on_every_key(&other, keys).is_empty());
    }

    #[tokio::test]
    async fn a_pool_confirmation_probe_is_claimed_once_per_interval_and_carries_nothing_of_the_request(
    ) {
        let store = crate::store::MemoryStore::new();
        let entry = mark_entry("openai/gpt-4o-mini", Some(&key_fingerprint("sk-pool")));
        assert!(claim_pool_probe(&store, &entry).await);
        assert!(!claim_pool_probe(&store, &entry).await, "one per interval");
        let other = mark_entry("openai/gpt-4o-mini", Some(&key_fingerprint("sk-other")));
        assert!(claim_pool_probe(&store, &other).await, "per pooled key");

        let probe = confirmation_probe("openai/gpt-4o-mini");
        assert_eq!(probe.model, "openai/gpt-4o-mini");
        assert_eq!(probe.all_text(), "ping");
        assert_eq!(probe.max_tokens, Some(16));
        assert!(probe.extra.is_empty() && probe.response_format.is_none());
        assert!(probe.tools.is_empty() && !probe.stream);
    }

    #[tokio::test]
    async fn a_listing_body_longer_than_the_cap_is_not_read() {
        // Track Q review round 3: the sweep buffered a tenant endpoint's whole `/models`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let huge = format!(
            r#"{{"data":[{{"id":"{}"}}]}}"#,
            "x".repeat(MAX_LISTING_BYTES)
        );
        let app = axum::Router::new()
            .route(
                "/huge",
                axum::routing::get(move || {
                    let huge = huge.clone();
                    async move { huge }
                }),
            )
            .route(
                "/small",
                axum::routing::get(|| async { r#"{"data":[{"id":"gpt-4.1"}]}"# }),
            )
            .route(
                "/chunked",
                axum::routing::get(|| async {
                    let chunk = axum::body::Bytes::from(vec![b' '; 1024 * 1024]);
                    let chunks = (0..5).map(move |_| Ok::<_, std::io::Error>(chunk.clone()));
                    axum::body::Body::from_stream(futures::stream::iter(chunks))
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::new();
        let get = |path: &str| http.get(format!("http://{address}{path}")).send();

        let small = read_listing(get("/small").await.unwrap()).await.unwrap();
        assert_eq!(listed_model_ids(&small), ["gpt-4.1"]);
        assert!(read_listing(get("/huge").await.unwrap()).await.is_none());
        // No Content-Length: cut off as it arrives.
        assert!(read_listing(get("/chunked").await.unwrap()).await.is_none());

        let too_many: Vec<String> = (0..=MAX_LISTED_IDS).map(|i| format!("m-{i}")).collect();
        assert!(!listing_is_recordable(&too_many));
        assert!(listing_is_recordable(&too_many[..MAX_LISTED_IDS]));
        assert!(!listing_is_recordable(&[]));
    }

    #[test]
    fn legacy_discovered_rows_are_unpriced_too() {
        // The first discovery wrote this source, with no UNVERIFIED marker, at a guessed
        // price; 0028 deactivated such rows only for OpenAI, Anthropic and Google.
        let pricing = table();
        let mut model = pricing
            .get_exact("zai/glm-4.6")
            .cloned()
            .unwrap_or_else(|| {
                pricing
                    .get_exact("google/gemini-3.8-flash")
                    .unwrap()
                    .clone()
            });
        model.source = "Discovered via live zai /models endpoint 2026-09-02".to_string();
        assert!(is_unpriced(&model));
        let r = reasons(&model, &pricing, None, None, None, Surface::Chat);
        assert_eq!(r.first(), Some(Unreachable::Unpriced));
    }

    #[test]
    fn a_mark_covers_the_bare_name_twin_of_the_model_it_was_learned_for() {
        // Track Q review round 3: production holds bare-name twins (`gpt-4.1` beside
        // `openai/gpt-4.1`, both active, separate candidates). A mark keyed by canonical
        // id left the twin routable for one more guaranteed 404 per scope.
        let mut rows = merge_with_seed(Vec::new());
        let canonical = rows
            .iter()
            .find(|m| m.model_id == "openai/gpt-4.1")
            .expect("seeded")
            .clone();
        rows.push(ModelPricing {
            model_id: "gpt-4.1".to_string(),
            ..canonical.clone()
        });
        let pricing = PricingTable::from_models(rows);
        let twin = pricing.get_exact("gpt-4.1").expect("the twin row").clone();
        assert!(twin.is_active && canonical.is_active);
        assert_eq!(availability_id(&canonical, &pricing), "openai/gpt-4.1");
        assert_eq!(availability_id(&twin, &pricing), "openai/gpt-4.1");

        let mut evidence = Evidence::default();
        evidence
            .unavailable
            .insert(availability_id(&canonical, &pricing));
        for model in [&canonical, &twin] {
            let r = reasons(model, &pricing, None, Some(&evidence), None, Surface::Chat);
            assert_eq!(
                r.first(),
                Some(Unreachable::Unavailable),
                "{}",
                model.model_id
            );
        }
    }

    #[test]
    fn under_the_pool_a_model_is_unavailable_only_once_every_pooled_key_was_told() {
        // Track Q review round 3: the deployment can pool several keys per provider, from
        // projects with different model access; one key's 404 took the model away from
        // every pooled organisation for a day while the other keys served it.
        let (one, two) = (
            key_fingerprint("sk-pool-one"),
            key_fingerprint("sk-pool-two"),
        );
        let openai_keys = |provider: &str| -> HashSet<String> {
            match provider {
                "openai" => [one.clone(), two.clone()].into_iter().collect(),
                _ => HashSet::new(),
            }
        };
        let mut marks: HashSet<String> = [mark_entry("openai/gpt-6-astra", Some(&one))]
            .into_iter()
            .collect();
        assert!(models_marked_on_every_key(&marks, openai_keys).is_empty());

        marks.insert(mark_entry("openai/gpt-6-astra", Some(&two)));
        assert_eq!(
            models_marked_on_every_key(&marks, openai_keys),
            ["openai/gpt-6-astra".to_string()].into_iter().collect()
        );

        // With one pooled key its mark is enough, as the one shared mark was.
        let single = |_: &str| -> HashSet<String> { [one.clone()].into_iter().collect() };
        let marks: HashSet<String> = [mark_entry("openai/gpt-6-astra", Some(&one))]
            .into_iter()
            .collect();
        assert_eq!(models_marked_on_every_key(&marks, single).len(), 1);
        // An entry that names no key counts for every key.
        let marks: HashSet<String> = ["openai/gpt-6-astra".to_string()].into_iter().collect();
        assert_eq!(models_marked_on_every_key(&marks, openai_keys).len(), 1);
        // An organisation's own scope names no key: every mark is its model.
        assert_eq!(
            models_marked(&marks),
            ["openai/gpt-6-astra".to_string()].into_iter().collect()
        );
    }

    #[test]
    fn a_key_fingerprint_is_short_stable_and_not_the_key() {
        let key = "sk-proj-0123456789abcdefghijklmnopqrstuvwxyz";
        let fingerprint = key_fingerprint(key);
        assert_eq!(fingerprint, key_fingerprint(key));
        assert_eq!(fingerprint.len(), 12);
        assert!(!key.contains(&fingerprint));
        assert_ne!(fingerprint, key_fingerprint("sk-proj-another-key"));
    }

    #[test]
    fn only_a_missing_credential_or_the_providers_own_404_substitutes_a_named_model() {
        // Track Q review round 3 (CLAUDE.md rule 4): a listing that lacks the model, a
        // retirement or a placeholder price does not move a request off the model it names.
        let mut weak = Reasons::default();
        for reason in [
            Unreachable::NotListedByProvider,
            Unreachable::Retired,
            Unreachable::Unpriced,
            Unreachable::NotChat,
            Unreachable::AbovePlanTier,
        ] {
            weak.insert(reason);
        }
        assert_eq!(credential_gap(weak), None);
        let mut learned = weak;
        learned.insert(Unreachable::Unavailable);
        assert_eq!(credential_gap(learned), Some(Unreachable::Unavailable));
        learned.insert(Unreachable::NotConfigured);
        assert_eq!(credential_gap(learned), Some(Unreachable::NotConfigured));
    }

    #[test]
    fn a_listing_is_parsed_from_either_shape_and_a_further_page_makes_it_incomplete() {
        let openai = serde_json::json!({"object": "list", "data": [{"id": "gpt-4.1"}]});
        assert_eq!(listed_model_ids(&openai), ["gpt-4.1"]);
        assert!(listing_is_complete(&openai));
        let google = serde_json::json!({
            "models": [{"name": "models/gemini-3.8-flash"}], "nextPageToken": "abc"
        });
        assert_eq!(listed_model_ids(&google), ["gemini-3.8-flash"]);
        assert!(!listing_is_complete(&google));
        let anthropic = serde_json::json!({"data": [{"id": "claude-haiku-5-5"}], "has_more": true});
        assert!(!listing_is_complete(&anthropic));
        assert_eq!(listing_page_query("google"), "?pageSize=1000");
        assert_eq!(listing_page_query("openai"), "");
    }

    #[tokio::test]
    async fn a_scope_never_holds_more_than_its_cap_and_drops_the_soonest_expiry_first() {
        let store = crate::store::MemoryStore::new();
        // An old mark that expires soonest, then more fresh ones than the cap allows.
        let now = chrono::Utc::now().timestamp();
        store
            .set_ex(
                &unavailable_key("pool"),
                &format!(r#"{{"openai/oldest":{}}}"#, now + 60),
                Duration::from_secs(120),
            )
            .await
            .unwrap();
        for i in 0..MAX_MARKS_PER_SCOPE + 10 {
            mark_unavailable(&store, "pool", &format!("openai/model-{i}")).await;
        }
        let marks = load_unavailable(&store, "pool").await;
        assert_eq!(marks.len(), MAX_MARKS_PER_SCOPE);
        assert!(
            !marks.contains("openai/oldest"),
            "the soonest expiry goes first"
        );
        // A full scope still takes every new mark, whatever its name sorts as.
        for i in 0..10 {
            let model = format!("aaa/fresh-{i}");
            mark_unavailable(&store, "pool", &model).await;
            let marks = load_unavailable(&store, "pool").await;
            assert!(marks.contains(&model));
            assert_eq!(marks.len(), MAX_MARKS_PER_SCOPE);
        }
    }

    #[tokio::test]
    async fn a_credential_change_clears_only_that_providers_marks() {
        let store = crate::store::MemoryStore::new();
        let scope = credential_scope(Uuid::new_v4(), true);
        mark_unavailable(&store, &scope, "openai/gpt-5").await;
        mark_unavailable(&store, &scope, "google/gemini-3.8-flash").await;
        clear_provider_unavailable(&store, &scope, "openai").await;
        let marks = load_unavailable(&store, &scope).await;
        assert!(!marks.contains("openai/gpt-5"));
        assert!(marks.contains("google/gemini-3.8-flash"));
    }

    #[tokio::test]
    async fn a_mark_is_scoped_expires_with_its_entry_and_a_success_clears_it() {
        let store = crate::store::MemoryStore::new();
        let org = Uuid::new_v4();
        let byok = credential_scope(org, true);
        mark_unavailable(&store, &byok, "openai/gpt-4.1-nano").await;

        assert!(load_unavailable(&store, &byok)
            .await
            .contains("openai/gpt-4.1-nano"));
        assert!(load_unavailable(&store, "pool").await.is_empty());
        assert!(
            load_unavailable(&store, &credential_scope(Uuid::new_v4(), true))
                .await
                .is_empty()
        );

        clear_unavailable(&store, &byok, "openai/gpt-4.1-nano").await;
        assert!(load_unavailable(&store, &byok).await.is_empty());

        // An entry past its expiry reads as absent even while the key lives on.
        store
            .set_ex(
                &unavailable_key("pool"),
                r#"{"openai/gpt-5":1}"#,
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert!(load_unavailable(&store, "pool").await.is_empty());
    }
}
