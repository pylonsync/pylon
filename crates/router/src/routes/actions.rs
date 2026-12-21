//! `/api/actions/<name>` — server-validated action invocations.
//!
//! Validates against the manifest action definition (required input
//! fields, types) and runs the policy check first. The action body
//! itself is a stub that echoes input + executed: true — actual
//! action execution is wired up by the runtime layer.

use crate::{json_error, json_error_safe, json_error_with_hint, RouterContext};
use pylon_http::HttpMethod;

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    let action_name = url.strip_prefix("/api/actions/")?;
    let action_name = action_name.split('?').next().unwrap_or(action_name);
    if method != HttpMethod::Post {
        return Some((
            405,
            json_error("METHOD_NOT_ALLOWED", "Actions require POST"),
        ));
    }

    let input: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => {
            return Some((
                400,
                json_error_safe(
                    "INVALID_JSON",
                    "Invalid request body",
                    &format!("Invalid JSON: {e}"),
                ),
            ));
        }
    };

    let policy_check = ctx
        .policy_engine
        .check_action(action_name, ctx.auth_ctx, Some(&input));
    if !policy_check.is_allowed() {
        if let pylon_policy::PolicyResult::Denied {
            policy_name,
            reason,
        } = policy_check
        {
            // Don't leak the raw allow expression to the client — it
            // reveals role names, field names, and the access-control
            // model. Log server-side so operators can debug.
            tracing::warn!(
                "[policy] action \"{action_name}\" denied by \"{policy_name}\": {reason}"
            );
            return Some((403, json_error("POLICY_DENIED", "Access denied by policy")));
        }
    }

    let manifest = ctx.store.manifest();
    let action_def = manifest.actions.iter().find(|a| a.name == action_name);
    if action_def.is_none() {
        let available: Vec<&str> = manifest.actions.iter().map(|a| a.name.as_str()).collect();
        return Some((
            404,
            json_error_with_hint(
                "ACTION_NOT_FOUND",
                &format!("Unknown action: \"{action_name}\""),
                &format!("Available actions: [{}]", available.join(", ")),
            ),
        ));
    }
    let action_def = action_def.unwrap();

    let input_obj = input.as_object();
    for field in &action_def.input {
        let value = input_obj.and_then(|o| o.get(&field.name));
        // The same rule as validateArgs in @pylonsync/functions: an
        // optional field may be omitted, and null is a value only for a
        // field whose validator accepts it. The SDK marks such a field
        // `nullable` (v.union(T, v.null()), v.any, v.json, v.null, a union
        // with one of them). A manifest from an older SDK has no marks.
        if let Some(message) =
            value.and_then(|v| null_input_error(field, v, action_def.nullable_inputs))
        {
            return Some((400, json_error("INVALID_ARGS", &message)));
        }
        if !field.optional {
            let has_field = value.is_some();
            if !has_field {
                let required: Vec<String> = action_def
                    .input
                    .iter()
                    .filter(|f| !f.optional)
                    .map(|f| format!("{}: {}", f.name, f.field_type))
                    .collect();
                return Some((
                    400,
                    json_error_with_hint(
                        "ACTION_MISSING_INPUT",
                        &format!(
                            "Required input field \"{}\" (type: {}) is missing for action \"{}\"",
                            field.name, field.field_type, action_name
                        ),
                        &format!("Required fields: [{}]", required.join(", ")),
                    ),
                ));
            }
        }
    }

    Some((
        200,
        serde_json::json!({
            "action": action_name,
            "input": input,
            "executed": true,
        })
        .to_string(),
    ))
}

