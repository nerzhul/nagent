#!/usr/bin/env bash
# Benchmark gate for the TTS engine decision (plan 1797500000003
# step 8). Synthesizes a fixed text corpus against a RUNNING
# nagent-voice-service instance, records per-sample latency, and
# (when a whisper CLI is available) transcribes each sample and
# computes word error rate against the reference text.
#
# Usage:
#   VOICE_BASE_URL=http://127.0.0.1:8081 VOICE_TOKEN=<jwt> \
#     scripts/benchmark-tts.sh [output_dir]
#
# Env:
#   VOICE_BASE_URL   voice-service base URL      (default http://127.0.0.1:8081)
#   VOICE_TOKEN      voice-service JWT (required — same credential the
#                    `/v1/audio/*` routes gate on; see the voice service's
#                    `[auth].shared_secret`)
#   PIPER_VOICES     space-separated voice ids   (default: the two defaults)
#   KOKORO_VOICES    space-separated voice ids   (default: af_heart ff_siwis)
#   WHISPER_BIN      ASR binary for the WER pass (default: auto-detect
#                    whisper-cli / whisper-cpp / whisper)
#
# The script does NOT run the engines itself: point it at one
# voice-service instance per engine (e.g. a Piper-configured instance
# and a Kokoro-configured one), or reconfigure between runs and merge
# the output dirs. The corpus + latency table below are the input to
# the MANUAL gate — see docs/tts.md "Benchmark gate": a human listens
# to the EN + FR samples from both engines (MOS 1-5) and signs off
# before `[tts] engine` flips away from piper. Kokoro's FR voice is a
# single option (ff_siwis, grade B/B-), so the FR listen is the part
# that can actually block the flip.

set -euo pipefail

VOICE_BASE_URL="${VOICE_BASE_URL:-http://127.0.0.1:8081}"
: "${VOICE_TOKEN:?VOICE_TOKEN must be set to a voice-service JWT (see the script header)}"
OUT_DIR="${1:-./tts-benchmark-$(date +%Y%m%d-%H%M%S)}"

# Representative texts — one EN, one FR. Fixed strings (no user
# input), so the naive JSON escaping below is safe.
TEXT_EN="The quick brown fox jumps over the lazy dog, while the little cat drinks warm milk by the window."
TEXT_FR="Le petit renard rouge court dans la foret verte quand la pluie tombe sur les feuilles mortes."

PIPER_VOICES="${PIPER_VOICES:-en_US-lessac-medium fr_FR-upmc-medium}"
KOKORO_VOICES="${KOKORO_VOICES:-af_heart ff_siwis}"

mkdir -p "${OUT_DIR}"
RESULTS="${OUT_DIR}/results.tsv"
printf "engine\tvoice\tlang\taudio\tlatency_ms\twer\n" > "${RESULTS}"

json_string() {
  # Minimal JSON string escaping for the fixed texts above.
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  printf '"%s"' "$s"
}

synth() {
  # synth <engine> <voice> <lang> <text> <out.wav>
  local engine="$1" voice="$2" lang="$3" text="$4" out="$5"
  local start end code
  start="$(date +%s%3N)"
  code="$(curl -sS -o "${out}" -w '%{http_code}' \
    -X POST "${VOICE_BASE_URL}/v1/audio/speech" \
    -H "Authorization: Bearer ${VOICE_TOKEN}" \
    -H "Content-Type: application/json" \
    -d "{\"input\":$(json_string "$text"),\"voice\":$(json_string "$voice")}")"
  end="$(date +%s%3N)"
  if [ "${code}" != "200" ]; then
    echo "error: ${engine}/${voice} synth failed (HTTP ${code}): $(head -c 200 "${out}" 2>/dev/null)" >&2
    return 1
  fi
  local latency=$((end - start))
  printf "%s\t%s\t%s\t%s\t%s\t\n" "${engine}" "${voice}" "${lang}" "${out}" "${latency}" >> "${RESULTS}"
  echo "  - ${engine}/${voice} (${lang}): ${latency} ms -> ${out}" >&2
}

run_engine() {
  # run_engine <engine> <voices...>
  local engine="$1"; shift
  local voices=("$@")
  echo "Synthesizing ${engine} corpus…" >&2
  for voice in "${voices[@]}"; do
    case "${voice}" in
      en*|En*) synth "${engine}" "${voice}" "en" "${TEXT_EN}" "${OUT_DIR}/${engine}-${voice}-en.wav" ;;
      fr*|Fr*) synth "${engine}" "${voice}" "fr" "${TEXT_FR}" "${OUT_DIR}/${engine}-${voice}-fr.wav" ;;
      *)
        # Unknown language prefix: synthesize the EN text so the
        # corpus stays complete (the voice may be exotic on purpose).
        synth "${engine}" "${voice}" "en" "${TEXT_EN}" "${OUT_DIR}/${engine}-${voice}-en.wav"
        ;;
    esac
  done
}

