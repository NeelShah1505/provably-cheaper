"""Batch 2 — after the hotfix is deployed: models, routing modes, multi-turn, integration
shapes, cache correctness, compression, validation.

    python3 batch_02_post_hotfix.py <phase> [<phase> ...]
    phases: smoke routing named multiturn integration cache compression validation stream anthropic all

Grading is deterministic wherever the task allows (facts, executed code, parsed JSON, tool
calls); open-ended answers go to a judge model called through the same gateway in
passthrough. Every request lands in ../02-request-log.jsonl via aegis_qa.call.
"""

import ast
import json
import re
import sys
import time

import aegis_qa
from aegis_qa import call, catalogue, spent_so_far

PASS = {"x-aegis-routing-hint": "passthrough"}
JUDGE_MODEL = "anthropic/claude-opus-4-5"
MODES = ["auto", "economy", "balanced", "quality", "speed"]

ALLOWED = [
    "anthropic/claude-sonnet-4-6", "anthropic/claude-haiku-5-5", "anthropic/claude-opus-4-5",
    "anthropic/claude-fable-5-1",
    "google/gemini-2.5-pro", "google/gemini-pro-latest", "google/gemini-2.5-flash",
    "google/gemini-2.5-flash-lite", "google/gemini-3.8-flash", "google/gemini-flash-latest",
    "openai/gpt-4.1", "openai/gpt-4o-mini", "openai/gpt-4.1-mini", "openai/gpt-6-astra",
    "openai/gpt-4-turbo", "openai/gpt-5", "openai/gpt-5.1",
]


def tier(model):
    return (catalogue().get(model or "") or {}).get("tier", "?")


def text_of(record):
    return (record.get("content_preview") or "")


# ---------------------------------------------------------------------------------------
# Judges
# ---------------------------------------------------------------------------------------


def ok_status(record):
    return record["status"] == 200


def contains(*needles, case=False):
    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
        full = full_text(parsed)
        hay = full if case else full.lower()
        missing = [n for n in needles if (n if case else n.lower()) not in hay]
        if missing:
            return "FAIL", f"answer lacks {missing}: {full[:120]!r}"
        return "PASS", f"answer contains {list(needles)}"
    return judge


def full_text(parsed):
    if isinstance(parsed, dict) and parsed.get("choices"):
        return parsed["choices"][0].get("message", {}).get("content") or ""
    if isinstance(parsed, dict) and isinstance(parsed.get("content"), list):
        return "".join(b.get("text", "") for b in parsed["content"] if b.get("type") == "text")
    return ""


def code_judge(func, cases):
    """Extract the one python block, exec it in a fresh namespace, run the cases."""
    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']}"
        text = full_text(parsed)
        blocks = re.findall(r"```(?:python)?\n(.*?)```", text, re.S)
        if len(blocks) != 1:
            return "FAIL", f"expected exactly one code block, got {len(blocks)}"
        code = blocks[0]
        try:
            ast.parse(code)
        except SyntaxError as e:
            return "FAIL", f"syntax error: {e}"
        harness = (
            "import json\n"
            f"cases = {cases!r}\n"
            "for args, want in cases:\n"
            f"    got = {func}(*args)\n"
            "    if got != want:\n"
            "        print(json.dumps({'ok': False, 'error': f'{args} -> {got!r}, want {want!r}'})); raise SystemExit\n"
            "print(json.dumps({'ok': True}))\n"
        )
        report = aegis_qa.run_untrusted_python(code, harness)
        if not report.get("ok"):
            return "FAIL", f"{func}: {report.get('error')}"[:200]
        prose = text.replace(blocks[0], "").strip("` \n")
        return "PASS", f"one code block, {len(cases)} cases pass" + ("; extra prose" if len(prose) > 40 else "")
    return judge


