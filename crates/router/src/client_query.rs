//! The field check of a read whose results go to the browser: a filter, a
//! sort or a lookup on a field the client cannot read would tell its value
//! by which rows match.

use pylon_http::DataError;
use pylon_kernel::AppManifest;

/// A lookup by `field`.
pub fn check_client_lookup(
    manifest: &AppManifest,
    entity: &str,
    field: &str,
) -> Result<(), DataError> {
    crate::require_public_field(manifest, entity, field).map_err(|_| not_public())
}

/// A `where` filter, with its `$order`, `$and` and `$or` parts.
pub fn check_client_filter(
    manifest: &AppManifest,
    entity: &str,
    filter: &serde_json::Value,
) -> Result<(), DataError> {
    crate::validate_public_filter(manifest, entity, filter).map_err(|_| not_public())
}

/// A graph query, `{ Entity: { where, include } }`, with every include.
pub fn check_client_graph(
    manifest: &AppManifest,
    query: &serde_json::Value,
) -> Result<(), DataError> {
    for (entity, options) in query.as_object().into_iter().flatten() {
        crate::routes::queries::validate_public_graph(manifest, entity, options)
            .and_then(|()| {
                crate::routes::queries::validate_public_includes(manifest, entity, options)
            })
            .map_err(|_| not_public())?;
    }
    Ok(())
}

fn not_public() -> DataError {
    DataError {
        code: "FIELD_NOT_PUBLIC".into(),
        message: "This read filters, sorts or looks up by a field that clients cannot read. \
                  Read it in a function, or use serverData.unsafe when the value does not come \
                  from the visitor."
            .into(),
    }
}
