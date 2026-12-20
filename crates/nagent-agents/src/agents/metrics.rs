//! `query_metrics` — ask-your-metrics (HL13).
//!
//! Read-only PromQL queries over the CALLER's own Prometheus /
//! VictoriaMetrics stack. Endpoints and mTLS material are per-user
//! vault config (service `metrics`, decision §7-13): this module
//! never reads an operator URL — `[agents.metrics]` only carries the
//! egress policy (allowlist, caps), unioned with each endpoint's own
//! `host_allowlist` and re-checked at call time by the egress layer
//! (fail-closed, same posture as the MCP agent).
//!
//! The agent issues GETs only (`/api/v1/query`,
//! `/api/v1/query_range`, `/api/v1/label/__name__/values`); the
//! response body is capped by `[agents.metrics].max_response_bytes`
//! and reduced to a compact top-N summary before it reaches the LLM.

use async_trait::async_trait;
use secrecy::ExposeSecret;
use serde_json::{Value, json};

use crate::MetricsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::egress::{EgressClient, EgressConfig, EgressError, EgressTlsMaterial};
use crate::metrics_endpoints::{DEFAULT_ENDPOINT_NAME, EndpointDef, parse_endpoints};

/// Top-N series kept in a query summary (the full result set stays
/// on the metrics endpoint; the LLM only needs the extremes).
const SUMMARY_TOP_N: usize = 20;

/// Cap on the `list_metrics` name dump.
const LIST_METRICS_CAP: usize = 200;

/// One endpoint resolved for the calling user: the wire target plus
/// the TLS material and allowlist the egress client is built with.
/// The PEM material lives in `SecretString`-backed bytes and is never
/// logged, formatted into an error, or echoed (AGENTS.md §6).
pub struct ResolvedEndpoint {
    pub name: String,
    pub base_url: String,
    pub host_allowlist: Vec<String>,
    pub tls: EgressTlsMaterial,
}

impl std::fmt::Debug for ResolvedEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedEndpoint")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("host_allowlist", &self.host_allowlist)
            .field(
                "tls",
                &if self.tls.is_empty() {
                    "none"
                } else {
                    "<redacted>"
                },
            )
            .finish()
    }
}

impl ResolvedEndpoint {
    /// Operator allowlist UNION the endpoint's own — the effective
    /// policy the egress client enforces at call time.
    fn effective_allowlist(&self, cfg: &MetricsAgentConfig) -> Vec<String> {
        let mut allowlist = cfg.allowlist.clone();
        allowlist.extend(self.host_allowlist.iter().cloned());
        allowlist
    }
}

fn tls_material(def: &EndpointDef) -> EgressTlsMaterial {
    EgressTlsMaterial {
        ca_cert_pem: def
            .ca_cert
            .as_ref()
            .map(|s| s.expose_secret().as_bytes().to_vec()),
        client_cert_pem: def
            .client_cert
            .as_ref()
            .map(|s| s.expose_secret().as_bytes().to_vec()),
        client_key_pem: def
            .client_key
            .as_ref()
            .map(|s| s.expose_secret().as_bytes().to_vec()),
    }
}

