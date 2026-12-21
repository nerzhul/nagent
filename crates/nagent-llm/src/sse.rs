//! `llm::sse` — SSE frame parsing + tool-loop event builders.
//!
//! Everything here deals with the wire format of an SSE stream:
//!
//! - [`SseStream`] wraps the upstream byte stream with an idle timeout
//!   and yields parsed [`SseEvent`]s (one event per blank-line split).
//! - [`drain_upstream_round`] drives the loop, forwarding each event
//!   to the client byte-for-byte while accumulating `tool_calls`
//!   deltas internally.
//! - [`ToolCallAccumulator`] merges SSE deltas into [`PendingToolCall`]
//!   records keyed by the upstream `index` field.
//! - [`sse_tool_call_event`] / [`sse_tool_result_event`] /
//!   [`sse_error_event`] are the synthesised frames the tool loop
//!   emits in addition to the verbatim upstream bytes.

use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

#[derive(Default)]
pub struct ToolCallAccumulator {
    /// Buffered tool calls keyed by their `index` field in the SSE
    /// delta. Multiple `index` values are possible when the LLM emits
    /// parallel tool calls in one round (rare with the supported
    /// models but legal in the spec).
    by_index: std::collections::BTreeMap<u32, PendingToolCall>,
}

#[derive(Debug, Default, Clone)]
pub struct PendingToolCall {
    pub id: String,
    pub name: Option<String>,
    pub arguments: String,
}

impl ToolCallAccumulator {
    pub fn new() -> Self {
        Self {
            by_index: std::collections::BTreeMap::new(),
        }
    }
    pub fn apply_delta(&mut self, raw: &Value) {
        let Some(arr) = raw.as_array() else { return };
        for tc in arr {
            let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let entry = self.by_index.entry(idx).or_default();
            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                entry.id = id.to_string();
            }
            if let Some(func) = tc.get("function") {
                if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                    entry.name = Some(name.to_string());
                }
                if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                    entry.arguments.push_str(args);
                }
            }
        }
    }
    pub fn into_sorted(self) -> Vec<PendingToolCall> {
        self.by_index.into_values().collect()
    }
}

