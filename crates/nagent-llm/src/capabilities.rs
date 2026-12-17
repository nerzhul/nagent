//! `llm::capabilities` — discovered per-model capabilities and the hot
//! in-memory registry that feeds the wire rules and the UI.
//!
//! Mistral's `GET /v1/models` answers full `BaseModelCard`s
//! (`capabilities.reasoning`, `max_context_length`,
//! `default_model_temperature`, …); most other providers answer bare
//! ids. Every successful listing fetch records its cards here, keyed
//! by the normalized upstream `base_url`, and the consumers resolve
//! **discovered-first**: a fresh card overrides the built-in family
//! lists, which remain the fallback for upstreams that publish
//! nothing (plan `1797532119304` §6).
//!
//! The registry is deliberately in-memory only (plan §4.6 v1): a
//! provider or base_url change moves to a different namespace, so no
//! dangling data survives a config change, and the 24 h TTL bounds
//! staleness. After a restart the first listing fetch (page load,
//! `/v1/models`, settings test) re-populates it; until then the wire
//! rules fall back to the built-in families exactly as before.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long a discovered card stays fresh. Listing data changes
/// rarely, but a removed model or a flipped capability must not be
/// served forever; every page load re-fetches and re-records anyway.
const REGISTRY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Recency window for the UI « Preview » badge (plan
/// `1797532119304` §4.7, operator choice): a model card whose
/// `released_at` is younger than this is shown as a preview. Mistral
/// cards carry no explicit preview flag, so recency is the derived
/// signal — approximate by design, and only a UI hint.
pub const PREVIEW_WINDOW_SECS: u64 = 90 * 24 * 60 * 60;

/// One upstream model card, parsed tolerantly from a `/v1/models`
/// `data[]` entry. Mistral publishes the rich fields; other providers
/// answer bare ids and every optional field stays `None` / `false`.
#[derive(Debug, Clone)]
pub struct ModelCard {
    pub id: String,
    pub name: Option<String>,
    pub aliases: Vec<String>,
    /// `capabilities.reasoning` — `None` when the upstream does not
    /// publish the field (do not confuse with `Some(false)`).
    pub reasoning: Option<bool>,
    pub function_calling: bool,
    pub vision: bool,
    pub max_context_length: Option<u64>,
    pub default_temperature: Option<f64>,
    /// `released_at` as unix seconds — `None` when the upstream does
    /// not publish it or uses an unparseable shape.
    pub released_at: Option<u64>,
}

impl ModelCard {
    /// Tolerant parse of one listing entry; `None` when the entry
    /// carries no usable `id`.
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = v.get("id")?.as_str()?.to_string();
        let caps = v.get("capabilities");
        Some(Self {
            id,
            name: v.get("name").and_then(Value::as_str).map(str::to_string),
            aliases: v
                .get("aliases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            reasoning: caps
                .and_then(|c| c.get("reasoning"))
                .and_then(Value::as_bool),
            function_calling: caps
                .and_then(|c| c.get("function_calling"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            vision: caps
                .and_then(|c| c.get("vision"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            max_context_length: v
                .get("max_context_length")
                .and_then(Value::as_u64)
                .filter(|w| *w > 0),
            default_temperature: v.get("default_model_temperature").and_then(Value::as_f64),
            released_at: v
                .get("released_at")
                .and_then(|r| r.as_u64().or_else(|| r.as_str()?.parse::<u64>().ok())),
        })
    }

    /// Bare-id card for providers whose listing returns no card
    /// fields (and for the lenient-fetch fallback lists).
    pub fn bare(id: &str) -> Self {
        Self {
            id: id.to_string(),
            name: None,
            aliases: Vec::new(),
            reasoning: None,
            function_calling: false,
            vision: false,
            max_context_length: None,
            default_temperature: None,
            released_at: None,
        }
    }

    /// Does this card answer to `model` — exact id first, then the
    /// published `aliases` (a request for `mistral-5` matches the card
    /// whose id is `mistral-5-2512` with `mistral-5` in its aliases).
    pub fn matches(&self, model: &str) -> bool {
        self.id == model || self.aliases.iter().any(|a| a == model)
    }

    /// The UI « Preview » badge derivation (plan `1797532119304`
    /// §4.7): true when the card publishes a `released_at` younger
    /// than [`PREVIEW_WINDOW_SECS`] relative to `now_unix`. False
    /// when the card carries no release date — no date, no badge,
    /// rather than a guessed one.
    pub fn is_preview(&self, now_unix: u64) -> bool {
        self.released_at
            .is_some_and(|ts| now_unix.saturating_sub(ts) < PREVIEW_WINDOW_SECS)
    }
}

/// Parse the `data[]` array of a `/v1/models` response body.
pub fn parse_model_cards(body: &Value) -> Vec<ModelCard> {
    body.get("data")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(ModelCard::from_json).collect())
        .unwrap_or_default()
}

/// Registry namespace of one upstream: the normalized `base_url`
/// (trailing slashes stripped). Keying on the endpoint — not on the
/// provider kind or the user — means a config change naturally moves
/// to a fresh namespace and two kinds pointing at the same upstream
/// share one discovery.
pub fn upstream_key(base_url: &str) -> String {
    base_url.trim_end_matches('/').to_string()
}

#[derive(Debug, Clone)]
struct Entry {
    card: ModelCard,
    fetched_at: Instant,
}

fn registry() -> &'static Mutex<HashMap<String, HashMap<String, Entry>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, HashMap<String, Entry>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Replace one upstream's namespace with its latest full listing.
/// Replace (not merge) so a model removed upstream disappears on the
/// next fetch instead of lingering until the TTL. Empty listings are
/// ignored — the caller only records successful non-empty fetches, so
/// a lenient fallback can never wipe a good namespace.
pub fn record_cards(key: &str, cards: &[ModelCard]) {
    if cards.is_empty() {
        return;
    }
    record_cards_at(key, cards, Instant::now());
}

fn record_cards_at(key: &str, cards: &[ModelCard], fetched_at: Instant) {
    let Ok(mut guard) = registry().lock() else {
        return;
    };
    // Drop namespaces that have fully expired so long-running
    // processes do not accumulate one namespace per base_url ever
    // configured.
    guard.retain(|_, ns| ns.values().any(|e| e.fetched_at.elapsed() < REGISTRY_TTL));
    let ns = guard.entry(key.to_string()).or_default();
    ns.clear();
    for card in cards {
        let entry = Entry {
            card: card.clone(),
            fetched_at,
        };
        ns.insert(card.id.clone(), entry.clone());
        for alias in &card.aliases {
            ns.insert(alias.clone(), entry.clone());
        }
    }
}

/// The fresh discovered card for `model` in upstream `key`, or `None`
/// when the namespace is unknown, the model is absent, or the entry
/// has expired — consumers then fall back to the built-in families.
pub fn lookup_discovered(key: &str, model: &str) -> Option<ModelCard> {
    let guard = registry().lock().ok()?;
    let entry = guard.get(key)?.get(model)?;
    if entry.fetched_at.elapsed() >= REGISTRY_TTL {
        return None;
    }
    Some(entry.card.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_a_full_mistral_card() {
        let card = ModelCard::from_json(&json!({
            "id": "mistral-5-2512",
            "name": "Mistral 5",
            "aliases": ["mistral-5", "mistral-large-latest"],
            "capabilities": {
                "reasoning": true,
                "function_calling": true,
                "vision": false,
            },
            "max_context_length": 262144u64,
            "default_model_temperature": null,
        }))
        .unwrap();
        assert_eq!(card.id, "mistral-5-2512");
        assert_eq!(card.name.as_deref(), Some("Mistral 5"));
        assert_eq!(card.reasoning, Some(true));
        assert!(card.function_calling);
        assert!(!card.vision);
        assert_eq!(card.max_context_length, Some(262_144));
        assert_eq!(card.default_temperature, None);
        assert!(card.matches("mistral-5-2512"));
        assert!(card.matches("mistral-5"), "alias match");
        assert!(!card.matches("mistral-small-latest"));
    }

    #[test]
    fn parses_a_bare_id_card() {
        let card = ModelCard::from_json(&json!({"id": "qwen3:32b", "object": "model"})).unwrap();
        assert_eq!(card.reasoning, None);
        assert!(!card.function_calling);
        assert_eq!(card.max_context_length, None);
        assert!(ModelCard::from_json(&json!({"object": "model"})).is_none());
    }

    #[test]
    fn zero_or_missing_window_yields_none() {
        let zero = ModelCard::from_json(&json!({"id": "m", "max_context_length": 0u64})).unwrap();
        assert_eq!(zero.max_context_length, None);
        let missing = ModelCard::from_json(&json!({"id": "m"})).unwrap();
        assert_eq!(missing.max_context_length, None);
    }

    #[test]
    fn parses_released_at_and_derives_the_preview_badge() {
        let now = 1_800_000_000u64;
        let day = 24 * 60 * 60;
        let fresh =
            ModelCard::from_json(&json!({"id": "m", "released_at": now - 10 * day})).unwrap();
        assert_eq!(fresh.released_at, Some(now - 10 * day));
        assert!(fresh.is_preview(now));

        let old =
            ModelCard::from_json(&json!({"id": "m", "released_at": now - 200 * day})).unwrap();
        assert!(!old.is_preview(now));

        let string_ts =
            ModelCard::from_json(&json!({"id": "m", "released_at": "1799990000"})).unwrap();
        assert_eq!(string_ts.released_at, Some(1_799_990_000));

        assert!(
            !ModelCard::bare("m").is_preview(now),
            "no release date, no badge"
        );
        let future =
            ModelCard::from_json(&json!({"id": "m", "released_at": now + 10_000})).unwrap();
        assert!(
            future.is_preview(now),
            "saturating_sub keeps clock-skewed future dates preview"
        );
    }

    #[test]
    fn parse_model_cards_reads_the_data_array() {
        let body = json!({"data": [{"id": "a"}, {"id": "b"}, {"no_id": true}]});
        let cards = parse_model_cards(&body);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].id, "a");
        assert!(parse_model_cards(&json!({})).is_empty());
    }

    #[test]
    fn upstream_key_strips_trailing_slashes() {
        assert_eq!(
            upstream_key("https://api.mistral.ai/v1/"),
            "https://api.mistral.ai/v1"
        );
        assert_eq!(
            upstream_key("https://api.mistral.ai/v1"),
            "https://api.mistral.ai/v1"
        );
    }

    #[test]
    fn registry_round_trips_and_matches_aliases() {
        let key = "http://registry-test-round-trip";
        record_cards(
            key,
            &[ModelCard {
                aliases: vec!["mistral-5".to_string()],
                ..ModelCard::bare("mistral-5-2512")
            }],
        );
        assert_eq!(
            lookup_discovered(key, "mistral-5-2512").map(|c| c.id),
            Some("mistral-5-2512".to_string())
        );
        assert_eq!(
            lookup_discovered(key, "mistral-5").map(|c| c.id),
            Some("mistral-5-2512".to_string()),
            "alias lookup"
        );
        assert!(lookup_discovered(key, "other-model").is_none());
        assert!(lookup_discovered("http://never-recorded", "mistral-5").is_none());
    }

    #[test]
    fn record_replaces_the_namespace() {
        let key = "http://registry-test-replace";
        record_cards(key, &[ModelCard::bare("model-a")]);
        assert!(lookup_discovered(key, "model-a").is_some());
        record_cards(key, &[ModelCard::bare("model-b")]);
        assert!(
            lookup_discovered(key, "model-a").is_none(),
            "a model removed upstream disappears on the next fetch"
        );
        assert!(lookup_discovered(key, "model-b").is_some());
    }

    #[test]
    fn empty_listings_never_wipe_a_namespace() {
        let key = "http://registry-test-empty";
        record_cards(key, &[ModelCard::bare("model-a")]);
        record_cards(key, &[]);
        assert!(lookup_discovered(key, "model-a").is_some());
    }

    #[test]
    fn expired_entries_are_not_served() {
        let key = "http://registry-test-ttl";
        record_cards_at(
            key,
            &[ModelCard::bare("model-a")],
            Instant::now() - REGISTRY_TTL - Duration::from_secs(1),
        );
        assert!(
            lookup_discovered(key, "model-a").is_none(),
            "stale discoveries fall back to the built-in families"
        );
    }
}
