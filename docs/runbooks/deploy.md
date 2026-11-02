# Runbook: deploy

> **Which deployment this describes.** The *planned cloud* topology:
> `MASTER_BUILD.md` Part 10 and [`docs/adr/0003-deployment-topology.md`](../adr/0003-deployment-topology.md)
> — one Hetzner CPX31 running Coolify, Cloudflare in front, roughly $40/month.
>
> **It is not how production runs today.** The live deployment is the office server, built
> and started by GitLab CI from `.gitlab-ci.yml` on every push to `main`, with
> `infra/docker-compose.self-hosted.yml`. For that one use
> [`office-server-deploy.md`](office-server-deploy.md) and, for this release,
> [`deploy-claude-overhaul.md`](deploy-claude-overhaul.md). The rollback that applies to it
> is the `AEGIS_ROUTING_STRATEGY=legacy` kill switch (decision D-021) plus re-running the
> deploy job on an earlier commit — not the Coolify redeploy described in this file's
> Rollback section.
>
> The verification commands below address the gateway at its own origin
> (`https://api.aegis.dev/health`). On the office server the gateway is reached only
> through nginx's `/api/` prefix, so those become `/api/health` and `/api/ready`, which
> exist as of 2026-11-02 — before that they answered 404 and this runbook's own checks
> could not pass (founder action FA-014 is the open question of which public URL to settle
> on).

---

## First-time server setup

### 1. Provision

Hetzner CPX31 (4 vCPU / 8GB / 80GB NVMe), Ubuntu 24.04, in an EU region unless a customer
contract requires otherwise.

```bash
# SSH key authentication only. Password auth on a public IP is found by scanners within
# minutes of the machine coming up.
sed -i 's/^#*PasswordAuthentication.*/PasswordAuthentication no/' /etc/ssh/sshd_config
sed -i 's/^#*PermitRootLogin.*/PermitRootLogin prohibit-password/' /etc/ssh/sshd_config
systemctl reload ssh

ufw default deny incoming
ufw default allow outgoing
ufw allow 22/tcp
ufw allow 80/tcp
ufw allow 443/tcp
ufw enable

apt update && apt upgrade -y
apt install -y unattended-upgrades
dpkg-reconfigure -plow unattended-upgrades
```

Note what is **not** exposed: Postgres, Redis, and Qdrant have no public port. They are
reachable only from the Docker network. A development compose file binds them to
`127.0.0.1`; on the server they should not be published at all.

### 2. Install Coolify

```bash
curl -fsSL https://cdn.coollabs.io/coolify/install.sh | bash
```

Set a strong admin password and enable 2FA immediately — the Coolify dashboard can deploy
arbitrary containers, so it is effectively root on this machine.

### 3. Cloudflare

- A record for `api.aegis.dev` → server IP, **proxied** (orange cloud).
- A record for `app.aegis.dev` → server IP, proxied.
- SSL/TLS mode: **Full (strict)**. "Flexible" leaves the origin leg unencrypted, which
  defeats the point.
- Enable "Always Use HTTPS" and the managed WAF ruleset.

### 4. Secrets

In Coolify's environment configuration, not in a file on disk:

```bash
# Generate the master key. This encrypts every customer BYOK credential; replacing it
# outright makes all stored credentials undecryptable (rotate it only with
# docs/runbooks/master-key-rotation.md), so store it in the password manager as well
# as here.
openssl rand -base64 32
```

Required in production — the gateway refuses to start without them:

```
AEGIS_ENV=prod
AEGIS_BASE_URL=https://api.aegis.dev
AEGIS_APP_URL=https://app.aegis.dev
DATABASE_URL=postgres://aegis:<password>@postgres:5432/aegis
REDIS_URL=redis://redis:6379
AEGIS_MASTER_KEY=<the generated key>
```

Also required behind Cloudflare and Coolify's proxy: which peers may name the client
(audit A-007).

```
AEGIS_TRUSTED_PROXIES=<Coolify proxy network CIDR>,<each range from https://www.cloudflare.com/ips/>
```

