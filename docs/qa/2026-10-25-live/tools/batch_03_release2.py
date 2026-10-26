"""Batch 3 — after release 2 (pricing at official prices, cross-provider tools, routing,
compression and cache v2 in the request path).

    python3 batch_03_release2.py <phase> [<phase> ...]
    phases: catalogue cost claude retired stream validation tools anthropic_tools cache2
            strategy feedback  (plus every batch-2 phase by name: routing named multiturn
            integration compression anthropic ...)

Every request lands in ../02-request-log.jsonl through aegis_qa.call. Expected costs come from
the official price record (docs/pricing/official-prices-2026-10-25.json, read from the
providers' pages), never from the gateway's own catalogue, so a wrong catalogue price fails.
"""

import json
import os
import re
import sys
import time
import urllib.request
import uuid
from pathlib import Path

import aegis_qa
import batch_02_post_hotfix as b2
from aegis_qa import call, catalogue, spent_so_far
from batch_02_post_hotfix import PASS, contains, full_text, ok_status, send

REPO = Path(__file__).resolve().parents[4]
PRICES = Path(os.environ.get("AEGIS_QA_PRICES", REPO / "docs/pricing/official-prices-2026-10-25.json"))

# Models the QA key may call that their providers still serve (FA-019 removes the rest).
ACTIVE = [
    "anthropic/claude-sonnet-4-6", "anthropic/claude-haiku-5-5", "anthropic/claude-opus-4-5",
    "anthropic/claude-fable-5-1", "google/gemini-pro-latest", "google/gemini-3.8-flash",
    "google/gemini-flash-latest", "openai/gpt-4.1", "openai/gpt-4o-mini", "openai/gpt-4.1-mini",
    "openai/gpt-6-astra", "openai/gpt-5", "openai/gpt-5.1",
]
RETIRED = ["google/gemini-2.5-pro", "google/gemini-2.5-flash", "google/gemini-2.5-flash-lite", "openai/gpt-4-turbo"]
PROVIDER_PICK = {"openai": "openai/gpt-4o-mini", "anthropic": "anthropic/claude-haiku-5-5", "google": "google/gemini-3.8-flash"}


def ref():
    return f"(QA ref {uuid.uuid4().hex[:10]} — ignore this line.)"


_OFFICIAL = None


def official():
    """Model id -> official price entry (micro-dollars per MTok), aliases resolved."""
    global _OFFICIAL
    if _OFFICIAL is None:
        data = json.loads(PRICES.read_text())
        _OFFICIAL = {m["id"]: m for m in data["models"]}
        # Aliases ({alias, target}) and floating names ({id, priced_as}) are priced as their target.
        pairs = [(a["alias"], a["target"]) for a in data.get("aliases") or []]
        pairs += [(f["id"], f["priced_as"]) for f in data.get("floating") or [] if f.get("priced_as")]
        for alias, tgt in pairs:
            key = alias if "/" in alias else f"{tgt.split('/')[0]}/{alias}"
            if tgt in _OFFICIAL and key not in _OFFICIAL:
                _OFFICIAL[key] = {**_OFFICIAL[tgt], "id": key, "alias_of": tgt}
    return _OFFICIAL


# Price aliases: names a provider serves itself that Aegis bills at another model's price
# (metering::pricing::PRICE_ALIASES; docs/pricing/2026-10-25-audit.md PQ-004). The request is
# sent upstream as asked; only the price comes from the target.
PRICE_ALIASES = {
    "google/gemini-flash-latest": "google/gemini-3.6-flash",
    "google/gemini-pro-latest": "google/gemini-3.1-pro-preview",
    "google/gemini-flash-lite-latest": "google/gemini-3.5-flash-lite",
    "google/gemini-3.5-flash": "google/gemini-3.6-flash",
}


def official_entry(mid):
    """The official record's entry for a model id, resolving a dated snapshot to its base.

    Track Q prices `gpt-5.4-2026-03-05` as `gpt-5.4` (verified live), so the check reads the
    same way; a snapshot whose base is absent stays unknown.
    """
    off = official()
    if mid in off:
        return off[mid]
    if mid in PRICE_ALIASES:
        return off.get(PRICE_ALIASES[mid])
    base = re.sub(r"[-@](?:\d{4}-\d{2}-\d{2}|\d{8})$", "", mid)
    return off.get(base)