/// Comma-separated list of tool names for log lines.
///
/// Names may be missing when the model emits the `arguments` delta
/// before the `name` (the SSE spec permits either order); we surface
/// `<unknown>` in that case so the count stays honest and the log
/// line is unambiguous. Arguments / payloads are deliberately omitted
/// — operators only need to know *which* agents ran, not *what they
/// were called with*.
pub fn tool_call_names(tool_calls: &[PendingToolCall]) -> String {
    tool_calls
        .iter()
        .map(|tc| tc.name.as_deref().unwrap_or("<unknown>"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Drain a single upstream SSE round and return what we learned.
///
/// `tx` receives the verbatim upstream SSE bytes — anything that
/// arrives from the upstream (including its final `[DONE]` marker) is
/// pushed straight through to the client. We additionally accumulate
/// `tool_calls` deltas internally and report them in the returned
/// [`RoundOutcome`] so the caller can decide whether to start a new
/// round.
/// Non-standard delta fields carrying the thinking trace on
/// OpenAI-compatible gateways: vLLM / SGLang / DeepSeek-style servers
/// (Strata included) use `reasoning_content`, Ollama-native-style
/// ones use `thinking`. The standard OpenAI field stays `reasoning`.
const REASONING_ALIASES: &[&str] = &["reasoning_content", "thinking"];

/// Move dialect reasoning aliases onto the OpenAI `reasoning` field.
/// Returns the rewritten chunk when an alias was present (the standard
/// field wins when both exist; the alias is dropped either way), or
/// `None` when the chunk needs no rewrite — callers then forward the
/// raw bytes verbatim.
fn rewrite_reasoning_aliases(value: &Value) -> Option<Value> {
    let mut out = value.clone();
    let mut rewritten = false;
    let choices = out.get_mut("choices").and_then(Value::as_array_mut)?;
    for choice in choices {
        for slot in ["delta", "message"] {
            let Some(obj) = choice.get_mut(slot).and_then(Value::as_object_mut) else {
                continue;
            };
            for alias in REASONING_ALIASES {
                if let Some(moved) = obj.remove(*alias) {
                    if obj.get("reasoning").is_none() && moved.is_string() {
                        obj.insert("reasoning".into(), moved);
                    }
                    rewritten = true;
                }
            }
        }
    }
    rewritten.then_some(out)
}

pub async fn drain_upstream_round(
    upstream_bytes: impl Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    idle_timeout: Duration,
    tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
) -> Result<RoundOutcome, std::io::Error> {
    let mut acc = ToolCallAccumulator::new();
    let mut assistant_text = String::new();
    // Sum of `delta.reasoning` string lengths received this round.
    // Reasoning models (qwen3.5 with reasoning on, deepseek-r1,
    // o1/o3) stream a separate `reasoning` field before any visible
    // `content`; the total bytes streamed there lets the tool loop
    // tell "model is actively reasoning" apart from "model is
    // emitting visible text" without re-parsing every SSE frame.
    // Diagnostic only — never surfaced to the client.
    let mut reasoning_chars: usize = 0;
    let mut reasoning_text = String::new();
    // `finish_reason` of the round's last chunk. The OpenAI spec
    // emits it on the final SSE frame of the round ("stop",
    // "tool_calls", "length", or "content_filter"). Empty until the
    // final frame of a normal round. The tool loop uses this to
    // decide whether to dispatch agents (any tool call present)
    // or close the stream.
    let mut finish_reason: Option<String> = None;

    // Prompt/completion sizes reported by the upstream, when it reports
    // them at all. Three sources, in the order the wire exposes them:
    // the OpenAI `usage` object (present only when the request carried
    // `stream_options.include_usage`), and the flat `prompt_eval_count`
    // / `eval_count` fields that both Ollama and llama-server append to
    // their final stream chunk.
    let mut prompt_tokens: Option<u64> = None;
    let mut completion_tokens: Option<u64> = None;

    let mut sse = SseStream::new(idle_timeout, upstream_bytes);
    while let Some(event) = sse.next_event().await? {
        // The `[DONE]` sentinel is special: the client uses it to
        // close the response stream (`reader.cancel()` on the
        // browser). If we forward it here, the client cuts the
        // connection and any subsequent `event: tool_call` /
        // `event: tool_result` frames we emit on the same response
        // arrive after the cancel and are dropped — the tool bubble
        // never resolves. So we *swallow* `[DONE]` here; the
        // `run_tool_loop` outer function emits a single final
        // `[DONE]` after the last round has completed.
        if event.data.trim() == "[DONE]" {
            break;
        }
        // Forward the event (normalized when a dialect alias is
        // present, verbatim otherwise), then parse it for tool_calls.
        // We *only* add an `event:` line when the upstream named the
        // event; this preserves the original SSE framing (no
        // synthetic `event: message`) so existing clients that expect
        // raw `data:` lines keep working byte-for-byte. Reasoning
        // deltas (`delta.reasoning`) flow through this verbatim path
        // too, so the chat UI receives them in real time without us
        // having to re-parse the round on the server.
        let parsed: Value = match serde_json::from_str(&event.data) {
            Ok(v) => v,
            Err(e) => {
                // Never drop a deviant frame silently: forward it
                // verbatim so the browser still sees it, and log only
                // the error + byte length, never the content
                // (AGENTS.md §6). Empty frames are keepalives.
                if event.data.trim().is_empty() {
                    continue;
                }
                tracing::warn!(
                    error = %e,
                    bytes = event.data.len(),
                    "llm: unparseable upstream SSE frame forwarded verbatim"
                );
                let frame = match &event.name {
                    Some(name) => format!("event: {name}\ndata: {}\n\n", event.data),
                    None => format!("data: {}\n\n", event.data),
                };
                if tx.send(Ok(Bytes::from(frame))).await.is_err() {
                    break;
                }
                continue;
            }
        };
        // Dialect normalization: OpenAI-compatible gateways that are
        // not Ollama stream the thinking trace under non-standard
        // delta fields (`reasoning_content` on vLLM / SGLang /
        // DeepSeek-style servers — Strata included — `thinking` on
        // Ollama-native-style ones). Move them onto the OpenAI
        // `reasoning` field so the client, the round accumulation and
        // the persistence all see one shape; frames without an alias
        // are forwarded byte-for-byte as before.
        let mut acc_value = parsed;
        let data = match rewrite_reasoning_aliases(&acc_value) {
            Some(v) => {
                acc_value = v;
                serde_json::to_string(&acc_value).unwrap_or_else(|_| event.data.clone())
            }
            None => event.data.clone(),
        };
        let frame = match &event.name {
            Some(name) => format!("event: {name}\ndata: {d}\n\n", d = data),
            None => format!("data: {d}\n\n", d = data),
        };
        if tx.send(Ok(Bytes::from(frame))).await.is_err() {
            break;
        }
        let parsed = acc_value;
        if let Some(usage) = parsed.get("usage") {
            prompt_tokens = usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .or(prompt_tokens);
            completion_tokens = usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .or(completion_tokens);
        }
        prompt_tokens = parsed
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .or(prompt_tokens);
        completion_tokens = parsed
            .get("eval_count")
            .and_then(Value::as_u64)
            .or(completion_tokens);
        if let Some(choices) = parsed.get("choices").and_then(|c| c.as_array()) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                        assistant_text.push_str(text);
                    }
                    if let Some(reasoning) = delta.get("reasoning").and_then(|v| v.as_str()) {
                        reasoning_chars += reasoning.len();
                        reasoning_text.push_str(reasoning);
                    }
                    if let Some(tcs) = delta.get("tool_calls") {
                        acc.apply_delta(tcs);
                    }
                }
                // `finish_reason` lives on the choice (not the delta)
                // because it describes the round, not the token.
                if finish_reason.is_none()
                    && let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str())
                    && !fr.is_empty()
                {
                    finish_reason = Some(fr.to_string());
                }
            }
        }
    }

    Ok(RoundOutcome {
        assistant_text,
        reasoning_chars,
        reasoning_text,
        finish_reason,
        tool_calls: acc.into_sorted(),
        prompt_tokens,
        completion_tokens,
    })
}

