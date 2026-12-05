//! `llm::debug_log` — optional JSONL trace of the tool loop (plan
//! 1796156438437).
//!
//! When `[llm].tool_debug_log_path` (or `LLM_TOOL_DEBUG_LOG_PATH`) is
//! set, the proxy appends one JSON event per line to that file for
//! every tool-loop event: request start, per-round `tools=[]`,
//! upstream round outcomes, tool dispatches and results,
//! `search_tools` queries and hits, `unknown agent` suggestions and
//! guard trips. The file is what gets handed over when a routing
//! problem needs analysis — see `docs/architecture/tool-loading.md`
//! §10 for the event catalogue.
//!
//! Security posture (AGENTS.md §6 alignment):
//!
//! - Every object key whose lowercased name contains one of
//!   [`REDACT_KEY_HINTS`] (`token`, `password`, `secret`, …) is
//!   replaced with `<redacted>` **recursively**, so a tool payload
//!   that echoes its arguments can never leak a credential into the
//!   file.
//! - Every string leaf is truncated to `max_field_bytes` on a char
//!   boundary.
//! - The file may still contain user message content (redacted only
//!   for credential keys) — it is sensitive, local-only, created with
//!   mode `0600` on unix, and must not be shipped to log aggregators.
//! - Writes are best-effort: a failing disk must never break a chat
//!   turn, so write errors degrade to a `tracing::warn!`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

/// Marker written in place of any sensitive field value.
pub const REDACTED: &str = "<redacted>";

/// Lowercased substrings that mark an object key as sensitive.
/// Substring match (not equality) so `access_token`, `refreshToken`,
/// `client_secret`, `x_api_key`, … are all covered by the shorter
/// hints. `token` already covers `access_token` / `refresh_token` /
/// `id_token`; the longer hints stay for readability and for keys
/// like `bearer_token_header`.
const REDACT_KEY_HINTS: &[&str] = &[
    "password",
    "passwd",
    "token",
    "secret",
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "credential",
];

/// `true` when an object key looks like it carries a credential.
fn key_is_sensitive(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    REDACT_KEY_HINTS.iter().any(|hint| k.contains(hint))
}

/// Recursively replace every sensitive-keyed value with
/// [`REDACTED`]. Arrays and nested objects recurse; non-string leaves
/// pass through untouched.
pub fn redact_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, val)| {
                    if key_is_sensitive(k) {
                        (k.clone(), Value::String(REDACTED.to_string()))
                    } else {
                        (k.clone(), redact_value(val))
                    }
                })
                .collect(),
        ),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        other => other.clone(),
    }
}

/// Truncate a string to at most `max` bytes on a char boundary,
/// appending a visible marker so truncation is obvious when reading
/// the log. `max == 0` is treated as 1 so the marker still fits.
fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let max = max.max(1);
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str("…[truncated]");
    out
}

/// Redact + truncate a whole JSON value: the transformation applied
/// to every caller-supplied extra field before it enters the log.
/// Objects and arrays recurse so nested payloads are truncated too.
fn sanitize(v: &Value, max_field_bytes: usize) -> Value {
    match redact_value(v) {
        Value::String(s) => Value::String(truncate_str(&s, max_field_bytes)),
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|x| sanitize(x, max_field_bytes)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, x)| (k.clone(), sanitize(x, max_field_bytes)))
                .collect(),
        ),
        other => other,
    }
}

/// Append-only JSONL writer behind a mutex. The tool loop is a single
/// task per request but several requests can log concurrently, so the
/// file handle is shared through `Arc<ToolDebugLog>` and each
/// `event()` call is one locked write of one full line.
pub struct ToolDebugLog {
    file: Mutex<File>,
    max_field_bytes: usize,
}

impl std::fmt::Debug for ToolDebugLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolDebugLog")
            .field("file", &"<File>")
            .field("max_field_bytes", &self.max_field_bytes)
            .finish()
    }
}