def official_cost(model, usage):
    """USD at the official list price for the usage the gateway reported, or None."""
    p = official_entry(model)
    if not p or not usage:
        return None
    prompt = usage.get("prompt_tokens", usage.get("input_tokens", 0)) or 0
    out = usage.get("completion_tokens", usage.get("output_tokens", 0)) or 0
    cached = ((usage.get("prompt_tokens_details") or {}).get("cached_tokens") or usage.get("cache_read_input_tokens") or 0)
    band = p
    lc = p.get("long_context")
    if lc and prompt > lc["over_tokens"]:
        band = {**p, **lc}
    cached_price = band.get("cached_input") if band.get("cached_input") is not None else band["input"]
    micro = (prompt - cached) * band["input"] + cached * cached_price + out * band["output"]
    return micro / 1e6 / 1e6


def header_usd(record):
    c = record.get("cost")
    return float(c[1:]) if isinstance(c, str) and c.startswith("$") else None


# ---------------------------------------------------------------------------------------


def phase_catalogue():
    """Every active chat row the gateway publishes for the three providers vs the official record."""
    # The public catalogue (no key): every row any customer can be billed at, not only this
    # key's allow-list.
    with urllib.request.urlopen(aegis_qa.BASE + "/models", timeout=60) as resp:
        status, body = resp.status, resp.read().decode()
    rows = json.loads(body).get("data", [])
    off = official()
    checked, bad, unknown = 0, [], []
    for m in rows:
        mid = m["id"]
        if mid.split("/")[0] not in ("openai", "anthropic", "google"):
            continue
        a = m.get("aegis", {})
        o = official_entry(mid)
        if not o:
            unknown.append(mid)
            continue
        checked += 1
        got = (a.get("input_cost_per_mtok_micro_cents"), a.get("output_cost_per_mtok_micro_cents"))
        want = (o["input"], o["output"])
        if got != want:
            bad.append(f"{mid}: catalogue ${got[0]/1e6}/${got[1]/1e6} vs official ${want[0]/1e6}/${want[1]/1e6}")
        if o.get("status") == "retired":
            bad.append(f"{mid}: retired officially but listed as routable")
    verdict = "PASS" if not bad and not unknown else "FAIL"
    rec = {"n": aegis_qa._next_n(), "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "phase": "P6-catalogue",
           "test": "P6-catalogue-vs-official", "status": status, "verdict": verdict,
           "reason": f"{checked} rows checked; {len(bad)} wrong; {len(unknown)} not in the official record",
           "details": {"wrong": bad[:200], "not_in_record": unknown[:200]}, "cost": None}
    with aegis_qa.LOG.open("a") as f:
        f.write(json.dumps(rec) + "\n")
    print(rec["n"], rec["test"], verdict, rec["reason"])
    for line in bad[:60]:
        print("   ", line)
    if unknown:
        print("    not in the official record:", ", ".join(unknown[:60]))


POLICY = (
    "Northwind Logistics travel policy, section 4. Economy class is required for flights under six hours; "
    "premium economy is allowed for six hours or more; business class needs written VP approval. Hotel nightly "
    "rates are capped at 180 USD in tier-one cities and 120 USD elsewhere. Meals are reimbursed up to 60 USD per "
    "day with itemised receipts. Expenses must be submitted within 30 days of return. "
)


def cost_judge(record, _parsed):
    if record["status"] != 200:
        return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
    want = official_cost(record["served_model"], record["usage"])
    got = header_usd(record)
    if want is None:
        return "BLOCKED", f"{record['served_model']} not in the official record"
    if got is None:
        return "FAIL", "no x-aegis-cost header"
    # x-aegis-cost prints six decimals below $0.01 and four above it (LQ-044), so the
    # tolerance is half of whatever the header could show, plus a unit of per-line rounding.
    tol = 0.00005 if want >= 0.01 else max(0.000003, want * 0.002)
    verdict = "PASS" if abs(got - want) <= tol else "FAIL"
    return verdict, f"header ${got:.6f} vs official ${want:.6f} (usage {record['usage']})"


