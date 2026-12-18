//! Central, read-only JSON Schema validation for tool arguments
//! (plan P1-7).
//!
//! Every production dispatch path validates the parsed arguments
//! against the called agent's [`Agent::parameters_schema`] **before**
//! `requires_confirmation`, permission overrides, pending-approval
//! creation or [`Agent::invoke`], so malformed or hallucinated
//! arguments become a recoverable tool error instead of reaching
//! confirmation logic or side effects. The validator never mutates
//! the arguments, and raw argument values, raw JSON and schema dumps
//! never leave this module (AGENTS.md §6).

use serde_json::Value;

use crate::agents::{Agent, AgentError};

/// Enough signal for the model to correct itself without flooding
/// the tool result.
const MAX_REPORTED_ERRORS: usize = 3;

/// Cap on the error portion of the summary; the recovery instruction
/// is appended after truncation so the model always gets it.
const MAX_SUMMARY_CHARS: usize = 240;

/// Validate `args` against the agent's [`Agent::parameters_schema`].
///
/// The top level must be a JSON object; the schema compiles offline
/// (invalid schemas and external `$ref`s fail closed with
/// [`AgentError::AgentFailed`]); instance mismatches return
/// [`AgentError::InvalidArguments`] carrying the bounded, redacted
/// summary from [`safe_summary`]. `args` is never mutated.
pub fn validate_agent_args(agent: &dyn Agent, args: &Value) -> Result<(), AgentError> {
    if !args.is_object() {
        return Err(AgentError::InvalidArguments(
            "tool arguments must be a single JSON object".to_string(),
        ));
    }
    let validator = compile_schema(&agent.parameters_schema()).map_err(|keyword| {
        // The schema is server-side (registered agent), never
        // model-supplied: a compile failure is an operator bug, not
        // something the LLM can fix by retrying.
        AgentError::AgentFailed(format!(
            "`{}` advertises a parameters schema the validator cannot compile; \
             the call was refused (keyword: {keyword})",
            agent.name()
        ))
    })?;
    let errors: Vec<jsonschema::ValidationError> = validator
        .iter_errors(args)
        .take(MAX_REPORTED_ERRORS)
        .collect();
    if errors.is_empty() {
        return Ok(());
    }
    Err(AgentError::InvalidArguments(safe_summary(
        agent.name(),
        &errors,
    )))
}

/// Compile a schema with retrieval disabled.
///
/// `offline()` refuses every `$ref` that is not an in-document
/// pointer (`#/$defs/…`), so a hostile or broken remote schema (MCP
/// `inputSchema`) fails closed instead of triggering network I/O
/// from a validation path. The retriever refuses synchronously, so
/// this is safe from async contexts.
fn compile_schema(schema: &Value) -> Result<jsonschema::Validator, String> {
    jsonschema::options()
        .offline()
        .build(schema)
        .map_err(|e| e.kind().keyword().to_string())
}