/// Read + parse the `metrics.endpoints` vault blob. A missing field
/// yields an empty list; an unparsable blob yields an
/// `AgentError::InvalidArguments` that names the key at fault, never
/// the blob or the PEM material (AGENTS.md §6).
pub async fn vault_endpoint_defs(
    ctx: &UserContext,
    cfg: &MetricsAgentConfig,
) -> Result<Vec<EndpointDef>, AgentError> {
    match ctx.secret("metrics", "endpoints").await {
        Ok(Some(blob)) => parse_endpoints(blob.expose_secret(), cfg.max_endpoints)
            .map_err(|e| AgentError::InvalidArguments(e.to_string())),
        Ok(None) => Ok(Vec::new()),
        Err(AgentError::CredentialsMissing { .. }) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The `metrics.default_endpoint` vault field, when set and
/// non-empty.
pub async fn vault_default_endpoint_name(ctx: &UserContext) -> Option<String> {
    match ctx.secret("metrics", "default_endpoint").await {
        Ok(Some(v)) => {
            let s = v.expose_secret().trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
        _ => None,
    }
}

/// Resolve the endpoint a `query_metrics` call targets. Order:
/// explicit `endpoint` arg (a name in `metrics.endpoints`) → the
/// `default_endpoint` field → the `base_url` field endpoint named
/// `"default"`. Unknown names error with the list of configured
/// NAMES — never the material. Fail-closed first: when the operator
/// allowlist is empty and `allow_public` is false, per-user
/// endpoints are refused (MCP posture).
pub async fn resolve_endpoint(
    ctx: &UserContext,
    cfg: &MetricsAgentConfig,
    endpoint_arg: Option<&str>,
) -> Result<ResolvedEndpoint, AgentError> {
    if cfg.allowlist.is_empty() && !cfg.allow_public {
        return Err(AgentError::SandboxDenied(
            "metrics: no [agents.metrics].allowlist configured, per-user metrics endpoints \
             are refused"
                .into(),
        ));
    }
    let defs = vault_endpoint_defs(ctx, cfg).await?;
    let default_name = vault_default_endpoint_name(ctx)
        .await
        .unwrap_or_else(|| DEFAULT_ENDPOINT_NAME.to_string());
    let name = endpoint_arg.unwrap_or(default_name.as_str()).to_string();
    if let Some(def) = defs.iter().find(|d| d.name == name) {
        return Ok(ResolvedEndpoint {
            name: def.name.clone(),
            base_url: def.base_url.clone(),
            host_allowlist: def.host_allowlist.clone(),
            tls: tls_material(def),
        });
    }
    if name == default_name {
        let base_url = match ctx.secret("metrics", "base_url").await? {
            Some(v) => v.expose_secret().trim().to_string(),
            None => String::new(),
        };
        if base_url.is_empty() {
            return Err(AgentError::CredentialsMissing {
                service: "metrics".to_string(),
                field: "base_url".to_string(),
            });
        }
        match url::Url::parse(&base_url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => {}
            _ => {
                return Err(AgentError::InvalidArguments(
                    "the `metrics.base_url` field must be an absolute http(s) URL; re-save it \
                     in Settings → Integrations"
                        .into(),
                ));
            }
        }
        return Ok(ResolvedEndpoint {
            name,
            base_url,
            host_allowlist: Vec::new(),
            tls: EgressTlsMaterial::default(),
        });
    }
    let mut known: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
    if ctx
        .secret("metrics", "base_url")
        .await
        .ok()
        .flatten()
        .is_some()
    {
        known.push(default_name);
    }
    Err(AgentError::InvalidArguments(format!(
        "unknown metrics endpoint `{name}` (configured endpoints: {})",
        if known.is_empty() {
            "none — add one in Settings → Integrations → Metrics".to_string()
        } else {
            known.join(", ")
        }
    )))
}

/// Build the egress client for a resolved endpoint: the effective
/// allowlist (operator UNION per-endpoint) plus the vault-sourced
/// TLS material. A partial material (cert without key, …) fails with
/// an error naming the endpoint — never the PEM (AGENTS.md §6).
fn build_client(
    resolved: &ResolvedEndpoint,
    cfg: &MetricsAgentConfig,
) -> Result<EgressClient, AgentError> {
    let egress_cfg = EgressConfig {
        timeout_ms: cfg.timeout_ms,
        allow_public: cfg.allow_public,
        allowlist: resolved.effective_allowlist(cfg),
        max_bytes: cfg.max_response_bytes,
        ..EgressConfig::default()
    };
    EgressClient::new_with_tls(egress_cfg, resolved.tls.clone())
        .map_err(|e| AgentError::AgentFailed(format!("metrics endpoint `{}`: {e}", resolved.name)))
}

/// Minimal percent-encoder for the query string (same shape as the
/// weather agent's: unreserved chars pass, everything else becomes a
/// `%XX` triplet, spaces become `+`). PromQL carries braces, quotes,
/// spaces and operators — all must be encoded.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn map_egress(err: EgressError, endpoint: &str) -> AgentError {
    match err {
        // The plan's redaction rule: a non-2xx surfaces the STATUS
        // only — the upstream body is dropped, it may echo the query
        // or internal topology back.
        EgressError::Upstream { status, .. } => AgentError::AgentFailed(format!(
            "metrics endpoint `{endpoint}` returned HTTP {status}"
        )),
        EgressError::NotInAllowlist { host } => AgentError::SandboxDenied(format!(
            "host `{host}` is not in the metrics allowlist (operator [agents.metrics].allowlist \
             or the endpoint's own host_allowlist)"
        )),
        EgressError::DisallowedAddress { host, .. } => AgentError::SandboxDenied(format!(
            "host `{host}` resolves to a disallowed address for metrics queries"
        )),
        EgressError::CircuitOpen(host) => AgentError::AgentFailed(format!(
            "metrics endpoint `{endpoint}` host `{host}` is cooling down after repeated \
             failures — retry shortly"
        )),
        EgressError::TlsMaterial(msg) => {
            AgentError::AgentFailed(format!("metrics endpoint `{endpoint}`: {msg}"))
        }
        EgressError::ResponseExceeded { budget } => AgentError::AgentFailed(format!(
            "metrics query response exceeded the configured cap (max_response_bytes={budget}); \
             narrow the query (shorter range, fewer series) or raise [agents.metrics].max_response_bytes"
        )),
        other => AgentError::AgentFailed(format!(
            "metrics query against endpoint `{endpoint}` failed: {other}"
        )),
    }
}

fn labels_of(metric: &Value) -> String {
    match metric.as_object() {
        Some(map) => map
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(","),
        None => String::new(),
    }
}

/// Reduce a Prometheus `data` envelope to a compact summary: the
/// top-N series by value for `vector`, sample count + last value for
/// `matrix`, the value itself for `scalar` / `string`.
fn summarize(data: &Value) -> Value {
    let result_type = data
        .get("resultType")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let result = data.get("result").cloned().unwrap_or(Value::Null);
    let items = result.as_array().cloned().unwrap_or_default();
    let total = items.len();
    let series: Vec<Value> = match result_type.as_str() {
        "vector" => items
            .iter()
            .take(SUMMARY_TOP_N)
            .map(|item| {
                let value = item.get("value");
                json!({
                    "labels": labels_of(item.get("metric").unwrap_or(&Value::Null)),
                    "timestamp": value.and_then(|v| v.get(0)).cloned().unwrap_or(Value::Null),
                    "value": value.and_then(|v| v.get(1)).cloned().unwrap_or(Value::Null),
                })
            })
            .collect(),
        "matrix" => items
            .iter()
            .take(SUMMARY_TOP_N)
            .map(|item| {
                let values = item
                    .get("values")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let last = values.last().cloned().unwrap_or(Value::Null);
                json!({
                    "labels": labels_of(item.get("metric").unwrap_or(&Value::Null)),
                    "samples": values.len(),
                    "last_timestamp": last.get(0).cloned().unwrap_or(Value::Null),
                    "last_value": last.get(1).cloned().unwrap_or(Value::Null),
                })
            })
            .collect(),
        "scalar" | "string" => vec![json!({ "value": result })],
        _ => vec![],
    };
    json!({
        "result_type": result_type,
        "series": series,
        "series_total": total,
        "truncated": total > series.len(),
    })
}

pub struct QueryMetricsAgent {
    cfg: MetricsAgentConfig,
}

impl QueryMetricsAgent {
    pub fn new(cfg: MetricsAgentConfig) -> Self {
        Self { cfg }
    }
}

crate::agents::agent_descriptor!(QueryMetricsAgent, "query_metrics", "metrics-agent", confirm: OnArgs, |cfgs, _pool| {
    Ok(Box::new(QueryMetricsAgent::new(cfgs.metrics.clone())))
});

#[async_trait]
impl Agent for QueryMetricsAgent {
    fn name(&self) -> &str {
        "query_metrics"
    }

    fn description(&self) -> &str {
        "Run a read-only PromQL query over the user's OWN metrics stack (Prometheus / \
         VictoriaMetrics). Translate the user's question to PromQL first. For \
         \"over time\" questions prefer a range query (`start` + `end` + `step`); for a \
         point-in-time value use `time` or omit it. NEVER invent metric names: when \
         unsure which metrics exist, call this agent with `list_metrics: true` first \
         and pick a name from the returned list. `endpoint` selects a named endpoint \
         from the user's configuration; omit it for the default. The response is capped \
         and summarized (top series by value)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "PromQL expression. Required unless `list_metrics` is true.",
                },
                "endpoint": {
                    "type": "string",
                    "description": "Name of a configured metrics endpoint; omit for the default.",
                },
                "time": {
                    "type": "string",
                    "description": "Evaluation timestamp for an instant query (RFC3339 or unix seconds).",
                },
                "start": {
                    "type": "string",
                    "description": "Range-query start (RFC3339, unix seconds, or a relative duration like 1h).",
                },
                "end": {
                    "type": "string",
                    "description": "Range-query end (same formats as `start`).",
                },
                "step": {
                    "type": "string",
                    "description": "Range-query step (e.g. `30s`, `5m`).",
                },
                "list_metrics": {
                    "type": "boolean",
                    "description": "When true, list the available metric names instead of running a query.",
                },
            },
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "metrics",
            "prometheus",
            "promql",
            "victoriametrics",
            "monitoring",
            "latency",
            "observability",
        ]
    }

    fn requires_confirmation(&self, _ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        let name = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ENDPOINT_NAME);
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`query_metrics` runs a read-only query against your metrics endpoint \
                 `{name}` — confirm to proceed"
            ),
        }
    }

    fn untrusted_output(&self) -> bool {
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let list_metrics = args
            .get("list_metrics")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if !list_metrics && query.is_none() {
            return Err(AgentError::InvalidArguments(
                "`query` is required unless `list_metrics` is true".into(),
            ));
        }
        let endpoint_arg = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved = resolve_endpoint(ctx, &self.cfg, endpoint_arg).await?;
        let client = build_client(&resolved, &self.cfg)?;

        let start = arg_str(&args, "start");
        let end = arg_str(&args, "end");
        let is_range = start.is_some() || end.is_some();
        if is_range && (start.is_none() || end.is_none()) {
            return Err(AgentError::InvalidArguments(
                "a range query needs both `start` and `end`".into(),
            ));
        }

        let (path, params): (&str, Vec<(String, String)>) = if list_metrics {
            ("/api/v1/label/__name__/values", Vec::new())
        } else if is_range {
            let mut params = vec![("query".to_string(), query.unwrap_or("").to_string())];
            if let Some(s) = start {
                params.push(("start".to_string(), s));
            }
            if let Some(e) = end {
                params.push(("end".to_string(), e));
            }
            if let Some(step) = arg_str(&args, "step") {
                params.push(("step".to_string(), step));
            }
            ("/api/v1/query_range", params)
        } else {
            let mut params = vec![("query".to_string(), query.unwrap_or("").to_string())];
            if let Some(t) = arg_str(&args, "time") {
                params.push(("time".to_string(), t));
            }
            ("/api/v1/query", params)
        };
        let url = format!(
            "{}{path}?{}",
            resolved.base_url.trim_end_matches('/'),
            params
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect::<Vec<_>>()
                .join("&")
        );

        let body = client
            .get(&url, None)
            .await
            .map_err(|e| map_egress(e, &resolved.name))?;
        let envelope: Value = serde_json::from_slice(&body).map_err(|_| {
            AgentError::AgentFailed(format!(
                "metrics endpoint `{}` returned a non-JSON body",
                resolved.name
            ))
        })?;
        if envelope.get("status").and_then(Value::as_str) != Some("success") {
            let upstream_error = envelope
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(AgentError::AgentFailed(format!(
                "metrics query rejected by `{}`: {}",
                resolved.name,
                upstream_error.chars().take(512).collect::<String>()
            )));
        }

        let result = if list_metrics {
            let names: Vec<Value> = envelope
                .get("data")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().take(LIST_METRICS_CAP).cloned().collect())
                .unwrap_or_default();
            let total = envelope
                .get("data")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            json!({
                "endpoint": resolved.name,
                "metrics": names,
                "metrics_total": total,
                "truncated": total > names.len(),
            })
        } else {
            let summary = summarize(envelope.get("data").unwrap_or(&Value::Null));
            json!({
                "endpoint": resolved.name,
                "query": query.unwrap_or(""),
                "range": is_range,
                "data": summary,
            })
        };
        Ok(json!({ "ok": true, "data": result }).to_string())
    }
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::SecretSource;
    use secrecy::SecretString;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const FAKE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nZmFrZQ==\n-----END PRIVATE KEY-----";
    const FAKE_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nZmFrZQ==\n-----END CERTIFICATE-----";

    struct UserSecrets {
        user_id: uuid::Uuid,
        fields: std::collections::HashMap<(String, String), String>,
    }

    #[async_trait::async_trait]
    impl SecretSource for UserSecrets {
        async fn fetch(
            &self,
            user_id: uuid::Uuid,
            service: &str,
            field: &str,
        ) -> Result<Option<SecretString>, AgentError> {
            if user_id != self.user_id || service != "metrics" {
                return Ok(None);
            }
            Ok(self
                .fields
                .get(&(service.to_string(), field.to_string()))
                .cloned()
                .map(SecretString::from))
        }
    }

    fn ctx_for(user_id: uuid::Uuid, fields: Vec<(&str, &str)>) -> UserContext {
        let mut map = std::collections::HashMap::new();
        for (k, v) in fields {
            map.insert(("metrics".to_string(), k.to_string()), v.to_string());
        }
        UserContext::new(
            user_id,
            Arc::new(crate::ServiceRegistry::empty()),
            Arc::new(UserSecrets {
                user_id,
                fields: map,
            }),
        )
    }

    fn cfg_with_allowlist(allowlist: &[&str]) -> MetricsAgentConfig {
        MetricsAgentConfig {
            allowlist: allowlist.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn endpoints_blob(entries: Value) -> String {
        entries.to_string()
    }

    fn blob_with(names: &[&str]) -> String {
        let entries: Vec<Value> = names
            .iter()
            .map(|n| json!({ "name": n, "base_url": "https://vm.example.com" }))
            .collect();
        endpoints_blob(json!(entries))
    }

    #[test]
    fn url_encode_percent_encodes_promql() {
        let encoded = url_encode("up{job=\"api\"} == 0");
        assert_eq!(encoded, "up%7Bjob%3D%22api%22%7D+%3D%3D+0");
        assert!(!encoded.contains('{') && !encoded.contains('"') && !encoded.contains(' '));
    }

    #[tokio::test]
    async fn fail_closed_without_operator_allowlist() {
        let user = uuid::Uuid::new_v4();
        let ctx = ctx_for(
            user,
            vec![
                ("base_url", "https://vm.example.com"),
                ("endpoints", &blob_with(&["prod"])),
            ],
        );
        let err = resolve_endpoint(&ctx, &MetricsAgentConfig::default(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        assert!(err.to_string().contains("[agents.metrics].allowlist"));
    }

    #[tokio::test]
    async fn unknown_endpoint_error_lists_names_never_material() {
        let user = uuid::Uuid::new_v4();
        let blob = endpoints_blob(json!([
            {
                "name": "prod",
                "base_url": "https://vm.example.com",
                "client_key": FAKE_KEY_PEM,
                "client_cert": FAKE_CERT_PEM,
                "ca_cert": FAKE_CERT_PEM
            }
        ]));
        let ctx = ctx_for(user, vec![("endpoints", &blob)]);
        let cfg = cfg_with_allowlist(&["vm.example.com"]);
        let err = resolve_endpoint(&ctx, &cfg, Some("nope"))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("nope") && msg.contains("prod"), "got {msg}");
        assert!(
            !msg.contains("PRIVATE KEY") && !msg.contains("ZmFrZQ=="),
            "AGENTS.md §6: the error must not carry PEM material; got {msg}"
        );
    }

    #[tokio::test]
    async fn partial_tls_material_error_names_endpoint_never_pem() {
        let user = uuid::Uuid::new_v4();
        let blob = endpoints_blob(json!([
            {
                "name": "mtls",
                "base_url": "https://vm.example.com",
                "client_cert": FAKE_CERT_PEM
            }
        ]));
        let ctx = ctx_for(user, vec![("endpoints", &blob)]);
        let cfg = cfg_with_allowlist(&["vm.example.com"]);
        let resolved = resolve_endpoint(&ctx, &cfg, Some("mtls")).await.unwrap();
        let err = build_client(&resolved, &cfg).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("mtls"), "got {msg}");
        assert!(
            !msg.contains("CERTIFICATE") && !msg.contains("ZmFrZQ=="),
            "the error must not carry PEM material; got {msg}"
        );
    }

    #[tokio::test]
    async fn wrong_user_never_sees_another_users_endpoints() {
        let user_a = uuid::Uuid::new_v4();
        // A's vault has its own endpoint; B's blob is invisible to A
        // (the resolver is keyed by user id).
        let ctx_a = ctx_for(user_a, vec![("endpoints", &blob_with(&["a-own"]))]);
        let cfg = cfg_with_allowlist(&["vm.example.com"]);
        let err = resolve_endpoint(&ctx_a, &cfg, Some("b-secret"))
            .await
            .unwrap_err();
        let msg = err.to_string();
        // The requested name is echoed (it is the caller's own
        // input); what must never leak is B's endpoint in the
        // configured-names list.
        let configured = msg.split("configured endpoints:").nth(1).unwrap_or("");
        assert!(
            configured.contains("a-own"),
            "A must only see its own names; got {msg}"
        );
        assert!(!configured.contains("b-secret"), "got {msg}");
        // A user with no vault rows at all gets CredentialsMissing
        // on the default endpoint, never B's data.
        let ctx_empty = ctx_for(uuid::Uuid::new_v4(), vec![]);
        let err = resolve_endpoint(&ctx_empty, &cfg, None).await.unwrap_err();
        assert!(
            matches!(err, AgentError::CredentialsMissing { .. }),
            "got {err:?}"
        );
    }

    /// Minimal HTTP/1.1 mock: records the raw request head and
    /// answers with `body`.
    async fn spawn_metrics_mock(body: String, recorded: Arc<Mutex<Vec<String>>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            recorded
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf).to_string());
            let _ = sock
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await;
            let _ = sock.shutdown().await;
        });
        format!("http://127.0.0.1:{}/", addr.port())
    }

    #[tokio::test]
    async fn invoke_only_ever_issues_get_and_summarizes() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let body = json!({
            "status": "success",
            "data": {
                "resultType": "vector",
                "result": [
                    { "metric": { "__name__": "up", "job": "api" }, "value": [1700000000, "1"] },
                    { "metric": { "__name__": "up", "job": "db" }, "value": [1700000000, "0"] }
                ]
            }
        })
        .to_string();
        let base = spawn_metrics_mock(body, Arc::clone(&recorded)).await;
        let user = uuid::Uuid::new_v4();
        let blob = endpoints_blob(json!([
            { "name": "local", "base_url": base }
        ]));
        let ctx = ctx_for(user, vec![("endpoints", &blob)]);
        let cfg = cfg_with_allowlist(&["127.0.0.1"]);
        let agent = QueryMetricsAgent::new(cfg);
        let out = agent
            .invoke(&ctx, json!({ "query": "up == 0", "endpoint": "local" }))
            .await
            .expect("query must succeed");
        let requests = recorded.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /api/v1/query?"),
            "only GET is ever issued; got {:?}",
            &requests[0][..requests[0].len().min(80)]
        );
        assert!(
            requests[0].contains("query=up+%3D%3D+0"),
            "PromQL must be URL-encoded; got {:?}",
            &requests[0][..requests[0].len().min(160)]
        );
        drop(requests);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["data"]["data"]["result_type"], "vector");
        assert_eq!(parsed["data"]["data"]["series_total"], 2);
        assert_eq!(parsed["data"]["endpoint"], "local");
    }

    #[tokio::test]
    async fn list_metrics_mode_hits_the_label_endpoint() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let body = json!({
            "status": "success",
            "data": ["up", "node_load1", "http_requests_total"]
        })
        .to_string();
        let base = spawn_metrics_mock(body, Arc::clone(&recorded)).await;
        let user = uuid::Uuid::new_v4();
        let ctx = ctx_for(user, vec![("base_url", &base)]);
        let cfg = cfg_with_allowlist(&["127.0.0.1"]);
        let agent = QueryMetricsAgent::new(cfg);
        let out = agent
            .invoke(&ctx, json!({ "list_metrics": true }))
            .await
            .expect("list_metrics must succeed");
        let requests = recorded.lock().unwrap();
        assert!(
            requests[0].starts_with("GET /api/v1/label/__name__/values"),
            "got {:?}",
            &requests[0][..requests[0].len().min(80)]
        );
        drop(requests);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["data"]["metrics_total"], 3);
        assert!(!parsed["data"]["truncated"].as_bool().unwrap());
    }

    #[tokio::test]
    async fn response_cap_rejects_huge_results() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        // Far above the 1024-byte floor of the egress config.
        let body = format!(
            "{{\"status\":\"success\",\"data\":{{\"resultType\":\"vector\",\"result\":[{}]}}}}",
            "x".repeat(4096)
        );
        let base = spawn_metrics_mock(body, Arc::clone(&recorded)).await;
        let user = uuid::Uuid::new_v4();
        let ctx = ctx_for(user, vec![("base_url", &base)]);
        let cfg = MetricsAgentConfig {
            allowlist: vec!["127.0.0.1".to_string()],
            max_response_bytes: 1024,
            ..Default::default()
        };
        let agent = QueryMetricsAgent::new(cfg);
        let err = agent
            .invoke(&ctx, json!({ "query": "up" }))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("exceeded the configured cap"),
            "got {err}"
        );
    }

    #[tokio::test]
    async fn range_query_uses_query_range_with_encoded_params() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let body = json!({
            "status": "success",
            "data": {
                "resultType": "matrix",
                "result": [
                    { "metric": { "__name__": "rate_x" }, "values": [[1, "1"], [2, "2.5"]] }
                ]
            }
        })
        .to_string();
        let base = spawn_metrics_mock(body, Arc::clone(&recorded)).await;
        let user = uuid::Uuid::new_v4();
        let ctx = ctx_for(user, vec![("base_url", &base)]);
        let cfg = cfg_with_allowlist(&["127.0.0.1"]);
        let agent = QueryMetricsAgent::new(cfg);
        let out = agent
            .invoke(
                &ctx,
                json!({ "query": "rate(http_total[5m])", "start": "1h", "end": "", "step": "30s" }),
            )
            .await;
        // `end: ""` is filtered out as empty → range rejected.
        assert!(
            matches!(out, Err(AgentError::InvalidArguments(_))),
            "got {out:?}"
        );
        let out = agent
            .invoke(
                &ctx,
                json!({ "query": "rate(http_total[5m])", "start": "1h", "end": "now", "step": "30s" }),
            )
            .await
            .expect("range query must succeed");
        let requests = recorded.lock().unwrap();
        assert!(
            requests[0].contains("/api/v1/query_range?"),
            "got {:?}",
            &requests[0][..requests[0].len().min(160)]
        );
        assert!(requests[0].contains("step=30s") && requests[0].contains("start=1h"));
        drop(requests);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["data"]["data"]["series"][0]["samples"], 2);
    }

    #[test]
    fn descriptor_id_feature_and_confirmation() {
        assert_eq!(QueryMetricsAgent::DESCRIPTOR.id, "query_metrics");
        assert_eq!(QueryMetricsAgent::DESCRIPTOR.feature, "metrics-agent");
        const { assert!(QueryMetricsAgent::DESCRIPTOR.untrusted_output) };
        let agent = QueryMetricsAgent::new(MetricsAgentConfig::default());
        let decision = agent.requires_confirmation(
            &crate::agents::UserContext::for_tests(
                uuid::Uuid::new_v4(),
                Arc::new(crate::ServiceRegistry::empty()),
            ),
            &json!({}),
        );
        assert!(
            matches!(decision, ConfirmationDecision::NeedsConfirmation { .. }),
            "every query confirms (hits the user's own infrastructure); got {decision:?}"
        );
    }
}
