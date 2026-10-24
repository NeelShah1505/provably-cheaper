# QA checklist

Run before every release candidate. The automated part gates a merge; the manual part is
what a person checks with their own eyes before a customer sees the build. Record the
outcome (date, commit, who, failures) at the bottom of the release's PR or in
`docs/progress.md`.

## 1. Automated gates (all must pass)

| check | command | expected |
|---|---|---|
| Format | `cargo fmt --all --check` | no diff |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | no warnings |
| Unit tests | `cargo test --workspace` | all pass (DB tests skip here) |
| DB-backed tests | `bash scripts/test-integration.sh` | all suites pass on `aegis_test` |
| Security regressions | included above (`tests/security_regressions.rs`) | every fixed Critical/High finding stays fixed |
| Dashboard | `cd apps/web && npm run lint && npm run typecheck && npm test && npm run build` | clean |
| Dashboard headers | `npm run check:headers` (no `NEXT_PUBLIC_*` set, as in CI) | CSP + nosniff + frame + referrer on every page |
| Browser E2E | `bash scripts/e2e.sh` | smoke + journeys green, no CSP console violations |
| Dependencies | `npm audit --audit-level=high` in `apps/web`; `cargo audit` | no high/critical |
| Pillar evals | `bash scripts/eval.sh all` + `./target/release/aegis-eval routing-ablations` | no regression against the latest `docs/evals/results/*` without a recorded reason |

## 2. Manual pass — new customer (Free)

- [ ] Sign up from `/signup?plan=team`: the form explains the org starts on Free, and the
      button says it continues to Team checkout; after sign-up you land on Billing with the
      upgrade card, not on a paid plan.
- [ ] Sign up with no plan: you land on the dashboard on Free.
- [ ] Create an API key: the key is shown once with a clear "copy now" warning; the keys
      list shows its prefix only; Reveal is not offered (key reveal off by default).
- [ ] Send a request with the key (`curl` below): 200, and the response carries
      `x-aegis-model`, `x-aegis-cost`, `x-aegis-savings`, `x-aegis-routing-explanation`.
- [ ] The request appears on Requests within seconds, with model, tokens, cost, latency;
      clicking it opens the decision trace.
- [ ] Enterprise pages (SSO, SCIM, audit export) show an upgrade path, not an error.
- [ ] Sign out, sign in with a wrong password (refused, generic message), sign in correctly.

```bash
curl -s $GATEWAY/v1/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"What is the capital of Australia?"}]}' -D - -o /dev/null | grep -i x-aegis
```

## 3. Manual pass — team and governance (Team/Enterprise org)

- [ ] Invite a member and a viewer; accept both invites in private windows. The member can
      create keys for themselves and sees only their own keys; the viewer cannot write.
- [ ] Create a project, a project budget with a hard limit, and a key in that project.
      Requests over the limit are refused with a budget error; a soft limit only alerts.
- [ ] Create a policy that denies a model; a request for it is refused with the policy
      named; a pin policy serves the pinned model.
- [ ] Turn key reveal on (owner): the risk text is shown; a new key can be revealed by its
      assignee; the reveal appears in the audit log; turning reveal off deletes copies.
- [ ] Turn zero retention on: cached answers stop being served immediately.
- [ ] Usage, savings and chargeback pages agree with each other and with the per-request
      headers for the same period; CSV/JSONL exports open and match.

## 4. Manual pass — routing, cache, compression (live keys; FA-001)

- [ ] A trivial request ("thanks!") on `auto` goes to a cheap model; a proof or a
      concurrency bug on `auto` goes to a strong model; the explanation header says why.
- [ ] A request naming a frontier model for a hard task is served by that model or an
      equivalent (never a much weaker one); a critical request (`x-aegis-critical: true`, or
      medical/legal/security wording) is never served below the named model without
      `x-aegis-degraded`.
- [ ] Ask the same question twice: the second is a cache hit at $0. Ask a paraphrase: hit.
      Change one number ("15% of 200" → "15% of 300"): miss. Ask "what's today's date?"
      twice: miss both times. Ask about a different attached image: miss.
- [ ] A long agent session (Claude Code against the gateway) keeps working past the model's
      window: tool calls stay valid, the task's constraints are still honoured after
      compaction, and the session cost reflects the provider prompt cache.
- [ ] Kill a provider (revoke its key): requests fail over to another provider at the same
      quality, other tenants are unaffected, and the dashboard's provider health shows it.

## 5. Accessibility and responsiveness

- [ ] Every page usable at 375 px wide without horizontal scrolling.
- [ ] Keyboard only: sign in, create a key, copy it, sign out — focus always visible.
- [ ] Forms have labels; errors are announced (role `alert`) and say how to fix them.
- [ ] Loading, empty and error states on Dashboard, Requests, Keys, Budgets, Usage, Team:
      no blank page, no raw stack trace, a clear next action.
- [ ] Text contrast meets WCAG AA in both light and dark modes.

## 6. Self-hosted install

- [ ] `docker compose -f infra/docker-compose.self-hosted.yml --env-file infra/self-hosted.env up -d`
      on a clean host with the documented env file starts all services healthy.
- [ ] Every org has every feature (plan floor `enterprise`), login throttles work per
      client behind the reverse proxy (trusted proxies set), and `/ready` is green.
- [ ] Restore drill: `bash scripts/backup-restore-drill.sh` on a copy, never production.