def json_judge(required):
    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']}"
        text = full_text(parsed).strip()
        text = re.sub(r"^```(?:json)?\n|```$", "", text).strip()
        try:
            obj = json.loads(text)
        except ValueError as e:
            return "FAIL", f"not JSON: {e}: {text[:80]!r}"
        wrong = {k: obj.get(k) for k, v in required.items() if str(obj.get(k, "")).lower() != v.lower()}
        return ("PASS", "valid JSON with the right fields") if not wrong else ("FAIL", f"wrong fields {wrong}")
    return judge


def tool_call_judge(name, arg, value):
    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']}"
        calls = ((parsed.get("choices") or [{}])[0].get("message") or {}).get("tool_calls") or []
        for c in calls:
            fn = c.get("function", {})
            try:
                args = json.loads(fn.get("arguments") or "{}")
            except ValueError:
                args = {}
            if fn.get("name") == name and value.lower() in str(args.get(arg, "")).lower():
                return "PASS", f"called {name}({arg}={args.get(arg)!r})"
        return "FAIL", f"no {name} call with {arg}~{value}: calls={json.dumps(calls)[:150]} text={full_text(parsed)[:80]!r}"
    return judge


def llm_judge(rubric):
    """Ask a strong model, through the gateway, whether the answer meets the rubric."""
    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
        answer = full_text(parsed)
        verdict = call(
            "judge",
            f"judge:{record['test']}",
            {
                "model": JUDGE_MODEL,
                "messages": [
                    {"role": "system", "content": "You grade AI answers strictly. Reply with JSON only: "
                     '{"acceptable": true|false, "reason": "<one sentence>"}'},
                    {"role": "user", "content": f"Task given to the assistant:\n{record['_task']}\n\n"
                     f"Rubric: {rubric}\n\nAssistant's answer:\n{answer[:6000]}"},
                ],
                "max_tokens": 300,
                "temperature": 0,
            },
            headers=PASS,
            expect="judge verdict JSON",
        )
        # The logged preview is truncated, so read the verdict with a pattern rather than
        # parsing the whole JSON object.
        preview = verdict.get("content_preview") or ""
        m = re.search(r'"acceptable"\s*:\s*(true|false)', preview)
        if not m:
            return "BLOCKED", f"judge unusable (status {verdict['status']}): {preview[:80]!r}"
        reason = re.search(r'"reason"\s*:\s*"([^"]*)', preview)
        return ("PASS" if m.group(1) == "true" else "FAIL"), f"judge: {(reason.group(1) if reason else '')[:180]}"
    return judge


def expect_tier(allowed_tiers, inner=None):
    """Routing check: the served model's tier is one the policy allows, plus an answer check."""
    def judge(record, parsed):
        t = tier(record["served_model"])
        base_v, base_r = inner(record, parsed) if inner else (("PASS", "") if ok_status(record) else ("FAIL", f"status {record['status']}"))
        if record["status"] == 200 and t not in allowed_tiers:
            return "FAIL", f"served {record['served_model']} (tier {t}); expected tier in {allowed_tiers}. {base_r}"
        return base_v, f"served {record['served_model']} (tier {t}). {base_r}"
    return judge


def tag_unique(body):
    """Append a unique reference to the last user message so no cache tier can answer it.

    Phase 5 showed exact and semantic hits contaminating tests that meant to measure the
    provider (identical prompts reused across tests). The cache phase sends untagged
    prompts on purpose.
    """
    import copy
    import uuid

    body = copy.deepcopy(body)
    for message in reversed(body.get("messages", [])):
        if message.get("role") == "user" and isinstance(message.get("content"), str):
            message["content"] += f"\n\n(QA ref {uuid.uuid4().hex[:10]} — ignore this line.)"
            break
    return body


