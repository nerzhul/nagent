//! Service catalogue exposed to the chat UI.
//!
//! `ServiceDef` is the static description of one integration (set of
//! fields it needs, label, icon, docs link). The runtime
//! [`ServiceRegistry`] holds a `&'static [ServiceDef]` and exposes
//! them to:
//!
//! - the `GET /api/integrations` HTTP handler;
//! - the LLM system prompt (configured-only slice, see
//!   `llm::prompt::configured_integrations_block`).
//!
//! v1 ships with an empty registry (`&[]`). Future verticals
//! (productivity, dev-tools, home automation) append their
//! `ServiceDef`s here.

use serde::Serialize;

/// Visual / semantic kind of a single field in a service form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    /// Plain text input (`<input type="text">`). Used for hosts,
    /// usernames, account IDs.
    Text,
    /// Password input (`<input type="password">`). The UI masks the
    /// value and the server still stores the plaintext encrypted.
    Password,
    /// URL input (`<input type="url">`). Browser validates the format
    /// before submitting.
    Url,
    /// Dropdown list (`<select>`). The options are carried by
    /// [`FieldDef::options`]; the wire format is the option's
    /// `value` string. Used for closed enumerations (TLS modes,
    /// provider presets) where a free-text field would invite
    /// typos that the user does not see until the probe fails.
    Select,
    /// Numeric input (`<input type="number">`). The wire format
    /// stays a string (the UI does not strip leading zeros, the
    /// server-side parser rounds non-integers to `u16`); the
    /// browser-side validation is a UX hint, the server is the
    /// source of truth.
    Number,
    /// Checkbox (`<input type="checkbox">`). The wire format is
    /// the string `"true"` / `"false"`; the UI always submits the
    /// checkbox explicitly (an unchecked box must persist
    /// `"false"`, not be skipped like an empty text input).
    /// Used for feature toggles on an integration (e.g. the
    /// Shortcut stories dashboard tab). Never required.
    Checkbox,
}

/// One option for a [`FieldKind::Select`] field. The `value` is
/// what the server stores and round-trips; the `label` is what
/// the user sees in the dropdown. The two are separated so a
/// stable, machine-friendly token (`"starttls"`) can ship with a
/// human-friendly description (`"STARTTLS (mandatory upgrade
/// before AUTH)"`).
#[derive(Debug, Clone, Serialize)]
pub struct SelectOption {
    /// Stable token written to the per-user vault and read by
    /// the server. Use a kebab-case / lowercase canonical form
    /// (the `tls_mode` parser in `agents::email` lowercases
    /// anyway, so `"STARTTLS"` and `"starttls"` would both
    /// match, but storing the canonical form keeps the audit
    /// log grep-friendly).
    pub value: &'static str,
    /// Human-readable label rendered in the dropdown.
    pub label: &'static str,
}

/// Shared dropdown options for a "writing language" field, reusable
/// by any integration that writes user-visible content (stories,
/// comments, emails, …). The `value` is a BCP-47 primary subtag
/// (`"fr"`, `"en"`, …) except the first entry `"auto"`, which means
/// "no explicit language — match the user's chat language" and is
/// treated as absent by the readers. Keep the list short and
/// ordered by likely usage; adding a language is a one-line change
/// here and every `FieldKind::Select` field referencing this slice
/// picks it up automatically.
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

