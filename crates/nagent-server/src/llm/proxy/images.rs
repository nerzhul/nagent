//! X14 — multimodal image markers in chat messages.
//!
//! The chat composer uploads an image through `POST /v1/documents`
//! and inserts an `[image:<uuid>]` marker into the message text.
//! This stage resolves every marker against the session's document
//! store and rewrites the message content into the OpenAI-style
//! multimodal array:
//!
//! ```json
//! [{"type": "text", "text": "…"},
//!  {"type": "image_url", "image_url": {"url": "data:image/png;base64,…"}}]
//! ```
//!
//! OpenAI-compatible providers forward the array verbatim; the
//! Anthropic wire conversion (`nagent_llm::anthropic::to_anthropic_body`)
//! already maps `image_url` data URLs onto `source.base64` image
//! blocks, so no per-provider work is needed here.
//!
//! ## Placement in the proxy pipeline
//!
//! The stage runs AFTER the server-side conversation rebuild
//! (`persistence::rebuild_conversation_in_body`) — the rebuild
//! replaces the conversation tail with the store replay, so an
//! earlier injection would be overwritten. The persisted history
//! keeps the raw marker text (small, stable); only the wire body
//! carries the base64 payload, and the data URL is never written to
//! any store.
//!
//! ## Fail-open contract (same as `mentions`)
//!
//! A marker that does not resolve — unknown / expired / foreign
//! document id, non-image MIME, unreadable bytes, disabled
//! documents subsystem, unauthenticated caller, or a missing chat
//! session — stays visible as plain text and the turn proceeds. A
//! bad marker never fails the turn.
//!
//! Images re-resolve on every turn: the marker lives in the
//! persisted history, so a later question about an earlier upload
//! still shows the model the image (until the document TTL purge
//! removes the bytes — after that the marker degrades to text).

use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::documents::storage::safe_disk_read;

/// Marker prefix the composer inserts: `[image:<uuid>]`.
const MARKER_PREFIX: &str = "[image:";

/// Hard cap on image parts per message. The upload quota
/// (`[documents].max_docs_per_session`) and the per-image cap
/// (`max_image_bytes`) bound the stored bytes; this bounds the
/// per-request wire expansion so one marker-dense message cannot
/// balloon a single turn's context.
const MAX_IMAGE_PARTS_PER_MESSAGE: usize = 8;

/// One well-formed `[image:<uuid>]` occurrence in a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MarkerHit {
    /// Byte offset of the `[` (inclusive).
    start: usize,
    /// Byte offset just past the `]` (exclusive).
    end: usize,
    id: Uuid,
}

/// Scan `text` for well-formed `[image:<uuid>]` markers, in order.
///
/// Malformed ids and unterminated markers are not hits — they stay
/// plain text. Scanning stops at the first unterminated `[image:`
/// (everything from there on is copied verbatim by the rebuild).
fn scan_markers(text: &str) -> Vec<MarkerHit> {
    let mut hits = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(MARKER_PREFIX) {
        let start = search_from + rel;
        let after = start + MARKER_PREFIX.len();
        let Some(rel_end) = text[after..].find(']') else {
            break;
        };
        let end = after + rel_end + 1; // exclusive, includes `]`
        let id_str = &text[after..end - 1];
        if let Ok(id) = Uuid::parse_str(id_str) {
            hits.push(MarkerHit { start, end, id });
        }
        // A malformed id is not a hit: the rebuild copies the
        // region verbatim, so skipping it here is equivalent.
        search_from = end;
    }
    hits
}

/// Rebuild `text` from the scan result: copy the non-marker regions,
/// drop the resolved markers, keep the unresolved ones as visible
/// text, and collect the `image_url` parts.
fn rebuild_with_resolved(
    text: &str,
    hits: &[MarkerHit],
    resolved: &[Option<Value>],
) -> (String, Vec<Value>) {
    let mut out = String::with_capacity(text.len());
    let mut parts = Vec::new();
    let mut cursor = 0usize;
    for (i, hit) in hits.iter().enumerate() {
        out.push_str(&text[cursor..hit.start]);
        match resolved.get(i).and_then(|v| v.as_ref()) {
            Some(part) => parts.push(part.clone()),
            None => out.push_str(&text[hit.start..hit.end]),
        }
        cursor = hit.end;
    }
    out.push_str(&text[cursor..]);
    (out, parts)
}