pub struct RoundOutcome {
    pub assistant_text: String,
    /// Total bytes of `delta.reasoning` streamed this round. Lets the
    /// tool loop distinguish "model produced visible text and was
    /// truncated" from "model only thought and produced no visible
    /// text" — the latter triggers the auto-continue heuristic.
    /// Diagnostic only; never forwarded to the client.
    pub reasoning_chars: usize,
    /// Concatenated `delta.reasoning` text streamed this round. The
    /// tool loop accumulates it across the turn and persists it with
    /// the assistant message so a reload keeps the reasoning pill.
    pub reasoning_text: String,
    pub finish_reason: Option<String>,
    pub tool_calls: Vec<PendingToolCall>,
    /// Prompt size of the round in tokens, as reported by the upstream.
    /// `None` when the provider reports no usage at all (a server that
    /// ignores `stream_options.include_usage`, an error frame before
    /// the first chunk, …) — the tool loop then falls back to an
    /// estimate rather than pretending to know.
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

pub struct SseEvent {
    pub name: Option<String>,
    pub data: String,
}

/// Line-oriented SSE parser wrapped around a byte stream with an
/// idle-timeout. The upstream sends events as
/// `event: name\ndata: …\n\n` (or just `data: …\n\n`); we accumulate
/// until we see a blank line, then yield the event. We tolerate CRLF
/// and tolerate comments / unknown fields.
pub struct SseStream<S> {
    src: S,
    timeout: Duration,
    buf: String,
}

impl<S> SseStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    pub fn new(timeout: Duration, src: S) -> Self {
        Self {
            src,
            timeout,
            buf: String::new(),
        }
    }

    pub async fn next_event(&mut self) -> Result<Option<SseEvent>, std::io::Error> {
        loop {
            if let Some((frame_end, sep_end)) = find_frame_boundary(&self.buf) {
                let raw = self.buf[..frame_end].to_string();
                self.buf.drain(..sep_end);
                return Ok(Some(parse_sse_frame(&raw)));
            }
            let chunk = match tokio::time::timeout(self.timeout, self.src.next()).await {
                Ok(Some(Ok(b))) => b,
                Ok(Some(Err(e))) => {
                    return Err(std::io::Error::other(e.to_string()));
                }
                Ok(None) => {
                    if self.buf.trim().is_empty() {
                        return Ok(None);
                    }
                    let raw = std::mem::take(&mut self.buf);
                    return Ok(Some(parse_sse_frame(&raw)));
                }
                Err(_elapsed) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "upstream idle timeout",
                    ));
                }
            };
            self.buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
}

/// Find the end of the first complete frame in `buf`: a blank line,
/// where a line terminator is `\n` or `\r\n`. Returns
/// `(frame_end, sep_end)` — the frame is `buf[..frame_end]` and the
/// separator spans `buf[frame_end..sep_end]`. The strict
/// `find("\n\n")` missed `\r\n\r\n` separators, which glued two
/// frames together and got both dropped.
fn find_frame_boundary(buf: &str) -> Option<(usize, usize)> {
    let b = buf.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'\n' {
            continue;
        }
        let mut j = i + 1;
        if j < b.len() && b[j] == b'\r' {
            j += 1;
        }
        if j < b.len() && b[j] == b'\n' {
            let frame_end = if i > 0 && b[i - 1] == b'\r' { i - 1 } else { i };
            return Some((frame_end, j + 1));
        }
    }
    None
}

fn parse_sse_frame(raw: &str) -> SseEvent {
    let mut name: Option<String> = None;
    let mut data_lines: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        // Tolerate a leading BOM (stream start) and whitespace before
        // the field prefix: an unrecognised line used to empty the
        // frame, which the drain then dropped silently.
        let line = line.trim_start_matches('\u{FEFF}').trim_start();
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        }
        // All other fields (id:, retry:, …) are intentionally
        // ignored — we forward what we know to the browser verbatim
        // and the LLM proxy doesn't depend on them.
    }
    SseEvent {
        name,
        data: data_lines.join("\n"),
    }
}

