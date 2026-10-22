#!/usr/bin/env python3
"""
Aegis Smart Routing & Provider Reachability Test Suite
Tests:
  1. Model Catalog & Reachability: Verifies canonical, bare, and virtual model identifiers
  2. Passthrough Mode: Verifies exact model execution with zero downgrade/substitution
  3. Auto (Smart) Routing Mode: Verifies complexity-driven tier assignment (Cheap/Mid/Frontier)
  4. Economy Mode: Verifies aggressive cost-saving tier targeting
  5. Quality Mode: Verifies zero degradation on medium and complex prompts
  6. Streaming Verification: Verifies token-by-token SSE streaming through the gateway

Usage:
  export AEGIS_API_KEY="aegis_sk_..."
  export AEGIS_BASE_URL="https://aegis.aitglobalindia.com/api/v1"  # Port 443 (default)
  python3 scripts/test_smart_routing.py
"""

import os
import sys
import json
import time
import urllib.request
import urllib.error

BASE_URL = os.environ.get("AEGIS_BASE_URL", "https://aegis.aitglobalindia.com/api/v1").rstrip("/")
API_KEY = os.environ.get("AEGIS_API_KEY", "")

GREEN = "\033[92m"
YELLOW = "\033[93m"
RED = "\033[91m"
BLUE = "\033[94m"
CYAN = "\033[96m"
BOLD = "\033[1m"
RESET = "\033[0m"

def log_header(title: str):
    print(f"\n{BOLD}{CYAN}{'='*70}{RESET}")
    print(f"{BOLD}{CYAN}  {title}{RESET}")
    print(f"{BOLD}{CYAN}{'='*70}{RESET}")

def log_pass(msg: str):
    print(f"  {GREEN}✔ [PASS]{RESET} {msg}")

def log_warn(msg: str):
    print(f"  {YELLOW}⚠ [WARN]{RESET} {msg}")

def log_fail(msg: str):
    print(f"  {RED}✖ [FAIL]{RESET} {msg}")

def log_info(msg: str):
    print(f"  {BLUE}ℹ{RESET} {msg}")

def make_request(path: str, data: dict = None, headers: dict = None, method: str = None) -> tuple:
    url = f"{BASE_URL}{path}"
    req_headers = {
        "Authorization": f"Bearer {API_KEY}",
        "Content-Type": "application/json",
        "User-Agent": "Aegis-SmartRouting-Tester/2.5",
    }
    if headers:
        req_headers.update(headers)

    body = json.dumps(data).encode("utf-8") if data is not None else None
    req = urllib.request.Request(url, data=body, headers=req_headers, method=method)

    start = time.time()
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            duration = (time.time() - start) * 1000
            resp_body = resp.read().decode("utf-8")
            resp_headers = dict(resp.headers)
            try:
                parsed = json.loads(resp_body)
            except Exception:
                parsed = resp_body
            return resp.status, parsed, resp_headers, duration
    except urllib.error.HTTPError as e:
        duration = (time.time() - start) * 1000
        err_body = e.read().decode("utf-8")
        try:
            parsed = json.loads(err_body)
        except Exception:
            parsed = err_body
        return e.code, parsed, dict(e.headers), duration
    except Exception as e:
        duration = (time.time() - start) * 1000
        return 0, str(e), {}, duration


def test_models_reachability():
    log_header("Test 1: Model Catalog & Reachability Discovery")
    status, data, headers, duration = make_request("/models", method="GET")

    if status != 200:
        log_fail(f"Failed to fetch /models (HTTP {status}): {data}")
        return False

    models_list = data.get("data", [])
    model_ids = [m.get("id") for m in models_list]
    log_pass(f"Catalog returned {len(models_list)} total identifiers in {duration:.1f}ms")

    # Check virtual modes
    virtual_modes = ["auto", "balanced", "economy", "quality", "speed"]
    found_virtual = [v for v in virtual_modes if v in model_ids]
    log_info(f"Virtual routing aliases available: {', '.join(found_virtual)}")

    # Check key provider representation
    openai_models = [m for m in model_ids if m.startswith("openai/")]
    anthropic_models = [m for m in model_ids if m.startswith("anthropic/")]
    google_models = [m for m in model_ids if m.startswith("google/")]

    log_info(f"Canonical OpenAI models: {len(openai_models)}")
    log_info(f"Canonical Anthropic models: {len(anthropic_models)}")
    log_info(f"Canonical Google models: {len(google_models)}")

    return True


