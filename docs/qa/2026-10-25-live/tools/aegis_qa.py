"""Evidence-logging client for the live QA of an Aegis deployment.

Every call appends one JSON line to ../02-request-log.jsonl: what was sent (prompt
summarised, never the key), what came back (status, every x-aegis-* header, usage, a short
content preview), the cost the gateway reported, the cost recomputed from the catalogue,
and a verdict. Standard library only.

The API key is read from the file named by AEGIS_QA_KEY_FILE and is never printed or
written anywhere. Anything shaped like an Aegis key is redacted from logged text.
"""

from __future__ import annotations

import json
import os
import re
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
LOG = HERE.parent / "02-request-log.jsonl"
BASE = os.environ.get("AEGIS_QA_BASE", "https://aegis.aitglobalindia.com/api/v1")
KEY_SHAPE = re.compile(r"aegis_sk_[A-Za-z0-9]{12,}")
SPEND_CEILING_USD = float(os.environ.get("AEGIS_QA_CEILING_USD", "5.0"))


def _key() -> str:
    path = os.environ.get("AEGIS_QA_KEY_FILE")
    if not path:
        raise SystemExit("set AEGIS_QA_KEY_FILE to the file holding the API key")
    return Path(path).read_text().strip()


def redact(text: str) -> str:
    return KEY_SHAPE.sub("aegis_sk_[REDACTED]", text)


def _next_n() -> int:
    if not LOG.exists():
        return 1
    with LOG.open() as f:
        return sum(1 for _ in f) + 1


def spent_so_far() -> float:
    total = 0.0
    if LOG.exists():
        for line in LOG.open():
            cost = json.loads(line).get("cost")
            if isinstance(cost, str) and cost.startswith("$"):
                total += float(cost[1:])
    return total


_CATALOGUE: dict[str, dict] | None = None


def catalogue() -> dict[str, dict]:
    """Model id -> the gateway's own price fields, from GET /models."""
    global _CATALOGUE
    if _CATALOGUE is None:
        status, _, body, _ = _raw("GET", "/models", None, {})
        data = json.loads(body).get("data", [])
        _CATALOGUE = {m["id"]: m.get("aegis", {}) for m in data}
    return _CATALOGUE


def expected_cost_usd(model: str | None, usage: dict | None) -> float | None:
    """Cost of `usage` at the catalogue's list prices (no cache discounts)."""
    if not model or not usage:
        return None
    price = catalogue().get(model)
    if not price:
        return None
    inp = usage.get("prompt_tokens", usage.get("input_tokens", 0)) or 0
    out = usage.get("completion_tokens", usage.get("output_tokens", 0)) or 0
    return (
        inp * price["input_cost_per_mtok_micro_cents"]
        + out * price["output_cost_per_mtok_micro_cents"]
    ) / 1e6 / 1e6


def _raw(method: str, path: str, body: dict | None, headers: dict) -> tuple[int, dict, str, float]:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    req.add_header("authorization", f"Bearer {_key()}")
    if data is not None:
        req.add_header("content-type", "application/json")
    for k, v in headers.items():
        req.add_header(k, v)
    started = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=180) as resp:
            return resp.status, dict(resp.headers), resp.read().decode(), time.monotonic() - started
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read().decode(), time.monotonic() - started