pub fn sse_tool_call_event(id: &str, name: &str, arguments: &str, round: u32) -> String {
    // `arguments` may be partial JSON if the model split the call
    // across SSE chunks — we forward what we have at the moment we
    // decide to dispatch. The browser is the only consumer of this
    // event for the live bubble; the LLM gets the full arguments
    // through the next round's request body. `round` is the 1-based
    // round number — the same numbering the `round` frames carry
    // (chat turn timeline UI, phase 5).
    let args_value: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
    let payload = json!({
        "id": id,
        "name": name,
        "args": args_value,
        "arguments_raw": arguments,
        "round": round,
    });
    format!("event: tool_call\ndata: {payload}\n\n")
}

/// Round boundary frame (chat turn timeline UI, phase 5): the
/// server's authoritative per-round text, emitted at each round
/// boundary in addition to the streamed deltas. `kind` is `text` or
/// `reasoning`; `index` is the 1-based round number — the same
/// numbering the `tool_call` frames carry in their `round` field.
///
/// The live bubble commits its text blocks from these frames, so the
/// strings it renders and the persisted `chat_message_blocks` rows
/// carry the same text by construction (the client/server split that
/// produced `c7717a3` cannot drift again). Old clients ignore unknown
/// event names.
///
/// `duration_ms` is the wall-clock time the round took — from the
/// outgoing request leaving the proxy to the round boundary — the
/// latency meter the chat UI renders next to the context pill
/// (plan P2-1 X9).
pub fn sse_round_event(index: u32, kind: &str, text: &str, duration_ms: u64) -> String {
    let payload = json!({
        "index": index,
        "kind": kind,
        "text": text,
        "duration_ms": duration_ms,
    });
    format!("event: round\ndata: {payload}\n\n")
}

/// `duration_ms` is the wall-clock time spent inside `Agent::invoke`, or
/// `None` when no dispatch happened (refused, denied, blocked, unknown
/// tool). The UI renders it next to the tool name.
pub fn sse_tool_result_event(
    id: &str,
    name: &str,
    ok: bool,
    payload: &str,
    duration_ms: Option<u64>,
) -> String {
    let summary = if ok {
        // Pull a short "summary" out of the JSON payload when
        // possible so the bubble can show something more useful than
        // the full text. Best-effort — falls back to the raw string
        // for non-JSON payloads.
        serde_json::from_str::<Value>(payload)
            .ok()
            .and_then(|v| v.get("summary").and_then(|s| s.as_str().map(String::from)))
            .unwrap_or_else(|| payload.chars().take(80).collect::<String>())
    } else {
        payload.chars().take(160).collect::<String>()
    };
    let payload_json = json!({
        "id": id,
        "name": name,
        "ok": ok,
        "summary": summary,
        "content": payload,
        "duration_ms": duration_ms,
    });
    format!("event: tool_result\ndata: {payload_json}\n\n")
}

/// Enriched `tool_result` SSE frame for an `Agent::requires_confirmation`
/// outcome. Carries `needs_approval: true`, the pre-formatted `prompt`
/// object the chat UI renders in the inline approval card, and the
/// `tool_call_id` so the client can build the `[APPROVE:...]`
/// sentinel. `payload` is the agent's own reason text — fed to the LLM
/// verbatim so the model still sees the request if the user types a
/// plain-text "yes" in the chat.
pub fn sse_tool_result_needs_approval(
    id: &str,
    name: &str,
    payload: &str,
    prompt: serde_json::Value,
) -> String {
    let payload_json = json!({
        "id": id,
        "name": name,
        "ok": false,
        "needs_approval": true,
        "tool_call_id": id,
        "prompt": prompt,
        "summary": payload.chars().take(160).collect::<String>(),
        "content": payload,
    });
    format!("event: tool_result\ndata: {payload_json}\n\n")
}

/// Per-round context-usage frame. Emitted after every drained round so
/// the chat header can render `ctx 12.4k / 32k · 38%`.
///
/// `pct` is absent when the window is unknown (the UI then shows tokens
/// only), and `estimated` marks a value derived from `chars / 4` because
/// the upstream reported no usage of its own. `suggest_compact` is set
/// when `pct` reaches `warn_pct` so the UI can offer a one-click
/// compaction (plan: context-optimization, `[llm].context_warn_pct`).
pub fn sse_context_usage_event(
    prompt_tokens: u64,
    completion_tokens: Option<u64>,
    window: Option<u64>,
    estimated: bool,
    warn_pct: u32,
) -> String {
    let pct = window
        .filter(|w| *w > 0)
        .map(|w| ((prompt_tokens as f64 / w as f64) * 100.0).round() as u64);
    let suggest_compact = pct.is_some_and(|p| p >= warn_pct as u64);
    let payload = json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "window": window,
        "pct": pct,
        "estimated": estimated,
        "suggest_compact": suggest_compact,
    });
    format!("event: context_usage\ndata: {payload}\n\n")
}

