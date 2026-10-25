# Deploying the `claude-overhaul` branch to aegis.aitglobalindia.com

**Who runs this:** the founder. Claude never deploys, pushes or touches production
(`CLAUDE.md`, hard stops). This page is the complete procedure; nothing else is needed.

Production is deployed by GitLab CI (`.gitlab-ci.yml`, job `PROD_deploy`) on the office
runner whenever a commit lands on `main` in `git.aitglobalindia.com/neel.shah/Aegis`.
`main` is still the pre-overhaul snapshot (`613935d`).

## 1. What you would ship

There are two releases.

**Release A, the security release (available now).** It contains everything merged on the
branch so far. The CI-equivalent gate result for the exact commit is recorded at the bottom of
this page. User-visible changes:

- **Next.js 15.5.28.** Production today runs 15.5.23, which has an unauthenticated
  remote-code-execution advisory in image optimisation, plus cache-poisoning and DoS
  advisories (A-059, Critical).
- **Seeded demo accounts disabled.** Those accounts use a password published in the
  repository (A-001, Critical). Migration 0024 handles this.
- **Signup starts on Free.** A paid plan is only an intention that leads to checkout, so a
  signup can no longer give itself Enterprise (A-002, Critical).
- **CI no longer prints production secrets** (A-003). Every deploy is now gated on fmt,
  clippy, the full test suite against throwaway databases, and the web build (A-022).
- **Embedding credentials never cross organisations** (A-004).
- **Plan gating** follows each org's effective plan, never the environment name (A-006).
- **Login and signup throttling** works per client, behind trusted proxies only (A-007).
- **API-key reveal** is opt-in per organisation, encrypted under a per-tenant key and
  assignee-only. The master key is rotatable (A-008, A-039).
- **Streams** are bounded by idle time and total length instead of the 30-second request
  timeout. The runaway retry loop is gone (A-015, A-016).
- **Dashboard headers:** a nonce-based Content-Security-Policy and HSTS (A-035).
- **Accessibility:** errors are announced, status panels are labelled, and decorative icons
  are hidden.

Release A does **not** contain the new routing, cache and compression engines in the live
request path. They are built and measured offline (`docs/ai-architecture.md`), and are
being wired in now. Release A also leaves the remaining findings marked `open` in
`docs/audit.md`.

**Release B, the full release (later).** Release B adds the engines in the request path and
the rest of the audit fixes. It ships once waves 3b and 4 are merged and verified;
`docs/progress.md` will say when.

**Recommendation: ship Release A as soon as you can.** The production site is exposed to the
Critical issues above until you do. Ship B when it is ready.

## 2. Before you deploy (blocking)

1. **Secrets that CI already printed (FA-005).** Erase the old `PROD_deploy` job logs, then
   rotate the Postgres password, `REDIS_PASSWORD`, `SMTP_PASSWORD` and `RESEND_API_KEY`.
   For `AEGIS_MASTER_KEY`, follow `docs/runbooks/master-key-rotation.md`. Release A stops
   new leaks, but it does not undo old ones.
2. **Back up the production database.** Run this on the office host. The database URL is
   read from GitLab, never typed into a shared terminal history:

   ```bash
   umask 077 && mkdir -p ~/aegis-backups
   docker run --rm -e PGURL="$PROD_DATABASE_URL" -v ~/aegis-backups:/b postgres:16-alpine \
     sh -c 'pg_dump --format=custom --file=/b/aegis-$(date +%Y%m%d-%H%M).dump "$PGURL"'
   ls -l ~/aegis-backups   # the newest file must be non-empty
   ```

3. **GitLab → Settings → CI/CD → Variables.**
   - Add `PROD_AEGIS_TRUSTED_PROXIES`, the CIDR of the reverse proxy in front of the
     gateway (FA-008). If the proxy runs on the same Docker host or network, the default
     private ranges already cover it and you can leave the variable unset.
   - Leave `PROD_AEGIS_MASTER_KEY_PREVIOUS` unset unless you are in the middle of a
     master-key rotation.
   - Mark every secret as *Masked* and *Protected*.
4. **Choose the remote (FA-004).** The branch contains `docs/audit.md`, which describes
   every vulnerability in detail. Push only to `origin`, the company GitLab. Do not push this
   branch to the `github` remote until Release A is live.
5. **Tell existing customers that key reveal is now off by default (FA-009).** Owners turn it
   back on under Settings, and must accept the risk notice.

## 3. Deploy

```bash
git checkout claude-overhaul
git status                       # must be clean
git push origin claude-overhaul  # pushes the branch only; no deploy happens yet
```

1. On git.aitglobalindia.com, open a merge request from `claude-overhaul` into `main`. The
   merge-request pipeline runs only the `check` stage:
   - gateway: fmt, clippy, every test against disposable Postgres and Redis containers;
   - web: lint, typecheck, unit tests, build and the security-header check.

   This is the first time those jobs run on the runner (FA-006). Expect 20–40 minutes for
   the cold build caches. Later runs are faster.
