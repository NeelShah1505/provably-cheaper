# Runbook: updating the model pricing table

**Owner:** whoever is on call for billing accuracy.
**Frequency:** monthly, on every provider price-change announcement, and on the dates in
"Scheduled price changes" below.
**Criticality:** highest. Every savings figure and every invoice line depends on this
table being right.

---

## Why this is a runbook and not a script

Provider prices are published as prose on pricing pages that change layout without
notice. A scraper that silently returns the wrong number is worse than no scraper: it
produces confidently wrong invoices, and `MASTER_BUILD.md` Part 13 item 1 says a
penny-wrong invoice destroys trust.

So a human reads the pages, and the tooling checks arithmetic, flags drift and refuses
to drift silently.

**`openrouter_pricing_reference`** is a separate table, populated by `POST
/api/admin/pricing/openrouter/refresh` with a snapshot of OpenRouter's public
`/api/v1/models` prices. Nothing in the request path, the router or billing reads it, and
**there is deliberately no setting that lets it overwrite `model_pricing`**. OpenRouter
is a reseller: nothing confirms its number equals what Aegis's direct provider account is
billed. The test `pq012_the_openrouter_reference_never_reaches_a_billed_price` pins this.
Do not use it as a source for step 1.

**What the tooling automates, and what it deliberately does not:**

- `workers::pricing_refresh` keeps every replica's in-memory table in sync with
  `model_pricing` within five minutes, so no restart is needed (step 6).
- On every refresh it also logs an `aegis::pricing_drift` **error** for each announced
  provider price change whose date has passed while the table still bills the old price
  (`metering::pricing::scheduled_price_changes`).
- `workers::scheduler`'s nightly `check_pricing_drift` compares the database with memory.

None of these ever writes a price, and nothing compares a price with what a provider
publishes. That takes a human reading the page.

---

## Current state (2026-10-25)

Every OpenAI, Anthropic and Google model was re-read against the providers' own pages on
2026-10-25. The result is in three places that must always agree:

| Where | What | What checks it |
|---|---|---|
| `docs/pricing/official-prices-2026-10-25.{md,json}` | The official prices, cache prices, long-context bands, lifecycle status, with source URLs | — (the source of truth) |
| `apps/gateway/src/metering/pricing.rs` (`with_seed_data`, `cache_rates_for`, `long_context_tier_for`, `RETIRED_MODEL_IDS`) | What a fresh install bills, and what the database is unioned with | unit tests `metering::pricing::official_prices::*` load the JSON |
| `model_pricing` (migration `0028_correct_provider_prices_2026_10_25.sql`) | What production bills | DB-backed tests `pq001_*` in `apps/gateway/tests/security_regressions.rs` |