/// Format validation failures into a bounded, redacted message.
///
/// Only safe components are echoed: the tool name, schema-declared
/// property paths (JSON Pointer into the instance — declared keys and
/// array indices only) and the failed keyword names. The `required`
/// failure additionally names the missing property; that name comes
/// from the schema's own `required` array, so it is schema-declared
/// and safe. Raw argument values, unknown model-supplied keys and the
/// validator's `Display` output (which echoes the rejected instance)
/// are never included.
fn safe_summary(tool: &str, errors: &[jsonschema::ValidationError]) -> String {
    let parts: Vec<String> = errors
        .iter()
        .map(|err| {
            let path = err.instance_path();
            let path = if path.is_empty() {
                "<arguments>"
            } else {
                path.as_str()
            };
            let keyword = err.kind().keyword();
            let detail = match err.kind() {
                jsonschema::error::ValidationErrorKind::Required { property } => property
                    .as_str()
                    .map(|p| format!(" missing `{p}`"))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            format!("`{path}` failed `{keyword}`{detail}")
        })
        .collect();
    let joined = parts.join("; ");
    let bounded = if joined.chars().count() > MAX_SUMMARY_CHARS {
        let cut: String = joined.chars().take(MAX_SUMMARY_CHARS).collect();
        format!("{cut}…")
    } else {
        joined
    };
    format!(
        "`{tool}` arguments do not match the tool schema: {bounded}. \
         Correct the arguments and call `{tool}` again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentRegistry, ConfirmationDecision, UserContext};
    use async_trait::async_trait;
    use serde_json::json;

    struct StubAgent {
        name: &'static str,
        schema: Value,
    }

    #[async_trait]
    impl Agent for StubAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters_schema(&self) -> Value {
            self.schema.clone()
        }
        async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
            Ok("{}".into())
        }
        fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
            ConfirmationDecision::Allow
        }
    }

    fn stub(name: &'static str, schema: Value) -> StubAgent {
        StubAgent { name, schema }
    }

    #[test]
    fn valid_object_accepted_unchanged() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
            }),
        );
        let args = json!({"name": "x"});
        let before = args.clone();
        assert!(validate_agent_args(&agent, &args).is_ok());
        assert_eq!(args, before, "validator must not mutate args");
    }

    #[test]
    fn non_object_top_level_rejected() {
        let agent = stub("t", json!({"type": "object"}));
        for bad in [json!(null), json!([]), json!("s"), json!(42)] {
            let err = validate_agent_args(&agent, &bad).unwrap_err();
            assert!(matches!(err, AgentError::InvalidArguments(_)), "{bad:?}");
        }
    }

    #[test]
    fn missing_required_property() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {"location": {"type": "string"}},
                "required": ["location"],
            }),
        );
        let err = validate_agent_args(&agent, &json!({})).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("required"), "{msg}");
        assert!(msg.contains("location"), "{msg}");
    }

    #[test]
    fn wrong_scalar_type_including_string_vs_integer() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {"n": {"type": "integer"}, "s": {"type": "string"}},
            }),
        );
        assert!(validate_agent_args(&agent, &json!({"n": 1, "s": "a"})).is_ok());
        assert!(validate_agent_args(&agent, &json!({"n": "1"})).is_err());
        assert!(validate_agent_args(&agent, &json!({"s": 1})).is_err());
    }

    #[test]
    fn additional_properties_false_rejects_undeclared_key() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {"a": {"type": "string"}},
                "additionalProperties": false,
            }),
        );
        assert!(validate_agent_args(&agent, &json!({"a": "x"})).is_ok());
        let err = validate_agent_args(&agent, &json!({"a": "x", "b": "y"})).unwrap_err();
        // The undeclared key name came from the model — it must not
        // appear in the error (AGENTS.md §6 posture).
        let msg = err.to_string();
        assert!(msg.contains("additionalProperties"), "{msg}");
        assert!(!msg.contains("\"b\"") && !msg.contains("`b`"), "{msg}");
    }

    #[test]
    fn nested_object_and_array_item_failures() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {
                    "inner": {
                        "type": "object",
                        "properties": {"x": {"type": "integer"}},
                        "required": ["x"],
                    },
                    "list": {"type": "array", "items": {"type": "string"}},
                },
            }),
        );
        assert!(validate_agent_args(&agent, &json!({"inner": {"x": 1}, "list": ["a"]})).is_ok());
        let err = validate_agent_args(&agent, &json!({"inner": {}, "list": ["a", 2]})).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("/inner"), "{msg}");
        assert!(msg.contains("/list/1"), "{msg}");
    }

    #[test]
    fn enum_minimum_maximum_min_max_length_pattern() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {
                    "e": {"enum": ["a", "b"]},
                    "n": {"type": "integer", "minimum": 1, "maximum": 10},
                    "s": {"type": "string", "minLength": 2, "maxLength": 4},
                    "p": {"type": "string", "pattern": "^[a-z]+$"},
                },
            }),
        );
        assert!(
            validate_agent_args(&agent, &json!({"e": "a", "n": 5, "s": "ab", "p": "abc"})).is_ok()
        );
        assert!(validate_agent_args(&agent, &json!({"e": "c"})).is_err());
        assert!(validate_agent_args(&agent, &json!({"n": 0})).is_err());
        assert!(validate_agent_args(&agent, &json!({"n": 11})).is_err());
        assert!(validate_agent_args(&agent, &json!({"s": "a"})).is_err());
        assert!(validate_agent_args(&agent, &json!({"s": "abcde"})).is_err());
        assert!(validate_agent_args(&agent, &json!({"p": "ABC"})).is_err());
    }

    #[test]
    fn combinators_and_local_ref() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {
                    "any": {"anyOf": [{"type": "string"}, {"type": "integer"}]},
                    "all": {"allOf": [{"type": "string"}, {"minLength": 2}]},
                    "one": {"oneOf": [{"type": "integer"}, {"type": "boolean"}]},
                    "not": {"not": {"type": "null"}},
                    "ref": {"$ref": "#/$defs/pos"},
                },
                "$defs": {"pos": {"type": "integer", "minimum": 1}},
            }),
        );
        assert!(
            validate_agent_args(
                &agent,
                &json!({"any": 1, "all": "ab", "one": true, "not": 5, "ref": 2})
            )
            .is_ok()
        );
        assert!(validate_agent_args(&agent, &json!({"any": true})).is_err());
        assert!(validate_agent_args(&agent, &json!({"all": "a"})).is_err());
        // `oneOf` matches neither branch; `not` rejects null.
        assert!(validate_agent_args(&agent, &json!({"one": "x"})).is_err());
        assert!(validate_agent_args(&agent, &json!({"not": null})).is_err());
        assert!(validate_agent_args(&agent, &json!({"ref": 0})).is_err());
    }

    #[test]
    fn invalid_schema_and_external_ref_fail_closed() {
        let bad_type = stub("t", json!({"type": "not-a-type"}));
        let err = validate_agent_args(&bad_type, &json!({})).unwrap_err();
        assert!(
            matches!(err, AgentError::AgentFailed(_)),
            "invalid schema must be AgentFailed, got {err:?}"
        );

        let http_ref = stub("t", json!({"$ref": "https://example.com/schema.json"}));
        let err = validate_agent_args(&http_ref, &json!({})).unwrap_err();
        assert!(matches!(err, AgentError::AgentFailed(_)), "{err:?}");

        let file_ref = stub("t", json!({"$ref": "file:///etc/passwd"}));
        assert!(matches!(
            validate_agent_args(&file_ref, &json!({})),
            Err(AgentError::AgentFailed(_))
        ));
    }

    #[test]
    fn defaults_not_inserted_and_no_coercion() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {
                    "n": {"type": "integer", "default": 7},
                    "s": {"type": "string"},
                },
            }),
        );
        // `default` is an annotation only: absent stays absent.
        let args = json!({"s": "x"});
        assert!(validate_agent_args(&agent, &args).is_ok());
        assert_eq!(args, json!({"s": "x"}));
        // No string→integer coercion.
        assert!(validate_agent_args(&agent, &json!({"n": "7"})).is_err());
    }

    #[test]
    fn secret_values_never_appear_in_error() {
        let agent = stub(
            "t",
            json!({
                "type": "object",
                "properties": {
                    "password": {"type": "string"},
                    "limit": {"type": "integer"},
                },
                "required": ["password", "limit"],
            }),
        );
        let err = validate_agent_args(
            &agent,
            &json!({"password": "do-not-leak", "limit": "wrong"}),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("do-not-leak"), "{msg}");
        assert!(!msg.contains("wrong"), "{msg}");
    }

    #[test]
    fn summary_capped_and_errors_capped() {
        // Many failing properties: at most MAX_REPORTED_ERRORS are
        // reported and the summary stays bounded.
        let props: serde_json::Map<String, Value> = (0..20)
            .map(|i| (format!("p{i:02}"), json!({"type": "integer"})))
            .collect();
        let agent = stub(
            "t",
            json!({"type": "object", "properties": props, "additionalProperties": false}),
        );
        let bad: Value = (0..20)
            .map(|i| (format!("p{i:02}"), json!("not-an-int")))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let err = validate_agent_args(&agent, &bad).unwrap_err();
        let msg = err.to_string();
        // The instruction tail survives; the error portion is capped.
        assert!(msg.contains("Correct the arguments"), "{msg}");
        assert!(msg.chars().count() < MAX_SUMMARY_CHARS + 200, "{msg}");
    }

    #[test]
    fn empty_schema_accepts_any_object() {
        let agent = stub("t", json!({"type": "object", "properties": {}}));
        assert!(validate_agent_args(&agent, &json!({"anything": [1, 2]})).is_ok());
    }

    #[test]
    fn registry_schemas_all_compile() {
        // Plan P1-7 phase 1: every descriptor-built agent's schema
        // must compile under the offline validator — a schema that
        // cannot compile would fail closed at dispatch time.
        let mut cfgs = crate::config::AgentConfigs::default();
        #[cfg(feature = "local-fs-agent")]
        {
            cfgs.local_fs.allowed_roots = vec![std::env::temp_dir()];
        }
        #[cfg(feature = "stock-agent")]
        {
            cfgs.stock.api_key = "schema-compile-test-key".to_string();
        }
        #[cfg(feature = "spec-write-agent")]
        {
            cfgs.sandboxes.sandbox_enabled = true;
        }
        let pool = crate::egress::EgressPool::new();
        let mut compiled = 0;
        for d in crate::agents::AGENT_DESCRIPTORS {
            let Ok(agent) = (d.build)(&cfgs, &pool) else {
                continue;
            };
            let schema = agent.parameters_schema();
            compile_schema(&schema).unwrap_or_else(|keyword| {
                panic!(
                    "descriptor `{}` advertises a schema that does not compile (keyword: {keyword})",
                    d.id
                )
            });
            compiled += 1;
        }
        assert!(compiled > 0, "no descriptor built under these features");
    }

    #[test]
    fn registry_lookup_matches_validator() {
        // Sanity: the registry's own `get` path and the validator
        // agree on a registered agent.
        let mut reg = AgentRegistry::empty();
        reg.push_agent(stub("demo", json!({"type": "object", "required": ["q"]})));
        let agent = reg.get("demo").expect("registered");
        assert!(validate_agent_args(agent.as_ref(), &json!({"q": 1})).is_ok());
        assert!(validate_agent_args(agent.as_ref(), &json!({})).is_err());
    }
}
