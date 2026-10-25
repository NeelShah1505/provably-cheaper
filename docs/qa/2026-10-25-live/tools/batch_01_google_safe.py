"""Batch 1 — safe before the hotfix: Google models that answer, passthrough only.

Cost accuracy (P6), thinking-token billing (P6/LQ-005) and an exact-repeat cache check
(P4). Nothing here can fail into a retired model or another provider.
"""

import time

from aegis_qa import call

PASS = {"x-aegis-routing-hint": "passthrough"}

POLICY = (
    "Northwind Logistics travel policy, section 4. Employees booking travel must use the "
    "approved portal. Economy class is required for flights under six hours; premium economy "
    "is allowed for flights of six hours or more; business class requires written approval "
    "from a vice president. Hotel nightly rates are capped at 180 USD in tier-one cities and "
    "120 USD elsewhere. Meals are reimbursed up to 60 USD per day with itemised receipts. "
    "Rental cars require the smallest category that fits the travelling party. Expenses must "
    "be submitted within 30 days of return; late submissions need a manager's sign-off. "
)
LONG_INPUT = POLICY * 12  # roughly 1,500 tokens


def cost_judge(record, _parsed):
    if record["status"] != 200:
        return "FAIL", f"status {record['status']}"
    cost = float((record["cost"] or "$0")[1:])
    recomputed = record["recomputed_cost_usd"]
    if recomputed is None:
        return "BLOCKED", "served model missing from the catalogue; cannot recompute"
    # x-aegis-cost has six decimals, so allow one unit of rounding per line item.
    if abs(cost - recomputed) <= 0.000002:
        return "PASS", f"header ${cost:.6f} == usage x catalogue ${recomputed:.6f}"
    return "FAIL", f"header ${cost:.6f} != usage x catalogue ${recomputed:.6f}"


def thinking_judge(record, _parsed):
    usage = record["usage"] or {}
    out = usage.get("completion_tokens", 0)
    if record["finish_reason"] == "length" and out < record["max_tokens"]:
        return "FAIL", (
            f"finish_reason=length means the model used all {record['max_tokens']} output "
            f"tokens, but only {out} were reported and billed (thinking tokens dropped, LQ-005)"
        )
    return "PASS", f"{out} output tokens reported for finish_reason={record['finish_reason']}"


for i, model in enumerate(["google/gemini-flash-latest", "google/gemini-pro-latest", "google/gemini-3.8-flash"], 1):
    r = call(
        "P6-cost",
        f"P6-cost-0{i}-long-input-short-output",
        {
            "model": model,
            "messages": [
                {"role": "user", "content": LONG_INPUT + "\n\nSummarise the policy in exactly three sentences."}
            ],
            "max_tokens": 2048,
            "temperature": 0,
        },
        headers=PASS,
        expect="200; x-aegis-cost equals usage x catalogue price",
        judge=cost_judge,
    )
    print(r["test"], r["status"], r["served_model"], r["cost"], r["recomputed_cost_usd"], r["usage"], r["verdict"], r["reason"][:90])
    time.sleep(2)

r = call(
    "P6-cost",
    "P6-think-01-thinking-tokens-billed",
    {
        "model": "google/gemini-flash-latest",
        "messages": [
            {
                "role": "user",
                "content": "A train leaves at 09:40 and travels 255 km at 85 km/h, then waits 25 minutes, "
                "then travels 120 km at 80 km/h. When does it arrive? Show your reasoning.",
            }
        ],
        "max_tokens": 64,
        "temperature": 0,
    },
    headers=PASS,
    expect="every output token Google bills (incl. thinking) is reported",
    judge=thinking_judge,
)
print(r["test"], r["status"], r["usage"], r["finish_reason"], r["verdict"], r["reason"][:120])
time.sleep(2)

question = {
    "model": "google/gemini-flash-latest",
    "messages": [{"role": "user", "content": "What is the capital city of Australia? Answer in one word."}],
    "max_tokens": 1024,
    "temperature": 0,
}
first = call("P4-cache", "P4-cache-01-exact-first", question, headers=PASS, expect="miss, billed")
print(first["test"], first["status"], first["cache"], first["cost"], first["content_preview"])
time.sleep(3)


def repeat_judge(record, _parsed):
    if record["status"] != 200:
        return "FAIL", f"status {record['status']}"
    if (record["cache"] or "").startswith("hit") or record["cache"] in ("exact", "semantic"):
        cost = float((record["cost"] or "$0")[1:])
        return ("PASS" if cost == 0 else "FAIL"), f"cache={record['cache']} cost={record['cost']}"
    return "FAIL", f"identical request was not served from cache (cache={record['cache']})"


second = call("P4-cache", "P4-cache-02-exact-repeat", question, headers=PASS, expect="hit at $0", judge=repeat_judge)
print(second["test"], second["status"], second["cache"], second["cost"], second["verdict"], second["reason"])