/// Static description of a single configurable field.
#[derive(Debug, Clone)]
pub struct FieldDef {
    /// Stable key used as the JSON property name in
    /// `PUT /api/integrations/:id/credentials` and in
    /// `ctx.secret("svc", field_key)`.
    pub key: &'static str,
    /// Human-readable label rendered above the input.
    pub label: &'static str,
    /// `Text` / `Password` / `Url` / `Select` / `Number` /
    /// `Checkbox` — drives the HTML input type.
    pub kind: FieldKind,
    /// Whether the field must be set for the service to count as
    /// "configured" in the UI. Server-side validation enforces this
    /// on PUT.
    pub required: bool,
    /// Optional help text rendered under the input.
    pub help: Option<&'static str>,
    /// Optional placeholder shown when the input is empty.
    pub placeholder: Option<&'static str>,
    /// Options for a [`FieldKind::Select`] field. `None` (or empty)
    /// for every other kind; the integrations UI ignores the
    /// field when `kind != Select` so a stray `options` array on a
    /// `Text` field is harmless.
    pub options: &'static [SelectOption],
    /// Whether the server should echo the saved plaintext back on
    /// `GET /api/integrations/:id` so the edit form can pre-fill
    /// the field. Defaults to `true` for non-`Password` kinds via
    /// the constants below; set to `false` for fields whose value
    /// is credential-adjacent and should never be displayed again
    /// once saved (e.g. CalDAV's `username`). The constant
    /// [`FieldDef::ECHO_ON_EDIT_NON_PASSWORD] holds that
    /// shared default so the call sites can opt in with a single
    /// identifier instead of repeating the bool. `Password` fields
    /// are always masked at the JSON layer regardless of this flag.
    pub echo_on_edit: bool,
}

/// Default for [`FieldDef::echo_on_edit`] when the field is not
/// a `Password`. Kept as a public constant so each service can
/// write `echo_on_edit: FieldDef::ECHO_ON_EDIT_NON_PASSWORD` and
/// stay readable at the call site.
pub const ECHO_ON_EDIT_NON_PASSWORD: bool = true;

/// Default for [`FieldDef::echo_on_edit`] when the field IS a
/// `Password`. Mirrors the JSON-layer mask; even if a service
/// accidentally sets `true` on a `Password` field,
/// `to_summary` and the JSON skip rule refuse to leak the value.
pub const ECHO_ON_EDIT_PASSWORD: bool = false;

/// Static description of one integration.
#[derive(Debug, Clone)]
pub struct ServiceDef {
    /// Stable identifier (`"email_imap"`, `"github"`, …). Used as the
    /// URL segment under `/api/integrations/:id` and as the
    /// `service` argument of `ctx.secret(...)`.
    pub id: &'static str,
    /// Display name shown in the UI (`"Email (IMAP)"`).
    pub display_name: &'static str,
    /// Icon — unicode emoji or short token. Rendered verbatim in
    /// the UI; the server does not interpret it.
    pub icon: &'static str,
    /// Ordered list of fields. Order is preserved in the UI form.
    pub fields: &'static [FieldDef],
    /// Keys of fields that are written **out of band** — by an
    /// OAuth callback redirect, a probe, or another server-side
    /// flow — and therefore must NOT be rendered as editable
    /// inputs in the integrations form (the user never types
    /// them). The UI hides any field whose key appears here and
    /// shows a read-only status instead; because the form only
    /// submits the controls it renders, a hidden field is never
    /// sent on `PUT` and its saved row is preserved. Empty for
    /// services whose fields are all user-typed.
    pub managed_fields: &'static [&'static str],
    /// Optional docs URL surfaced in the UI.
    pub docs_url: Option<&'static str>,
}

/// Cheap, `Clone`-friendly catalogue. The internal slice is
/// `'static` so the registry can be built once at boot and shared via
/// `Arc` without lifetime gymnastics.
#[derive(Debug, Clone, Copy)]
pub struct ServiceRegistry {
    services: &'static [ServiceDef],
}

impl ServiceRegistry {
    /// Build a registry from a static slice.
    pub const fn new(services: &'static [ServiceDef]) -> Self {
        Self { services }
    }

    /// Empty registry — the v1 default. The UI renders
    /// "no integrations available yet" and the LLM does not get any
    /// integration list block.
    pub const fn empty() -> Self {
        Self { services: &[] }
    }

    /// Wrap in an `Arc` for cheap cloning into per-request contexts.
    pub fn into_arc(self) -> std::sync::Arc<Self> {
        std::sync::Arc::new(self)
    }

