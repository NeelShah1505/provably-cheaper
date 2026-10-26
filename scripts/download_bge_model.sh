#!/usr/bin/env bash
# Download the BGE-small-en-v1.5 ONNX model and tokenizer for the local-embeddings feature
# (docs/adr/0009-local-onnx-embeddings.md, docs/runbooks/local-embeddings-setup.md) into
# models/bge-small-en-v1.5/, where infra/docker-compose.self-hosted.yml and
# scripts/eval.sh look for them.
#
#   bash scripts/download_bge_model.sh
#
# Every file is checked against a pinned SHA-256 before it is put in place, and a mismatch
# stops the script with nothing installed. Two reasons:
#   * the weights come from a third-party mirror on HuggingFace Hub, the "untrusted source"
#     the runbook warns about, fetched from a moving `main` branch;
#   * the semantic cache's similarity threshold only means what it was measured to mean
#     for these exact vectors (ADR-0009): a different file — re-exported, quantised, or
#     simply updated upstream — needs the cache eval re-run before it is trusted.
# The pinned hashes are those of the files the committed cache eval results were measured
# with. If upstream changes, do not just update the hashes: re-run
# `bash scripts/eval.sh cache` with the new files first and record the result.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
TARGET_DIR="${ROOT_DIR}/models/bge-small-en-v1.5"
BASE_URL="https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main"

MODEL_SHA256="828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35"
TOKENIZER_SHA256="d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING"' EXIT

# fetch <url path> <file name> <expected sha256>
fetch() {
  local path="$1" name="$2" expected="$3" actual
  if [ -f "${TARGET_DIR}/${name}" ] && [ "$(sha256_of "${TARGET_DIR}/${name}")" = "$expected" ]; then
    echo "  ${name}: already present and verified"
    return 0
  fi
  echo "  ${name}: downloading"
  curl -fL --progress-bar -o "${STAGING}/${name}" "${BASE_URL}/${path}"
  actual="$(sha256_of "${STAGING}/${name}")"
  if [ "$actual" != "$expected" ]; then
    echo "REFUSING: ${name} does not match its pinned SHA-256." >&2
    echo "  expected ${expected}" >&2
    echo "  got      ${actual}" >&2
    echo "Nothing was installed. See this script's header before changing the pin." >&2
    exit 1
  fi
}

echo "Fetching BGE-small-en-v1.5 (ONNX model ~133 MB, tokenizer ~711 KB)"
fetch "onnx/model.onnx" "model.onnx" "$MODEL_SHA256"
fetch "tokenizer.json" "tokenizer.json" "$TOKENIZER_SHA256"

# Install only once every file has verified, so a failed run never leaves a mixed pair.
mkdir -p "${TARGET_DIR}"
for name in model.onnx tokenizer.json; do
  if [ -f "${STAGING}/${name}" ]; then
    mv "${STAGING}/${name}" "${TARGET_DIR}/${name}"
  fi
done
# The self-hosted compose mounts models/ read-only into a container running as another user.
chmod -R a+rX "${ROOT_DIR}/models"

echo "Verified and installed in ${TARGET_DIR}"
