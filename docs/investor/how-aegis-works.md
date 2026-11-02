# How Aegis saves money without costing quality

*An explainer for investors. Every number below is measured by an evaluation anyone can
re-run (`scripts/eval.sh`); how it is measured, and what it does not prove, is at the end.*

## The problem

Companies now spend real money on AI models, and most of it is wasted: the same expensive
model answers "thanks!" and a hard engineering question alike, the same question is paid
for again and again, and long conversations are re-sent in full on every turn. Picking a
cheaper model by hand is risky — get it wrong and answers quietly get worse — so teams
default to the most expensive one.

## What Aegis does

Aegis sits between a company's software and every AI provider. Changing one URL routes all
of their AI traffic through it. For every request it makes three decisions:

**1. Which model should answer?** Aegis predicts, for this specific request, how likely each
model is to get it right — a hard proof needs a strong model, a greeting does not — and picks
the cheapest model that is predicted to be as good as the one the customer asked for. If
the request is high-stakes (medical, legal, financial, security, a live production
incident), it never uses a weaker model. If an answer comes back broken — empty, refused,
malformed — it automatically retries on a stronger model before the customer sees it.

**2. Has this already been answered?** If the same question was asked before, Aegis can
return the stored answer for free — but only when it is genuinely the same question, about
the same document or image, for someone allowed to see it, and the stored answer came from
a model at least as good as the one this customer would get. "What is 15% of 200?" must
never get the answer to "15% of 300".

**3. Does the conversation fit?** When a long conversation outgrows a model, Aegis keeps the
task, the recent turns and every constraint and decision word for word, and condenses the
rest. Anything that already fits is left untouched — because AI providers give a 75–90%
discount on input they have seen before, and rewriting it throws that discount away.

The three work as one system: the routing decision tells the cache what quality a stored
answer must meet and tells compression how much room the chosen model has; the same quality
checks protect what is returned and what is stored; and every outcome feeds back into the
next decision for that customer.

## What it achieves (measured)

| | without Aegis's new engines | with them |
|---|---|---|
| Requests answered acceptably, **balanced** setting | 86.6% (old engine) | **97.5%** at 48% of the cost of always using the model customers asked for |
| **Quality** setting | 91.3% at 77% of the cost | **99.2% at 61%** — the same quality as no optimisation, for 39% less |
| High-stakes requests downgraded | 3–4 per 97 | **0** |
| Repeated questions answered wrongly by the cache | **1 in 2** | **0** on the main test; **1 in 25** on a blind test, now fixed |
| Long conversations: facts and constraints kept | 35% and 33% | **94% and 100%**, every request valid |
| During a provider outage | 88% | **97%** |

Always using the strongest model would cost about six times more than customers' current
choices for ~0.4 points of extra quality; Aegis's quality setting gets within a fraction of
a point of that for less than the customer pays today.

## Why this is defensible

* **Quality is measured, not assumed.** Most gateways pick cheaper models by price tier or
  rules and cannot tell when quality drops. Aegis's decisions are tested against held-out
  data, with the full results and their weaknesses published.
* **Savings are auditable per request.** Every response states what it would have cost,
  what it did cost, and why — the basis for Aegis's pricing (a share of verified savings).
* **It learns per customer.** When a provider silently ships a worse model, the feedback
  loop notices from customers' own traffic and routes around it (recovering 2.0 of the 2.4
  points such a regression costs in testing).
* **Built for enterprises.** Single sign-on, user provisioning, audit logs, budgets per
  team, data residency, zero retention, and a self-hosted version for regulated industries;
  every tenant boundary is pinned by automated security tests.

## Honest caveats

* **The quality numbers come from a simulator.** Real model calls are replaced by a
  documented model of how good each model is; this proves the *decisions*, not the real
  answers. Running the same tests against live providers needs provider keys and is the next
  step.
* **The tests were written by the team that built the engines.** Held-out test splits and a
  blind cache test reduce this bias; independent, production-sampled evaluation removes it.
* **On the balanced setting Aegis now spends more than the old engine did** (48% vs 35% of
  baseline cost) — because the old engine saved money by sending hard questions to cheap
  models that got them wrong (13% failures vs 2.5%).
* **The measurements above are offline.** The new engines have since been wired into the
  live request path and have served production traffic since 2026-10-29, re-measured on the
  merged tree rather than per-track (`docs/evals/HISTORY.md`, 2026-10-27). What is still
  outstanding is evaluation against *live* providers rather than the simulated world model
  (founder action FA-001), and production-sampled verification.
