//! Per-user metrics endpoint blob — the `metrics.endpoints` vault
//! field (HL13).
//!
//! The blob is a JSON array of named Prometheus / VictoriaMetrics
//! endpoints:
//!
//! ```json
//! [{"name": "prod", "base_url": "https://vm.example.com:8428",
//!   "host_allowlist": ["vm.example.com"],
//!   "client_cert": "<PEM>", "client_key": "<PEM>", "ca_cert": "<PEM>"}]
//! ```
//!
//! It holds mTLS key material, so it is a multi-credential field
//! under AGENTS.md §6: managed ONLY through the dedicated
//! `…/metrics/endpoints` routes, never echoed back, and parse errors
//! name the key / index at fault — never the raw blob or the PEM
//! material. The `"default"` name is reserved: the default endpoint
//! is the plain `metrics.base_url` vault field.

use secrecy::{ExposeSecret, SecretString};

/// Reserved endpoint name — the default endpoint lives in the
/// `metrics.base_url` field, never in the blob.
pub const DEFAULT_ENDPOINT_NAME: &str = "default";

/// Maximum length of an endpoint name (same charset / length rules
/// as the GitHub account names).
pub const MAX_ENDPOINT_NAME_LEN: usize = 32;

/// One parsed endpoint entry of the `metrics.endpoints` blob.
#[derive(Debug, Clone)]
pub struct EndpointDef {
    pub name: String,
    pub base_url: String,
    /// Per-endpoint host allowlist, unioned with the operator
    /// `[agents.metrics].allowlist` at query time.
    pub host_allowlist: Vec<String>,
    /// mTLS client certificate PEM (public material, but never
    /// echoed — it travels as `SecretString` so no Debug / error
    /// path can surface it by accident).
    pub client_cert: Option<SecretString>,
    /// mTLS client private key PEM — the actual secret.
    pub client_key: Option<SecretString>,
    /// Custom CA certificate PEM pinning the endpoint's chain.
    pub ca_cert: Option<SecretString>,
}

impl EndpointDef {
    /// True when the endpoint references at least one PEM field.
    pub fn has_tls_material(&self) -> bool {
        self.client_cert.is_some() || self.client_key.is_some() || self.ca_cert.is_some()
    }
}

/// Wire shape of one blob entry. Plain strings on the wire; the
/// PEM fields become `SecretString` only after parsing.
#[derive(Debug, serde::Deserialize)]
struct RawEndpoint {
    name: String,
    base_url: String,
    #[serde(default)]
    host_allowlist: Vec<String>,
    #[serde(default)]
    client_cert: Option<String>,
    #[serde(default)]
    client_key: Option<String>,
    #[serde(default)]
    ca_cert: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum MetricsEndpointsError {
    #[error("metrics.endpoints holds {got} entries but max_endpoints is {max}")]
    TooManyEntries { got: usize, max: usize },
    #[error("metrics.endpoints blob is not a valid JSON array")]
    InvalidBlob,
    #[error(
        "invalid endpoint name `{name}` (charset [a-z0-9][a-z0-9-_], max 32 chars; `default` is reserved)"
    )]
    InvalidName { name: String },
    #[error("endpoint `{name}` is defined more than once in the blob")]
    DuplicateName { name: String },
    #[error("endpoint `{name}` base_url must be an absolute http(s) URL")]
    InvalidBaseUrl { name: String },
    #[error("endpoint `{name}` has an empty PEM field ({field}); re-save the endpoint")]
    EmptyPem { name: String, field: &'static str },
}

/// True when `name` passes the endpoint-name charset and length
/// rules (`"default"` is reserved for the `base_url` field).
pub fn valid_endpoint_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_ENDPOINT_NAME_LEN || name == DEFAULT_ENDPOINT_NAME {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn valid_base_url(base_url: &str) -> bool {
    match url::Url::parse(base_url) {
        Ok(u) => matches!(u.scheme(), "http" | "https"),
        Err(_) => false,
    }
}

fn secret_or_none(
    value: Option<String>,
    name: &str,
    field: &'static str,
) -> Result<Option<SecretString>, MetricsEndpointsError> {
    match value {
        None => Ok(None),
        Some(v) => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Err(MetricsEndpointsError::EmptyPem {
                    name: name.to_string(),
                    field,
                })
            } else {
                Ok(Some(SecretString::from(trimmed.to_string())))
            }
        }
    }
}

