//! Shared graph-query option handling for all storage adapters.

use crate::StorageError;

/// Build the parent filter before relation expansion.
/// Both limits remain upper bounds. The adapter applies the global query cap.
/// Non-object filters retain their existing behavior when no limit is supplied.
pub fn parent_filter(options: &serde_json::Value) -> serde_json::Value {
    let mut filter = options
        .get("where")
        .cloned()
        .unwrap_or(serde_json::json!({}));
    if let Some(limit) = options.get("limit").and_then(serde_json::Value::as_u64) {
        let nested_limit = filter.get("$limit").and_then(serde_json::Value::as_u64);
        let limit = nested_limit.map_or(limit, |nested| nested.min(limit));
        if !filter.is_object() {
            filter = serde_json::json!({});
        }
        filter["$limit"] = limit.into();
    }
    filter
}

/// Whether an include failed because the manifest declares its relation
/// wrong: the target entity or the join column does not exist. Such an
/// include stays unset in the result. Any other error fails the query, as a
/// missing include would look like a row without related rows.
pub fn is_misdeclared_relation(code: &str) -> bool {
    matches!(
        code,
        "ENTITY_NOT_FOUND" | "UNKNOWN_COLUMN" | "INVALID_COLUMN"
    )
}

/// Rows that the includes of one graph query may add, in multiples of the
/// row limit of one query.
const INCLUDE_ROWS_FACTOR: u64 = 10;
/// Megabytes that the includes of one graph query may add, when
/// `PYLON_GRAPH_MAX_MB` is unset.
const DEFAULT_INCLUDE_MB: u64 = 64;

/// What the includes of one graph query may still add to the result. A
/// related row counts once for each parent it is copied to.
pub struct GraphBudget {
    rows_left: u64,
    bytes_left: u64,
    max_rows: u64,
    max_mb: u64,
}

impl GraphBudget {
    pub fn new(max_rows: u64, max_mb: u64) -> Self {
        Self {
            rows_left: max_rows,
            bytes_left: max_mb.saturating_mul(1 << 20),
            max_rows,
            max_mb,
        }
    }

    /// The limits of this server: `PYLON_QUERY_MAX_LIMIT` and
    /// `PYLON_GRAPH_MAX_MB`. A size of 0 falls back to the default.
    pub fn from_env() -> Self {
        let max_mb = std::env::var("PYLON_GRAPH_MAX_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|mb| *mb > 0)
            .unwrap_or(DEFAULT_INCLUDE_MB);
        Self::new(
            pylon_kernel::util::query_max_limit().saturating_mul(INCLUDE_ROWS_FACTOR),
            max_mb,
        )
    }

    fn max_rows_to_read(&self) -> u64 {
        self.rows_left.saturating_add(1)
    }

    /// Counts related rows as they are read. A related row is copied to one
    /// parent at least, so rows that do not fit here do not fit the budget.
    pub fn reader(&self) -> GraphReader {
        GraphReader(Self { ..*self })
    }

    /// Take `rows` rows of `bytes` bytes from the budget. Call this before
    /// the rows are copied.
    pub fn charge(&mut self, rows: u64, bytes: u64) -> Result<(), StorageError> {
        let refuse = |message: String| {
            Err(StorageError {
                code: "GRAPH_TOO_LARGE".into(),
                message,
            })
        };
        if rows > self.rows_left {
            return refuse(format!(
                "The includes add more than {} rows. Select fewer parents, or raise PYLON_QUERY_MAX_LIMIT (the limit is {INCLUDE_ROWS_FACTOR} times that value).",
                self.max_rows
            ));
        }
        if bytes > self.bytes_left {
            return refuse(format!(
                "The includes add more than {} MB. Select fewer parents, or raise PYLON_GRAPH_MAX_MB.",
                self.max_mb
            ));
        }
        self.rows_left -= rows;
        self.bytes_left -= bytes;
        Ok(())
    }
}

/// See [`GraphBudget::reader`].
pub struct GraphReader(GraphBudget);

impl GraphReader {
    /// The most rows a read of related rows needs: one over the budget is
    /// enough to know that they do not fit.
    pub fn max_rows(&self) -> u64 {
        self.0.max_rows_to_read()
    }

    /// Count `row`. An error ends the read.
    pub fn take(&mut self, row: &serde_json::Value) -> Result<(), StorageError> {
        self.0.charge(1, json_size(row))
    }
}

/// About how many bytes `value` takes in memory.
pub fn json_size(value: &serde_json::Value) -> u64 {
    use serde_json::Value;
    let own = std::mem::size_of::<Value>() as u64;
    own + match value {
        Value::String(s) => s.len() as u64,
        Value::Array(items) => items.iter().map(json_size).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| std::mem::size_of::<String>() as u64 + k.len() as u64 + json_size(v))
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::parent_filter;
    use serde_json::json;

    #[test]
    fn graph_parent_filter_preserves_both_bounds_and_other_options() {
        for (nested, top, expected) in [(2, 5, 2), (5, 2, 2), (5, 0, 0), (0, 5, 0)] {
            assert_eq!(
                parent_filter(&json!({
                    "where": {"$limit": nested, "$offset": 3, "$order": {"id": "desc"}, "owner": "a"},
                    "limit": top,
                })),
                json!({"$limit": expected, "$offset": 3, "$order": {"id": "desc"}, "owner": "a"})
            );
        }
        assert_eq!(parent_filter(&json!({})), json!({}));
        assert_eq!(
            parent_filter(&json!({"where": {"$limit": 2}})),
            json!({"$limit": 2})
        );
        assert_eq!(
            parent_filter(&json!({"where": null, "limit": 0})),
            json!({"$limit": 0})
        );
        assert_eq!(
            parent_filter(&json!({"where": {"$limit": "bad"}, "limit": 2})),
            json!({"$limit": 2})
        );
    }
}
