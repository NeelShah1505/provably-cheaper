#!/usr/bin/env bash
# Run the offline evaluation harness for the three pillars.
#
#   scripts/eval.sh                  # routing + cache + compression -> docs/evals/results/latest/
#   scripts/eval.sh routing          # one pillar
#   scripts/eval.sh all --out DIR    # custom output directory
#
# Uses the real bge-small-en-v1.5 embedding model for the cache eval when its files exist
# under models/bge-small-en-v1.5/ (see docs/runbooks/local-embeddings-setup.md); otherwise
# the cache eval falls back to a hash embedder and says so in its output.

set -euo pipefail
cd "$(dirname "$0")/.."

command="${1:-all}"
shift || true

features=()
if [ -f models/bge-small-en-v1.5/model.onnx ] && [ -f models/bge-small-en-v1.5/tokenizer.json ]; then
  features=(--features local-embeddings)
fi

cargo build -q -p aegis-eval --release "${features[@]}"
exec ./target/release/aegis-eval "$command" "$@"