    /// Iterate every registered service.
    pub fn list(&self) -> &'static [ServiceDef] {
        self.services
    }

    /// Look up a service by id.
    pub fn get(&self, id: &str) -> Option<&'static ServiceDef> {
        self.services.iter().find(|s| s.id == id)
    }

    /// Whether the registry has no services registered.
    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
    }

    /// Number of registered services.
    pub fn len(&self) -> usize {
        self.services.len()
    }
}

/// JSON shape returned by `GET /api/integrations` for each service.
/// Built per-request so the `configured` boolean reflects the
/// caller's `user_credentials` rows.
#[derive(Debug, Serialize)]
pub struct ServiceSummary {
    pub id: &'static str,
    pub display_name: &'static str,
    pub icon: &'static str,
    pub fields: Vec<FieldSummary>,
    /// Keys of the out-of-band-managed fields (see
    /// [`ServiceDef::managed_fields`]) so the UI can hide their
    /// inputs and render a status line instead.
    pub managed_fields: Vec<&'static str>,
    pub configured: bool,
    pub docs_url: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct FieldSummary {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub required: bool,
    pub help: Option<&'static str>,
    pub placeholder: Option<&'static str>,
    /// Options for a [`FieldKind::Select`] field. The
    /// `Serialize` skip keeps the array absent from the payload
    /// when the field is not a select (the UI does not need to
    /// see an empty list for a `Text` / `Number` field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<&'static [SelectOption]>,
    /// True iff the user has saved a value for this field.
    pub filled: bool,
    /// Plaintext value for **non-Password** fields when the
    /// field is filled AND the field's `echo_on_edit` flag
    /// allows it. The server populates this only for fields
    /// whose `kind` is not `Password` AND whose
    /// [`FieldDef::echo_on_edit`] is `true` — the form echoes
    /// the saved value back on edit so the user does not have
    /// to retype the connector's URL every time. `Password`
    /// fields are always `None` so the masked placeholder is
    /// the only signal the JSON ever carries for a secret;
    /// credential-adjacent `Text` fields (e.g. CalDAV's
    /// `username`) opt out via `echo_on_edit = false`. The
    /// `Serialize` skip keeps the field absent from the
    /// payload when it is not relevant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl ServiceDef {
    /// Project to the JSON shape returned to the browser. `filled`
    /// is computed by the caller from
    /// `AuthStore::list_configured_field_keys(user_id, id)`.
    /// `plaintext_values` is the map of decrypted values for
    /// non-`Password` fields; the route handler builds it by
    /// iterating over the filled fields, skipping `Password`
    /// ones, and calling the existing `decrypt` helper on the
    /// `(nonce, ciphertext)` row.
    pub fn to_summary(
        &self,
        filled_keys: &[String],
        plaintext_values: &std::collections::HashMap<String, String>,
    ) -> ServiceSummary {
        let fields = self
            .fields
            .iter()
            .map(|f| {
                let filled = filled_keys.iter().any(|k| k == f.key);
                // Only non-Password fields with `echo_on_edit = true`
                // get their plaintext surfaced back to the form.
                // Passwords are always `None` regardless of
                // `plaintext_values` so a route handler that
                // mis-populates the map cannot accidentally leak a
                // secret. Credential-adjacent `Text` fields (e.g.
                // CalDAV's `username`) opt out via
                // `echo_on_edit = false` and are also `None` here.
                let value = match (f.kind, filled, f.echo_on_edit) {
                    (FieldKind::Password, _, _) => None,
                    (_, false, _) => None,
                    (_, _, false) => None,
                    (_, _, true) => plaintext_values.get(f.key).cloned(),
                };
                FieldSummary {
                    key: f.key,
                    label: f.label,
                    kind: f.kind,
                    required: f.required,
                    help: f.help,
                    placeholder: f.placeholder,
                    // Surface the option list only for select
                    // fields; the `Serialize` skip drops an
                    // empty array for non-select kinds.
                    options: if matches!(f.kind, FieldKind::Select) && !f.options.is_empty() {
                        Some(f.options)
                    } else {
                        None
                    },
                    filled,
                    value,
                }
            })
            .collect();
        let configured = self
            .fields
            .iter()
            .filter(|f| f.required)
            .all(|f| filled_keys.iter().any(|k| k == f.key));
        ServiceSummary {
            id: self.id,
            display_name: self.display_name,
            icon: self.icon,
            fields,
            managed_fields: self.managed_fields.to_vec(),
            configured,
            docs_url: self.docs_url,
        }
    }

    /// One-line human-readable description used in the configured
    /// integrations system-prompt block. Mirrors `Agent::description()`
    /// in tone so the LLM sees the same summary as for any agent
    /// tool.
    pub fn description_line(&self) -> String {
        let required: Vec<&'static str> = self
            .fields
            .iter()
            .filter(|f| f.required)
            .map(|f| f.key)
            .collect();
        if required.is_empty() {
            "per-user integration; call the matching tool when the user references this service."
                .to_string()
        } else {
            format!(
                "per-user integration (required fields: {}); call the matching tool when the user references this service.",
                required.join(", ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_SERVICE: ServiceDef = ServiceDef {
        id: "fake",
        display_name: "Fake",
        icon: "?",
        fields: &[
            FieldDef {
                key: "host",
                label: "Host",
                kind: FieldKind::Text,
                required: true,
                help: None,
                placeholder: Some("imap.example.com"),
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "password",
                label: "Password",
                kind: FieldKind::Password,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };

    /// Service that opts its `username` field out of edit-mode echo
    /// so we can verify the per-field flag is honoured.
    const FAKE_SERVICE_NO_USERNAME_ECHO: ServiceDef = ServiceDef {
        id: "fake-no-username-echo",
        display_name: "Fake (no username echo)",
        icon: "?",
        fields: &[
            FieldDef {
                key: "url",
                label: "URL",
                kind: FieldKind::Url,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "username",
                label: "Username",
                kind: FieldKind::Text,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: false,
            },
            FieldDef {
                key: "password",
                label: "Password",
                kind: FieldKind::Password,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };

    #[test]
    fn empty_registry_has_no_services() {
        let reg = ServiceRegistry::empty();
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);
        assert!(reg.list().is_empty());
    }

    #[test]
    fn registry_get_returns_known_service() {
        let reg = ServiceRegistry::new(&[FAKE_SERVICE]);
        assert!(reg.get("fake").is_some());
        assert!(reg.get("nope").is_none());
    }

    #[test]
    fn summary_configured_only_when_required_fields_filled() {
        let empty = std::collections::HashMap::new();
        let s = FAKE_SERVICE.to_summary(&[], &empty);
        assert!(!s.configured, "no fields filled → not configured");
        let s = FAKE_SERVICE.to_summary(&["host".to_string()], &empty);
        assert!(!s.configured, "missing required password → not configured");
        let s = FAKE_SERVICE.to_summary(&["host".to_string(), "password".to_string()], &empty);
        assert!(s.configured, "both required fields filled");
        assert_eq!(s.fields.len(), 2);
        assert!(s.fields[0].filled);
    }

    /// `managed_fields` must reach the JSON summary so the
    /// integrations UI can hide those inputs (they are written
    /// out of band, e.g. by an OAuth callback redirect).
    #[test]
    fn summary_exposes_managed_fields_in_json() {
        let empty = std::collections::HashMap::new();
        let s = FAKE_SERVICE.to_summary(&[], &empty);
        assert!(s.managed_fields.is_empty());
        let json = serde_json::to_value(&s).expect("serialize");
        assert_eq!(json["managed_fields"], serde_json::json!([]));

        const FAKE_MANAGED: ServiceDef = ServiceDef {
            id: "fake_managed",
            display_name: "Fake managed",
            icon: "🧪",
            fields: &[FieldDef {
                key: "token",
                label: "Token",
                kind: FieldKind::Password,
                required: false,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            }],
            managed_fields: &["token"],
            docs_url: None,
        };
        let s = FAKE_MANAGED.to_summary(&["token".to_string()], &empty);
        assert_eq!(s.managed_fields, vec!["token"]);
        let json = serde_json::to_value(&s).expect("serialize");
        assert_eq!(json["managed_fields"], serde_json::json!(["token"]));
        // The managed field is still a Password: its value never
        // serialises even though the key is listed.
        assert!(json["fields"][0].get("value").is_none());
    }

    /// Non-Password fields surface their saved plaintext so the
    /// integrations UI can pre-fill the form on edit. Password
    /// fields are always `None` regardless of what the caller
    /// hands the summary helper — the type-level guard is the
    /// last line of defence against a route handler that
    /// accidentally populates the plaintext map for a secret.
    #[test]
    fn summary_surfaces_plaintext_only_for_non_password_fields() {
        let mut plaintext = std::collections::HashMap::new();
        plaintext.insert("host".to_string(), "imap.example.com".to_string());
        plaintext.insert("password".to_string(), "hunter2".to_string());
        let s = FAKE_SERVICE.to_summary(&["host".to_string(), "password".to_string()], &plaintext);
        let host = s.fields.iter().find(|f| f.key == "host").unwrap();
        assert_eq!(host.value.as_deref(), Some("imap.example.com"));
        let pwd = s.fields.iter().find(|f| f.key == "password").unwrap();
        assert!(
            pwd.value.is_none(),
            "password field must never carry a plaintext value, got {:?}",
            pwd.value
        );
    }

    /// A field whose `echo_on_edit` flag is `false` must surface
    /// `value: None` even when the route handler populates the
    /// plaintext map for that field — the flag is the per-field
    /// opt-out so a `Text` field like CalDAV's `username` can be
    /// saved without being echoed back on edit.
    #[test]
    fn summary_respects_echo_on_edit_opt_out() {
        let mut plaintext = std::collections::HashMap::new();
        plaintext.insert(
            "url".to_string(),
            "https://cal.example.com/u/cal/".to_string(),
        );
        plaintext.insert("username".to_string(), "alice".to_string());
        plaintext.insert("password".to_string(), "hunter2".to_string());
        let s = FAKE_SERVICE_NO_USERNAME_ECHO.to_summary(
            &[
                "url".to_string(),
                "username".to_string(),
                "password".to_string(),
            ],
            &plaintext,
        );
        let url = s.fields.iter().find(|f| f.key == "url").unwrap();
        assert_eq!(
            url.value.as_deref(),
            Some("https://cal.example.com/u/cal/"),
            "Url fields with the default `echo_on_edit = true` must be echoed"
        );
        let user = s.fields.iter().find(|f| f.key == "username").unwrap();
        assert!(
            user.value.is_none(),
            "fields with `echo_on_edit = false` must never carry a plaintext value, got {:?}",
            user.value
        );
        let pwd = s.fields.iter().find(|f| f.key == "password").unwrap();
        assert!(
            pwd.value.is_none(),
            "password fields must never carry a plaintext value, got {:?}",
            pwd.value
        );
    }

    /// Service that exercises the new `Select` and `Number` field
    /// kinds so the JSON projection (options array present for
    /// selects, absent otherwise) is locked in. Used by the
    /// integrations UI to render a `<select>` dropdown instead of
    /// a free-text input.
    const FAKE_SERVICE_SELECT_NUMBER: ServiceDef = ServiceDef {
        id: "fake-select-number",
        display_name: "Fake (select + number)",
        icon: "?",
        fields: &[
            FieldDef {
                key: "tls_mode",
                label: "TLS mode",
                kind: FieldKind::Select,
                required: true,
                help: None,
                placeholder: None,
                options: &[
                    SelectOption {
                        value: "implicit",
                        label: "Implicit TLS",
                    },
                    SelectOption {
                        value: "starttls",
                        label: "STARTTLS",
                    },
                ],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "port",
                label: "Port",
                kind: FieldKind::Number,
                required: true,
                help: None,
                placeholder: Some("993"),
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };

    /// A `Select` field's `options` array must surface in the
    /// JSON response so the integrations UI can render a
    /// dropdown. The label and value round-trip verbatim.
    #[test]
    fn select_field_options_surface_in_summary() {
        let empty = std::collections::HashMap::new();
        let s = FAKE_SERVICE_SELECT_NUMBER
            .to_summary(&["tls_mode".to_string(), "port".to_string()], &empty);
        let tls = s.fields.iter().find(|f| f.key == "tls_mode").unwrap();
        let opts = tls
            .options
            .expect("select fields must surface their options array");
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].value, "implicit");
        assert_eq!(opts[0].label, "Implicit TLS");
        assert_eq!(opts[1].value, "starttls");
        assert_eq!(opts[1].label, "STARTTLS");
    }

    /// A `Checkbox` field serialises as `"checkbox"` on the wire
    /// (the integrations UI renders `<input type="checkbox">`) and,
    /// like other non-`Password` fields with `echo_on_edit = true`,
    /// carries its saved `"true"` / `"false"` value back to the
    /// form so the box stays ticked on reopen.
    #[test]
    fn checkbox_field_kind_serializes_and_echoes_value() {
        const FAKE_SERVICE_CHECKBOX: ServiceDef = ServiceDef {
            id: "fake-checkbox",
            display_name: "Fake (checkbox)",
            icon: "?",
            fields: &[FieldDef {
                key: "show_dashboard",
                label: "Show dashboard",
                kind: FieldKind::Checkbox,
                required: false,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            }],
            managed_fields: &[],
            docs_url: None,
        };
        // Wire format: lowercase "checkbox".
        assert_eq!(
            serde_json::to_value(FieldKind::Checkbox).unwrap(),
            serde_json::json!("checkbox")
        );
        // The saved value echoes back for non-Password fields with
        // `echo_on_edit = true`; an optional checkbox is not part
        // of the `configured` computation (only required fields are).
        let mut plaintext = std::collections::HashMap::new();
        plaintext.insert("show_dashboard".to_string(), "true".to_string());
        let s = FAKE_SERVICE_CHECKBOX.to_summary(&["show_dashboard".to_string()], &plaintext);
        let f = &s.fields[0];
        assert!(f.filled);
        assert_eq!(f.value.as_deref(), Some("true"));
        // The checkbox is optional, so it never gates `configured`:
        // with zero required fields the `all()` over required fields
        // is vacuously true (existing semantic, unchanged).
        assert!(s.configured);
        let s = FAKE_SERVICE_CHECKBOX.to_summary(&[], &std::collections::HashMap::new());
        assert!(s.fields[0].value.is_none(), "unfilled → no value echoed");
    }

    /// The shared [`LANGUAGE_OPTIONS`] picker starts with the
    /// `"auto"` sentinel and carries unique BCP-47-ish values so a
    /// `FieldKind::Select` field can reuse it verbatim and the
    /// `language_label` lookup round-trips every value.
    #[test]
    fn language_options_are_unique_and_labeled() {
        assert_eq!(LANGUAGE_OPTIONS[0].value, "auto");
        let mut values: Vec<&str> = LANGUAGE_OPTIONS.iter().map(|o| o.value).collect();
        let len_before = values.len();
        values.sort_unstable();
        values.dedup();
        assert_eq!(values.len(), len_before, "option values must be unique");
        for o in LANGUAGE_OPTIONS {
            assert_eq!(language_label(o.value), Some(o.label));
            assert!(!o.label.is_empty());
        }
        assert_eq!(language_label(" FR "), Some(LANGUAGE_OPTIONS[2].label));
        assert!(language_label("xx").is_none());
    }

    /// A `Number` field must NOT carry an `options` array in the
    /// JSON response — the `Serialize` skip keeps the field
    /// absent so the integrations UI does not render an empty
    /// dropdown next to a numeric input.
    #[test]
    fn number_field_has_no_options_array_in_summary() {
        let empty = std::collections::HashMap::new();
        let s = FAKE_SERVICE_SELECT_NUMBER
            .to_summary(&["tls_mode".to_string(), "port".to_string()], &empty);
        let port = s.fields.iter().find(|f| f.key == "port").unwrap();
        assert!(
            port.options.is_none(),
            "number fields must not surface an options array; got {:?}",
            port.options
        );
    }
}
