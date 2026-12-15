//! Shared vocabulary lists (consolidated plan §1.2 B, P1-5 seam).
//!
//! [`SelectOption`] + [`LANGUAGE_OPTIONS`] used to live in
//! `nagent-agents/src/services.rs` (the integrations field-descriptor
//! surface). The chat prompt layer (`nagent-llm::prompt`) needs the
//! same language list to render the Shortcut story-writing-language
//! block, and `nagent-llm` may never depend on `nagent-agents` — so
//! the list moved here (the only internal crate both may depend on)
//! and `nagent-agents` re-exports it, keeping the
//! `nagent_agents::LANGUAGE_OPTIONS` path stable for every existing
//! caller.

use serde::Serialize;

/// One option for a [`FieldKind::Select`] field (the field-descriptor
/// surface lives in `nagent-agents::services`). The `value` is what
/// the server stores and round-trips; the `label` is what the user
/// sees in the dropdown. The two are separated so a stable,
/// machine-friendly token (`"starttls"`) can ship with a
/// human-friendly description (`"STARTTLS (mandatory upgrade before
/// AUTH)"`).
#[derive(Debug, Clone, Serialize)]
pub struct SelectOption {
    /// Stable token written to the per-user vault and read by the
    /// server. Use a kebab-case / lowercase canonical form (the
    /// `tls_mode` parser in `agents::email` lowercases anyway, so
    /// `"STARTTLS"` and `"starttls"` would both match, but storing
    /// the canonical form keeps the audit log grep-friendly).
    pub value: &'static str,
    /// Human-readable label rendered in the dropdown.
    pub label: &'static str,
}

/// Shared dropdown options for a "writing language" field, reusable
/// by any integration that writes user-visible content (stories,
/// comments, emails, …) and by the chat prompt layer's language
/// blocks. The `value` is a BCP-47 primary subtag (`"fr"`, `"en"`,
/// …) except the first entry `"auto"`, which means "no explicit
/// language — match the user's chat language" and is treated as
/// absent by the readers. Keep the list short and ordered by likely
/// usage; adding a language is a one-line change here and every
/// `FieldKind::Select` field referencing this slice picks it up
/// automatically.
pub const LANGUAGE_OPTIONS: &[SelectOption] = &[
    SelectOption {
        value: "auto",
        label: "Auto — match the language of the conversation",
    },
    SelectOption {
        value: "en",
        label: "English",
    },
    SelectOption {
        value: "fr",
        label: "French",
    },
    SelectOption {
        value: "es",
        label: "Spanish",
    },
    SelectOption {
        value: "de",
        label: "German",
    },
    SelectOption {
        value: "it",
        label: "Italian",
    },
    SelectOption {
        value: "pt",
        label: "Portuguese",
    },
    SelectOption {
        value: "nl",
        label: "Dutch",
    },
    SelectOption {
        value: "ru",
        label: "Russian",
    },
    SelectOption {
        value: "ja",
        label: "Japanese",
    },
    SelectOption {
        value: "zh",
        label: "Chinese",
    },
    SelectOption {
        value: "ko",
        label: "Korean",
    },
];

/// Look up the human-readable label of a [`LANGUAGE_OPTIONS`] value
/// (case-insensitive). Returns `None` for unknown values — callers
/// decide whether to reject or fall back to `"auto"`.
pub fn language_label(value: &str) -> Option<&'static str> {
    let v = value.trim().to_lowercase();
    LANGUAGE_OPTIONS
        .iter()
        .find(|o| o.value == v)
        .map(|o| o.label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_options_start_with_auto_and_round_trip() {
        assert_eq!(LANGUAGE_OPTIONS[0].value, "auto");
        let mut values: Vec<&str> = LANGUAGE_OPTIONS.iter().map(|o| o.value).collect();
        values.sort();
        values.dedup();
        assert_eq!(
            values.len(),
            LANGUAGE_OPTIONS.len(),
            "duplicate language value in LANGUAGE_OPTIONS"
        );
        for o in LANGUAGE_OPTIONS {
            assert_eq!(language_label(o.value), Some(o.label));
        }
    }

    #[test]
    fn language_label_is_case_insensitive_and_trims() {
        assert_eq!(language_label(" FR "), Some(LANGUAGE_OPTIONS[2].label));
        assert!(language_label("xx").is_none());
    }
}
