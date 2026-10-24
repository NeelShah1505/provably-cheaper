# Live QA — access and safety register

Target: the founder's deployment at `https://aegis.aitglobalindia.com` (dashboard) with the
gateway reachable at `https://aegis.aitglobalindia.com/api/…` through nginx. Port 8080 is not
reachable from outside the office network (TCP connect times out; outbound 8080 from the test
machine works to other hosts).

## Credentials received

| what | where it lives | notes |
|---|---|---|
| One member API key for the founder's organisation | a 0600 file in Claude's session scratchpad, outside the repository; referenced only through `$(cat …)` | never printed, logged, committed or copied anywhere else; the founder said it exists for this test only and will be revoked afterwards |
| Dashboard login | **not provided** | dashboard-side checks (analytics, audit log, admin views) are done on the local stack or need a login |
| Provider dashboards / usage exports | **not provided** | provider-side reconciliation needs the founder to export usage for the test window |

## Permitted scope

- Environment: the live deployment, read-mostly. Requests through the inference API with the
  key above count as real spend on the founder's provider accounts.
- Providers configured on the deployment (founder's statement): OpenAI, Google, Anthropic.
- Spend ceiling: **$5.00 total** through this key unless the founder raises it in writing
  (their stated member budget). Running total is kept in `02-request-log.jsonl` from the
  `x-aegis-cost` header of every response.
- Allowed: inference requests, reading the model catalogue, controlled authorisation checks
  with keys and sessions that belong to the test organisations, one throwaway signup for a
  second organisation (named so it can be deleted), small bursts (≤ 10 requests) to observe
  throttles.
- Needs written approval first: anything destructive on the live deployment (deleting
  organisations, keys, budgets, credentials, data), floods, load tests, spend above the ceiling,
  deploying, pushing to `main`.

## Change policy

Code and configuration changes happen on the `claude-overhaul` branch only, each with a
regression test, each reversible by reverting the commit. Nothing is deployed by Claude; the
founder deploys from GitLab (`docs/runbooks/deploy-claude-overhaul.md`).

## Evidence and retention

- `02-request-log.jsonl`: one line per live request — timestamp, phase, test id, request
  summary, requested model, served model, status, headers (`x-aegis-*`), usage, cost, latency,
  verdict. Never the API key. Never raw PII test values (hashes or placeholders instead).
- Response bodies are kept under the session scratchpad for the duration of the engagement and
  are not committed, because they may quote test prompts.
- Defects go to `03-defect-register.md`; the final package to `10-final-report.md`.