/// The error for a `null` sent to a field whose type does not accept null,
/// or `None`. The message matches validateArgs in @pylonsync/functions.
/// `nullable_inputs` is [`pylon_kernel::ManifestAction::nullable_inputs`]:
/// without it the manifest does not say which `json` inputs accept null,
/// and they all do, as with the SDK that wrote it.
fn null_input_error(
    field: &pylon_kernel::ManifestField,
    value: &serde_json::Value,
    nullable_inputs: bool,
) -> Option<String> {
    if !value.is_null() || field.nullable {
        return None;
    }
    if field.field_type == "json" {
        if !nullable_inputs {
            return None;
        }
        // An array, object, literal or union validator: the manifest keeps
        // only "json", so the message can not name the validator.
        return Some(format!(
            "{}: expected a value, got null (add v.null() to the validator to allow null)",
            field.name
        ));
    }
    let (expected, source) = match field.field_type.as_str() {
        "int" => ("int", "v.int()".to_string()),
        "float" => ("number", "v.number()".to_string()),
        "bool" => ("boolean", "v.boolean()".to_string()),
        t if t.starts_with("id(") => {
            let table = t.trim_start_matches("id(").trim_end_matches(')');
            ("id", format!("v.id({table:?})"))
        }
        _ => ("string", "v.string()".to_string()),
    };
    Some(format!(
        "{}: expected {expected}, got null (use v.union({source}, v.null()) to allow null)",
        field.name
    ))
}

#[cfg(test)]
mod tests {
    use super::null_input_error;
    use serde_json::json;

    fn field(name: &str, field_type: &str, optional: bool) -> pylon_kernel::ManifestField {
        serde_json::from_value(
            json!({ "name": name, "type": field_type, "optional": optional, "unique": false }),
        )
        .unwrap()
    }

    fn nullable(name: &str, field_type: &str, optional: bool) -> pylon_kernel::ManifestField {
        serde_json::from_value(json!({
            "name": name, "type": field_type, "optional": optional, "unique": false,
            "nullable": true,
        }))
        .unwrap()
    }

    #[test]
    fn null_is_a_value_for_a_nullable_typed_field() {
        assert_eq!(
            null_input_error(
                &nullable("assigneeId", "id(User)", false),
                &json!(null),
                true
            ),
            None
        );
        assert_eq!(
            null_input_error(&nullable("dueAt", "datetime", true), &json!(null), true),
            None
        );
    }

    #[test]
    fn null_is_not_a_value_for_an_optional_typed_field() {
        assert_eq!(
            null_input_error(&field("title", "string", true), &json!(null), true).as_deref(),
            Some("title: expected string, got null (use v.union(v.string(), v.null()) to allow null)")
        );
        assert_eq!(
            null_input_error(&field("owner", "id(User)", true), &json!(null), true).as_deref(),
            Some("owner: expected id, got null (use v.union(v.id(\"User\"), v.null()) to allow null)")
        );
    }

    #[test]
    fn null_is_a_value_only_for_a_nullable_json_field() {
        // v.any(), v.json(), or a union with v.null(): the SDK marks it nullable.
        assert_eq!(
            null_input_error(&nullable("note", "json", true), &json!(null), true),
            None
        );
        // v.array(...) or v.object({...}): not nullable.
        assert_eq!(
            null_input_error(&field("items", "json", false), &json!(null), true).as_deref(),
            Some("items: expected a value, got null (add v.null() to the validator to allow null)")
        );
        assert_eq!(
            null_input_error(&field("title", "string", true), &json!("x"), true),
            None
        );
    }

    #[test]
    fn a_manifest_from_an_older_sdk_accepts_null_for_every_json_field() {
        // That SDK wrote v.any(), v.json() and v.null() as json with no
        // nullable mark, and left out nullableInputs.
        assert_eq!(
            null_input_error(&field("note", "json", false), &json!(null), false),
            None
        );
        // Typed fields keep the rule: null was never a string.
        assert_eq!(
            null_input_error(&field("title", "string", true), &json!(null), false).as_deref(),
            Some("title: expected string, got null (use v.union(v.string(), v.null()) to allow null)")
        );
    }

    #[test]
    fn nullable_inputs_is_read_from_the_manifest() {
        let old: pylon_kernel::ManifestAction =
            serde_json::from_value(json!({ "name": "a", "input": [] })).unwrap();
        assert!(!old.nullable_inputs);
        let new: pylon_kernel::ManifestAction =
            serde_json::from_value(json!({ "name": "a", "input": [], "nullableInputs": true }))
                .unwrap();
        assert!(new.nullable_inputs);
    }

    #[test]
    fn an_int_field_names_int_as_validate_args_does() {
        assert_eq!(
            null_input_error(&field("count", "int", false), &json!(null), true).as_deref(),
            Some("count: expected int, got null (use v.union(v.int(), v.null()) to allow null)")
        );
    }
}