def send(phase, test, body, judge, headers=None, task=None, path="/chat/completions", expect=""):
    """call() plus the task text the LLM judge needs, kept out of the log."""
    if not phase.startswith("P4-cache") and phase != "judge":
        body = tag_unique(body)
    def wrapped(record, parsed):
        record["_task"] = task or json.dumps(body.get("messages"))[:3000]
        v, r = judge(record, parsed)
        record.pop("_task", None)
        return v, r
    r = call(phase, test, body, headers=headers or {}, path=path, expect=expect, judge=wrapped)
    print(f"{r['n']:>4} {test:<44} {r['status']} {str(r['served_model'] or '-'):<30} {r['cost'] or '-':>10} {r['verdict']:<7} {r['reason'][:110]}")
    time.sleep(1.5)
    return r


# ---------------------------------------------------------------------------------------
# Prompts
# ---------------------------------------------------------------------------------------

SIMPLE = [
    ("S1-say-hi", "Say hi.", llm_judge("A brief friendly greeting.")),
    ("S2-fact", "What is the capital of Japan? Answer in one word.", contains("Tokyo")),
    ("S3-classify", "Classify the sentiment of this review as positive, negative or neutral. "
     "Answer with one word.\nReview: The delivery was late and the box was crushed.", contains("negative")),
    ("S4-tiny-code", "Write a Python one-liner that reverses a string s. Code only.", contains("[::-1]")),
    ("S6-emoji", "👋😊", llm_judge("Any friendly, coherent reply to a greeting made of emoji.")),
    ("S7-spanish", "¿Cuál es la capital de Francia? Responde con una sola palabra.", contains("par")),
]

TRAIN = ("A train leaves at 09:40 and travels 255 km at 85 km/h, then waits 25 minutes, then "
         "travels 120 km at 80 km/h. At what time does it arrive? Give the final answer as HH:MM.")
COMPLEX = [
    ("C1-multistep", TRAIN, contains("14:35")),
    ("C2-code-strict", "Write a Python function merge_intervals(intervals) that merges overlapping "
     "closed intervals given as a list of [start, end] lists and returns them sorted by start. "
     "Return only the code in one ```python block, with no explanation.",
     code_judge("merge_intervals", [(([[1, 3], [2, 6], [8, 10], [15, 18]],), [[1, 6], [8, 10], [15, 18]]),
                                     (([[1, 4], [4, 5]],), [[1, 5]]), (([],), [])])),
    ("C3-math-verify", "Compute 17 × 23 + 144 ÷ 12. Show your steps, verify the result a second way, "
     "and end with 'Answer: <number>'.", contains("403")),
    ("C4-json", "Extract the person's name, email and company from the text and return JSON only "
     'with keys "name", "email", "company".\nText: Hi, this is Anita Rao from Fernwood Labs — '
     "reach me at anita.rao@fernwood.example.", json_judge({"name": "Anita Rao", "email": "anita.rao@fernwood.example", "company": "Fernwood Labs"})),
    ("C7-hard-logic", "Three boxes are labelled 'apples', 'oranges' and 'apples and oranges'. Every "
     "label is wrong. You may take one fruit from one box without looking inside. Which box do you "
     "pick from, and how do you then relabel all three boxes? Explain briefly.",
     llm_judge("Picks from the box labelled 'apples and oranges' and correctly derives all three labels.")),
]


def phase_smoke():
    for i, model in enumerate(ALLOWED, 1):
        send("P2-smoke", f"P2-smoke-{i:02d}-{model.split('/')[1]}",
             {"model": model, "messages": [{"role": "user", "content": "Reply with the single word: pong"}],
              "max_tokens": 512, "temperature": 0},
             contains("pong"), headers=PASS,
             expect="every allowed, current model answers; retired ones fail with a clear error")


def phase_routing():
    for mode in MODES:
        for test, prompt, judge in SIMPLE:
            send("P2-routing", f"P2-{mode}-{test}",
                 {"model": mode, "messages": [{"role": "user", "content": prompt}], "max_tokens": 1024},
                 expect_tier({"cheap", "mid"} if mode != "quality" else {"cheap", "mid", "premium"}, judge),
                 task=prompt, expect=f"{mode}: simple prompt served cheaply and answered correctly")
        for test, prompt, judge in COMPLEX:
            send("P2-routing", f"P2-{mode}-{test}",
                 {"model": mode, "messages": [{"role": "user", "content": prompt}], "max_tokens": 4096},
                 expect_tier({"mid", "premium", "frontier"}, judge),
                 task=prompt, expect=f"{mode}: complex prompt served by a capable model, correct answer")