def phase_cost():
    """One ~1.2k-token passthrough request per model the key may call, priced from the official record."""
    for model in ACTIVE:
        send("P6-cost2", f"P6-cost2-{model.split('/')[1]}",
             {"model": model, "max_tokens": 400,
              "messages": [{"role": "user", "content": POLICY * 8 + "\n\nIn one sentence: what is the hotel cap in tier-one cities?"}]},
             cost_judge, headers=PASS, expect="x-aegis-cost == usage x official list price")
    # Provider-side prompt caching: the same long prefix twice with a different suffix (so the
    # gateway's own cache cannot answer); the second should report cached tokens, billed at the
    # cached-input price.
    prefix = POLICY * 14
    for model in ["openai/gpt-4o-mini", "openai/gpt-4.1-mini", "google/gemini-3.8-flash"]:
        for i in (1, 2):
            send("P6-cost2", f"P6-cache-read-{model.split('/')[1]}-{i}",
                 {"model": model, "max_tokens": 120,
                  "messages": [{"role": "system", "content": prefix},
                               {"role": "user", "content": f"Question {i}: what is the meal allowance per day? One sentence."}]},
                 cost_judge, headers=PASS, expect="second request reports cached tokens at the cached price")
            time.sleep(3)


def phase_claude():
    """LQ-035: Claude models that think by default still answer at a modest max_tokens."""
    for model in ["anthropic/claude-haiku-5-5", "anthropic/claude-fable-5-1", "anthropic/claude-sonnet-4-6"]:
        send("P2-claude-thinking", f"P2-claude-maxtok300-{model.split('/')[1]}",
             {"model": model, "max_tokens": 300, "messages": [{"role": "user", "content": b2.TRAIN}]},
             contains("14:35"), headers=PASS, expect="non-empty, correct answer; thinking billed as output")


def phase_retired():
    def judge(record, parsed):
        err = (parsed or {}).get("error") or {}
        ok = record["status"] == 410 and err.get("type") == "model_retired" and not record.get("cost")
        return ("PASS" if ok else "FAIL"), f"status {record['status']} error={json.dumps(err)[:160]}"
    for model in RETIRED:
        send("P7-retired", f"P7-retired-{model.split('/')[1]}",
             {"model": model, "max_tokens": 32, "messages": [{"role": "user", "content": "Reply: ok"}]},
             judge, headers=PASS, expect="410 model_retired naming a replacement; no upstream call, no cost")
    send("P7-retired", "P7-retired-anthropic-endpoint",
         {"model": "google/gemini-2.5-flash", "max_tokens": 32, "messages": [{"role": "user", "content": "Reply: ok"}]},
         judge, headers={**PASS, "anthropic-version": "2023-06-01"}, path="/messages", expect="same on /v1/messages")