2. When the pipeline is green, merge. The `main` pipeline runs the checks again, then runs
   `PROD_deploy`:
   1. It writes `infra/self-hosted.env` from the variables. The file is never printed.
   2. It reports any required setting that is missing, by name only.
   3. It builds the images.
   4. It runs `docker compose down`, then `up -d`.
3. Migrations run when the gateway starts.

Expect a short outage, under a minute, between `down` and `up`. Deploy outside working
hours or warn users. Wave 4 replaces this with an in-place restart and an automatic
rollback.

## 4. What the migrations do to production data

- **0024** disables the ten seeded demo users and expires their sessions. It only touches a
  user whose password hash is still the published one. Nothing else changes.
- **0025** adds two columns:
  - `organizations.allow_key_reveal`, which defaults to false, so reveal is off for every
    org until an owner turns it on;
  - `api_keys.encrypted_key_version`, which marks existing recoverable copies as version 1.
    **Nothing is deleted.**

- **0026** (hotfix) sets `is_active = false` on the nine Gemini 2.5 rows (google/, bare and
  vertex/ ids). The rows stay and stay priced; the router stops choosing them. Undo: the same
  UPDATE with `true`.
- **0027** (hotfix) corrects Gemini prices that migration 0023 had overwritten by pattern
  (3.x Flash $0.75/$3.75, 3.1 Pro Preview and `gemini-pro-latest` $2/$12 with a $4/$18 tier
  past 200k tokens, 2.5 Flash $0.30/$2.50). It closes each wrong row and inserts a new one —
  requests already billed keep the price they were billed at. Undo: close the new rows and
  re-open the old ones (each old row's `effective_to` equals its replacement's
  `effective_from`).
- **0028** (pricing release, not part of the hotfix) supersedes every OpenAI, Anthropic and
  Google row that differs from the providers' 2026-10-25 price sheets
  (`docs/pricing/official-prices-2026-10-25.md`), deactivates models retired at the provider
  and rows with no verified price, and inserts sheet models the table lacks. It runs after
  0027 and agrees with every Gemini price 0027 set. Versioned like 0027, nothing deleted,
  safe to re-run. Undo as for 0027; a deactivated row comes back with `is_active = true`.

All of these only add or version rows. The previous release runs unchanged against the new
schema, which is what makes the rollback below safe.

## 5. Verify (about 5 minutes)

First, make sure no proxy in front of the dashboard serves pages from an older build (live QA
found the aaPanel nginx cache doing exactly that, FA-017):

```bash
curl -sI --compressed -H 'accept-encoding: gzip, deflate, br, zstd' https://aegis.aitglobalindia.com/keys \
  | grep -i cache-control    # must be "private, no-cache, no-store, …", never "s-maxage=…"
```


```bash
curl -sI https://aegis.aitglobalindia.com/login | grep -iE 'content-security-policy|strict-transport-security|x-frame-options'
API="<the value of PROD_AEGIS_API_PUBLIC_URL>"
curl -s -o /dev/null -w '%{http_code}\n' "$API/health"   # 200
curl -s -o /dev/null -w '%{http_code}\n' "$API/ready"    # 200
```

Then in a browser:

1. Sign in with a real account. The dashboard loads with no console CSP errors.
2. Create an API key and send one request (the `curl` in `docs/qa-checklist.md` §2). It shows
   up on Requests within seconds.
3. A seeded demo account, for example `owner-enterprise@aegis.local` with the published
   password, is refused.
4. A new signup lands on the Free plan.

Then walk `docs/qa-checklist.md` §2–3.

## 6. Roll back

- **The code is bad but the data is fine.** Revert the merge on `main`, using the merge
  request's *Revert* button or `git revert -m 1 <merge-commit>` followed by
  `git push origin main`. The pipeline redeploys the previous code. The schema stays, which
  is safe because §4 only added.
- **The database is damaged.** Stop the gateway, restore the backup from step 2 with
  `docs/runbooks/restore.md`, then redeploy the previous code as above.

## 7. Known risks in this release

- **The CI checks have never run on the runner (FA-006).** They can fail for environmental
  reasons such as Docker permissions, disk space or registry access. A failed check blocks
  the deploy, by design. Read the job log, which contains no secrets now.
- **Throttling behind a proxy.** If the reverse proxy is outside the trusted ranges, every
  visitor looks like the proxy and shares one login throttle. Symptom: "too many attempts"
  for everyone. Fix: set `PROD_AEGIS_TRUSTED_PROXIES`.
- **Stream limits.** A stream now ends after 60 s with no data, or 15 minutes in total
  (`AEGIS_STREAM_IDLE_TIMEOUT_SECS`, `AEGIS_STREAM_MAX_SECS`). Raise them if agents stream
  single responses for longer.
- **HSTS.** The dashboard sends `max-age=63072000; includeSubDomains` when its public URL is
  `https://`. That pins HTTPS for `aegis.aitglobalindia.com` and its subdomains for two years
  (FA-010). It does not affect the parent domain.

## 8. Gate result for the commit you deploy

Recorded by Claude on a clean checkout, using the same commands as the `check` stage, with
local Postgres and Redis standing in for the CI containers:

| check | result |
|---|---|
| _pending_ | _filled in when the run finishes_ |