def call(
    phase: str,
    test: str,
    body: dict,
    *,
    headers: dict | None = None,
    path: str = "/chat/completions",
    expect: str = "",
    judge=None,
) -> dict:
    """Send one request, log it, return the parsed record."""
    if spent_so_far() >= SPEND_CEILING_USD:
        raise SystemExit(f"spend ceiling ${SPEND_CEILING_USD} reached; not sending {test}")
    headers = headers or {}
    status, resp_headers, text, seconds = _raw("POST", path, body, headers)
    aegis = {k.lower(): v for k, v in resp_headers.items() if k.lower().startswith("x-aegis")}
    try:
        parsed = json.loads(text)
    except ValueError:
        parsed = {"_raw": text[:500]}
    content = None
    usage = parsed.get("usage") if isinstance(parsed, dict) else None
    finish = None
    if isinstance(parsed, dict) and parsed.get("choices"):
        message = parsed["choices"][0].get("message", {})
        content = message.get("content")
        finish = parsed["choices"][0].get("finish_reason")
        if message.get("tool_calls"):
            content = (content or "") + f" [tool_calls: {json.dumps(message['tool_calls'])[:200]}]"
    elif isinstance(parsed, dict) and isinstance(parsed.get("content"), list):
        content = "".join(b.get("text", "") for b in parsed["content"] if b.get("type") == "text")
        finish = parsed.get("stop_reason")
    served = aegis.get("x-aegis-model")
    cost = aegis.get("x-aegis-cost")
    recomputed = expected_cost_usd(served, usage)
    record = {
        "n": _next_n(),
        "ts_utc": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "phase": phase,
        "test": test,
        "path": path,
        "requested_model": body.get("model"),
        "hint": headers.get("x-aegis-routing-hint"),
        "stream": bool(body.get("stream")),
        "max_tokens": body.get("max_tokens"),
        "prompt_summary": redact(_summarise(body))[:300],
        "status": status,
        "request_id": aegis.get("x-aegis-request-id"),
        "served_model": served,
        "routing": aegis.get("x-aegis-routing"),
        "routing_explanation": aegis.get("x-aegis-routing-explanation"),
        "cache": aegis.get("x-aegis-cache"),
        "cost": cost,
        "baseline_cost": aegis.get("x-aegis-baseline-cost"),
        "savings": aegis.get("x-aegis-savings"),
        "recomputed_cost_usd": round(recomputed, 9) if recomputed is not None else None,
        "latency_s": round(seconds, 3),
        "headers": aegis,
        "usage": usage,
        "finish_reason": finish,
        "content_preview": redact(content)[:160] if isinstance(content, str) else None,
        "error": redact(json.dumps(parsed.get("error")))[:300] if isinstance(parsed, dict) and parsed.get("error") else None,
        "expect": expect,
    }
    verdict, reason = judge(record, parsed) if judge else ("RECORDED", "")
    record["verdict"] = verdict
    record["reason"] = reason
    # Numbered at write time: a judge call made inside `judge` writes its own line first.
    record["n"] = _next_n()
    with LOG.open("a") as f:
        f.write(json.dumps(record) + "\n")
    return record


def run_untrusted_python(code: str, harness: str, timeout_s: int = 10) -> dict:
    """Run model-written code in a separate, isolated interpreter and return its JSON report.

    The code comes from a model's answer, so it never runs in this process: a child
    `python3 -I` in an empty temporary directory, with a timeout, no inherited environment
    beyond PATH, and stdin closed.
    """
    import subprocess
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        script = Path(tmp) / "answer_check.py"
        script.write_text(code + "\n\n" + harness)
        try:
            out = subprocess.run(
                ["python3", "-I", str(script)],
                cwd=tmp,
                capture_output=True,
                text=True,
                timeout=timeout_s,
                stdin=subprocess.DEVNULL,
                env={"PATH": os.environ.get("PATH", "/usr/bin:/bin")},
            )
        except subprocess.TimeoutExpired:
            return {"ok": False, "error": f"timed out after {timeout_s}s"}
        lines = [l for l in out.stdout.splitlines() if l.startswith("{")]
        if not lines:
            return {"ok": False, "error": (out.stderr or out.stdout)[-300:]}
        return json.loads(lines[-1])


def _summarise(body: dict) -> str:
    msgs = body.get("messages") or []
    parts = []
    for m in msgs:
        c = m.get("content")
        if isinstance(c, list):
            c = " ".join(p.get("text", f"<{p.get('type')}>") for p in c if isinstance(p, dict))
        parts.append(f"{m.get('role')}: {str(c)[:80]}")
    extra = [k for k in body if k not in ("model", "messages", "max_tokens", "temperature", "stream")]
    return f"{len(msgs)} msgs | " + " || ".join(parts[-3:]) + (f" | extra={extra}" if extra else "")
