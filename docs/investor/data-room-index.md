# Data room index

What exists, where it is, and — the part most indexes omit — what does not exist yet.
An investor finds the gaps regardless; finding them listed by us is a different
conversation from finding them by accident.

**Prepared: 2026-08-21 · Updated: 2026-10-25 · Stage: pre-seed, pre-revenue**

---

## 1. Company

| Document | Status | Location |
|---|---|---|
| Certificate of incorporation | ❌ Not incorporated | — |
| Cap table | ❌ | — |
| Founder agreements, vesting | ❌ | — |
| IP assignment agreements | ❌ | — |
| Board consents / minutes | ❌ No board | — |

**Everything in this section is outstanding.** Incorporation and IP assignment should
precede any external fundraising conversation; a term sheet cannot close without them, and
IP assignment in particular gets more awkward the longer it waits.

## 2. Product and technology

| Document | Status | Location |
|---|---|---|
| Product overview | ✅ | `docs/product.md` |
| How the AI pillars work, for investors | ✅ Plain language, measured numbers, caveats | `docs/investor/how-aegis-works.md` |
| AI architecture (routing, caching, compression) | ✅ Old vs new designs, alternatives, results | `docs/ai-architecture.md` |
| System architecture | ✅ Components, data, security model, deployment | `docs/architecture.md` |
| Technical audit | ✅ 59 findings with evidence and fix status — written to be read by diligence | `docs/audit.md` |
| Evaluation harness and results | ✅ Re-runnable (`scripts/eval.sh`); every run recorded with method and caveats | `docs/evals/` |
| Decisions and assumptions | ✅ Including the business assumptions the founder must confirm | `docs/decisions.md` |
| Specification (original) | ✅ | `MASTER_BUILD.md` |
| Architecture decision records | ✅ ADR-0001..0013 | `docs/adr/` |
| Engineering state and handoff | ✅ | `docs/progress.md`, `docs/roadmap.md`, `CLAUDE.md` |
| Runbooks | ✅ Deploy, restore, master-key rotation, pricing update, launch | `docs/runbooks/` |
| QA checklist | ✅ Automated gates + manual release pass | `docs/qa-checklist.md` |
| Source code | ✅ ~1,170 unit and ~150 database-backed tests, browser end-to-end journeys; CI-gated deploy | This repository |

This section is the strongest part of the data room. A technical diligence reviewer can
start at `docs/audit.md` (what was wrong, and what is fixed), then
`docs/ai-architecture.md` and `docs/evals/HISTORY.md` (what the product's core claims rest
on, measured, with the limits of the measurement stated).

## 3. Security and compliance

| Document | Status | Location |
|---|---|---|
| Security whitepaper | ✅ | `docs/compliance/security-whitepaper.md` |
| Data flow / DPIA input | ✅ | `docs/compliance/data-flow.md` |
| Subprocessor list | ✅ | `docs/compliance/subprocessors.md` |
| DPA template | ⚠️ Written, **not reviewed by counsel** | `docs/compliance/dpa-template.md` |
| SOC 2 gap analysis | ✅ Honest, with costed remediation | `docs/compliance/soc2-readiness.md` |
| SOC 2 / ISO 27001 attestation | ❌ Not started | — |
| Penetration test report | ❌ Not performed | — |
| Information security policy set | ❌ Not written | — |

## 4. Financial

| Document | Status | Location |
|---|---|---|
| Metrics definitions | ✅ | `docs/investor/metrics-definitions.md` |
| Unit economics model | ⚠️ Formulas defined; **no actuals — pre-revenue** | Same |
| Historical financials | ❌ No operating history | — |
| Financial projections | ❌ | — |
| Bank statements | ❌ | — |

**Pre-revenue.** Any metric quoted today is a formula, not a measurement. The definitions
document is written so that the moment there is real traffic, the numbers can be produced
without anyone having to decide what they mean under pressure.

## 5. Commercial

| Document | Status | Location |
|---|---|---|
| Pricing and plans | ✅ | `MASTER_BUILD.md`, `/pricing` |
| Customer contracts | ❌ No customers | — |
| Pipeline | ❌ | — |
| Terms of service | ❌ Not drafted | — |
| Partner agreements | ❌ | — |

## 6. Team

| Document | Status | Location |
|---|---|---|
| Founder biographies | ❌ | — |
| Org chart / hiring plan | ❌ | — |
| Employment agreements | ❌ No employees | — |
| Option pool | ❌ | — |

---

## Honest summary for a reader

**What is real:** a complete, tested, deployable product, independently audited in October
2026: the audit's critical and high findings are fixed and pinned by regression tests,
the production deploy is gated on the full test suite, and the three engines the value
proposition rests on — routing, caching, compression — were rebuilt and measured against
the previous versions on held-out data (quality setting: same answer quality as no
optimisation at 39% lower cost; cache wrong-answer rate from 50% to ~0%).

**What is not real yet:** the company. No incorporation, no customers, no revenue, no
attestations, no legal review. The engineering is materially ahead of the corporate
formation, which is an unusual shape and worth naming rather than hiding.

**The three things that most change this picture, cheapest first:**

1. Run the live-provider evaluation (founder action FA-001), the restore drill and the load
   test. All scripted; together they turn the simulator-based quality claims and the two
   largest unproven operational claims into measurements. Days of work.
2. Incorporate and assign IP. Weeks, mostly waiting.
3. Get the first paying customer. Everything in Section 4 and Section 5 is blocked on this
   and on nothing else.