def _stream(test, body, path="/chat/completions", headers=None):
    key = aegis_qa._key()
    req = urllib.request.Request(aegis_qa.BASE + path, data=json.dumps(body).encode(), method="POST")
    req.add_header("authorization", f"Bearer {key}")
    req.add_header("content-type", "application/json")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    started = time.monotonic()
    text, chunks, usage, ttft, tool_deltas, events, status, hdrs = "", 0, None, None, [], [], 0, {}
    try:
        with urllib.request.urlopen(req, timeout=180) as resp:
            status = resp.status
            hdrs = {k.lower(): v for k, v in resp.headers.items() if k.lower().startswith("x-aegis")}
            for raw in resp:
                line = raw.decode().strip()
                if line.startswith("event:"):
                    events.append(line[6:].strip())
                if not line.startswith("data:") or line == "data: [DONE]":
                    continue
                data = json.loads(line[5:])
                chunks += 1
                if data.get("usage"):
                    usage = data["usage"]
                if data.get("type") == "message_delta" and data.get("usage"):
                    usage = {**(usage or {}), **data["usage"]}
                if data.get("type") == "message_start":
                    usage = {**(usage or {}), **((data.get("message") or {}).get("usage") or {})}
                for ch in data.get("choices", []):
                    d = ch.get("delta", {})
                    if d.get("content"):
                        ttft = ttft or time.monotonic() - started
                        text += d["content"]
                    if d.get("tool_calls"):
                        tool_deltas.extend(d["tool_calls"])
                if data.get("type") == "content_block_delta":
                    dd = data.get("delta") or {}
                    text += dd.get("text", "") or dd.get("partial_json", "")
                if data.get("type") == "content_block_start" and (data.get("content_block") or {}).get("type") == "tool_use":
                    tool_deltas.append(data["content_block"])
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()[:300]
    rec = {"n": aegis_qa._next_n(), "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "phase": "P2-stream2",
           "test": test, "path": path, "requested_model": body.get("model"), "stream": True, "status": status,
           "request_id": hdrs.get("x-aegis-request-id"), "served_model": hdrs.get("x-aegis-model"), "headers": hdrs,
           "usage": usage, "chunks": chunks, "ttft_s": round(ttft, 3) if ttft else None, "content_preview": text[:160],
           "tool_deltas": json.dumps(tool_deltas)[:400], "events": sorted(set(events)), "cost": None}
    # The judge reads the parsed list, never the logged string: a Gemini thought signature
    # pushes one delta past the log's 400-character cap, and a truncated string parsed as
    # "no tool calls" (requests 310, 348, 383 were harness failures, not the gateway).
    rec["_tool_deltas"] = tool_deltas
    return rec


def _log(rec, verdict, reason):
    rec.pop("_tool_deltas", None)
    rec["verdict"], rec["reason"] = verdict, reason
    rec["n"] = aegis_qa._next_n()
    with aegis_qa.LOG.open("a") as f:
        f.write(json.dumps(rec) + "\n")
    print(f"{rec['n']:>4} {rec['test']:<44} {rec['status']} {str(rec.get('served_model')):<30} {verdict:<7} {reason[:110]}")


def phase_stream():
    """LQ-034: a usage chunk on OpenAI-shaped streams whoever serves them."""
    for model in PROVIDER_PICK.values():
        rec = _stream(f"P2-stream-usage-{model.split('/')[1]}",
                      {"model": model, "stream": True, "stream_options": {"include_usage": True}, "max_tokens": 300,
                       "messages": [{"role": "user", "content": f"Count from 1 to 5, separated by commas. {ref()}"}]},
                      headers=PASS)
        ok = rec["status"] == 200 and rec["usage"] and rec["usage"].get("completion_tokens") and all(str(i) in rec["content_preview"] for i in range(1, 6))
        _log(rec, "PASS" if ok else "FAIL", f"{rec['chunks']} chunks usage={rec['usage']}")


def phase_validation():
    def want400(record, parsed):
        err = (parsed or {}).get("error") or {}
        ok = record["status"] == 400 and err.get("type") == "invalid_request"
        return ("PASS" if ok else "FAIL"), f"status {record['status']} error={json.dumps(err)[:150]}"
    # Untagged on purpose: send() appends a "(QA ref ...)" line, which would give the message
    # real content and make the 200 correct. This one must reach the gateway as sent.
    r = call("P7-validation2", "P7-V1-whitespace-only",
             {"model": "auto", "messages": [{"role": "user", "content": "   \n\t "}]},
             expect="400 invalid_request", judge=want400)
    print(f"{r['n']:>4} {r['test']:<44} {r['status']} {r['verdict']:<7} {r['reason'][:110]}")
    send("P7-validation2", "P7-V4-bad-tool-name",
         {"model": "auto", "messages": [{"role": "user", "content": f"hi {ref()}"}],
          "tools": [{"type": "function", "function": {"name": 42}}]}, want400)
    send("P7-validation2", "P7-V4b-tool-name-with-space",
         {"model": "auto", "messages": [{"role": "user", "content": f"hi {ref()}"}],
          "tools": [{"type": "function", "function": {"name": "get weather", "parameters": {"type": "object"}}}]}, want400)


