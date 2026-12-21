//! Parse the `$order` value of a query filter.
//!
//! `$order` takes one of two forms:
//!
//! - An object with one field: `{ "createdAt": "desc" }`.
//! - An array of one-field objects, in sort priority:
//!   `[{ "startsAt": "asc" }, { "id": "asc" }]`.
//!
//! An object with more than one field is rejected. The filter arrives as a
//! `serde_json::Map` without `preserve_order`, which sorts its keys, so the
//! order the caller wrote is already gone when the store reads it.
//!
//! Every store (SQLite, Postgres, D1) and the router's public-field check
//! read `$order` through [`parse_order`], so they accept and reject the same
//! values.

use serde_json::Value;

use crate::errors::INVALID_ORDER;

/// The direction of one sort term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderDirection {
    Asc,
    Desc,
}

impl OrderDirection {
    /// The SQL for this direction, with the place of NULL stated: after
    /// every value in ascending order, before every value in descending
    /// order. That is the Postgres default and the client comparator's
    /// order. SQLite (and D1) put NULL first in ascending order by default.
    pub fn sql(self) -> &'static str {
        match self {
            OrderDirection::Asc => "ASC NULLS LAST",
            OrderDirection::Desc => "DESC NULLS FIRST",
        }
    }
}

/// One field of an `$order`, with its direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderTerm {
    pub field: String,
    pub direction: OrderDirection,
}

/// Why an `$order` value was rejected. `code` is always
/// [`INVALID_ORDER`](crate::errors::INVALID_ORDER).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderError {
    pub code: &'static str,
    pub message: String,
}

impl OrderError {
    fn new(message: String) -> Self {
        Self {
            code: INVALID_ORDER,
            message,
        }
    }
}

const ARRAY_FORM: &str = r#"[{ "a": "asc" }, { "b": "desc" }]"#;

/// Parse an `$order` value into its sort terms, highest priority first.
///
/// `null`, `{}` and `[]` give no terms. Field names are not checked against
/// the entity here; each store validates them against its own columns.
pub fn parse_order(value: &Value) -> Result<Vec<OrderTerm>, OrderError> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Object(map) => match map.len() {
            0 => Ok(Vec::new()),
            1 => {
                let (field, dir) = map.iter().next().expect("one entry");
                Ok(vec![term(field, dir)?])
            }
            n => Err(OrderError::new(format!(
                "$order names {n} fields in one object, and an object does not keep its \
                 field order. Use an array with one field per element, highest priority \
                 first: {ARRAY_FORM}."
            ))),
        },
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| match item.as_object() {
                Some(map) if map.len() == 1 => {
                    let (field, dir) = map.iter().next().expect("one entry");
                    term(field, dir)
                }
                _ => Err(OrderError::new(format!(
                    "$order[{index}] must be an object with exactly one field, like \
                     {{ \"createdAt\": \"desc\" }}."
                ))),
            })
            .collect(),
        _ => Err(OrderError::new(format!(
            "$order must be an object with one field, like {{ \"createdAt\": \"desc\" }}, \
             or an array of them: {ARRAY_FORM}."
        ))),
    }
}

fn term(field: &str, dir: &Value) -> Result<OrderTerm, OrderError> {
    let direction = match dir.as_str() {
        Some("asc" | "ASC") => OrderDirection::Asc,
        Some("desc" | "DESC") => OrderDirection::Desc,
        _ => {
            return Err(OrderError::new(format!(
                "$order.{field} must be \"asc\" or \"desc\", not {dir}."
            )))
        }
    };
    Ok(OrderTerm {
        field: field.to_string(),
        direction,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields(value: Value) -> Vec<(String, OrderDirection)> {
        parse_order(&value)
            .unwrap()
            .into_iter()
            .map(|t| (t.field, t.direction))
            .collect()
    }

    #[test]
    fn a_single_field_object_gives_one_term() {
        assert_eq!(
            fields(json!({ "createdAt": "desc" })),
            vec![("createdAt".to_string(), OrderDirection::Desc)]
        );
    }

    #[test]
    fn the_array_form_keeps_its_element_order() {
        // `startsAt` sorts after `id` alphabetically. The array keeps it first.
        assert_eq!(
            fields(json!([{ "startsAt": "asc" }, { "id": "desc" }])),
            vec![
                ("startsAt".to_string(), OrderDirection::Asc),
                ("id".to_string(), OrderDirection::Desc),
            ]
        );
    }

    #[test]
    fn empty_and_null_give_no_terms() {
        assert!(fields(json!(null)).is_empty());
        assert!(fields(json!({})).is_empty());
        assert!(fields(json!([])).is_empty());
    }

    #[test]
    fn upper_case_directions_are_accepted() {
        assert_eq!(
            fields(json!([{ "a": "ASC" }, { "b": "DESC" }])),
            vec![
                ("a".to_string(), OrderDirection::Asc),
                ("b".to_string(), OrderDirection::Desc),
            ]
        );
    }

    #[test]
    fn a_multi_field_object_is_rejected_with_the_array_form() {
        let err = parse_order(&json!({ "startsAt": "asc", "id": "asc" })).unwrap_err();
        assert_eq!(err.code, "INVALID_ORDER");
        assert!(err.message.contains("2 fields"), "{}", err.message);
        assert!(err.message.contains(ARRAY_FORM), "{}", err.message);
    }

    #[test]
    fn array_elements_must_have_exactly_one_field() {
        for bad in [
            json!([{ "a": "asc", "b": "asc" }]),
            json!([{}]),
            json!(["a"]),
            json!([null]),
        ] {
            let err = parse_order(&bad).unwrap_err();
            assert_eq!(err.code, "INVALID_ORDER", "{bad}");
            assert!(err.message.contains("$order[0]"), "{bad}: {}", err.message);
        }
    }

    #[test]
    fn other_value_types_are_rejected() {
        for bad in [json!("createdAt"), json!(1), json!(true)] {
            assert_eq!(parse_order(&bad).unwrap_err().code, "INVALID_ORDER");
        }
    }

    #[test]
    fn directions_other_than_asc_and_desc_are_rejected() {
        for bad in [
            json!({ "a": "DROP TABLE User" }),
            json!({ "a": "descending" }),
            json!({ "a": -1 }),
            json!({ "a": null }),
            json!([{ "a": "Desc" }]),
        ] {
            let err = parse_order(&bad).unwrap_err();
            assert_eq!(err.code, "INVALID_ORDER", "{bad}");
            assert!(err.message.contains("$order.a"), "{bad}: {}", err.message);
        }
    }
}