/// Parse + validate the `metrics.endpoints` blob. `max_endpoints` is
/// the operator cap (`[agents.metrics].max_endpoints`). Errors name
/// the key / index / endpoint name at fault — never the blob content
/// and never any PEM material (AGENTS.md §6).
pub fn parse_endpoints(
    blob: &str,
    max_endpoints: usize,
) -> Result<Vec<EndpointDef>, MetricsEndpointsError> {
    let raw: Vec<RawEndpoint> =
        serde_json::from_str(blob).map_err(|_| MetricsEndpointsError::InvalidBlob)?;
    if raw.len() > max_endpoints {
        return Err(MetricsEndpointsError::TooManyEntries {
            got: raw.len(),
            max: max_endpoints,
        });
    }
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw.iter() {
        let name = entry.name.trim();
        if !valid_endpoint_name(name) {
            return Err(MetricsEndpointsError::InvalidName {
                name: entry.name.clone(),
            });
        }
        if out.iter().any(|d: &EndpointDef| d.name == name) {
            return Err(MetricsEndpointsError::DuplicateName {
                name: name.to_string(),
            });
        }
        let base_url = entry.base_url.trim();
        if !valid_base_url(base_url) {
            return Err(MetricsEndpointsError::InvalidBaseUrl {
                name: name.to_string(),
            });
        }
        let host_allowlist = entry
            .host_allowlist
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .collect();
        out.push(EndpointDef {
            name: name.to_string(),
            base_url: base_url.to_string(),
            host_allowlist,
            client_cert: secret_or_none(entry.client_cert.clone(), name, "client_cert")?,
            client_key: secret_or_none(entry.client_key.clone(), name, "client_key")?,
            ca_cert: secret_or_none(entry.ca_cert.clone(), name, "ca_cert")?,
        });
    }
    Ok(out)
}

/// Serialize parsed endpoints back into the vault blob. The PEM
/// fields are written verbatim (the blob is encrypted at rest by
/// the vault layer); callers must never log the result.
pub fn serialize_endpoints(defs: &[EndpointDef]) -> String {
    let entries: Vec<serde_json::Value> = defs
        .iter()
        .map(|d| {
            let mut entry = serde_json::json!({
                "name": d.name,
                "base_url": d.base_url,
                "host_allowlist": d.host_allowlist,
            });
            if let Some(v) = &d.client_cert {
                entry["client_cert"] = serde_json::Value::String(v.expose_secret().to_string());
            }
            if let Some(v) = &d.client_key {
                entry["client_key"] = serde_json::Value::String(v.expose_secret().to_string());
            }
            if let Some(v) = &d.ca_cert {
                entry["ca_cert"] = serde_json::Value::String(v.expose_secret().to_string());
            }
            entry
        })
        .collect();
    serde_json::Value::Array(entries).to_string()
}