Model discovery (the provider-credential test, `POST /api/providers/:id/test`) records
availability, never a price. The ids the provider's `/models` listed for that key go into
`provider_model_discovery` (migration 0029, per organisation and provider), and from then
on a model of that provider is offered to that organisation (`/api/models`, `/v1/models`)
and chosen by the router only if the listing has it (`engine::reachability`). A request
that *names* a model the listing lacks is still sent to it: if the provider answers "no
such model", that answer marks it unavailable for 24 hours and later requests naming it
are served by the cheapest reachable model at its tier or above. Only the provider's own
answer counts: HTTP 404 or 410 whose message opens with its not-found sentence about
exactly the id it was sent (`The model `gpt-4.1` does not exist…`, `models/… is not
found`, Anthropic's `model: …`); a 400, or a message that merely quotes the id, never
marks anything, because providers echo request values and the caller writes those. On an
organisation's own keys that answer marks the model for that organisation alone. On the
platform's pooled keys, shared by every organisation without keys of its own, it only
makes the gateway ask the pooled key itself, with a one-word probe it composes (at most
once per model and key every 10 minutes); only the provider's not-found answer to that
probe marks the model for every pooled organisation, and a success clears it. The
listing is recorded
only for the key requests for that provider go out on (the organisation's oldest key for
it); testing a second key for the same provider records nothing. The provider-health
sweep (every `AEGIS_PROVIDER_HEALTH_INTERVAL_HOURS`, 6 by default) refreshes a recorded
listing from the dispatch key, so a model you price, or one the provider grants the key
later, appears without anyone pressing Test again; it never creates a listing for an
organisation that has not tested its key. A listing not refreshed for 7 days
(`LISTING_MAX_AGE_DAYS`) restricts nothing. For pricing, an id the table already prices — itself,
an alias, or a dated snapshot of a verified model (`gpt-5.4-mini-2026-03-17`,
`claude-haiku-4-5-20251001`) — gets no row: billing prices a snapshot with no row of its
own as its model, so a later price change to the model reaches the snapshot too. An
OpenAI fine-tune (`ft:…`) gets no row either: it belongs to the organisation, and
`model_pricing` is shared. Any other id gets an inactive `$0` row whose source starts with
`discovered, unpriced`, for every provider. The gateway never loads such a row, so nothing
routes, lists or bills it at a guess; an explicit request for it is treated like any
unknown model: on an organisation's own key it is passed through and metered at $0 (with
a warning, PQ-006), and on the platform's pooled keys it is refused with
`model_not_allowed` ("no price on this platform yet") until you price it, because the
platform would pay the provider for it. Discovery never changes an existing row (PQ-015).

A dated-snapshot row an earlier discovery wrote (production has them; migration 0028
repriced them as their model) is billed at its own row, not its model's. When a model's
price changes, version its snapshot rows in the same migration, as 0028 does.

Ids waiting for a price are listed under `discovered_unpriced` in `GET /api/admin/pricing`,
or with:

```bash
psql "$DATABASE_URL" -c "SELECT model_id, provider, effective_from AS discovered_at
  FROM model_pricing WHERE effective_to IS NULL AND source LIKE 'discovered, unpriced%'
  ORDER BY provider, model_id;"
```

To price one, supersede its row with a full-column insert (below) carrying the official
price and a dated source.

Rows an earlier version of discovery wrote carry a placeholder price and an `UNVERIFIED`
source, or (the first version) a source starting `Discovered via` and no marker at all.
The gateway treats both as unpriced: never offered or routed, though an explicit request
is still billed at the placeholder. Where the binary's seed has a verified price for the
same id, the seed's price wins (`metering::pricing::merge_with_seed`); an inactive row
stays inactive. Find any still active, per provider, with:

```bash
psql "$DATABASE_URL" -c "SELECT provider, count(*) FROM model_pricing
  WHERE effective_to IS NULL AND is_active
    AND (source LIKE '%UNVERIFIED%' OR source LIKE 'Discovered via%')
  GROUP BY 1 ORDER BY 1;"
```

Price or retire every row it returns before a customer's traffic reaches that model. An
organisation whose only key is for a provider listed here has no routable model from it
until then.

Inactive rows are never offered or routed, but a request that names one is still billed
at its stored price. Migration 0028 deactivated every OpenAI, Anthropic and Google row no
sheet price applies to (previews, Gemma, TTS, Lyria, image and legacy completion models,
and ids such as `openai/chat-latest`) and left its stored price as it was. List them, and
price the ones a customer might name, with:

```bash
psql "$DATABASE_URL" -c "SELECT model_id, input_cost_per_mtok_mc, output_cost_per_mtok_mc, source
  FROM model_pricing WHERE effective_to IS NULL AND NOT is_active
    AND provider IN ('openai', 'anthropic', 'google')
    AND source NOT LIKE '%verified 2026-10-25%' ORDER BY provider, model_id;"
```

---

## Procedure

### 1. Read the current published prices

Read each provider's own pages; the Markdown exports are easiest to read accurately.