/// Rewrite every user message in `body` that carries an
/// `[image:<uuid>]` marker into a multimodal content array (text
/// with the markers stripped + one `image_url` part per resolved
/// image). Messages without markers — or whose markers do not
/// resolve — are left untouched.
pub(super) async fn inject_image_parts(
    body: &mut Value,
    app: &AppState,
    user_id: Uuid,
    chat_session_id: Option<Uuid>,
) {
    // Unauthenticated callers have no document store scope; markers
    // (if any) stay text.
    if user_id.is_nil() {
        return;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        // Array content is already multimodal (or something else
        // exotic) — never rewrite it.
        let Some(text) = msg
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        if !text.contains(MARKER_PREFIX) {
            continue;
        }
        let hits = scan_markers(&text);
        if hits.is_empty() {
            continue;
        }
        // Resolve each hit (the cap stops further lookups — the
        // overflow markers stay text).
        let mut resolved: Vec<Option<Value>> = Vec::with_capacity(hits.len());
        for hit in hits.iter().take(MAX_IMAGE_PARTS_PER_MESSAGE) {
            resolved.push(resolve_image(app, user_id, chat_session_id, hit.id).await);
        }
        for _ in MAX_IMAGE_PARTS_PER_MESSAGE..hits.len() {
            resolved.push(None);
        }
        let (stripped, parts) = rebuild_with_resolved(&text, &hits, &resolved);
        if parts.is_empty() {
            continue;
        }
        let mut content = Vec::with_capacity(parts.len() + 1);
        if !stripped.trim().is_empty() {
            content.push(json!({ "type": "text", "text": stripped }));
        }
        content.extend(parts);
        msg["content"] = Value::Array(content);
    }
}

/// Resolve one document id to an `image_url` part. Returns `None`
/// (fail-open) when the subsystem is off, the row is missing or
/// foreign to `(user, session)`, the MIME is not an image, or the
/// bytes cannot be read.
async fn resolve_image(
    app: &AppState,
    user_id: Uuid,
    chat_session_id: Option<Uuid>,
    id: Uuid,
) -> Option<Value> {
    let session_id = chat_session_id?;
    let store = &app.documents.as_ref()?.store;
    let row = store
        .db()
        .for_user(user_id)
        .documents()
        .get_for_session(id, session_id)
        .await
        .ok()
        .flatten()?;
    if !row.mime.starts_with("image/") {
        return None;
    }
    let bytes = safe_disk_read(&row.disk_path, store.cache_dir()).ok()?;
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(json!({
        "type": "image_url",
        "image_url": { "url": format!("data:{};base64,{}", row.mime, b64) },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_markers_finds_well_formed_ids_in_order() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let text = format!("look [image:{a}] then [image:{b}] done");
        let hits = scan_markers(&text);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, a);
        assert_eq!(hits[1].id, b);
        assert_eq!(&text[hits[0].start..hits[0].end], &format!("[image:{a}]"));
    }

    #[test]
    fn scan_markers_ignores_malformed_and_unterminated() {
        let text = "[image:not-a-uuid] and [image:00000000-0000-0000-0000-000000000001";
        assert!(scan_markers(text).is_empty());
        // An unterminated marker stops the scan; a well-formed
        // marker after it is not reached.
        let text2 = "[image:00000000-0000-0000-0000-000000000001 [image:00000000-0000-0000-0000-000000000002]";
        let hits = scan_markers(text2);
        assert!(
            hits.is_empty(),
            "the unterminated marker must stop the scan"
        );
    }

    #[test]
    fn rebuild_drops_resolved_and_keeps_unresolved() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let text = format!("before [image:{a}] middle [image:{b}] after");
        let hits = scan_markers(&text);
        let part_a =
            json!({ "type": "image_url", "image_url": { "url": "data:image/png;base64,AAA" } });
        let resolved = vec![Some(part_a.clone()), None];
        let (stripped, parts) = rebuild_with_resolved(&text, &hits, &resolved);
        assert_eq!(parts, vec![part_a]);
        assert_eq!(stripped, format!("before  middle [image:{b}] after"));
    }

    #[test]
    fn rebuild_keeps_everything_when_nothing_resolves() {
        let text = "see [image:00000000-0000-0000-0000-000000000001] please";
        let hits = scan_markers(text);
        let resolved = vec![None];
        let (stripped, parts) = rebuild_with_resolved(text, &hits, &resolved);
        assert!(parts.is_empty());
        assert_eq!(stripped, text);
    }

    #[test]
    fn rebuild_copies_trailing_text_verbatim() {
        let a = Uuid::from_u128(7);
        let text = format!("[image:{a}] tail with [unterminated");
        let hits = scan_markers(&text);
        let resolved = vec![Some(json!({ "type": "image_url" }))];
        let (stripped, parts) = rebuild_with_resolved(&text, &hits, &resolved);
        assert_eq!(parts.len(), 1);
        assert!(stripped.ends_with("tail with [unterminated"), "{stripped}");
    }
}