/// Token-free metadata of one endpoint — the only shape that may
/// leave the process (GET list, confirmation cards). PEM fields are
/// reduced to presence booleans, never the material.
pub fn endpoint_meta(def: &EndpointDef) -> serde_json::Value {
    serde_json::json!({
        "name": def.name,
        "base_url": def.base_url,
        "host_allowlist": def.host_allowlist,
        "has_client_cert": def.client_cert.is_some(),
        "has_client_key": def.client_key.is_some(),
        "has_ca_cert": def.ca_cert.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nZmFrZQ==\n-----END PRIVATE KEY-----";
    const FAKE_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nZmFrZQ==\n-----END CERTIFICATE-----";

    fn blob_with_tls() -> String {
        serde_json::json!([
            {
                "name": "prod",
                "base_url": "https://vm.example.com:8428",
                "host_allowlist": ["vm.example.com"],
                "client_cert": FAKE_CERT_PEM,
                "client_key": FAKE_KEY_PEM,
                "ca_cert": FAKE_CERT_PEM,
            },
            {
                "name": "staging",
                "base_url": "http://localhost:9090",
            }
        ])
        .to_string()
    }

    #[test]
    fn parse_roundtrips_and_keeps_material_secret() {
        let defs = parse_endpoints(&blob_with_tls(), 8).unwrap();
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "prod");
        assert_eq!(defs[0].base_url, "https://vm.example.com:8428");
        assert_eq!(defs[0].host_allowlist, vec!["vm.example.com".to_string()]);
        assert!(defs[0].has_tls_material());
        assert_eq!(
            defs[0].client_key.as_ref().map(|s| s.expose_secret()),
            Some(FAKE_KEY_PEM)
        );
        assert!(!defs[1].has_tls_material());
        let blob = serialize_endpoints(&defs);
        let reparsed = parse_endpoints(&blob, 8).unwrap();
        assert_eq!(reparsed.len(), 2);
        assert_eq!(
            reparsed[0].client_key.as_ref().map(|s| s.expose_secret()),
            Some(FAKE_KEY_PEM)
        );
    }

    #[test]
    fn endpoint_meta_never_contains_pem_material() {
        let defs = parse_endpoints(&blob_with_tls(), 8).unwrap();
        let meta = endpoint_meta(&defs[0]);
        let text = meta.to_string();
        assert!(text.contains("prod") && text.contains("has_client_key\":true"));
        assert!(
            !text.contains("PRIVATE KEY")
                && !text.contains("CERTIFICATE")
                && !text.contains("ZmFrZQ=="),
            "meta must carry presence booleans only; got {text}"
        );
    }

    #[test]
    fn parse_errors_name_fields_never_the_blob() {
        let err = parse_endpoints("not json", 8).unwrap_err();
        assert!(err.to_string().contains("not a valid JSON array"));
        let err = parse_endpoints(
            &serde_json::json!([{"name": "Default", "base_url": "https://x.example.com"}])
                .to_string(),
            8,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Default"));
        let err = parse_endpoints(
            &serde_json::json!([{"name": "prod", "base_url": "ftp://vm.example.com"}]).to_string(),
            8,
        )
        .unwrap_err();
        assert!(err.to_string().contains("prod") && err.to_string().contains("http"));
        let err = parse_endpoints(
            &serde_json::json!([{"name": "a".repeat(40), "base_url": "https://x.example.com"}])
                .to_string(),
            8,
        )
        .unwrap_err();
        assert!(matches!(err, MetricsEndpointsError::InvalidName { .. }));
        // The reserved name is refused even though it looks valid.
        let err = parse_endpoints(
            &serde_json::json!([{"name": "default", "base_url": "https://x.example.com"}])
                .to_string(),
            8,
        )
        .unwrap_err();
        assert!(matches!(err, MetricsEndpointsError::InvalidName { .. }));
        // Cap enforcement.
        let many: Vec<_> = (0..9)
            .map(|i| serde_json::json!({"name": format!("ep{i}"), "base_url": "https://x.example.com"}))
            .collect();
        let err = parse_endpoints(&serde_json::Value::Array(many).to_string(), 8).unwrap_err();
        assert!(matches!(
            err,
            MetricsEndpointsError::TooManyEntries { got: 9, max: 8 }
        ));
        // Duplicates.
        let dup = serde_json::json!([
            {"name": "prod", "base_url": "https://a.example.com"},
            {"name": "prod", "base_url": "https://b.example.com"}
        ]);
        let err = parse_endpoints(&dup.to_string(), 8).unwrap_err();
        assert!(matches!(err, MetricsEndpointsError::DuplicateName { .. }));
    }

    #[test]
    fn error_messages_never_carry_the_pem_material() {
        let blob = serde_json::json!([
            {"name": "prod", "base_url": "https://vm.example.com", "client_key": FAKE_KEY_PEM}
        ])
        .to_string();
        // A cert without a key is a save-time shape problem only when
        // the key field is present-but-empty; the empty-PEM error
        // must not echo the material.
        let blob_empty = serde_json::json!([
            {"name": "prod", "base_url": "https://vm.example.com", "client_key": "   "}
        ])
        .to_string();
        let err = parse_endpoints(&blob_empty, 8).unwrap_err();
        assert!(err.to_string().contains("client_key"));
        assert!(!err.to_string().contains("ZmFrZQ=="));
        let defs = parse_endpoints(&blob, 8).unwrap();
        assert!(defs[0].has_tls_material());
        let _ = FAKE_CERT_PEM;
    }

    #[test]
    fn valid_endpoint_name_charset() {
        assert!(valid_endpoint_name("prod"));
        assert!(valid_endpoint_name("vm-2_eu"));
        assert!(!valid_endpoint_name(""));
        assert!(!valid_endpoint_name("default"));
        assert!(!valid_endpoint_name("Prod"));
        assert!(!valid_endpoint_name("-lead"));
        assert!(!valid_endpoint_name("has space"));
        assert!(!valid_endpoint_name(&"a".repeat(MAX_ENDPOINT_NAME_LEN + 1)));
    }
}
