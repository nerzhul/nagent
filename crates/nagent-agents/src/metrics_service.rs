//! `metrics` integration entry in the per-user service catalogue
//! (HL13 — ask-your-metrics).
//!
//! Endpoints are PER-USER config (decision §7-13): each user
//! declares their own Prometheus / VictoriaMetrics endpoints in
//! Settings → Integrations, exactly like GitHub accounts or CalDAV
//! calendars. The operator config keeps ONLY egress policy
//! (`[agents.metrics]`: allowlist, caps) — no endpoint URLs, no
//! cert material.
//!
//! - `base_url` (Url, required) — the default endpoint's base URL,
//!   e.g. `https://victoria.example.com:8428`. Echoed on edit.
//! - `default_endpoint` (Text) — name of the endpoint used when a
//!   `query_metrics` call names no endpoint. Echoed on edit.
//! - `endpoints` (Text, managed) — JSON array of
//!   `{name, base_url, host_allowlist, client_cert, client_key,
//!   ca_cert}` entries holding the EXTRA named endpoints
//!   (cap `[agents.metrics].max_endpoints`). The blob contains mTLS
//!   key material, so it is a multi-credential field under
//!   AGENTS.md §6: managed ONLY through the dedicated
//!   `…/metrics/endpoints` endpoints, never echoed
//!   (`echo_on_edit = false`), never logged, never formatted into
//!   an error string.

use crate::services::{ECHO_ON_EDIT_NON_PASSWORD, FieldDef, FieldKind, ServiceDef};

/// `metrics` integration entry in the per-user service catalogue.
pub const METRICS_SERVICE: ServiceDef = ServiceDef {
    id: "metrics",
    display_name: "Metrics (Prometheus / VictoriaMetrics)",
    icon: "📈",
    fields: &[
        FieldDef {
            key: "base_url",
            label: "Default endpoint base URL",
            kind: FieldKind::Url,
            required: true,
            help: Some(
                "Base URL of your default Prometheus / VictoriaMetrics endpoint, e.g. \
                 `https://victoria.example.com:8428`. The `query_metrics` agent appends \
                 `/api/v1/query` (or `/api/v1/query_range`) to it. For mTLS-protected \
                 endpoints, add a named endpoint with its certificates in the Endpoints \
                 section below instead.",
            ),
            placeholder: Some("https://victoria.example.com:8428"),
            options: &[],
            // Not a secret: the saved URL echoes back so the form
            // pre-fills it on reopen.
            echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
        },
        FieldDef {
            key: "default_endpoint",
            label: "Default endpoint name",
            kind: FieldKind::Text,
            required: false,
            help: Some(
                "Which named endpoint the `query_metrics` agent uses when a call names \
                 no endpoint. When empty, the default endpoint is the base URL above.",
            ),
            placeholder: Some("prod"),
            options: &[],
            echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
        },
        FieldDef {
            key: "endpoints",
            label: "Named metrics endpoints",
            kind: FieldKind::Text,
            required: false,
            help: Some(
                "Extra named endpoints (JSON array of {name, base_url, host_allowlist, \
                 client_cert, client_key, ca_cert}, max `[agents.metrics].max_endpoints`). \
                 Managed ONLY through the dedicated `GET/POST/DELETE \
                 /api/integrations/metrics/endpoints` endpoints from the Endpoints \
                 section of this form — never through the generic credentials PUT, and \
                 never echoed back: the blob contains mTLS key material (AGENTS.md §6).",
            ),
            placeholder: None,
            options: &[],
            // Multi-credential field: NEVER echoed (AGENTS.md §6).
            echo_on_edit: false,
        },
    ],
    // `endpoints` is written out of band through the dedicated
    // endpoints, so the generic form never renders or submits it
    // (a hidden field would risk the PEM material round-tripping
    // through the generic PUT).
    managed_fields: &["endpoints"],
    docs_url: Some("https://github.com/nagent/nagent/blob/main/docs/integrations/metrics.md"),
};

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nZmFrZQ==\n-----END PRIVATE KEY-----";

    /// AGENTS.md §6: the `endpoints` field is a multi-credential
    /// blob (mTLS key material) — even if a caller hands `to_summary`
    /// the decrypted plaintext map, the field's `echo_on_edit =
    /// false` must keep `value` at `None` so no PEM inside the blob
    /// can leak into the GET /api/integrations JSON.
    #[test]
    fn endpoints_field_is_never_echoed_even_with_plaintext() {
        let blob = serde_json::json!([
            {
                "name": "prod",
                "base_url": "https://vm.example.com:8428",
                "client_key": FAKE_KEY_PEM,
            }
        ])
        .to_string();
        let mut plaintext = std::collections::HashMap::new();
        plaintext.insert("endpoints".to_string(), blob);
        plaintext.insert(
            "base_url".to_string(),
            "https://default.example.com".to_string(),
        );
        let summary = METRICS_SERVICE.to_summary(
            &["base_url".to_string(), "endpoints".to_string()],
            &plaintext,
        );
        let endpoints = summary
            .fields
            .iter()
            .find(|f| f.key == "endpoints")
            .unwrap();
        assert!(
            endpoints.value.is_none(),
            "the endpoints blob must never echo (AGENTS.md §6), got {:?}",
            endpoints.value
        );
        let json = serde_json::to_value(&summary).unwrap();
        let text = json.to_string();
        assert!(
            !text.contains("PRIVATE KEY") && !text.contains("ZmFrZQ=="),
            "no PEM material from the endpoints blob may appear in the summary JSON"
        );
        assert!(summary.managed_fields.contains(&"endpoints"));
        // base_url is a normal echoed field.
        let base = summary.fields.iter().find(|f| f.key == "base_url").unwrap();
        assert_eq!(base.value.as_deref(), Some("https://default.example.com"));
    }
}
