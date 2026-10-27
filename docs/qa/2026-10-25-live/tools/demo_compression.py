#!/usr/bin/env python3
"""Build a conversation that genuinely overflows a model's context window, so the live
request path has to compact it — the only honest way to show compression v2 on stage.

The public /compress page is NOT this: it calls the legacy compressor, which truncates
and drops facts (it loses 4 of the 6 ticket numbers below). This script sends a real
request, so the response carries the v2 numbers and the answer proves the facts survived.

    python3 demo_compression.py > /tmp/payload.json
    curl -sS -D - -o /tmp/out.json -X POST "$AEGIS/chat/completions" \
      -H "authorization: Bearer $KEY" -H 'content-type: application/json' \
      -H 'x-aegis-routing-hint: passthrough' --data-binary @/tmp/payload.json \
      | grep -i '^x-aegis-compression'

Expect ~161k tokens in, ~74k out (54% saved) and all six TKT numbers in the answer.
Keep the payload under ~1 MB: the gateway's body limit answers 413 above that.
"""

import json

TOPICS = [
    ("the pallet scanner at Pune DC", "TKT-4471"),
    ("the API webhook retries", "TKT-4498"),
    ("the driver app GPS drift", "TKT-4512"),
    ("the invoice rounding mismatch", "TKT-4530"),
    ("the cold-chain temperature alerts", "TKT-4555"),
    ("the SSO login loop", "TKT-4571"),
]

FILLER = (
    "Diagnostics: timestamps, device identifiers, firmware versions, network conditions, "
    "operator notes, retry counters, payload sizes and queue depths recorded at each "
    "escalation step. "
)


def main() -> None:
    messages = [
        {
            "role": "system",
            "content": "You are a support engineer for Northwind Logistics. "
            "Always cite ticket numbers exactly.",
        }
    ]
    # Twelve rounds per topic puts the conversation ~34k tokens over gpt-4o-mini's
    # 128k window, so compaction is forced rather than merely possible.
    for topic, ticket in TOPICS:
        for round_no in range(12):
            messages.append(
                {
                    "role": "user",
                    "content": f"Round {round_no + 1} on {topic} ({ticket}). " + FILLER * 30,
                }
            )
            messages.append(
                {
                    "role": "assistant",
                    "content": f"Noted on {ticket}. Likely a firmware mismatch. " + FILLER * 30,
                }
            )
    # The ask is a fact-retention test: every ticket number lives in a turn that
    # compaction had to summarise away.
    messages.append(
        {
            "role": "user",
            "content": "List every ticket number mentioned anywhere in this "
            "conversation, one per line. Nothing else.",
        }
    )
    print(json.dumps({"model": "openai/gpt-4o-mini", "max_tokens": 200, "messages": messages}))


if __name__ == "__main__":
    main()