# --- ASR / WER pass (optional) ------------------------------------------------
detect_whisper() {
  if [ -n "${WHISPER_BIN:-}" ]; then
    echo "${WHISPER_BIN}"
    return
  fi
  for candidate in whisper-cli whisper-cpp whisper; do
    if command -v "${candidate}" >/dev/null 2>&1; then
      echo "${candidate}"
      return
    fi
  done
}

wer_pass() {
  local whisper
  whisper="$(detect_whisper)"
  if [ -z "${whisper}" ]; then
    echo "WER pass skipped: no whisper CLI on PATH (set WHISPER_BIN to enable)." >&2
    return
  fi
  if ! command -v python3 >/dev/null 2>&1; then
    echo "WER pass skipped: python3 not on PATH (needed for the edit distance)." >&2
    return
  fi
  echo "WER pass: ${whisper}…" >&2
  # shellcheck disable=SC2086
  while IFS=$'\t' read -r engine voice lang audio latency wer; do
    [ -n "${audio}" ] || continue
    local ref
    if [ "${lang}" = "fr" ]; then ref="${TEXT_FR}"; else ref="${TEXT_EN}"; fi
    local transcript
    transcript="$("${whisper}" -f "${audio}" --output_format txt --output_dir "${OUT_DIR}/asr" 2>/dev/null \
      | tail -n +1)" || transcript=""
    # Some whisper CLIs write <audio>.txt instead of stdout; fall back.
    if [ -z "${transcript}" ] && [ -f "${OUT_DIR}/asr/$(basename "${audio}" .wav).txt" ]; then
      transcript="$(cat "${OUT_DIR}/asr/$(basename "${audio}" .wav).txt")"
    fi
    if [ -z "${transcript}" ]; then
      echo "  - ${engine}/${voice}: transcription failed (WER left blank)" >&2
      continue
    fi
    local score
    score="$(python3 - "${ref}" "${transcript}" <<'PYEOF'
import sys
ref, hyp = sys.argv[1].lower().split(), sys.argv[2].lower().split()
d = [[0] * (len(hyp) + 1) for _ in range(len(ref) + 1)]
for i in range(len(ref) + 1):
    d[i][0] = i
for j in range(len(hyp) + 1):
    d[0][j] = j
for i in range(1, len(ref) + 1):
    for j in range(1, len(hyp) + 1):
        cost = 0 if ref[i - 1] == hyp[j - 1] else 1
        d[i][j] = min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + cost)
print(f"{d[len(ref)][len(hyp)] / max(len(ref), 1):.3f}")
PYEOF
)" || score=""
    # Rewrite the row with the WER filled in.
    local tmp="${RESULTS}.tmp"
    awk -F '\t' -v e="${engine}" -v v="${voice}" -v a="${audio}" -v w="${score}" \
      'BEGIN{OFS="\t"} {if ($1==e && $4==a) {$6=w}; print}' "${RESULTS}" > "${tmp}" && mv "${tmp}" "${RESULTS}"
    echo "  - ${engine}/${voice}: WER ${score}" >&2
  done < "${RESULTS}"
}

# --- Main ----------------------------------------------------------------------
echo "Benchmarking ${VOICE_BASE_URL} into ${OUT_DIR}…" >&2

# Sanity: the service must be up and TTS registered.
if ! curl -sS -o /dev/null --max-time 5 "${VOICE_BASE_URL}/v1/audio/voices" \
  -H "Authorization: Bearer ${VOICE_TOKEN}"; then
  echo "error: cannot reach ${VOICE_BASE_URL}/v1/audio/voices — is the voice service up?" >&2
  exit 1
fi

run_engine piper ${PIPER_VOICES}
run_engine kokoro ${KOKORO_VOICES}

wer_pass

echo >&2
echo "=== Results (${RESULTS}) ===" >&2
column -t -s $'\t' "${RESULTS}" >&2 || cat "${RESULTS}" >&2
echo >&2
echo "Manual gate (docs/tts.md 'Benchmark gate'): listen to the EN + FR" >&2
echo "samples from BOTH engines (MOS 1-5) and record the sign-off before" >&2
echo "flipping [tts] engine away from piper." >&2