#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
TARGET_DIR="${ROOT_DIR}/models/bge-small-en-v1.5"

mkdir -p "${TARGET_DIR}"

echo "========================================================"
echo " Downloading BGE-small-en-v1.5 ONNX model and tokenizer "
echo "========================================================"

echo "1/2: Downloading model.onnx (~133 MB)..."
curl -L --progress-bar -o "${TARGET_DIR}/model.onnx" \
  "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/onnx/model.onnx"

echo "2/2: Downloading tokenizer.json (~711 KB)..."
curl -L --progress-bar -o "${TARGET_DIR}/tokenizer.json" \
  "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/tokenizer.json"

chmod -R a+r "${ROOT_DIR}/models"

echo ""
echo "Successfully downloaded BGE-small-en-v1.5 files to:"
echo "  - ${TARGET_DIR}/model.onnx"
echo "  - ${TARGET_DIR}/tokenizer.json"
echo "Permissions set: readable by all container users."