/// Announce that older history was replaced by a summary.
pub fn sse_context_compacted_event(
    before_units: usize,
    after_units: usize,
    prompt_tokens: Option<u64>,
    window: Option<u64>,
    summarized: bool,
) -> String {
    let payload = json!({
        "before_units": before_units,
        "after_units": after_units,
        "prompt_tokens": prompt_tokens,
        "window": window,
        // `false` = the pre-send budget gate dropped the older units
        // without summarizing them (the model keeps only the newest
        // units + the todo block); `true` = the compaction funnels
        // replaced them with a summary. The chat notice words the two
        // differently so the UI never claims a summary that was not
        // made.
        "summarized": summarized,
    });
    format!("event: context_compacted\ndata: {payload}\n\n")
}

/// Typed `error` frame for "the prompt does not fit". `error.type` lets
/// the chat UI render hints instead of the raw upstream text.
pub fn sse_context_exceeded_event(detail: &str, hints: &[&str]) -> String {
    let payload = json!({
        "error": "context_length_exceeded",
        "type": "context_length_exceeded",
        "detail": detail,
        "hints": hints,
    });
    format!("event: error\ndata: {payload}\n\n")
}

pub fn sse_error_event(reason: &str, detail: &str) -> String {
    let payload = json!({
        "error": reason,
        "detail": detail,
    });
    format!("event: error\ndata: {payload}\n\n")
}

/// `round_paused` SSE frame. Emitted exactly
/// once at the end of a paused round, right after the
/// `tool_result` frame carrying `needs_approval: true`. The
/// client uses it to:
/// - dim the most recent user bubble and render a small
///   "⏸ Waiting for approval" pill,
/// - disable the chat input until the user sends a decision
///   message (re-enabled on the next user-message send).
///
/// Carries `id` (the gated `tool_call_id`), `name` (the tool
/// that asked), and the agent's `reason` text so the UI can
/// quote it on the pill without re-fetching.
pub fn sse_round_paused(id: &str, name: &str, reason: &str) -> String {
    let payload = json!({
        "id": id,
        "name": name,
        "reason": reason,
    });
    format!("event: round_paused\ndata: {payload}\n\n")
}

/// `message_saved` SSE frame: emitted
/// once the server has persisted the final assistant message of the
/// turn, right before `[DONE]`. Carries the server-side `message_id`
/// so the client knows the turn is durable even if it disconnects
/// from here on.
pub fn sse_message_saved_event(message_id: &str) -> String {
    let payload = json!({ "message_id": message_id });
    format!("event: message_saved\ndata: {payload}\n\n")
}

pub type UpstreamByteStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

