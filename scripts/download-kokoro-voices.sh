#!/usr/bin/env bash
# Download the Kokoro-82M ONNX model + voice style vectors from
# HuggingFace (plan 1797500000003, Kokoro TTS engine).
#
# Usage:
#   scripts/download-kokoro-voices.sh [voice_id ...]
#   scripts/download-kokoro-voices.sh af_heart ff_siwis
#
# With no arguments, downloads the two defaults the `[tts]` config
# projects onto when `engine = "kokoro"` (af_heart = EN, ff_siwis =
# the only FR voice).
#
# Writes the shared model + per-voice style matrices into
# $TTS_MODEL_DIR (default `./models/kokoro`), mirroring the upstream
# repo layout:
#
#   <dest>/onnx/model_q8f16.onnx   (~86 MB, mixed precision)
#   <dest>/tokenizer.json          (phoneme vocab)
#   <dest>/voices/<id>.bin         (~510 KB per voice)
#
# The script is idempotent: files already on disk are SHA-256
# verified and skipped; a mismatch (corruption or tampering)
# re-downloads the file. Every file without a pinned checksum aborts
# instead of silently installing unverified bytes.
#
# Supply chain: the upstream `hexgrad` HF account was compromised in
# Nov 2026 — this script prefers the `onnx-community/` mirror and
# pins an exact revision (commit SHA, never the `main` branch name)
# plus a SHA-256 per file, verified on every download. Bump the
# revision together with the checksums (re-download, re-hash) and the
# version documented in the README.
#
# Model license: Apache-2.0 (Kokoro-82M). See README
# "Voice attribution & license".

set -euo pipefail

# Default voices match the Kokoro projection in
# `nagent-voice-service`'s `TtsSection` (`kokoro_default_voice_*`).
DEFAULT_VOICES=(af_heart ff_siwis)

HF_REPO="onnx-community/Kokoro-82M-v1.0-ONNX"
# Pinned exact revision — do NOT use "main".
HF_REVISION="1939ad2a8e416c0acfeecc08a694d14ef25f2231"

# SHA-256 checksums, generated at pin time (2026-12-19) and verified
# on every download AND on every already-present file.
declare -A CHECKSUMS=(
    ["onnx/model_q8f16.onnx"]="04c658aec1b6008857c2ad10f8c589d4180d0ec427e7e6118ceb487e215c3cd0"
    ["tokenizer.json"]="77a02c8e164413299b4b4c403b14f8e0e1c1b727db4d46a09d6327b861060a34"
    ["voices/af_heart.bin"]="d583ccff3cdca2f7fae535cb998ac07e9fcb90f09737b9a41fa2734ec44a8f0b"
    ["voices/ff_siwis.bin"]="a35f5675ad08948e326ae75fd0ea16ba5d0042e4f76b5f3d1df77d0a48c54861"
)

DEST_DIR="${TTS_MODEL_DIR:-./models/kokoro}"
BASE_URL="https://huggingface.co/${HF_REPO}/resolve/${HF_REVISION}"

if [ "$#" -gt 0 ]; then
  VOICES=("$@")
else
  VOICES=("${DEFAULT_VOICES[@]}")
fi

mkdir -p "${DEST_DIR}/voices"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    echo "error: need sha256sum or shasum on PATH to verify $1" >&2
    exit 1
  fi
}

download_and_verify() {
  local path="$1"
  local url="${BASE_URL}/${path}"
  local dest="${DEST_DIR}/${path}"
  local expected="${CHECKSUMS[$path]:-}"

  if [ -z "${expected}" ]; then
    echo "error: ${path}: no SHA-256 pinned — refusing to install unverified bytes" >&2
    rm -f "${dest}"
    exit 1
  fi

  # Already on disk? Verify; skip when clean, re-download on mismatch.
  if [ -f "${dest}" ]; then
    local actual
    actual="$(sha256_of "${dest}")"
    if [ "${actual}" = "${expected}" ]; then
      echo "  - ${path}: already present, sha256 verified, skipping" >&2
      return
    fi
    echo "  - ${path}: checksum mismatch on disk — re-downloading" >&2
    rm -f "${dest}"
  fi

  echo "  - downloading ${path}…" >&2
  if command -v curl >/dev/null 2>&1; then
    curl -fL --retry 3 -o "${dest}" "${url}"
  elif command -v wget >/dev/null 2>&1; then
    wget -O "${dest}" "${url}"
  else
    echo "error: need curl or wget on PATH" >&2
    exit 1
  fi

  local actual
  actual="$(sha256_of "${dest}")"
  if [ "${actual}" != "${expected}" ]; then
    echo "error: SHA-256 mismatch for ${path}" >&2
    echo "  expected: ${expected}" >&2
    echo "  actual:   ${actual}" >&2
    rm -f "${dest}"
    exit 1
  fi
  echo "  - ${path}: sha256 verified" >&2
}

echo "Downloading Kokoro-82M (revision ${HF_REVISION}) into ${DEST_DIR}…" >&2

# Core model files
download_and_verify "onnx/model_q8f16.onnx"
download_and_verify "tokenizer.json"

# Voice style matrices
for voice in "${VOICES[@]}"; do
  download_and_verify "voices/${voice}.bin"
done

echo "Done. Files in ${DEST_DIR}:" >&2
find "${DEST_DIR}" -type f | sort | sed 's/^/  - /' >&2