Without it the gateway ignores `X-Forwarded-For` and `CF-Connecting-IP`, so every visitor
looks like the proxy and they all share one login and signup throttle. If only the proxy
network is listed, visitors are told apart per Cloudflare edge rather than per person, and
listing Cloudflare's ranges too reaches the real visitor. Find the proxy network's subnet
with `docker network inspect coolify`. The gateway's first log line shows the setting it
loaded (`trusted_proxies=...`).

Optional, and worth knowing before this deploy: which request path serves inference.

```
# Unset means v2 (routing v2 + compression v2 + cache v2), which is the default from
# release 2b onwards: deploying it moves every live request onto the new router and the
# new cache.
AEGIS_ROUTING_STRATEGY=v2      # or: legacy | shadow | ab:<0-100>
```

* `legacy` is the **kill switch**: the previous router, classifier and cache, unchanged.
  Setting it needs only a gateway restart — no migration, no data change — so it is the
  first thing to reach for if routing or caching misbehaves after a deploy.
* `shadow` serves every request on legacy and records what v2 *would* have planned
  (`aegis_routing_shadow_agreement_total`), which compares the two on real traffic at no
  risk.
* `ab:<0-100>` serves v2 for that percentage of conversations, split deterministically per
  conversation, for a staged rollout or a demo on a slice of traffic.

Per-request cache control (`Cache-Control: no-store`, `x-aegis-cache: bypass`) is honoured
on `v2` only; on `legacy` the directives are ignored.

### 5. Services

Add through Coolify, in this order:

1. **PostgreSQL 16** with a persistent volume. Set `max_connections=200` and enable
   `pg_stat_statements` (Part 4 requires both).
2. **Redis 7** with AOF persistence. The usage stream is the only copy of a metered
   request between emission and persistence — losing it on restart loses revenue.
3. **Qdrant** with a volume, on the private Docker network with **encryption at rest on
   that volume** and no published port. The semantic cache tier stores the redacted
   question and the answer as plaintext payload (the durable Postgres tier encrypts the
   same class of content per tenant; a vector store has nowhere to put a per-tenant key).
   PII redaction runs before anything is stored, so this is not a secrets exposure, but
   anyone who can read the Qdrant volume can read customers' questions. If this Qdrant is
   **shared with another Aegis install**, that is supported: the nightly expiry sweep only
   touches collections belonging to org ids in this deployment's own `organizations`
   table.
4. **aegis-gateway** from the GitHub repository, Dockerfile at `apps/gateway/Dockerfile`.
5. **aegis-web** from `apps/web/Dockerfile`.

### 6. Migrate

Migrations run automatically at gateway startup, and they write the model pricing table:
migration 0028 carries the providers' 2026-10-25 prices. Nothing else needs to run for
pricing. **Do not run `scripts/seed.sql` here.** It creates a development organisation,
user and API key whose credentials are published in the file, and it used to rewrite the
pricing table: run after the migrations, it put the 2026-09-21 prices back and re-activated
models their providers have shut down.

**Then follow "Verify the database" in `docs/runbooks/pricing-update.md`.** No active row
may carry `UNVERIFIED`; price or retire any that does before customer traffic reaches it.

#### The first owner signs up

No account exists yet, and none is seeded: `scripts/seed.sql` creates its development
organisation, user and API key only on a local development database, because their
credentials are published in this repository (decision D-022). It refuses to run without
`-v i_am_local_dev=yes` or on a database not named like a local one (`aegis_dev`,
`aegis_test*`, ...). Never pass that flag here.
Instead, the first owner signs up through the dashboard (`/signup`), which creates their
account and an organisation they own. Platform admin (`/api/admin/*`, every organisation's
data) is never granted through the API; grant it to that one account in the database:

```bash
docker exec -i aegis-postgres psql -U aegis aegis \
  -c "UPDATE users SET is_admin = true WHERE email = 'you@your-company.com';"
```

### 7. Verify

```bash
curl -s https://api.aegis.dev/health | jq
curl -s https://api.aegis.dev/ready -o /dev/null -w "%{http_code}\n"

# Security headers should be present on every response.
curl -sD - https://api.aegis.dev/health -o /dev/null | grep -iE "strict-transport|content-security|x-frame"
```

---

## Routine deploys

Push to `main`. GitHub Actions runs the full suite, builds a multi-arch image, pushes it to
GHCR, and triggers a Coolify webhook for a rolling restart.