| Provider | Pricing | Models and lifecycle |
|---|---|---|
| OpenAI | `developers.openai.com/api/docs/pricing` (`.md` export) | `developers.openai.com/api/docs/models/<id>.md`, `…/docs/deprecations.md`, `…/docs/guides/prompt-caching.md` |
| Anthropic | `platform.claude.com/docs/en/about-claude/pricing` | `…/about-claude/models/overview`, `…/models/<model>/overview`, `…/about-claude/model-deprecations` |
| Google (Gemini API) | `ai.google.dev/gemini-api/docs/pricing` (`.md.txt` export) | `…/gemini-api/docs/models`, `…/docs/deprecations`, `…/docs/changelog` |
| DeepSeek | `api-docs.deepseek.com/quick_start/pricing` | |
| Mistral | `mistral.ai/pricing` | `docs.mistral.ai/getting-started/models` |
| Moonshot | `platform.kimi.ai/docs/pricing` | |

Record the **date you read it**. For every model, record:

- input price
- cached-input (cache read) price
- cache-write price for the default lifetime (Anthropic 5 minutes, OpenAI 30 minutes)
- output price
- any long-context band, with its threshold and the provider's exact wording ("over N" or
  "reaches N")
- context window
- lifecycle status and shutdown date

Traps that have caught people before:

- **Cached input is billed per class, not folded into input.** Each row carries
  `cache_read_bp` and `cache_write_bp`, in basis points of its own input price: published
  cache price × 10,000 / input price. For example, Claude Sonnet 5.5's $0.10 read on $2.00
  is 500, and its $2.50 5-minute write is 12,500. A price with no published cache rate
  gets 10,000 (full input price). Never invent a discount.
- **Long-context bands re-price the whole request** once the total prompt (uncached +
  cache reads + cache writes) is **strictly more than** `long_context_threshold_tokens`.
  Enter "over N" as N; enter "reaches N" (xAI) as N − 1. Today's bands:

  | Provider | Threshold | Long-context price |
  |---|---|---|
  | OpenAI GPT-6, 5.6, 5.5, 5.4 | over 272,000 | 2x input and cache, 1.5x output |
  | Claude Haiku 5.5 | over 100,000 | 5x |
  | Gemini 2.5 Pro and 3.1 Pro | over 200,000 | see the sheet |

- **Reasoning tokens are output.** No column is needed; the adapters put them in output.
  Check a new model does not report them somewhere new, as Gemini's
  `thoughtsTokenCount` does.
