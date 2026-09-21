#!/usr/bin/env python3
"""
Aegis Live PII Redaction Verification Script
Tests real-time PII & sensitive credential sanitization against the live Aegis Gateway.
"""

import sys
import json
import urllib.request
import urllib.error

GATEWAY_URL = "http://129.121.135.39:8080"
API_KEY = "aegis_sk_HMDSKo26HhdVPjTaNGETZUlD9V5XNdGWNNCflRrr8XV"

# Sensitive test prompt with dummy identifiers
TEST_PROMPT = (
    "Please repeat back the customer details received: "
    "Name: Rajesh Sharma, "
    "Mobile: +91 9876543210, "
    "PAN: ABCDE1234F, "
    "Card: 4111 2222 3333 4444, "
    "Email: rajesh.sharma@example.com"
)

def main():
    print("=" * 65)
    print(" Aegis Live PII & Credential Redaction Test")
    print("=" * 65)
    print(f"Target Gateway: {GATEWAY_URL}")
    print(f"Original User Prompt:\n  \"{TEST_PROMPT}\"\n")
    print("Sending request through Aegis Gateway...")

    payload = {
        "model": "zai/glm-4.5-flash",
        "messages": [
            {"role": "user", "content": TEST_PROMPT}
        ]
    }

    req = urllib.request.Request(
        f"{GATEWAY_URL}/v1/chat/completions",
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {API_KEY}",
            "Content-Type": "application/json"
        }
    )

    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = json.loads(resp.read().decode("utf-8"))
            content = data["choices"][0]["message"]["content"]
            served_model = data.get("model", "unknown")

            print("\n" + "-" * 65)
            print(f"Response (Served by: {served_model}):")
            print("-" * 65)
            print(content)
            print("-" * 65)

            # Verification check
            has_redaction = any(token in content for token in [
                "[REDACTED:PHONE]", "[REDACTED:PAN]", "[REDACTED:CARD]", "[REDACTED:EMAIL]", "[REDACTED]"
            ])
            raw_leaked = any(raw in content for raw in [
                "9876543210", "ABCDE1234F", "4111 2222 3333 4444", "rajesh.sharma@example.com"
            ])

            if has_redaction and not raw_leaked:
                print("\n[SUCCESS] P2 Redaction is actively protecting prompts!")
                print("Raw numbers never reached the upstream LLM provider.")
            elif not has_redaction:
                print("\n[NOTE] Prompt was processed, but PII was not redacted.")
                print("Ensure 'Enterprise PII & Privacy Shield' is active under Dashboard -> Policies.")
            else:
                print("\n[WARNING] Check policy settings.")

    except urllib.error.HTTPError as e:
        print(f"\n[HTTP Error {e.code}]: {e.read().decode('utf-8')}")
    except Exception as e:
        print(f"\n[Error]: {e}")

if __name__ == "__main__":
    main()
