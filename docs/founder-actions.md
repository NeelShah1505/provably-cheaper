# Founder Actions

Things only you can do: keys, accounts, deploys, and business choices. Each item says
exactly what to do and what it unblocks. Ordered by urgency.

| ID | Urgency | Action | Unblocks |
|----|---------|--------|----------|
| FA-021 | **URGENT** | Check usage on the Aegis API keys that were published in git history (revoked automatically by the next release's migration) and issue new keys for anything that used them; confirm `dev@aegis.local` is not an account you rely on | Leaked keys stop working; no unknown traffic on your providers |
| FA-022 | **URGENT** | Revoke the GitHub access token and the GitLab password/token embedded in this machine's git remote URLs (they were printed into a session transcript); switch to a credential helper | Repository write access cannot be reused |
| FA-017 | **URGENT, before the demo** | Purge and turn off the nginx proxy cache for aegis.aitglobalindia.com (still serving the old build's `/`, `/keys`, `/providers` at 14:10 IST on 2026-10-25) | Home, Keys and Providers load in every browser |
| FA-019 | High, before the demo | Remove provider-retired models from the QA member key's allowed list (gemini-2.5-pro, gemini-2.5-flash, gemini-2.5-flash-lite, gpt-4-turbo); after the pricing release, consider adding the current ones (claude-sonnet-5-5, claude-opus-5-5, gpt-6-luna, gpt-6.1-sol) | No 404/410 errors on the demo key |
| FA-020 | High, after testing | Change the member and owner dashboard passwords and revoke the QA API key that were shared for live testing | Credentials shared in chat stop working |
| FA-002 | **URGENT, today** | Disable the 10 demo accounts on every deployed instance (see below) | Closes a live account-takeover hole |
| FA-005 | **URGENT, today** | Rotate every production secret printed into GitLab CI job logs; erase those logs | Closes a credential leak |
| FA-006 | High | Run the new CI checks once on the office runner before merging this branch | A deploy gate you can trust |
| FA-001 | High | Provide provider API keys for live evals | Live quality evals (offline evals already run) |
| FA-003 | High | Confirm the self-hosted default plan | Correct plan gating on the office server |
| FA-008 | High | Set `AEGIS_TRUSTED_PROXIES` to your real proxy ranges (office + cloud) when deploying this branch | Login/signup throttles work per client |
| FA-009 | High | Tell customers who use API-key "Reveal" before deploying; decide on legacy key copies | Key reveal is off by default after this deploy |
| FA-010 | High | Confirm the dashboard host and all its subdomains are HTTPS before deploying (HSTS) | Safe HSTS rollout |
| FA-011 | Medium | Local dev: add `AEGIS_ENV=dev` and `AEGIS_PLAN_FLOOR=enterprise` to your `.env` | Gateway starts locally with all features |
| FA-007 | Medium | Set `NEXT_PUBLIC_SALES_EMAIL` for the dashboard's Enterprise contact link | Enterprise upgrade path |
| FA-004 | Medium | Decide whether `docs/` goes to the company GitLab | Pushing this branch |

---

## FA-002 — URGENT: demo accounts with a published password exist on every deployment

Migration `0019_seed_demo_rbac_users.sql` creates 10 email-verified users across four orgs
(including an **Enterprise owner**) with one password, which is written in the migration
file itself. Migrations run on every deployment, so the office server at
`129.121.135.39` almost certainly has them right now.

The `claude-overhaul` branch adds migration `0024_disable_seeded_demo_accounts.sql`, which
disables these logins automatically, but it only takes effect when you deploy. **Until
then, on each deployed instance**, run the same statements by hand:

```sql
-- Run as the database owner on each deployed instance. Not destructive: it keeps every
-- row, makes the password unusable, disables the account and ends live sessions. It only
-- touches accounts still on the published password, so one you already changed is left
-- alone.
BEGIN;
WITH demo AS (
    SELECT id FROM users
     WHERE email LIKE '%@aegis.local'
       AND password_hash = '$argon2id$v=19$m=19456,t=2,p=1$wOr5Z7+FZKkctsBbQl8zpw$6hBSkrjmCvvWu3RSJ8zZz4YhWi8c2RyNj0B+eBZLr8A'
)
UPDATE sessions SET expires_at = NOW()
 WHERE user_id IN (SELECT id FROM demo) AND expires_at > NOW();
UPDATE users SET password_hash = NULL, disabled_at = COALESCE(disabled_at, NOW())
 WHERE email LIKE '%@aegis.local'
   AND password_hash = '$argon2id$v=19$m=19456,t=2,p=1$wOr5Z7+FZKkctsBbQl8zpw$6hBSkrjmCvvWu3RSJ8zZz4YhWi8c2RyNj0B+eBZLr8A';
COMMIT;
```

Then check the audit log for any `user.login` by those users that you did not perform.

**Local development:** the migration also disables the demo accounts on your laptop's
database. To get them back there (never on a server):
`psql "$DATABASE_URL" -v i_am_local_dev=yes -f scripts/dev-demo-accounts.sql`.

## FA-005 — URGENT: production secrets are printed in GitLab CI job logs

`.gitlab-ci.yml` (commits `c5068ae` / `a4772d0`, "added a step to view the generated env
file") runs `cat infra/self-hosted.env` on every deploy. That file contains
`PROD_DATABASE_URL` (with the DB password), `AEGIS_MASTER_KEY` (decrypts every stored
provider key), `REDIS_PASSWORD`, `SMTP_PASSWORD`, `RESEND_API_KEY` and
`AEGIS_LICENSE_KEY`. GitLab only masks variables flagged "masked" *and* in a maskable
format; a base64 master key or a URL with `@` in it often is not. Assume every value is
readable by anyone who can open the pipeline logs.

The `claude-overhaul` branch removes the `cat` step. You still need to:

1. In GitLab → CI/CD → Pipelines, **erase the job logs** of every `PROD_deploy` run since
   `c5068ae` (each job page has an "Erase job log" button).
2. **Rotate**: the Postgres password (then update `PROD_DATABASE_URL`), `REDIS_PASSWORD`,
   `SMTP_PASSWORD`, `RESEND_API_KEY`. Mark each GitLab variable as *Masked* and *Protected*.
3. **`AEGIS_MASTER_KEY`** cannot simply be replaced: stored provider keys are encrypted
   with it. Follow `docs/runbooks/master-key-rotation.md` (added on this branch) to
   re-encrypt, or, if the stored provider keys are few, delete them in the dashboard,
   rotate the master key, and re-enter them. Also rotate the upstream provider keys
   themselves (OpenAI/Anthropic/etc. dashboards): whoever holds the old master key and a DB
   dump can decrypt them.

## FA-006 — Run the new CI checks once on the office runner

`.gitlab-ci.yml` now has a `check` stage (`gateway_checks`, `web_checks`) that must pass
before `PROD_deploy` runs. I could not run GitLab CI from here, so it has never run on your
runner. It assumes the runner tagged `AIT-aapnel-51` is a **shell executor on the
deployment host with Docker** (which the existing deploy job already requires).

1. Push the branch to a non-`main` branch and open a merge request into `main`. That runs
   only the checks; nothing deploys from a merge request.
2. Expect the first `gateway_checks` run to take 15–25 minutes (cold Rust build inside a
   container). Later runs reuse the `aegis-ci-*` Docker volumes and are much faster.
3. If a job fails for an environment reason (no Docker access, no outbound network for
   crates/npm), tell me the error; do not delete the stage to get a deploy through.
4. Disk: the cache volumes grow to a few GB. `docker volume rm aegis-ci-target` resets the
   Rust cache if it ever needs to be reclaimed.

## FA-007 — Sales email for Enterprise upgrades

The billing page's Enterprise card links to `mailto:` the address in
`NEXT_PUBLIC_SALES_EMAIL` (default `sales@aegis.dev`, a placeholder). Set the real address
as a build argument/env var for the web image. It is inlined at build time.

## FA-008 — Trusted proxies for client IPs (audit A-007)

The gateway now believes `X-Forwarded-For` / `CF-Connecting-IP` only from addresses in
`AEGIS_TRUSTED_PROXIES`. Without the right value, either every visitor shares one
20-per-minute login bucket (proxy not trusted), or a user inside a trusted range can claim
another address.

- **Office (aaPanel):** run `docker network inspect aapanel` on the server and put that
  subnet in the GitLab variable `PROD_AEGIS_TRUSTED_PROXIES` (the CI env file now passes it
  through; empty keeps the shipped default, which trusts every private range). Confirm
  aaPanel's site config appends the client address (`proxy_set_header X-Forwarded-For
  $proxy_add_x_forwarded_for;`). If the gateway port is reached directly with no proxy, set
  it to `none`.
- **Cloud (Coolify + Cloudflare):** set `AEGIS_TRUSTED_PROXIES` to the Coolify proxy
  network's subnet (`docker network inspect coolify`) plus every range listed at
  https://www.cloudflare.com/ips/.
- **After deploying:** if the gateway log shows the one-time warning "ignored
  X-Forwarded-For/CF-Connecting-IP from a peer that is not in AEGIS_TRUSTED_PROXIES", the
  proxy is not trusted yet.

## FA-009 — API-key reveal becomes opt-in (audit A-008)

After this branch deploys, every organisation has `allow_key_reveal = false`. Keys keep
working, but none can be revealed again until an owner or admin turns reveal on in
Settings (with the risk wording shown there) — and turning it off deletes the stored
copies. Before deploying: tell customers who rely on "Reveal" that they should copy keys at
creation or enable the setting. Also decide what to do with the legacy copies created since
migration 0018: they are encrypted under the **global master key that leaked in CI
(FA-005)**. Rotating the master key (runbook) re-encrypts them; deleting them (setting
reveal off for every org, then on again where wanted) removes the risk entirely.

## FA-010 — HTTPS everywhere before HSTS ships (audit A-035)

The dashboard now sends `Strict-Transport-Security: max-age=63072000; includeSubDomains`
when its site URL is https. Browsers remember it for two years from the first visit.
Confirm that `PROD_AEGIS_APP_URL` is https and that every subdomain of that host serves
HTTPS; if any must stay plain HTTP, say so and `includeSubDomains` will be dropped. After
the deploy, `curl -sI https://<dashboard>/login | grep -iE 'content-security|strict-transport'`
and open a few pages with the browser console: "Refused to connect" means
`AEGIS_API_PUBLIC_URL` does not match the gateway the browser calls.

## FA-011 — Local development settings

`AEGIS_ENV` is now required (unset refuses to start) and development no longer unlocks
paid features by itself. In your local `.env` (never committed), make sure it has
`AEGIS_ENV=dev`, and add `AEGIS_PLAN_FLOOR=enterprise` if you want every local org to have
every feature. `scripts/seed_scenario` needs `AEGIS_ENV=dev` too.

## FA-013 — URGENT: deploy the security release to aegis.aitglobalindia.com

Production runs `main` (`613935d`). That build has Next.js 15.5.23, which carries an
unauthenticated remote-code-execution advisory (A-059). It also still has the
published-password demo accounts (A-001) and paid plans a signup can give itself (A-002).
The branch fixes all three. Claude does not deploy (hard stop); the complete procedure is
`docs/runbooks/deploy-claude-overhaul.md`:

1. FA-005 first (secrets already printed in CI).
2. Back up the database.
3. Set `PROD_AEGIS_TRUSTED_PROXIES` if your proxy is outside the private ranges.
4. Push the branch to `origin`.
5. Open a merge request into `main` and wait for its check pipeline (FA-006).
6. Merge.
7. Verify.

The full release (new engines in the request path) follows once it is finished.

## FA-001 — Provider API keys for live testing

The evals so far run offline, against simulated providers (decision D-006). The live-testing
kit measures real answers, latency and spend: `scripts/live-test.sh`, documented in
`docs/runbooks/live-testing.md` (being built — wave 4, track L). The keys never pass through
Claude or the chat; the kit exports them only into the local gateway process it starts, and
its results contain no secrets.

1. `cp .env.live.example .env.live` (gitignored) and fill at least `SHARED_OPENAI_KEYS`,
   `SHARED_ANTHROPIC_KEYS`, `SHARED_GOOGLE_KEYS` (comma-separated when you have several keys
   for one provider). Never paste a key into chat, a commit, an issue or a screenshot.
2. Set a hard spend cap on each provider's dashboard. The kit also prints an upper-bound cost
   estimate before it spends anything, asks you to confirm, and stops before `--budget-usd`.
3. Run `bash scripts/live-test.sh --sample 30` first, then `bash scripts/live-test.sh --suite all`.
4. Share the results directory it prints (`docs/evals/results/<date>-live/`); Claude analyses it.

Correction (2026-10-25): an earlier version of this entry named `OPENAI_API_KEY`-style
variables and a `scripts/eval.sh --live` flag. Neither exists; the gateway reads pooled keys
from `SHARED_<PROVIDER>_KEYS`.

## FA-017 — URGENT: purge the nginx proxy cache in front of the dashboard (home, Keys and Providers are broken for every visitor)

Live QA 2026-10-25 (LQ-013). Something in front of the app (the aaPanel nginx site's reverse-proxy
cache, by every sign) still serves **year-old copies of three pages from the previous build** —
`/` (the home page), `/keys` and `/providers` — to every browser. The previous build marked those
pages static (`Cache-Control: s-maxage=31536000`), the proxy cached them for a year, and it keeps
serving them although the new build sends `no-store`. The cached HTML points at JavaScript files
that no longer exist, so the pages render blank (Keys, Providers) or stale (home). It only
affects requests whose `Accept-Encoding` is exactly what Chrome sends
(`gzip, deflate, br, zstd`), which is why a quick `curl` looks fine.

**Re-checked 2026-10-25 14:10 IST:** still broken. With `Accept-Encoding: gzip, deflate, br, zstd`,
`/`, `/keys` and `/providers` return HTML whose chunk files 404 (2–3 of the first six); with
`Accept-Encoding: identity` the same URLs return the current build with
`cache-control: private, no-cache, no-store, max-age=0, must-revalidate`. Nothing in the code can
evict entries the proxy already holds; only the purge can.

Fix (on the office host, a few minutes):

1. aaPanel → Websites → `aegis.aitglobalindia.com` → Reverse proxy → open the proxy entry →
   **turn the cache off** (Next.js already sets correct cache headers for its static files;
   page HTML must not be cached because every page carries a per-request CSP nonce).
2. Clear the existing cache: aaPanel's "clear cache" button for the site, or on the shell
   `grep -rn proxy_cache_path /www/server/nginx/conf/ /www/server/panel/vhost/nginx/` to find
   the cache directory, delete its contents, then `nginx -t && nginx -s reload`.
3. Check: `curl -s --compressed -H 'accept-encoding: gzip, deflate, br, zstd' https://aegis.aitglobalindia.com/keys | grep -o '1255-[a-f0-9]*\.js'`
   must print `1255-dc3ddf72a1dc71a7.js` (or the next build's hash) — not `1255-a20f6c5e797a687b.js`
   — and the response header must say `cache-control: private, no-cache, no-store…`.
4. Add "purge the proxy cache" to every deploy until the cache is off
   (`docs/runbooks/deploy-claude-overhaul.md` step 5 says so now).

## FA-014 — Public gateway URL: open port 8080 or document the nginx path

From outside the office network `https://aegis.aitglobalindia.com:8080` does not connect (TCP
connect times out), while nginx already proxies the gateway at
`https://aegis.aitglobalindia.com/api/…`. Customers' SDKs must use ONE of these:

- `base_url = https://aegis.aitglobalindia.com/api/v1` (OpenAI SDKs) and
  `https://aegis.aitglobalindia.com/api` for Anthropic SDKs (they append `/v1/messages`) — works
  today, no infrastructure change; or
- open 8080 on the firewall/router and front it with TLS, then keep `…:8080/v1`.

Pick one, and make the dashboard's "Connect" page, README and docs print that URL. Until then the
live QA uses the nginx path. (LQ-007 in `docs/qa/2026-10-25-live/03-defect-register.md`.)

## FA-015 — Deploy the live-QA hotfix (needed before the paid tests and the demo)

Branch `claude-overhaul` now carries, each with a regression test and adversarial review:

- OpenAI and Anthropic answer again: provider-native model ids (LQ-001); GPT-5 / o-series
  get `max_completion_tokens` and no unsupported sampling parameters.
- The circuit breaker counts only provider-side failures and can no longer get stuck
  half-open (LQ-003, A-024); a passthrough hint or policy pin is never answered by another
  model (LQ-002).
- Billing: Gemini thinking tokens billed (LQ-005); Gemini prices corrected to Google's list
  prices, versioned (LQ-031, migration 0027); retired Gemini 2.5 rows priced but not routed
  (migration 0026).
- Thinking models no longer return truncated answers (LQ-026).
- PII redaction runs before every cache tier and only for matching rules (LQ-023, LQ-024);
  a redaction-only policy no longer switches smart routing off.
- Owner Settings/Team pages no longer 500 (LQ-017); the request id a client gets is the one
  in the request log (LQ-018).
- Plan/billing hardening: SCIM gated on Enterprise (A-050), default plan check (A-057).

Deploy exactly as before (`docs/runbooks/deploy-claude-overhaul.md`): take a database backup,
`git checkout main && git merge --ff-only claude-overhaul && git push origin main`, let the
pipeline's checks pass, then **purge the nginx proxy cache (FA-017)** and verify with the
commands in the runbook. Migrations 0026 and 0027 run at start-up; both are non-destructive
and versioned.

## FA-016 — Provider usage exports for cost reconciliation

For the reconciliation phase of the live QA, export each provider's usage/cost for the test
window (UTC day) from the OpenAI, Anthropic and Google Cloud consoles and share the exports
(they contain no keys). Without them the platform's costs can only be checked against the
official price lists, not against what the providers actually billed.

## FA-018 — Scheduled price changes to apply on time

Google's pricing page lists 3.x Flash (3.8 and 3.6) at $0.75/$3.75 until 2026-12-31, then
$1.50/$7.50, and Gemini 4 Argon at $2/$10 until 2026-11-30, then $4/$20. The gateway bills from
its pricing table, so on those dates a versioned price update is needed (a migration like 0027,
or `docs/runbooks/pricing-update.md`). Put both dates in the team calendar.

## FA-012 — Decide whether the "99% uptime SLA" is a real commitment

The pricing page's Enterprise tier promises **"99.99% uptime SLA & dedicated architect"**
(`apps/web/app/(marketing)/pricing/page.tsx`, verified live 2026-11-02). Nothing in the
product or the operations setup (one office host, no redundancy) backs an SLA yet, and 99.99%
is 52 minutes of downtime a year.

This item previously said the copy pass had reworded it to "SLA available on Enterprise —
terms on request". **It did not** — the stronger promise is what ships today. So this is a
live claim on the marketing site, not a pending edit: either commit to it contractually or
have the copy changed. Claude has not changed it, because which way it goes is a business
decision, not a defect.

## FA-003 — Confirm the self-hosted default plan

Today every new signup gets `enterprise` by default, and the signup form lets anyone pick
any plan for free (`audit.md` A-002). On this branch, cloud signups now always start on
`free`; a paid plan comes only from billing (Stripe) or a platform admin. A self-hosted
deployment that should give everyone every feature sets `AEGIS_DEFAULT_PLAN=enterprise`
explicitly in its env file. **Confirm this matches how the office server should behave.**

## FA-004 — Should `docs/` and `*.md` go to the company remote?

Commit `0909d6f` gitignored them; this branch tracks them again (decision D-002). If the
company GitLab must not receive docs, re-add the ignore rule on the branch you push.

## FA-019 — Clean up the QA member key's model list

The member key used for live QA allows four models their providers no longer serve:
`google/gemini-2.5-pro`, `google/gemini-2.5-flash`, `google/gemini-2.5-flash-lite` (404 "no
longer available") and `openai/gpt-4-turbo` (404 "has been deprecated", shut down 2026-10-23).
Requests naming them fail (live QA LQ-036; after the next release they fail fast with 410
`model_retired` and no upstream call). In the dashboard: Keys → the member's key → Allowed
models → remove those four. After the pricing release (track Q) the catalogue also offers the
current models; for the demo, Claude Sonnet 5.5 / Opus 5.5, GPT-6 Luna / 6.1 Sol and Gemini 4
Argon are good additions (prices in `docs/pricing/official-prices-2026-10-25.md`).

## FA-020 — Rotate the credentials shared for live testing

For the live QA you shared the member login, the owner (manager) login and a member API key.
They were kept only in 0600 files in the session's scratch directory and never written to the
repository, logs or the request log, but they did pass through the chat. When testing is over:
change both passwords, revoke the QA key (Keys → revoke) and issue a new one if the member still
needs it. Every change the QA made as the owner is listed in
`docs/qa/2026-10-25-live/04-owner-changes.jsonl`, all of them temporary and already removed.

## FA-021 — Published Aegis API keys and the seed.sql platform admin

A review of the legacy scripts (release-2 track G) found real Aegis API keys committed to
`scripts/test_live_pii.py` (commits 09217dd and 5c18463 — the second "rotated in" a new key and
sent it over plain HTTP to the office server) and `scripts/generate_rich_traffic.py` (5730adf),
plus the development key and the platform admin `dev@aegis.local` (is_admin, password written in
the file) that `scripts/seed.sql` creates — and the office-server runbook told operators to run
seed.sql (applied 2026-10-12). Deleting files does not remove them from git history on
`origin` and `github`.

The next release ships migration `0030_revoke_published_credentials.sql` (decision D-022): it
revokes every key whose stored hash matches one of the nine `aegis_sk_` tokens found anywhere in
history (computed locally; no key value is in the repository) and disables `dev@aegis.local`
only while its password is still the published one. What you still need to do:

1. After the deploy, in the dashboard's request log / analytics, look for traffic on keys named
   `development` or created by the legacy scripts that you did not send (or ask me to query it).
2. Anything that used those keys (a cron job, a test script on the office server) needs a new
   key from the dashboard.
3. If you rely on `dev@aegis.local` on any deployment, give it a real password first (the
   migration leaves an account with a changed password alone).

## FA-022 — Rotate the git credentials embedded in remote URLs

This machine's `.git/config` stores the GitHub remote with an embedded access token and the
GitLab remote with an embedded password/token, in plain text. A command in the 2026-10-25 QA
session printed the remote list, so both values are in that session's transcript. Revoke both
(GitHub → Settings → Developer settings → tokens; GitLab → Preferences → Access tokens / change
the password), then set the remotes back to plain URLs (`git remote set-url origin
https://git.aitglobalindia.com/neel.shah/Aegis.git`, the same for `github`) and use a credential
helper (`git config --global credential.helper osxkeychain`) so tokens are never stored in the
URL again.

## FA-023 — Raise (or path-exempt) the WAF body limit in front of the gateway

The reverse proxy on the office host runs an aaPanel web application firewall that refuses a
POST body over roughly **512 KB**. It does not refuse it cleanly: it returns its own HTML page
under **HTTP 200**, so a client cannot tell a blocked request from a malformed answer. Measured
2026-10-27 against `/api/compression/preview`: 511,999 bytes answered normally, 565,828 bytes
came back as `<html>…aaPanel WAF…Nginx buffer overflow…`.

Why it matters beyond the demo: a customer sending a genuinely long conversation — the exact
traffic context compression exists for — is refused by the firewall before the gateway sees it,
and the error they get back is an HTML page claiming success. The gateway's own limit is higher
and answers a proper `413`.

What to do, in the aaPanel WAF settings for `aegis.aitglobalindia.com`:

1. Raise the maximum request body size to at least **8 MB**, or exempt the API paths
   (`/api/v1/*` and `/api/compression/preview`) from the body-size rule so the gateway's own
   limit governs.
2. If the limit must stay, make the WAF answer **413** rather than 200, so clients can
   distinguish it.
3. Tell me once it is changed and I will re-run the oversized-body checks and drop the
   workaround (LQ-052) from the compress page.

Until then the page mitigates it: it detects the HTML and reports "too large" instead of
"could not read", and offers a 32k-window model so compaction can be demonstrated from a
~160 KB paste.

## FA-024 — Reply to the infrastructure team about CI Docker networks

Rohit Darekar flagged on 2026-10-27 that `.gitlab-ci.yml` created a custom Docker network
per CI job (`aegis-ci-$CI_JOB_ID`), which interferes with the host's aapanel network
configuration. He deleted the network and stopped the associated containers.

**Fixed in this commit, and the fix needs no exception from them.** `gateway_checks` now
creates **no** network at all: Postgres runs on the pre-existing default bridge, and Redis
and the test container join its network namespace with `--network container:`, so all three
share one localhost and talk over `127.0.0.1`. Verified locally — `docker network ls` is
byte-identical before and after a run, and both services answer from a third container.
Nothing is published to the host either, so the test database is reachable only from inside
that namespace: tighter than the private network it replaces, not looser.

What to tell him:

1. The custom network is gone as of this commit; no aapanel network is needed either.
2. Any `aegis-ci-*` containers or the `aegis-ci-<job id>` network still lying around are
   from runs before the fix and are safe to delete.
3. The job still needs the Docker socket and two named volumes (`aegis-ci-cargo-registry`,
   `aegis-ci-target`, plus `aegis-ci-npm-cache` for the web job). Those are build caches,
   not networks — worth confirming they are acceptable so this does not come up again.
4. Ask whether there are other host conventions we should be following (naming prefixes,
   volume policy, acceptable base images), so the next change does not surprise anyone.

One thing to check with him: he said he stopped "the associated Docker containers". If a
pipeline was mid-run, its `gateway_checks` job will have failed and the deploy behind it
will not have landed. Confirm the production containers were untouched.