pub fn tool_call_names_pub(tool_calls: &[PendingToolCall]) -> String {
    tool_call_names(tool_calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc(name: Option<&str>) -> PendingToolCall {
        PendingToolCall {
            id: "call_x".into(),
            name: name.map(str::to_owned),
            arguments: "{}".into(),
        }
    }

    #[tokio::test]
    async fn drain_upstream_round_accumulates_reasoning_text() {
        let frames = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"Hmm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"…\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let raw: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![Ok(bytes::Bytes::from(frames))];
        let stream = futures_util::stream::iter(raw.into_iter());
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let outcome = drain_upstream_round(stream, std::time::Duration::from_secs(5), &tx)
            .await
            .unwrap();
        assert_eq!(outcome.reasoning_text, "Hmm…");
        assert_eq!(outcome.assistant_text, "ok");
    }

    #[tokio::test]
    async fn drain_keeps_the_head_when_frames_arrive_one_chunk_each() {
        // Regression net for the truncated-bubble reports: every
        // frame must survive even when the transport hands the stream
        // over one SSE frame per chunk (the first chunk ends exactly
        // on a frame boundary), and the very first content token must
        // never be dropped.
        let chunks = vec![
            Ok(bytes::Bytes::from(
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
            )),
            Ok(bytes::Bytes::from(
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"J'ai\"},\"finish_reason\":null}]}\n\n",
            )),
            Ok(bytes::Bytes::from(
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" utilisé l'outil\"},\"finish_reason\":null}]}\n\n",
            )),
            Ok(bytes::Bytes::from(
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            )),
            Ok(bytes::Bytes::from("data: [DONE]\n\n")),
        ];
        let stream = futures_util::stream::iter(chunks.into_iter());
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let outcome = drain_upstream_round(stream, std::time::Duration::from_secs(5), &tx)
            .await
            .unwrap();
        assert_eq!(outcome.assistant_text, "J'ai utilisé l'outil");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn drain_keeps_the_head_when_the_first_chunk_ends_mid_frame() {
        // The first TCP chunk can end anywhere (mid-JSON): the
        // accumulator must buffer across the boundary without
        // dropping the partial first frame.
        let chunks = vec![
            Ok(bytes::Bytes::from(
                "data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"conten",
            )),
            Ok(bytes::Bytes::from(
                "t\":\"J'ai\"},\"finish_reason\":null}]}

data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" used\"},\"finish_reason\":\"stop\"}]}

data: [DONE]

",
            )),
        ];
        let stream = futures_util::stream::iter(chunks.into_iter());
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let outcome = drain_upstream_round(stream, std::time::Duration::from_secs(5), &tx)
            .await
            .unwrap();
        assert_eq!(outcome.assistant_text, "J'ai used");
    }

    async fn drain_collect(chunks: Vec<&'static str>) -> (RoundOutcome, String) {
        let raw: Vec<Result<bytes::Bytes, reqwest::Error>> = chunks
            .into_iter()
            .map(|c| Ok(bytes::Bytes::from(c)))
            .collect();
        let stream = futures_util::stream::iter(raw);
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let outcome = drain_upstream_round(stream, std::time::Duration::from_secs(5), &tx)
            .await
            .unwrap();
        drop(tx);
        let mut forwarded = String::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            forwarded.push_str(&String::from_utf8_lossy(&chunk));
        }
        (outcome, forwarded)
    }

    #[tokio::test]
    async fn drain_keeps_the_head_when_the_stream_starts_with_a_bom() {
        let (outcome, forwarded) = drain_collect(vec![
            "\u{FEFF}data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Je \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"corrige le code\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ])
        .await;
        assert_eq!(outcome.assistant_text, "Je corrige le code");
        assert!(forwarded.contains("Je "), "got {forwarded}");
    }

    #[tokio::test]
    async fn drain_keeps_the_head_when_the_data_prefix_is_indented() {
        let (outcome, _) = drain_collect(vec![
            "  data: {\"choices\":[{\"delta\":{\"content\":\"Je \"}}]}\n\n",
            "\tdata: {\"choices\":[{\"delta\":{\"content\":\"corrige\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ])
        .await;
        assert_eq!(outcome.assistant_text, "Je corrige");
    }

    #[tokio::test]
    async fn drain_splits_frames_on_crlf_separators() {
        // Several frames in one chunk, all terminated by \r\n\r\n:
        // the strict "\n\n" search glued them into one unparseable
        // frame and dropped every head.
        let (outcome, _) = drain_collect(vec![concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Je \"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"corrige\"},\"finish_reason\":\"stop\"}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        )])
        .await;
        assert_eq!(outcome.assistant_text, "Je corrige");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn drain_forwards_unparseable_frames_verbatim_and_keeps_going() {
        let (outcome, forwarded) = drain_collect(vec![concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Je \"}}]}\n\n",
            ": keepalive\n\n",
            "data: {not json}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"corrige\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        )])
        .await;
        assert_eq!(outcome.assistant_text, "Je corrige");
        assert!(
            forwarded.contains("{not json}"),
            "deviant frame must be forwarded verbatim: {forwarded}"
        );
        assert!(
            !forwarded.contains("keepalive"),
            "empty keepalive frames stay dropped: {forwarded}"
        );
    }

    #[test]
    fn frame_boundary_tolerates_crlf_and_mixed_terminators() {
        assert_eq!(find_frame_boundary("data: x\n\nrest"), Some((7, 9)));
        assert_eq!(find_frame_boundary("data: x\r\n\r\nrest"), Some((7, 11)));
        assert_eq!(find_frame_boundary("data: x\n\r\nrest"), Some((7, 10)));
        assert_eq!(find_frame_boundary("data: x\r\n\nrest"), Some((7, 10)));
        assert_eq!(find_frame_boundary("data: x\n"), None);
        assert_eq!(find_frame_boundary("data: x\r\n"), None);
        assert_eq!(find_frame_boundary(""), None);
    }

    #[test]
    fn parse_frame_tolerates_bom_and_leading_whitespace() {
        assert_eq!(parse_sse_frame("\u{FEFF}data: x").data, "x");
        assert_eq!(parse_sse_frame("  data: x").data, "x");
        assert_eq!(parse_sse_frame("\tdata: x").data, "x");
        assert_eq!(parse_sse_frame("data: x").data, "x");
    }

    #[tokio::test]
    async fn drain_upstream_round_normalizes_dialect_reasoning_aliases() {
        // Strata / vLLM-style `reasoning_content` and Ollama-style
        // `thinking` must reach the client and the accumulation as the
        // OpenAI `reasoning` field.
        let frames = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Hmm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"thinking\":\"…\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let raw: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![Ok(bytes::Bytes::from(frames))];
        let stream = futures_util::stream::iter(raw.into_iter());
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let outcome = drain_upstream_round(stream, std::time::Duration::from_secs(5), &tx)
            .await
            .unwrap();
        drop(tx);
        let mut forwarded = String::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            forwarded.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert_eq!(outcome.reasoning_text, "Hmm…");
        assert_eq!(outcome.assistant_text, "ok");
        assert!(
            forwarded.contains("\"reasoning\":\"Hmm\""),
            "alias must be rewritten to the OpenAI field: {forwarded}"
        );
        assert!(
            forwarded.contains("\"reasoning\":\"…\""),
            "thinking alias must be rewritten too: {forwarded}"
        );
        assert!(
            !forwarded.contains("reasoning_content") && !forwarded.contains("\"thinking\""),
            "aliases must not leak to the client: {forwarded}"
        );
    }

    #[test]
    fn rewrite_reasoning_aliases_leaves_standard_chunks_alone() {
        let plain = json!({"choices":[{"delta":{"content":"hi"}}]});
        assert!(rewrite_reasoning_aliases(&plain).is_none());
        let standard = json!({"choices":[{"delta":{"reasoning":"r","content":"hi"}}]});
        assert!(rewrite_reasoning_aliases(&standard).is_none());
    }

    #[test]
    fn rewrite_reasoning_aliases_prefers_the_standard_field() {
        let both = json!({
            "choices":[{"delta":{"reasoning":"std","reasoning_content":"dialect"}}]
        });
        let out = rewrite_reasoning_aliases(&both).expect("rewritten");
        assert_eq!(out["choices"][0]["delta"]["reasoning"], "std");
        assert!(
            out["choices"][0]["delta"]
                .get("reasoning_content")
                .is_none()
        );
    }

    #[test]
    fn rewrite_reasoning_aliases_handles_message_slots_and_non_strings() {
        let msg = json!({"choices":[{"message":{"thinking":"t"}}]});
        let out = rewrite_reasoning_aliases(&msg).expect("rewritten");
        assert_eq!(out["choices"][0]["message"]["reasoning"], "t");
        let non_str = json!({"choices":[{"delta":{"thinking":{"nested":true}}}]});
        let out = rewrite_reasoning_aliases(&non_str).expect("rewritten");
        assert!(out["choices"][0]["delta"].get("reasoning").is_none());
        assert!(out["choices"][0]["delta"].get("thinking").is_none());
    }

    #[test]
    fn tool_result_event_carries_dispatch_duration_for_the_ui() {
        let frame = sse_tool_result_event("call_1", "local_exec", true, "{}", Some(1234));
        let payload: Value = serde_json::from_str(
            frame
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .expect("data line"),
        )
        .expect("valid json payload");
        assert_eq!(payload["duration_ms"], 1234);

        let no_dispatch = sse_tool_result_event("call_2", "<denied>", false, "{}", None);
        let payload: Value = serde_json::from_str(
            no_dispatch
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .expect("data line"),
        )
        .expect("valid json payload");
        assert!(
            payload["duration_ms"].is_null(),
            "a refused call ran nothing and must not claim a duration"
        );
    }

    #[test]
    fn round_frame_serializes_index_kind_text() {
        let frame = sse_round_event(2, "text", "Voici la réponse.", 1234);
        assert!(frame.starts_with("event: round\n"), "{frame}");
        let data = frame.strip_prefix("event: round\n").unwrap();
        let data = data.strip_prefix("data: ").unwrap().trim();
        let v: Value = serde_json::from_str(data).unwrap();
        assert_eq!(v["index"], 2);
        assert_eq!(v["kind"], "text");
        assert_eq!(v["text"], "Voici la réponse.");
        assert_eq!(v["duration_ms"], 1234);
    }

    #[test]
    fn round_frame_escapes_the_text_payload() {
        let frame = sse_round_event(1, "reasoning", "ligne\navec saut", 0);
        let data = frame.split("data: ").nth(1).unwrap().trim();
        let v: Value = serde_json::from_str(data).unwrap();
        assert_eq!(v["kind"], "reasoning");
        assert_eq!(v["text"], "ligne\navec saut");
    }

    #[test]
    fn tool_call_frame_carries_the_round_field() {
        let frame = sse_tool_call_event("call_1", "web_fetch", "{}", 3);
        assert!(frame.starts_with("event: tool_call\n"), "{frame}");
        let data = frame.split("data: ").nth(1).unwrap().trim();
        let v: Value = serde_json::from_str(data).unwrap();
        assert_eq!(v["id"], "call_1");
        assert_eq!(v["round"], 3);
        assert!(v.get("index").is_none(), "the old `index` field is gone");
    }

    #[test]
    fn tool_call_names_joins_known_names() {
        let calls = vec![tc(Some("web_fetch")), tc(Some("web_search"))];
        assert_eq!(tool_call_names(&calls), "web_fetch, web_search");
    }

    #[test]
    fn tool_call_names_marks_missing_name_as_unknown() {
        let calls = vec![tc(Some("web_fetch")), tc(None), tc(Some("weather"))];
        assert_eq!(tool_call_names(&calls), "web_fetch, <unknown>, weather");
    }

    #[test]
    fn tool_call_names_handles_empty_input() {
        assert_eq!(tool_call_names(&[]), "");
    }

    /// Recorded Mistral API stream (`chat.completion.chunk` objects):
    /// a content chunk, an indexed `tool_calls` delta split across
    /// three chunks (name, then two `arguments` fragments), a
    /// `finish_reason: "tool_calls"` chunk, then a final content +
    /// `usage` chunk with `finish_reason: "stop"`, and `[DONE]`.
    /// Mistral uses the same OpenAI-shaped SSE framing as Ollama, so
    /// this must round-trip through `drain_upstream_round` into one
    /// complete tool call — a future Mistral wire drift should fail
    /// here, not in production.
    fn mistral_sse_stream(frames: &[&str]) -> Vec<Result<Bytes, reqwest::Error>> {
        let mut all = String::new();
        for f in frames {
            all.push_str("data: ");
            all.push_str(f);
            all.push_str("\n\n");
        }
        all.push_str("data: [DONE]\n\n");
        // Split into two uneven byte chunks so the parser also
        // exercises partial-frame buffering.
        let mid = all.len() / 2;
        vec![
            Ok(Bytes::from(all[..mid].to_string())),
            Ok(Bytes::from(all[mid..].to_string())),
        ]
    }

    #[tokio::test]
    async fn mistral_recorded_stream_round_trips_through_accumulator() {
        let chunks = mistral_sse_stream(&[
            r#"{"id":"cmpl-m1","object":"chat.completion.chunk","created":1763000000,"model":"mistral-small-latest","choices":[{"index":0,"delta":{"role":"assistant","content":"Let me check. "},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_abc123","type":"function","function":{"name":"get_datetime","arguments":""}}]},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"timezone\":"}}]},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Europe/Paris\"}"}}]},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        ]);
        let stream = futures_util::stream::iter(chunks);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let outcome = drain_upstream_round(stream, Duration::from_secs(5), &tx)
            .await
            .expect("drain must succeed");

        let mut forwarded = String::new();
        while let Ok(Ok(b)) = rx.try_recv() {
            forwarded.push_str(&String::from_utf8_lossy(&b));
        }
        assert!(forwarded.contains("chat.completion.chunk"));
        assert!(
            !forwarded.contains("[DONE]"),
            "upstream [DONE] must be swallowed by the forwarder"
        );

        assert_eq!(outcome.tool_calls.len(), 1, "one complete tool call");
        let tc = &outcome.tool_calls[0];
        assert_eq!(tc.id, "call_abc123");
        assert_eq!(tc.name.as_deref(), Some("get_datetime"));
        assert_eq!(tc.arguments, r#"{"timezone":"Europe/Paris"}"#);
        assert_eq!(outcome.assistant_text, "Let me check. ");
        assert_eq!(outcome.finish_reason.as_deref(), Some("tool_calls"));
    }

    /// Second half of a recorded Mistral round trip: the final round
    /// carries content chunks, a trailing `usage` object on the
    /// `finish_reason: "stop"` chunk, and `[DONE]`.
    #[tokio::test]
    async fn mistral_final_round_with_usage_chunk_is_clean_stop() {
        let chunks = mistral_sse_stream(&[
            r#"{"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"role":"assistant","content":"It is "},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"content":"10:00 in Paris."},"finish_reason":null}]}"#,
            r#"{"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}}"#,
        ]);
        let stream = futures_util::stream::iter(chunks);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let outcome = drain_upstream_round(stream, Duration::from_secs(5), &tx)
            .await
            .expect("drain must succeed");
        assert!(outcome.tool_calls.is_empty());
        assert_eq!(outcome.assistant_text, "It is 10:00 in Paris.");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    }
}