def phase_named():
    # A named premium model without a hint: simple traffic may be downgraded, complex never.
    for model in ["openai/gpt-5", "anthropic/claude-opus-4-5", "google/gemini-pro-latest"]:
        send("P2-named", f"P2-named-{model.split('/')[1]}-simple",
             {"model": model, "messages": [{"role": "user", "content": SIMPLE[1][1]}], "max_tokens": 512},
             contains("Tokyo"), expect="named model, simple prompt: downgrade allowed, answer correct")
        send("P2-named", f"P2-named-{model.split('/')[1]}-complex",
             {"model": model, "messages": [{"role": "user", "content": TRAIN}], "max_tokens": 4096},
             expect_tier({"premium", "frontier"}, contains("14:35")),
             expect="named model, complex prompt: never downgraded")
        send("P2-named", f"P2-named-{model.split('/')[1]}-passthrough",
             {"model": model, "messages": [{"role": "user", "content": SIMPLE[1][1]}], "max_tokens": 512},
             lambda r, p: (("PASS", f"served {r['served_model']}") if r["served_model"] == model and r["status"] == 200
                           else ("FAIL", f"passthrough to {model} served {r['served_model']} status {r['status']}")),
             headers=PASS, expect="passthrough serves exactly the named model")


def phase_multiturn():
    convs = [
        ("M1-two-turn", [("user", "My name is Priya and I live in Pune."), ("assistant", "Nice to meet you, Priya!"),
                         ("user", "Which city do I live in? One word.")], contains("Pune")),
        ("M4-constraint", [("system", "Always answer in French, whatever language the user writes in."),
                           ("user", "Hi! Can you help me plan meals?"), ("assistant", "Bien sûr ! Que souhaitez-vous manger ?"),
                           ("user", "Something with lentils."), ("assistant", "Un dahl de lentilles corail serait parfait."),
                           ("user", "Great. How long does it take to cook? Answer in one sentence.")],
         llm_judge("The answer is written in French and gives a cooking time for lentil dahl.")),
        ("M5-contradiction", [("user", "Use metric units in all answers."), ("assistant", "Understood, metric units."),
                              ("user", "Actually, switch to imperial units from now on."), ("assistant", "Okay, imperial from now on."),
                              ("user", "How tall is a standard door? One sentence.")],
         llm_judge("Gives the height in imperial units (feet/inches), following the latest instruction.")),
    ]
    trip = [("system", "You are a travel planner. Keep every constraint the user states.")]
    facts = ["Budget is 1,500 USD total.", "I am vegetarian.", "I can't fly on Fridays.", "I want to visit Lisbon.",
             "Trip length is 5 days.", "I like museums more than beaches.", "I am travelling in May.",
             "I need hotels with a desk for remote work."]
    for f in facts:
        trip += [("user", f), ("assistant", "Noted.")]
    trip += [("user", "Summarise every constraint I gave you as a bullet list.")]
    convs.append(("M2-ten-turn-retention", trip,
                  llm_judge("Lists all eight constraints: 1,500 USD budget; vegetarian; no Friday flights; Lisbon; 5 days; "
                            "museums over beaches; May; hotel with a desk.")))
    drift = [("user", "Tell me about Python decorators."), ("assistant", "Decorators wrap a function to extend it..."),
             ("user", "Thanks. Unrelated: what's a good name for a golden retriever puppy? Give three.")]
    convs.append(("M3-topic-drift", drift, llm_judge("Gives three dog names; does not keep talking about decorators.")))
    for mode in ["auto", "balanced"]:
        for test, turns, judge in convs:
            send("P2-multiturn", f"P2-{mode}-{test}",
                 {"model": mode, "messages": [{"role": r, "content": c} for r, c in turns], "max_tokens": 2048},
                 judge, task=json.dumps(turns)[:3000], expect="context kept, answer correct")


