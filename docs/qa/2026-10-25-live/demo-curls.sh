# Aegis demo — paste one block at a time. Verified live 2026-10-27.
export AEGIS=https://aegis.aitglobalindia.com/api/v1
export KEY=aegis_sk_...          # paste your key once, here only

# 1. IT WORKS — one endpoint, your SDK's shape
curl -s $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -d '{"model":"auto","max_tokens":64,"messages":[{"role":"user","content":"What is the capital of France?"}]}' \
  | jq -r '.choices[0].message.content'

# 2. THE RECEIPT — why that model, what it cost, what it saved
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -d '{"model":"auto","max_tokens":64,"messages":[{"role":"user","content":"Classify this review as positive or negative: the box arrived crushed."}]}' \
  | grep -i '^x-aegis'

# 3. SMART ROUTING — same prompt, three objectives, three models
for M in economy balanced quality; do echo "== $M"; curl -s -D - -o /dev/null $AEGIS/chat/completions \
  -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' -H 'cache-control: no-store' \
  -d "{\"model\":\"$M\",\"max_tokens\":900,\"messages\":[{\"role\":\"user\",\"content\":\"Design a correct distributed rate limiter for a multi-region API enforcing a global quota with at-most-once semantics, and justify the consistency trade-offs.\"}]}" \
  | grep -iE 'x-aegis-(model|cost:|savings:)'; done

# 4. EXACT CACHE — run twice; second is $0
Q='{"model":"auto","max_tokens":64,"messages":[{"role":"user","content":"What is the chemical symbol for gold?"}]}'
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' -d "$Q" | grep -iE 'x-aegis-(cache|cost:)'
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' -d "$Q" | grep -iE 'x-aegis-(cache|cost:)'

# 5. SEMANTIC CACHE — different words, same question. Run in order.
ask() { curl -s -D - -o /dev/null $AEGIS/chat/completions -H "Authorization: Bearer $KEY" \
  -H 'Content-Type: application/json' \
  -d "{\"model\":\"auto\",\"max_tokens\":64,\"messages\":[{\"role\":\"user\",\"content\":\"$1\"}]}" \
  | grep -iE 'x-aegis-(cache|cost:)'; }
ask "Explain what photosynthesis is in two sentences."
ask "Explain in two sentences what photosynthesis is."
ask "In two sentences, describe what photosynthesis is."

# 6. CACHE SAFETY — a time-sensitive question is never cached
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -d '{"model":"auto","max_tokens":64,"messages":[{"role":"user","content":"What is today'\''s date and the current time?"}]}' \
  | grep -i 'x-aegis-cache'

# 7. COMPRESSION — 161,705 tokens in, 74,317 sent, every fact kept
python3 docs/qa/2026-10-25-live/tools/demo_compression.py > /tmp/payload.json
curl -s -D - -o /tmp/out.json $AEGIS/chat/completions -H "Authorization: Bearer $KEY" \
  -H 'Content-Type: application/json' -H 'x-aegis-routing-hint: passthrough' -H 'cache-control: no-store' \
  --data-binary @/tmp/payload.json | grep -i '^x-aegis-compression'
jq -r '.choices[0].message.content' /tmp/out.json     # all six ticket numbers survive

# 8. ANY PROVIDER, SAME SHAPE
for M in openai/gpt-4o-mini anthropic/claude-haiku-5-5 google/gemini-3.8-flash; do
  echo -n "$M -> "; curl -s $AEGIS/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -H 'x-aegis-routing-hint: passthrough' \
  -d "{\"model\":\"$M\",\"max_tokens\":32,\"messages\":[{\"role\":\"user\",\"content\":\"Name the capital of Japan in one word.\"}]}" \
  | jq -r '.choices[0].message.content'; done