impl ToolDebugLog {
    /// Open (or create) `path` in append mode, creating parent
    /// directories as needed. On unix the file is created with mode
    /// `0600`; an already-existing file keeps its mode, so operators
    /// should not pre-create it world-readable. `max_field_bytes` is
    /// the per-string truncation cap (already clamped by the config
    /// layer).
    pub fn new(path: &Path, max_field_bytes: u32) -> std::io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(path)?
        };
        #[cfg(not(unix))]
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file: Mutex::new(file),
            max_field_bytes: max_field_bytes as usize,
        })
    }

    /// Append one event. `extra` is merged into the envelope after
    /// redaction + truncation. Never fails the caller: a poisoned
    /// mutex or a broken disk degrades to a `tracing::warn!`.
    pub fn event(
        &self,
        session_id: Option<uuid::Uuid>,
        user_id: uuid::Uuid,
        round: Option<u32>,
        event: &str,
        extra: Value,
    ) {
        let mut line = json!({
            "ts": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "event": event,
            "session_id": session_id.map(|u| u.to_string()),
            "user_id": user_id.to_string(),
            "round": round,
        });
        if let (Some(line_obj), Some(extra_obj)) = (line.as_object_mut(), extra.as_object()) {
            for (k, v) in extra_obj {
                line_obj.insert(k.clone(), sanitize(v, self.max_field_bytes));
            }
        }
        let mut serialized = serde_json::to_string(&line)
            .unwrap_or_else(|_| "{\"event\":\"serialize_error\"}".into());
        serialized.push('\n');
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = file.write_all(serialized.as_bytes()) {
            tracing::warn!(error = %e, "tool debug log: append failed");
        }
    }
}

/// Extract the tool names of a `tools=[]` array (or any JSON value
/// shaped like one) for the `round_begin` event — names only, the
/// schemas stay out of the log to keep lines small.
pub fn tool_names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.pointer("/function/name")
                        .or_else(|| t.get("name"))
                        .and_then(|n| n.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Build a JSON object from an iterator of key/value pairs (small
/// helper so call sites stay one-liners).
pub fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Map<_, _>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_covers_nested_objects_arrays_and_key_variants() {
        let v = json!({
            "password": "hunter2",
            "nested": { "access_token": "abc", "ok": "fine" },
            "list": [ { "Client_Secret": "xyz" }, 42, null ],
            "authorization": "Bearer abc",
            "note": "the api_key is rotated quarterly"
        });
        let r = redact_value(&v);
        assert_eq!(r["password"], REDACTED);
        assert_eq!(r["nested"]["access_token"], REDACTED);
        assert_eq!(r["nested"]["ok"], "fine");
        assert_eq!(r["list"][0]["Client_Secret"], REDACTED);
        assert_eq!(r["list"][1], 42);
        assert_eq!(r["list"][2], Value::Null);
        assert_eq!(r["authorization"], REDACTED);
        // "note" is a *value* mentioning api_key — only keys are
        // redacted, the text itself stays (it contains no secret).
        assert_eq!(r["note"], "the api_key is rotated quarterly");
    }

    #[test]
    fn truncate_respects_char_boundaries_and_marks() {
        let s = "aé💯".repeat(1000);
        let t = truncate_str(&s, 10);
        assert!(t.ends_with("…[truncated]"));
        assert!(t.len() < s.len());
        // The cut must not split a multi-byte char: the prefix is
        // valid UTF-8 by construction, and shorter than the cap +
        // marker.
        assert!(t.len() <= 10 + "…[truncated]".len());
        // Short strings pass through untouched.
        assert_eq!(truncate_str("hello", 4096), "hello");
    }

    #[test]
    fn event_writes_one_valid_jsonl_line_with_envelope() {
        let dir =
            std::env::temp_dir().join(format!("nagent-debug-log-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("sub/dir/debug.jsonl");
        let log = ToolDebugLog::new(&path, 64).expect("open");
        let sid = uuid::Uuid::new_v4();
        let uid = uuid::Uuid::new_v4();
        log.event(
            Some(sid),
            uid,
            Some(2),
            "tool_result",
            obj(vec![
                ("name", json!("mcp_shortcut_create_story")),
                ("ok", json!(true)),
                (
                    "payload",
                    json!({ "access_token": "leak-me", "body": "x".repeat(500) }),
                ),
            ]),
        );
        drop(log);
        let content = std::fs::read_to_string(&path).expect("read log");
        let line: Value = serde_json::from_str(content.trim()).expect("valid JSON line");
        assert_eq!(line["event"], "tool_result");
        assert_eq!(line["session_id"], sid.to_string());
        assert_eq!(line["user_id"], uid.to_string());
        assert_eq!(line["round"], 2);
        assert!(line["ts"].as_str().unwrap().ends_with('Z'));
        // Redaction + truncation applied to the extra payload.
        assert_eq!(line["payload"]["access_token"], REDACTED);
        assert!(
            line["payload"]["body"]
                .as_str()
                .unwrap()
                .ends_with("…[truncated]")
        );
        // Unix mode 0600 on the created file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_names_reads_function_style_and_plain_shapes() {
        let tools = json!([
            { "type": "function", "function": { "name": "search_tools" } },
            { "name": "mcp_shortcut_create_story" },
            { "type": "function" }
        ]);
        assert_eq!(
            tool_names(&tools),
            vec![
                "search_tools".to_string(),
                "mcp_shortcut_create_story".to_string()
            ]
        );
        assert!(tool_names(&json!({ "not": "an array" })).is_empty());
    }
}