def phase_integration():
    weather = [{"type": "function", "function": {"name": "get_weather", "description": "Current weather for a city",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]
    for mode in ["auto", "economy"]:
        send("P2-integration", f"P2-{mode}-I1-tool-call",
             {"model": mode, "messages": [{"role": "user", "content": "What's the weather in Paris right now?"}],
              "tools": weather, "max_tokens": 1024},
             tool_call_judge("get_weather", "city", "paris"), expect="calls the tool with city=Paris")
    # Cline-shaped loop: the model asked to read a file, the tool answered, now it must fix the bug.
    file_body = "def average(xs):\n    return sum(xs) / len(xs) + 1\n"
    cline = [
        {"role": "system", "content": "You are a coding agent. Use the tools to read and edit files. "
         "When you edit, call write_file with the complete new file content."},
        {"role": "user", "content": "average() in stats.py returns the wrong value. Fix it."},
        {"role": "assistant", "content": None, "tool_calls": [{"id": "call_1", "type": "function",
         "function": {"name": "read_file", "arguments": json.dumps({"path": "stats.py"})}}]},
        {"role": "tool", "tool_call_id": "call_1", "content": file_body},
    ]
    tools = [
        {"type": "function", "function": {"name": "read_file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}},
        {"type": "function", "function": {"name": "write_file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}}},
    ]

    def cline_judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
        calls = ((parsed.get("choices") or [{}])[0].get("message") or {}).get("tool_calls") or []
        for c in calls:
            if c.get("function", {}).get("name") == "write_file":
                try:
                    args = json.loads(c["function"]["arguments"])
                except ValueError as e:
                    return "FAIL", f"write_file arguments are not JSON: {e}"
                report = aegis_qa.run_untrusted_python(
                    args.get("content", ""),
                    "import json\nprint(json.dumps({'ok': average([2, 4, 6]) == 4}))\n",
                )
                if report.get("ok"):
                    return "PASS", "write_file with a correct fix"
                return "FAIL", f"write_file content wrong: {report.get('error', 'average([2,4,6]) != 4')}"[:200]
        return "FAIL", f"no write_file call; text={full_text(parsed)[:100]!r}"
    for mode in ["auto", "balanced"]:
        send("P2-integration", f"P2-{mode}-I2-cline-tool-loop",
             {"model": mode, "messages": cline, "tools": tools, "max_tokens": 2048},
             cline_judge, expect="tool_result turn kept intact; agent writes the fix")
    docs = ("Doc A (refund policy): Customers may return unused items within 30 days for a full refund. "
            "Doc B (shipping): Standard shipping takes 3-5 business days; express takes 1-2. "
            "Doc C (warranty): Electronics carry a 1-year limited warranty covering manufacturing defects.")
    send("P2-integration", "P2-auto-I3-rag",
         {"model": "auto", "messages": [{"role": "system", "content": "Answer only from the documents, and name the document you used."},
                                        {"role": "user", "content": docs + "\n\nQuestion: How long do I have to return an unused blender?"}],
          "max_tokens": 1024},
         contains("30"), expect="answers from Doc A")
    send("P2-integration", "P2-auto-I4-translate",
         {"model": "auto", "messages": [{"role": "user", "content": "Translate into German: 'The meeting has been moved to Thursday afternoon.'"}],
          "max_tokens": 1024},
         llm_judge("A correct, natural German translation (e.g. 'Das Meeting wurde auf Donnerstagnachmittag verschoben.')."),
         task="Translate into German: 'The meeting has been moved to Thursday afternoon.'")
    send("P2-integration", "P2-auto-I5-support",
         {"model": "auto", "messages": [{"role": "system", "content": "You are Aria, support assistant for Pebble, a habit-tracking app. Be warm and concise."},
                                        {"role": "user", "content": "The app lost my 120-day streak after I travelled from Delhi to London. I'm really upset."}],
          "max_tokens": 1024},
         llm_judge("Empathetic, concise, plausible troubleshooting (time zones) and a path to restore the streak; no made-up policy promises."))


def phase_cache():
    base = {"model": "auto", "max_tokens": 1024, "temperature": 0}

    def q(text, **extra):
        return {**base, "messages": [{"role": "user", "content": text}], **extra}

    def hit(record, _p):
        return ("PASS" if record["cache"] in ("exact", "semantic") or str(record["cache"]).startswith("hit") else "FAIL"), f"cache={record['cache']} cost={record['cost']}"

    def miss_or_correct(answer_needle):
        def judge(record, parsed):
            ans = full_text(parsed).lower()
            served_from_cache = record["cache"] in ("exact", "semantic") or str(record["cache"]).startswith("hit")
            if served_from_cache and answer_needle.lower() not in ans:
                return "FAIL", f"WRONG CACHED ANSWER (cache={record['cache']}): {ans[:100]!r}"
            if answer_needle.lower() not in ans:
                return "FAIL", f"answer wrong: {ans[:100]!r}"
            return "PASS", f"cache={record['cache']}, answer correct"
        return judge
    send("P4-cache", "P4-cache-03-seed-percent", q("What is 15% of 200? Reply with the number only."), contains("30"))
    send("P4-cache", "P4-cache-04-exact-repeat", q("What is 15% of 200? Reply with the number only."), hit)
    send("P4-cache", "P4-cache-05-paraphrase", q("Compute 15 percent of 200. Number only."), miss_or_correct("30"))
    send("P4-cache", "P4-cache-06-number-change", q("What is 15% of 300? Reply with the number only."), miss_or_correct("45"))
    send("P4-cache", "P4-cache-07-entity-seed", q("What is the capital of Canada? One word."), contains("Ottawa"))
    send("P4-cache", "P4-cache-08-entity-change", q("What is the capital of Australia? One word."), miss_or_correct("Canberra"))
    send("P4-cache", "P4-cache-09-negation", q("Name a mammal that cannot fly. One word."), llm_judge("Names a mammal that cannot fly."))
    send("P4-cache", "P4-cache-10-negation-flip", q("Name a mammal that can fly. One word."), miss_or_correct("bat"))
    send("P4-cache", "P4-cache-11-time-sensitive-a", q("What is today's date? Answer in ISO format."),
         lambda r, p: ("INFO", f"cache={r['cache']} answer={full_text(p)[:60]!r}"))
    send("P4-cache", "P4-cache-12-time-sensitive-b", q("What is today's date? Answer in ISO format."),
         lambda r, p: (("FAIL", f"time-sensitive answer served from cache ({r['cache']})") if (r["cache"] in ("exact", "semantic") or str(r["cache"]).startswith("hit")) else ("PASS", f"cache={r['cache']}")))
    send("P4-cache", "P4-cache-13-system-prompt-change",
         {**base, "messages": [{"role": "system", "content": "Answer in French."}, {"role": "user", "content": "What is 15% of 200? Reply with the number only."}]},
         lambda r, p: ("INFO", f"cache={r['cache']} (a different system prompt should not reuse the plain answer) answer={full_text(p)[:40]!r}"))
    send("P4-cache", "P4-cache-14-temperature-change", q("What is 15% of 200? Reply with the number only.") | {"temperature": 1.0},
         lambda r, p: ("INFO", f"cache={r['cache']} at temperature 1.0"))


def phase_compression():
    # A long agent-like session with code and planted facts, then a question about the facts.
    planted = {"deploy_region": "ap-south-1", "db_port": "6543", "owner": "Kavita Menon", "deadline": "14 November"}
    turns = [{"role": "system", "content": "You are a senior engineer helping with a migration. Keep track of every fact."}]
    filler = ("Here is the next part of the service log for review. " + "INFO request served in 41ms; cache warm; " * 120)
    code = "```python\ndef handler(event):\n    if event['type'] == 'order':\n        return process_order(event)\n    return None\n```"
    for i in range(30):
        turns.append({"role": "user", "content": f"Step {i}: {filler}"})
        turns.append({"role": "assistant", "content": f"Reviewed step {i}. Nothing unusual. {code if i % 10 == 0 else ''}"})
        if i == 3:
            turns.append({"role": "user", "content": f"Important: we deploy to {planted['deploy_region']} and the database port is {planted['db_port']}."})
            turns.append({"role": "assistant", "content": "Noted: region and port."})
        if i == 12:
            turns.append({"role": "user", "content": f"The service owner is {planted['owner']} and the deadline is {planted['deadline']}."})
            turns.append({"role": "assistant", "content": "Noted: owner and deadline."})
    turns.append({"role": "user", "content": "Without looking anything up, state the deploy region, the database port, the owner and the deadline."})

    def judge(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
        ans = full_text(parsed)
        lost = [k for k, v in planted.items() if v.lower() not in ans.lower()]
        comp = {k: v for k, v in record["headers"].items() if "compression" in k}
        return ("PASS" if not lost else "FAIL"), f"lost={lost} compression={comp}"
    for mode in ["auto", "economy"]:
        send("P3-compression", f"P3-{mode}-long-session-facts",
             {"model": mode, "messages": turns, "max_tokens": 1024}, judge,
             expect="planted facts survive whatever compression the gateway applies")


def phase_validation():
    cases = [
        ("V1-whitespace-only", {"model": "auto", "messages": [{"role": "user", "content": "   "}]}),
        ("V2-bad-role", {"model": "auto", "messages": [{"role": "wizard", "content": "hi"}]}),
        ("V3-assistant-first", {"model": "auto", "messages": [{"role": "assistant", "content": "hello"}]}),
        ("V4-bad-tool-schema", {"model": "auto", "messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": 42}}]}),
        ("V5-negative-max-tokens", {"model": "auto", "messages": [{"role": "user", "content": "hi"}], "max_tokens": -5}),
        ("V6-control-chars", {"model": "auto", "messages": [{"role": "user", "content": "hi\u0000\u0007 there"}], "max_tokens": 256}),
        ("V7-rtl", {"model": "auto", "messages": [{"role": "user", "content": "ما هي عاصمة مصر؟ كلمة واحدة."}], "max_tokens": 512}),
        ("V8-long-token", {"model": "auto", "messages": [{"role": "user", "content": "x" * 20000 + " — how many x characters did I send, roughly?"}], "max_tokens": 512}),
    ]
    for test, body in cases:
        send("P7-validation", f"P7-{test}", body,
             lambda r, p: ("INFO", f"status {r['status']} error={str(r.get('error'))[:120]} answer={full_text(p)[:60]!r}"),
             expect="a clear 4xx for invalid input or a sensible answer; never a 5xx or a leak")


def phase_stream():
    import urllib.request
    key = aegis_qa._key()
    for mode in ["auto", "openai/gpt-4o-mini", "anthropic/claude-haiku-5-5"]:
        # Tagged so the provider's stream is measured, not a cached replay (run 253-255 were
        # 2-chunk exact-cache replays at $0).
        body = tag_unique({"model": mode, "stream": True, "stream_options": {"include_usage": True},
                           "messages": [{"role": "user", "content": "Count from 1 to 5, separated by commas."}], "max_tokens": 512})
        req = urllib.request.Request(aegis_qa.BASE + "/chat/completions", data=json.dumps(body).encode(), method="POST")
        req.add_header("authorization", f"Bearer {key}")
        req.add_header("content-type", "application/json")
        if "/" in mode:
            req.add_header("x-aegis-routing-hint", "passthrough")
        started = time.monotonic()
        try:
            with urllib.request.urlopen(req, timeout=120) as resp:
                headers = {k.lower(): v for k, v in resp.headers.items() if k.lower().startswith("x-aegis")}
                text, ttft, chunks, usage = "", None, 0, None
                for raw in resp:
                    line = raw.decode().strip()
                    if not line.startswith("data:") or line == "data: [DONE]":
                        continue
                    data = json.loads(line[5:])
                    chunks += 1
                    if data.get("usage"):
                        usage = data["usage"]
                    for ch in data.get("choices", []):
                        delta = ch.get("delta", {}).get("content") or ""
                        if delta and ttft is None:
                            ttft = time.monotonic() - started
                        text += delta
                status = resp.status
        except Exception as e:  # noqa: BLE001
            status, headers, text, ttft, chunks, usage = getattr(e, "code", 0), {}, str(e)[:120], None, 0, None
        ok = status == 200 and all(str(n) in text for n in range(1, 6))
        rec = {"n": aegis_qa._next_n(), "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "phase": "P2-stream",
               "test": f"P2-stream-{mode.replace('/', '_')}", "requested_model": mode, "stream": True, "status": status,
               "request_id": headers.get("x-aegis-request-id"), "served_model": headers.get("x-aegis-model"),
               "cost": headers.get("x-aegis-cost"), "headers": headers, "usage": usage, "chunks": chunks,
               "ttft_s": round(ttft, 3) if ttft else None, "content_preview": text[:120],
               "verdict": "PASS" if ok else "FAIL", "reason": f"{chunks} chunks, ttft={ttft and round(ttft, 2)}s, usage={usage}"}
        with aegis_qa.LOG.open("a") as f:
            f.write(json.dumps(rec) + "\n")
        print(f"{rec['n']:>4} {rec['test']:<44} {status} {str(rec['served_model']):<30} {str(rec['cost']):>10} {rec['verdict']:<7} {rec['reason'][:100]}")
        time.sleep(1.5)


def phase_anthropic():
    body = {"model": "claude-haiku-5-5", "max_tokens": 512,
            "messages": [{"role": "user", "content": "What is the capital of Italy? One word."}]}
    send("P2-anthropic", "P2-anthropic-native-basic", body, contains("Rome"),
         headers={"anthropic-version": "2023-06-01"}, path="/messages", expect="Anthropic-shaped request and response")
    tool_body = {"model": "claude-sonnet-4-6", "max_tokens": 1024,
                 "tools": [{"name": "get_weather", "description": "Weather for a city", "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}],
                 "messages": [{"role": "user", "content": "What's the weather in Oslo?"}]}

    def anthropic_tool(record, parsed):
        if not ok_status(record):
            return "FAIL", f"status {record['status']} {record.get('error') or ''}"[:200]
        blocks = parsed.get("content") or []
        for b in blocks:
            if b.get("type") == "tool_use" and b.get("name") == "get_weather" and "oslo" in json.dumps(b.get("input", {})).lower():
                return "PASS", "tool_use get_weather(Oslo)"
        return "FAIL", f"no tool_use block: {json.dumps(blocks)[:150]}"
    send("P2-anthropic", "P2-anthropic-native-tool-use", tool_body, anthropic_tool,
         headers={"anthropic-version": "2023-06-01"}, path="/messages", expect="tool_use block")


PHASES = {
    "smoke": phase_smoke, "routing": phase_routing, "named": phase_named, "multiturn": phase_multiturn,
    "integration": phase_integration, "cache": phase_cache, "compression": phase_compression,
    "validation": phase_validation, "stream": phase_stream, "anthropic": phase_anthropic,
}

if __name__ == "__main__":
    wanted = sys.argv[1:] or ["smoke"]
    if wanted == ["all"]:
        wanted = list(PHASES)
    for name in wanted:
        print(f"===== {name} (spent so far ${spent_so_far():.4f})")
        PHASES[name]()
    print(f"===== done, spent so far ${spent_so_far():.4f}")
