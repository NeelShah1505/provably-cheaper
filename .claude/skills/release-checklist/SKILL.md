---
name: release-checklist
description: Pre-merge and pre-deploy verification for the Aegis gateway and dashboard — every check that gates a release, in order, with the founder actions a deploy depends on. Use before declaring a task done, before merging a branch, or when asked whether something is ready to ship.
---

# Release checklist

Run from the repository root. Every step must pass; report exact counts, never "should pass".

1. Gateway
   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace                        # unit tests; DB tests skip here
   bash scripts/test-integration.sh              # DB-backed suites on aegis_test (never `aegis`)
   ```
2. Dashboard (in `apps/web`)
   ```bash
   npm run lint && npm run typecheck && npm test && npm run build
   npm run check:headers                          # needs no NEXT_PUBLIC_* set, like CI
   npx playwright test                            # browser E2E against the build
   # The configuration production runs, as CI's web-https job and GitLab's web_checks
   # check it: an https site (HSTS, upgrade-insecure-requests) and a gateway on its own
   # origin (connect-src names it exactly). NEXT_PUBLIC_* values are inlined at build
   # time, so this is a rebuild; run it after Playwright, which tests the build above.
   NEXT_PUBLIC_SITE_URL=https://aegis.example.com \
     NEXT_PUBLIC_AEGIS_API_URL=https://api.aegis.example.com \
     sh -c 'npm run build && npm run check:headers'
   npm audit --audit-level=high
   ```
3. Pillars: run the `run-evals` skill; no headline regression without a recorded reason.
4. Migrations: sequential numbering (a test enforces it), additive and non-destructive,
   safe on a populated database.
5. Security regressions: `tests/security_regressions.rs` covers every fixed Critical/High
   finding in `docs/audit.md`; a new fix adds a test there.
6. Docs: `docs/progress.md`, `docs/roadmap.md`, audit statuses, decisions and founder actions
   updated; commit with a conventional message ending in the Co-Authored-By line.
7. Deploy gates (founder only — see `docs/founder-actions.md`): FA-002 demo accounts, FA-005
   secret rotation, FA-006 CI on the runner, FA-008 trusted proxies, FA-009 key-reveal
   notice, FA-010 HTTPS before HSTS. Never deploy or push from an agent session.