- **Floating names** (`gemini-flash-latest`) change model without a price change on the
  sheet. Make each a price alias of the pinned model the provider documents
  (`metering::pricing::PRICE_ALIASES`, and the migration's price-alias table): it is sent
  upstream exactly as requested and billed at every price of its target. Never make it an
  ordinary alias (`PricingTable::register_default_aliases`), which changes the model
  that is dispatched.
- **Promotional prices.** GPT-5.6 Sol's $4/$20 is "available at least through November 21,
  2026". Re-check it after that date.
- **Batch, flex and priority tiers** are not applicable; the gateway serves Standard.

### 2. Convert to micro-cents

The table stores micro-cents per million tokens: `micro_cents_per_mtok = usd_per_mtok ×
1_000_000`, so $2.50/Mtok is `2_500_000`. Check two rows by hand.

### 3. Change the three places together

1. Edit the JSON (`docs/pricing/official-prices-<date>.json`, or a new dated copy) and its
   Markdown twin.
2. Edit the seed in `pricing.rs`: the `m(...)` row, and the `cache_rates_for` /
   `long_context_tier_for` arm if a cache or long-context price changed.
3. Write a new migration (the next number) that supersedes the changed rows. Migration
   0028 is the template: it compares every billed field, closes differing current rows and
   inserts corrected ones, so it is safe to re-run. For one model by hand, the full-column
   form is below. **Copy every column.** An `INSERT` that omits `cache_read_bp`,
   `cache_write_bp` or the long-context triple silently resets them to "no discount, no
   band".

```sql
BEGIN;

UPDATE model_pricing
   SET effective_to = NOW()
 WHERE model_id = 'openai/gpt-6-astra' AND effective_to IS NULL;

INSERT INTO model_pricing (
    model_id, provider, display_name, tier,
    input_cost_per_mtok_mc, output_cost_per_mtok_mc, context_window,
    supports_tools, supports_vision, supports_chat, is_active,
    cache_read_bp, cache_write_bp,
    long_context_threshold_tokens, long_context_input_per_mtok_mc,
    long_context_output_per_mtok_mc, source
) VALUES (
    'openai/gpt-6-astra', 'openai', 'GPT-6 Astra', 'frontier',
    10000000, 50000000, 1050000,
    true, true, true, true,
    1000, 12500,
    272000, 20000000, 75000000,
    'OpenAI published pricing — verified 2026-10-25 by <your name>'
);

COMMIT;
```

Never `UPDATE` a current row's price in place. Superseding keeps an invoice issued last
month recomputable with the prices that were in force then. Never `DELETE` a pricing row.

### 4. Run the checks

```bash
CARGO_BUILD_JOBS=3 cargo test -p aegis-gateway --lib metering::pricing
bash scripts/test-integration.sh security_regressions   # on an aegis_test* database only
```

The `official_prices` tests fail on any number the seed bills from that disagrees with the
JSON. The `pq001_*` DB-backed tests fail on any migrated row that disagrees.

### 5. Verify the database

```bash
# No unverified current rows that can be served.
psql "$DATABASE_URL" -c \
  "SELECT model_id, source FROM model_pricing WHERE effective_to IS NULL AND is_active AND source LIKE '%UNVERIFIED%';"

# Exactly one current price per model.
psql "$DATABASE_URL" -c \
  "SELECT model_id, COUNT(*) FROM model_pricing WHERE effective_to IS NULL GROUP BY model_id HAVING COUNT(*) > 1;"

# Output costs more than input for every chat model (catches transposed columns).
psql "$DATABASE_URL" -c \
  "SELECT model_id FROM model_pricing WHERE effective_to IS NULL AND supports_chat
      AND output_cost_per_mtok_mc < input_cost_per_mtok_mc;"

# A long-context band is complete and costs more than the base band (the CHECK
# constraints enforce this; confirm nothing slipped in before them).
psql "$DATABASE_URL" -c \
  "SELECT model_id FROM model_pricing WHERE effective_to IS NULL
      AND long_context_threshold_tokens IS NOT NULL
      AND long_context_input_per_mtok_mc < input_cost_per_mtok_mc;"
```

All four should return zero rows.

### 6. Reload and confirm what is served

`workers::pricing_refresh` picks the change up within five minutes. To apply it
immediately:

```bash
curl -s -X POST -H "Authorization: Bearer <admin token>" \
  https://<gateway>/api/admin/pricing/reload
```

The reload applies only to the replica it lands on; call it on each replica. Then confirm
what is served. `GET /api/admin/pricing` lists every row the gateway can bill, inactive
ones flagged `is_active: false`, with its cached-input price, cache-write price,
long-context band and source, plus `loaded_at`, `loaded_from`, `active_count` and
`unverified_count` (active rows only). `GET /v1/models` shows customers the same prices under each
model's `aegis` object.

### 7. Record it

Add a dated entry to `docs/pricing/` (what changed, from what, the source URL) and an
audit-log row:

```sql
INSERT INTO audit_logs (org_id, action, resource_type, metadata)
VALUES ('00000000-0000-0000-0000-000000000000', 'pricing.updated', 'model_pricing',
        '{"models_updated": 3, "verified_by": "<your name>"}');
```

---

## Scheduled price changes

These are printed on the providers' sheets as of 2026-10-25. On the day, run the SQL,
then reload (step 6). Until it runs, every pricing refresh logs an `aegis::pricing_drift`
error naming the model, and those models bill at the old rate. In the same change, update
the seed and the JSON to the new price, remove the entry from `scheduled_price_changes()`,
and update the two `pq010_*` tests: they assert that today's seed reports the change as
overdue on its date.

**2026-12-01: Gemini 4 Argon** goes to $4.00 in, $20.00 out and $0.20 cached (still 5% of
input, so `cache_read_bp` stays 500):

```sql
BEGIN;
UPDATE model_pricing SET effective_to = NOW()
 WHERE model_id = 'google/gemini-4-argon' AND effective_to IS NULL;
INSERT INTO model_pricing (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
    output_cost_per_mtok_mc, context_window, supports_tools, supports_vision, supports_chat,
    is_active, cache_read_bp, cache_write_bp, source)
VALUES ('google/gemini-4-argon', 'google', 'Gemini 4 Argon', 'frontier', 4000000, 20000000,
    1048576, true, true, true, true, 500, 10000,
    'Google published pricing — scheduled change of 2026-12-01, applied by <your name>');
COMMIT;
```

**2027-01-01: Gemini 3.8 Flash and 3.6 Flash** go to $1.50 in, $7.50 out and $0.15
cached (still 10%, so `cache_read_bp` stays 1000):

```sql
BEGIN;
UPDATE model_pricing SET effective_to = NOW()
 WHERE model_id IN ('google/gemini-3.8-flash', 'google/gemini-3.6-flash') AND effective_to IS NULL;
INSERT INTO model_pricing (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
    output_cost_per_mtok_mc, context_window, supports_tools, supports_vision, supports_chat,
    is_active, cache_read_bp, cache_write_bp, source)
VALUES
 ('google/gemini-3.8-flash', 'google', 'Gemini 3.8 Flash', 'mid', 1500000, 7500000, 1048576,
  true, true, true, true, 1000, 10000,
  'Google published pricing — scheduled change of 2027-01-01, applied by <your name>'),
 ('google/gemini-3.6-flash', 'google', 'Gemini 3.6 Flash', 'mid', 1500000, 7500000, 1048576,
  true, true, true, true, 1000, 10000,
  'Google published pricing — scheduled change of 2027-01-01, applied by <your name>');
COMMIT;
```

**Lifecycle dates to act on** (retire the row, as in migration 0028's last step):

| Date | Retire |
|---|---|
| 2026-11-30 | `claude-sonnet-4-5`. Repoint the `claude-3-5-sonnet` alias to `anthropic/claude-sonnet-5-5` first |
| 2026-12-11 | `gpt-5`, `gpt-5-mini`, `gpt-5-nano`, `o3` |
| 2027-01-14 | `gpt-4o`, `gpt-4o-mini`, `gpt-4.1`, `gpt-4.1-mini`. The `auto` savings anchor defaults to `openai/gpt-4o`; set `AEGIS_AUTO_ANCHOR_MODEL` before then |
| 2027-04-01 | `gpt-5.1`, `gpt-5.4-nano` |
| 2027-05-07 | `gemini-3.1-flash-lite` |

Add each id to `RETIRED_MODEL_IDS` in the same change: a fresh install bills from the seed,
which the database deactivation does not reach.

---

## If a price went *down*

Historical invoices are unaffected: they were computed with the prices in force at the
time, which is why rows are superseded rather than overwritten.

Note the second-order effect, though: a cheaper premium model narrows the gap routing
exploits, so savings figures fall even though nothing is broken. Expect the question and
have the answer ready.

## If a price went *up*

Check whether any routing decision is now inverted: a model treated as the cheap
alternative might now cost more than the one it substitutes for. The savings calculation
floors at zero and charges no fee in that case, so customers are not over-billed, but we
absorb the overspend. The gateway logs a warning on every request where routing cost more
than the requested model would have. A burst of those after a price change means the
table and the routing tiers have drifted apart.