WEATHER = [{"type": "function", "function": {"name": "get_weather", "description": "Current weather for a city",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]


def openai_tool_shape_judge(record, parsed):
    if not ok_status(record):
        return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
    choice = (parsed.get("choices") or [{}])[0]
    calls = (choice.get("message") or {}).get("tool_calls") or []
    for c in calls:
        fn = c.get("function") or {}
        try:
            args = json.loads(fn.get("arguments") or "")
        except (ValueError, TypeError):
            return "FAIL", f"arguments not a JSON string: {json.dumps(c)[:150]}"
        allowed = {"id", "type", "function", "index", "extra_content"}
        well_formed = c.get("type") == "function" and isinstance(c.get("id"), str) and set(c) <= allowed
        if fn.get("name") == "get_weather" and "paris" in str(args.get("city", "")).lower():
            if not well_formed:
                return "FAIL", f"provider-native fields leaked: {json.dumps(c)[:160]}"
            if choice.get("finish_reason") != "tool_calls":
                return "FAIL", f"finish_reason={choice.get('finish_reason')!r}, want 'tool_calls'"
            return "PASS", "OpenAI-shaped tool call, finish_reason tool_calls"
    return "FAIL", f"no get_weather(Paris) call: {json.dumps(calls)[:160]} text={full_text(parsed)[:80]!r}"


def phase_tools():
    for prov, model in PROVIDER_PICK.items():
        send("P2-tools", f"P2-tools-I1-{prov}",
             {"model": model, "max_tokens": 1024, "tools": WEATHER,
              "messages": [{"role": "user", "content": f"What's the weather in Paris right now? {ref()}"}]},
             openai_tool_shape_judge, headers=PASS, expect="OpenAI tool_calls whichever provider serves")
        # The second half of the loop: the tool answered; the model must use the result.
        send("P2-tools", f"P2-tools-I1b-result-{prov}",
             {"model": model, "max_tokens": 1024, "tools": WEATHER,
              "messages": [
                  {"role": "user", "content": f"What's the weather in Paris right now? {ref()}"},
                  {"role": "assistant", "content": None, "tool_calls": [{"id": "call_w1", "type": "function", "function": {"name": "get_weather", "arguments": "{\"city\": \"Paris\"}"}}]},
                  {"role": "tool", "tool_call_id": "call_w1", "content": "{\"city\":\"Paris\",\"temp_c\":17,\"sky\":\"light rain\"}"},
              ]},
             contains("17"), headers=PASS, expect="answer uses the tool result")
        rec = _stream(f"P2-tools-stream-{prov}",
                      {"model": model, "stream": True, "max_tokens": 1024, "tools": WEATHER,
                       "messages": [{"role": "user", "content": f"What's the weather in Paris right now? {ref()}"}]}, headers=PASS)
        deltas = rec.pop("_tool_deltas", [])
        names = [((d.get("function") or {}).get("name")) for d in deltas if isinstance(d, dict)]
        args = "".join(((d.get("function") or {}).get("arguments") or "") for d in deltas if isinstance(d, dict))
        ok = rec["status"] == 200 and "get_weather" in names and "paris" in args.lower()
        _log(rec, "PASS" if ok else "FAIL", f"tool deltas names={names} args={args[:80]!r}")
    # Batch 2's Cline-shaped loop and the auto/economy tool calls, unchanged, for comparison.
    b2.phase_integration()


def anthropic_tool_judge(record, parsed):
    if not ok_status(record):
        return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
    for blk in parsed.get("content") or []:
        if blk.get("type") == "tool_use" and blk.get("name") == "get_weather" and "oslo" in json.dumps(blk.get("input", {})).lower():
            return ("PASS" if parsed.get("stop_reason") == "tool_use" else "FAIL"), f"tool_use get_weather(Oslo), stop_reason={parsed.get('stop_reason')}"
    return "FAIL", f"no tool_use block: {json.dumps(parsed.get('content'))[:150]}"


def phase_anthropic_tools():
    tools = [{"name": "get_weather", "description": "Weather for a city",
              "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}]
    hdr = {**PASS, "anthropic-version": "2023-06-01"}
    for prov, model in PROVIDER_PICK.items():
        send("P2-anthropic-tools", f"P2-anthropic-tool-use-{prov}",
             {"model": model, "max_tokens": 1024, "tools": tools,
              "messages": [{"role": "user", "content": f"What's the weather in Oslo? {ref()}"}]},
             anthropic_tool_judge, headers=hdr, path="/messages", expect="tool_use block whichever provider serves")
        send("P2-anthropic-tools", f"P2-anthropic-tool-result-{prov}",
             {"model": model, "max_tokens": 1024, "tools": tools,
              "messages": [
                  {"role": "user", "content": f"What's the weather in Oslo? {ref()}"},
                  {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_qa1", "name": "get_weather", "input": {"city": "Oslo"}}]},
                  {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_qa1", "content": "Oslo: 4 C, clear sky"}]},
              ]},
             contains("4"), headers=hdr, path="/messages", expect="answer uses the tool_result")
        rec = _stream(f"P2-anthropic-tool-stream-{prov}",
                      {"model": model, "stream": True, "max_tokens": 1024, "tools": tools,
                       "messages": [{"role": "user", "content": f"What's the weather in Oslo? {ref()}"}]},
                      path="/messages", headers=hdr)
        ok = rec["status"] == 200 and "tool_use" in rec["tool_deltas"] and "oslo" in rec["content_preview"].lower()
        _log(rec, "PASS" if ok else "FAIL", f"events={rec['events']} deltas={rec['tool_deltas'][:80]} json={rec['content_preview'][:60]!r}")


def phase_cache2():
    def is_hit(r):
        return r["cache"] in ("exact", "semantic") or str(r["cache"]).startswith("hit")
    q = {"model": "auto", "max_tokens": 200, "messages": [{"role": "user", "content": "What is today's date? Answer in ISO format."}]}
    send("P4-cache2", "P4-cache2-time-a", q, lambda r, p: ("INFO", f"cache={r['cache']}"))
    send("P4-cache2", "P4-cache2-time-b", q, lambda r, p: (("FAIL", f"served from cache ({r['cache']})") if is_hit(r) else ("PASS", f"cache={r['cache']}")))
    seed = {"model": "auto", "max_tokens": 200, "messages": [{"role": "user", "content": "Name the largest planet in the solar system. One word."}]}
    send("P4-cache2", "P4-cache2-seed", seed, contains("jupiter"))
    send("P4-cache2", "P4-cache2-repeat-hit", seed, lambda r, p: (("PASS" if is_hit(r) else "FAIL"), f"cache={r['cache']} cost={r['cost']}"))
    send("P4-cache2", "P4-cache2-no-store", seed, lambda r, p: (("PASS" if not is_hit(r) else "FAIL"), f"cache={r['cache']}"),
         headers={"cache-control": "no-store"})
    send("P4-cache2", "P4-cache2-bypass-header", seed, lambda r, p: (("PASS" if not is_hit(r) else "FAIL"), f"cache={r['cache']}"),
         headers={"x-aegis-cache": "bypass"})
    first = None
    for model in ["openai/gpt-4o-mini", "anthropic/claude-haiku-5-5"]:
        body = {"model": model, "max_tokens": 200, "messages": [{"role": "user", "content": "Name the largest moon of Saturn. One word."}]}
        r = send("P4-cache2", f"P4-cache2-exact-{model.split('/')[1]}", body,
                 lambda r, p: ("INFO", f"served={r['served_model']} cache={r['cache']}") if first is None else
                 ((("FAIL", f"passthrough to {model} served from another model's entry") if is_hit(r) and r["served_model"] != model else ("PASS", f"cache={r['cache']} served={r['served_model']}"))),
                 headers=PASS)
        first = first or r


def phase_strategy():
    def judge(record, parsed):
        strat = record["headers"].get("x-aegis-routing-strategy")
        expl = record.get("routing_explanation") or ""
        problems = []
        if strat not in ("v2",):
            problems.append(f"strategy={strat!r}")
        if "mistral" in expl.lower() or "groq" in expl.lower() or "  " in expl:
            problems.append(f"explanation names unconfigured providers or has a doubled space: {expl[:120]!r}")
        return ("FAIL" if problems else "PASS"), "; ".join(problems) or f"strategy={strat}; {expl[:120]}"
    send("P2-strategy", "P2-strategy-header-and-explanation",
         {"model": "auto", "max_tokens": 200, "messages": [{"role": "user", "content": f"What is the capital of Japan? One word. {ref()}"}]}, judge)


def phase_feedback():
    rows = [json.loads(l) for l in aegis_qa.LOG.open()]
    rid = next((r["request_id"] for r in reversed(rows) if r.get("request_id") and r.get("status") == 200), None)
    for test, body, want in [("P2-feedback-own-request", {"request_id": rid, "rating": "up"}, 200),
                             ("P2-feedback-unknown-request", {"request_id": str(uuid.uuid4()), "rating": "down"}, 404)]:
        status, _, text, _ = aegis_qa._raw("POST", "/feedback", body, {})
        rec = {"n": aegis_qa._next_n(), "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "phase": "P2-feedback",
               "test": test, "status": status, "cost": None, "content_preview": aegis_qa.redact(text)[:160]}
        _log(rec, "PASS" if status in (want, 201 if want == 200 else want, 204 if want == 200 else want) else "FAIL", f"status {status}, want {want}")



def phase_reach():
    """Release 2a: the catalogue and /v1/models offer only models a request can be served by."""
    off = official()
    status, _, body, _ = aegis_qa._raw("GET", "/models", None, {})
    keyed = json.loads(body).get("data", [])
    ids = {m["id"] for m in keyed}
    problems = []
    for mid in RETIRED:
        if mid in ids:
            problems.append(f"{mid}: retired by its provider but still listed for this key")
    for mid in ids:
        o = off.get(mid)
        if o and o.get("status") == "retired":
            problems.append(f"{mid}: retired in the official record but listed")
        if not (m := next((x for x in keyed if x["id"] == mid), None)):
            continue
        if m.get("aegis", {}).get("supports_chat") is False:
            problems.append(f"{mid}: not a chat model but listed on a chat surface")
    with urllib.request.urlopen(aegis_qa.BASE + "/models", timeout=60) as resp:
        public = json.loads(resp.read().decode()).get("data", [])
    non_chat = [m["id"] for m in public if m.get("aegis", {}).get("supports_chat") is False]
    verdict = "PASS" if not problems and not non_chat else "FAIL"
    rec = {"n": aegis_qa._next_n(), "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
           "phase": "P6-reach", "test": "P6-reach-only-serveable-models-are-offered", "status": status,
           "verdict": verdict, "cost": None,
           "reason": f"{len(ids)} models for this key, {len(public)} public; {len(problems)} wrong, {len(non_chat)} non-chat public",
           "details": {"problems": problems[:60], "non_chat_public": non_chat[:60]}}
    with aegis_qa.LOG.open("a") as f:
        f.write(json.dumps(rec) + "\n")
    print(rec["n"], rec["test"], verdict, rec["reason"])
    for line in problems[:30]:
        print("   ", line)
    if non_chat:
        print("    non-chat on the public list:", ", ".join(non_chat[:30]))

PHASES = {
    "catalogue": phase_catalogue, "reach": phase_reach, "cost": phase_cost, "claude": phase_claude, "retired": phase_retired,
    "stream": phase_stream, "validation": phase_validation, "tools": phase_tools,
    "anthropic_tools": phase_anthropic_tools, "cache2": phase_cache2, "strategy": phase_strategy,
    "feedback": phase_feedback,
}

if __name__ == "__main__":
    for name in sys.argv[1:]:
        print(f"===== {name} (spent so far ${spent_so_far():.4f})")
        (PHASES.get(name) or b2.PHASES[name])()
    print(f"===== done, spent so far ${spent_so_far():.4f}")