```
push → CI (fmt, clippy, tests, audit, licence gate, dashboard security headers)
     → build image → GHCR → Coolify webhook → rolling restart
```

Deploys are zero-downtime because the gateway is stateless and Coolify starts the new
container before stopping the old one.

### Before merging

```bash
cd apps/gateway && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cd apps/web && npm run lint && npm run typecheck && npm test && npm run build
npm run check:headers          # still in apps/web; the build above set no NEXT_PUBLIC_* values
# Again on the configuration production runs: an https site and a gateway on its own
# origin. NEXT_PUBLIC_* values are inlined at build time, so this needs a rebuild.
NEXT_PUBLIC_SITE_URL=https://aegis.example.com \
  NEXT_PUBLIC_AEGIS_API_URL=https://api.aegis.example.com \
  sh -c 'npm run build && npm run check:headers'
```

The MEMORY.md freshness check (`scripts/check-memory-freshness.sh`) is retired with the
ritual it served (decision D-005); `docs/progress.md` is the handoff now.

### After deploying

```bash
curl -s https://api.aegis.dev/health | jq '.status, .version'

# The metering gap must be null. A non-null value means requests were served without a
# usage record, which violates Principle 2 and means somebody is not being billed.
curl -s https://api.aegis.dev/api/admin/metrics -H "Cookie: $ADMIN_SESSION" | jq '.metering_gap'

# P99 overhead is the Principle 1 claim.
curl -s https://api.aegis.dev/api/admin/metrics -H "Cookie: $ADMIN_SESSION" | jq '.gateway_overhead_p99_ms'
```

---

## Rollback

```bash
# Through Coolify: Deployments → select the previous deployment → Redeploy.
# Or directly:
docker service update --rollback aegis-gateway
```

If the symptom is routing, caching or compression rather than the build, set
`AEGIS_ROUTING_STRATEGY=legacy` and restart the gateway instead of rolling back the image:
it is the one switch that reverts the whole v2 request path without touching data.

**Known limitation of the `legacy` arm — budget pressure and a high-stakes prompt.** Under
`Critical` budget pressure (an organisation within about one request of its monthly cap)
legacy's gate is its own classifier's band, which calls some production-incident prompts
`Medium` rather than `Complex`, so such a request can be steered to a cheap model — the
downgrade CLAUDE.md rule 4 says never to make. v2 reads the critical profile and leaves
those requests alone. Pre-existing behaviour of the legacy pipeline, not introduced by the
kill switch, and pinned (for v2) by
`a_near_cap_organisation_is_steered_on_both_strategies_and_v2_alone_spares_a_high_stakes_one`.
If the switch has to be thrown while an organisation is near its cap, raise that
organisation's budget for the duration (track R review round 4).

**Migrations are not automatically reversed.** If the bad deploy included a migration,
check whether it is backward-compatible before rolling back the image — an old binary
against a new schema usually works if the migration only added columns, and usually does
not if it renamed or dropped one. This is why migrations should only add.

---

## Health check semantics

Two endpoints, easily confused, with different consequences:

| Endpoint | Question | Behaviour on a sick dependency |
|---|---|---|
| `/health` | Is the process alive? | Still 200. Restarting will not fix a sick database, and a restart loop turns a partial outage into a total one. |
| `/ready` | Should traffic route here? | 503 when the store is unreachable, so the load balancer drains this instance without killing it. |

Point the container healthcheck at `/ready` and the orchestrator liveness probe at
`/health`. Reversing them is how a database blip becomes a crash loop.

---

## Scaling

Do not scale ahead of a trigger. `MASTER_BUILD.md` Part 10 lists them:

| Trigger | Action |
|---|---|
| CPU > 60% sustained, or P99 overhead > 3ms | Second server, gateway only |
| Redis > 512MB or > 5k cmd/s | Dedicated Redis host |
| Postgres > 60% CPU or > 20GB | Dedicated database host + read replica |
| > 5k RPS or multi-region demand | Third region + Cloudflare load balancing |
| > 10k RPS sustained | *Now* consider Kubernetes — not before |

The discipline is the point. Adding orchestration at 100 RPS takes the bill from $40 to
$400 and buys nothing a user can see.