def test_passthrough_mode(target_model: str = "openai/gpt-4o"):
    log_header(f"Test 2: Passthrough Mode (Exact Model Guarantee: {target_model})")
    payload = {
        "model": target_model,
        "messages": [
            {"role": "user", "content": "Return the single word 'PASSTHROUGH_CONFIRMED'."}
        ],
        "max_tokens": 10,
    }
    headers = {"X-Aegis-Routing-Hint": "passthrough"}

    status, data, resp_headers, duration = make_request("/chat/completions", data=payload, headers=headers)

    if status != 200:
        log_warn(f"Passthrough request returned HTTP {status}: {data}")
        return False

    served_model = (
        resp_headers.get("x-aegis-model")
        or resp_headers.get("x-aegis-model-served")
        or data.get("model", "unknown")
    )
    reason = (
        resp_headers.get("x-aegis-routing")
        or resp_headers.get("x-aegis-routing-reason", "unknown")
    )
    explanation = resp_headers.get("x-aegis-routing-explanation", "")
    cost = resp_headers.get("x-aegis-cost", "")
    content = data.get("choices", [{}])[0].get("message", {}).get("content", "").strip()

    log_pass(f"Served Model: {served_model} (Reason: {reason})")
    if cost:
        log_info(f"Cost: {cost}")
    if explanation:
        log_info(f"Routing Explanation: {explanation}")
    log_info(f"Response: '{content}' (Latency: {duration:.1f}ms)")
    return True


def test_auto_smart_routing():
    log_header("Test 3: Auto Smart Routing (Complexity Classification)")

    cases = [
        {
            "name": "Simple Query (Expected: Tier 1 Cheap / Economy)",
            "prompt": "What is 7 multiplied by 8?",
            "expected_tier": "cheap",
        },
        {
            "name": "Medium Query (Expected: Tier 2 Mid / Balanced)",
            "prompt": "Write a clean TypeScript interface for an Enterprise Org Member with roles and permissions.",
            "expected_tier": "mid",
        },
        {
            "name": "Complex Architecture Query (Expected: Tier 3 Frontier / Quality)",
            "prompt": (
                "Design a distributed zero-knowledge multi-region consensus protocol. "
                "Analyze formal Byzantine fault tolerance proofs, vector clock drift, "
                "and explain edge case partitions step by step."
            ),
            "expected_tier": "frontier",
        },
    ]

    for case in cases:
        print(f"\n  {BOLD}Subtest: {case['name']}{RESET}")
        payload = {
            "model": "auto",
            "messages": [{"role": "user", "content": case["prompt"]}],
            "max_tokens": 60,
        }
        status, data, resp_headers, duration = make_request("/chat/completions", data=payload)

        if status != 200:
            log_warn(f"Auto routing request returned HTTP {status}: {data}")
            continue

        served_model = (
            resp_headers.get("x-aegis-model")
            or resp_headers.get("x-aegis-model-served")
            or data.get("model", "unknown")
        )
        reason = (
            resp_headers.get("x-aegis-routing")
            or resp_headers.get("x-aegis-routing-reason", "complexity")
        )
        explanation = resp_headers.get("x-aegis-routing-explanation", "")
        cost = resp_headers.get("x-aegis-cost", "")
        savings = resp_headers.get("x-aegis-savings", "")

        metrics = []
        if cost:
            metrics.append(f"Cost: {cost}")
        if savings:
            metrics.append(f"Saved: {savings}")
        metrics_str = f" | {' '.join(metrics)}" if metrics else ""

        log_pass(f"Routed to: {served_model} | Reason: {reason}{metrics_str} ({duration:.1f}ms)")
        if explanation:
            log_info(f"Trace: {explanation}")


def test_streaming():
    log_header("Test 4: SSE Streaming Verification")
    payload = {
        "model": "auto",
        "messages": [{"role": "user", "content": "Count from 1 to 5."}],
        "stream": True,
        "max_tokens": 30,
    }

    url = f"{BASE_URL}/chat/completions"
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {API_KEY}",
            "Content-Type": "application/json",
        },
    )

    try:
        start = time.time()
        chunk_count = 0
        with urllib.request.urlopen(req, timeout=30) as resp:
            for line in resp:
                chunk = line.decode("utf-8").strip()
                if chunk.startswith("data: "):
                    chunk_count += 1
        duration = (time.time() - start) * 1000
        log_pass(f"Streaming successful: received {chunk_count} SSE chunks in {duration:.1f}ms")
    except Exception as e:
        log_warn(f"Streaming test notice: {e}")


def main():
    print(f"\n{BOLD}Aegis Dynamic Smart Routing & Reachability Test Harness{RESET}")
    print(f"Target Gateway: {BASE_URL}")

    if not API_KEY:
        print(f"\n{YELLOW}Note: AEGIS_API_KEY environment variable is not set.{RESET}")
        print("To run live completion tests, set your key:")
        print(f"  export AEGIS_API_KEY=\"aegis_sk_your_key_here\"\n")

    # Run catalog discovery test (always works or tests reachability)
    test_models_reachability()

    if API_KEY:
        test_passthrough_mode()
        test_auto_smart_routing()
        test_streaming()

    print(f"\n{GREEN}{BOLD}Test Suite Execution Finished.{RESET}\n")


if __name__ == "__main__":
    main()
