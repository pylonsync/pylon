//! File upload (init, local-put, confirm), Range-aware download, and delete routes (/api/files/*).

#[allow(unused_imports)]
use std::io::Read;

use crate::http_transport::{Header, Method, Response};

use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::*;

/// The refusal of an upload request whose `expected_user` is not the caller,
/// or whose `expected_tenant` is not the active organization. Each is a
/// string or null; without the field there is no check.
fn other_session_expected(
    body: &serde_json::Value,
    auth: &pylon_auth::AuthContext,
) -> Option<(u16, String)> {
    let expected = body.get("expected_user").map(|user| match user {
        serde_json::Value::Null => None,
        named => Some(named.as_str().unwrap_or_default()),
    });
    pylon_router::session_changed(expected, auth).or_else(|| {
        let tenant = body.get("expected_tenant")?;
        let same = match &auth.tenant_id {
            Some(active) => tenant.as_str() == Some(active),
            None => tenant.is_null(),
        };
        (!same).then(org_changed)
    })
}

fn org_changed() -> (u16, String) {
    (
        409,
        json_error(
            "SESSION_CHANGED",
            "Another organization is active now. The server changed nothing.",
        ),
    )
}

/// The `expected_user` and `expected_tenant` of an upload URL, in the shape
/// of a request body. An empty value is null.
fn expected_session_of(url: &str) -> serde_json::Value {
    let query = url.split_once('?').map_or("", |(_, query)| query);
    url::form_urlencoded::parse(query.as_bytes())
        .filter(|(name, _)| name == "expected_user" || name == "expected_tenant")
        .map(|(name, value)| {
            let value = Some(value.into_owned()).filter(|v| !v.is_empty());
            (name.into_owned(), serde_json::json!(value))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// `upload_url` with the session that `init`, the body of the init request,
/// expects. The PUT has only bytes, so it gets the same check as init and
/// confirm through its URL.
fn with_expected_session(upload_url: &str, init: &serde_json::Value) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for name in ["expected_user", "expected_tenant"] {
        if let Some(value) = init.get(name) {
            query.append_pair(name, value.as_str().unwrap_or_default());
        }
    }
    let query = query.finish();
    if query.is_empty() {
        return upload_url.to_string();
    }
    let sep = if upload_url.contains('?') { '&' } else { '?' };
    format!("{upload_url}{sep}{query}")
}

/// The answer for an upload `asset_id` that is not of the caller. The same
/// user with another active organization gets 409: the client sends the
/// request again when the first organization is active. Any other caller does
/// not learn that the file exists.
fn not_your_upload(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    auth: &pylon_auth::AuthContext,
) -> (u16, String) {
    match owner {
        Ok(Some(owner)) if Some(owner.user_id.as_str()) == auth.user_id.as_deref() => org_changed(),
        _ => (404, json_error("NOT_FOUND", "File not found")),
    }
}

pub(super) fn try_handle(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    mut request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let file_ops = &ctx.file_ops;
    let mt = &ctx.metrics;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let auth_ctx = &authed.auth_ctx;

    // --- File upload: 3-step flow (init → client PUT → confirm) ---
    //
    // A direct-to-S3 flow so large upload bytes never buffer in pylon's
    // process (the source of OOMs):
    //
    //   1. POST /api/files/init  →  {uploadUrl, assetId, cdnUrl}
    //   2. client PUTs raw bytes to uploadUrl (S3 for Stack0,
    //      pylon's `/api/files/local-put/<id>` for local)
    //   3. POST /api/files/confirm {assetId}  →  {id, url, size}
    //
    // Bytes never transit pylon's process for Stack0. Local backend
    // still receives bytes via PUT, but as a single binary stream
    // (no multipart parsing overhead).

    // POST /api/files/init — step 1.
    if url == "/api/files/init" && method == Method::Post {
        if auth_ctx.user_id.is_none() {
            let err = json_error(
                "AUTH_REQUIRED",
                "/api/files/init requires an authenticated session",
            );
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", 401);
            return None;
        }
        use std::io::Read;
        let mut body_bytes = Vec::new();
        if let Err(read_err) = request
            .as_reader()
            .take(64 * 1024)
            .read_to_end(&mut body_bytes)
        {
            let (status, code, msg) = if read_err.kind() == std::io::ErrorKind::TimedOut {
                (408u16, "REQUEST_TIMEOUT", "Request body read timed out")
            } else {
                (400u16, "INVALID_BODY", "Incomplete request body")
            };
            let err = json_error(code, msg);
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", status);
            return None;
        }
        let body_str = String::from_utf8_lossy(&body_bytes);
        let v: serde_json::Value = match serde_json::from_str(&body_str) {
            Ok(v) => v,
            Err(e) => {
                let err = json_error("INVALID_JSON", &e.to_string());
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 400);
                return None;
            }
        };
        if let Some((status, err)) = other_session_expected(&v, auth_ctx) {
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", status);
            return None;
        }
        let filename = v["filename"].as_str().unwrap_or("upload");
        // The declared type is stored and later sent as a header, so
        // it must be a plain `type/subtype` (no line breaks, which would
        // add headers of the uploader's choosing to every download).
        let mime_type = match pylon_storage::files::normalize_media_type(
            v["mimeType"].as_str().unwrap_or("application/octet-stream"),
        ) {
            Some(t) => t,
            None => {
                let err = json_error(
                    "INVALID_MIME_TYPE",
                    "mimeType must be a media type such as image/png",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 400);
                return None;
            }
        };
        let mime_type = mime_type.as_str();
        let size = v["size"].as_u64().unwrap_or(0) as usize;
        let public = match parse_file_visibility(&v["visibility"]) {
            Ok(public) => public,
            Err(message) => {
                let err = json_error("INVALID_VISIBILITY", message);
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 400);
                return None;
            }
        };

        // Enforce upload-max BEFORE handing out the URL. S3 binds this
        // declared size into the presigned PUT's Content-Length, while
        // Stack0 enforces its own limits server-side. Confirmation still
        // checks stored metadata as defense-in-depth across backends.
        let upload_max = upload_max_bytes();
        if size > upload_max {
            let err = json_error(
                "PAYLOAD_TOO_LARGE",
                &format!("size {size} exceeds upload max of {upload_max}"),
            );
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(413u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", 413);
            return None;
        }

        let user = auth_ctx.user_id.as_deref().unwrap_or_default();
        if let Err(retry_after) = upload_starts().check(user) {
            let err = json_error(
                "RATE_LIMITED",
                &format!("You can start {UPLOADS_PER_HOUR} uploads in an hour. Try again later."),
            );
            let _ =
                request.respond(upload_answer(429, &err, cors_origin).with_header(
                    Header::from_bytes("Retry-After", retry_after.to_string()).unwrap(),
                ));
            mt.record_request("POST", 429);
            return None;
        }

        let storage = &file_ops.storage;
        let (status, body) = match storage.init_upload(
            filename,
            mime_type,
            size,
            pylon_storage::files::Visibility::from_public(public),
        ) {
            Ok(mut init) => {
                if storage.accepts_local_put() {
                    init.upload_url = with_expected_session(&init.upload_url, &v);
                }
                // Bind the freshly-minted asset to its initiator NOW so the
                // `local-put` byte-receiver can reject a write from any
                // OTHER user, and so a confirmed file can never later be
                // overwritten or deleted by a different caller.
                let owner_result = if storage.tracks_owners() {
                    match auth_ctx.user_id.as_ref() {
                        Some(uid) => storage.begin_upload(
                            &init.asset_id,
                            &pylon_storage::files::FileOwner {
                                user_id: uid.clone(),
                                tenant_id: auth_ctx.tenant_id.clone(),
                                public,
                            },
                            size as u64,
                        ),
                        None => Err(pylon_storage::files::FileStorageError {
                            code: "INTERNAL".into(),
                            message: "auth lost between checks".into(),
                        }),
                    }
                } else {
                    Ok(())
                };

                match owner_result {
                    Ok(()) => (
                        200u16,
                        serde_json::to_string(&init).unwrap_or_else(|_| "{}".into()),
                    ),
                    Err(e) => {
                        tracing::error!(
                            file_id = %init.asset_id,
                            error = %e.message,
                            "Failed to bind file owner at init"
                        );
                        let _ = storage.delete(&init.asset_id);
                        match upload_refusal(&e) {
                            Some(status) => (status, json_error(&e.code, &e.message)),
                            None => (500u16, json_error("OWNERSHIP_RECORD_FAILED", &e.message)),
                        }
                    }
                }
            }
            Err(e) => (500u16, json_error(&e.code, &e.message)),
        };
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Origin",
                        cors_origin.as_bytes().to_vec(),
                    )
                    .unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("POST", status);
        return None;
    }

    // POST /api/files/confirm — step 3. Ownership-tracking backends only
    // allow the exact init-time user + tenant to complete the upload.
    if url == "/api/files/confirm" && method == Method::Post {
        if auth_ctx.user_id.is_none() {
            let err = json_error(
                "AUTH_REQUIRED",
                "/api/files/confirm requires an authenticated session",
            );
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", 401);
            return None;
        }
        use std::io::Read;
        let mut body_bytes = Vec::new();
        if let Err(read_err) = request
            .as_reader()
            .take(64 * 1024)
            .read_to_end(&mut body_bytes)
        {
            let (status, code, msg) = if read_err.kind() == std::io::ErrorKind::TimedOut {
                (408u16, "REQUEST_TIMEOUT", "Request body read timed out")
            } else {
                (400u16, "INVALID_BODY", "Incomplete request body")
            };
            let err = json_error(code, msg);
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", status);
            return None;
        }
        let body_str = String::from_utf8_lossy(&body_bytes);
        let v: serde_json::Value = match serde_json::from_str(&body_str) {
            Ok(v) => v,
            Err(e) => {
                let err = json_error("INVALID_JSON", &e.to_string());
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 400);
                return None;
            }
        };
        if let Some((status, err)) = other_session_expected(&v, auth_ctx) {
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", status);
            return None;
        }
        let asset_id = match v["assetId"].as_str() {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => {
                let err = json_error("MISSING_ASSET_ID", "Body must include `assetId`");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 400);
                return None;
            }
        };

        let storage = &file_ops.storage;
        let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
        // Only the user and org that started the upload confirm it. No admin
        // bypass: confirming must not become a way to take a file over.
        let tracks_owners = storage.tracks_owners();
        if tracks_owners && !matches!(caller_owns_file(storage, &asset_id, auth_ctx), Ok(true)) {
            let (status, err) = not_your_upload(&storage.owner_of(&asset_id), auth_ctx);
            let _ = request.respond(upload_answer(status, &err, cors_origin));
            mt.record_request("POST", status);
            return None;
        }

        let (status, body) = match storage.confirm_upload(&asset_id) {
            Ok(stored) => {
                let upload_max = upload_max_bytes();
                if !upload_size_allowed(stored.size, upload_max) {
                    // S3 binds the admitted size into the upload signature;
                    // this metadata check is defense-in-depth. Destructive
                    // cleanup is safe only after the owner check above has
                    // proven this caller's init-time claim. Without one, a
                    // caller-supplied ID must never delete an existing asset.
                    if tracks_owners {
                        if let Err(e) = storage.delete(&stored.id) {
                            tracing::error!(
                                file_id = %stored.id,
                                error = %e.message,
                                "Failed to delete oversized upload"
                            );
                        }
                    }
                    (
                        413u16,
                        json_error(
                            "PAYLOAD_TOO_LARGE",
                            &format!(
                                "actual size {} exceeds upload max of {upload_max}",
                                stored.size
                            ),
                        ),
                    )
                } else {
                    // The init-time owner is authoritative. Rewriting it
                    // here would turn confirmation into an ownership claim.
                    (
                        200u16,
                        serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
                    )
                }
            }
            Err(e) => (500u16, json_error(&e.code, &e.message)),
        };
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Origin",
                        cors_origin.as_bytes().to_vec(),
                    )
                    .unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("POST", status);
        return None;
    }

    // PUT /api/files/local-put/<id> — local backend's byte
    // receiver. Stack0 callers PUT to S3 directly so this path
    // only fires for the local backend. Auth required so an
    // unauth'd attacker can't spam disk writes.
    if method == Method::Put {
        if let Some(rest) = url.strip_prefix("/api/files/local-put/") {
            let asset_id = rest.split('?').next().unwrap_or(rest);
            // Only the local backend receives bytes here. With S3 or
            // Stack0 active, uploads go to the provider; without this,
            // any signed-in user could fill the machine's disk.
            if !file_ops.storage.accepts_local_put() {
                let err = json_error("NOT_FOUND", "Not found");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(404u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("PUT", 404);
                return None;
            }
            // Before the ownership check: a file of the user who was signed
            // in is "not found" for the user who is signed in now.
            if let Some((status, err)) = other_session_expected(&expected_session_of(url), auth_ctx)
            {
                let _ = request.respond(upload_answer(status, &err, cors_origin));
                mt.record_request("PUT", status);
                return None;
            }
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "PUT /api/files/local-put requires an authenticated session",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(401u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("PUT", 401);
                return None;
            }
            let upload_max = upload_max_bytes();
            if let Some(declared) = request.body_length() {
                if declared > upload_max {
                    let err = json_error(
                        "PAYLOAD_TOO_LARGE",
                        &format!("Content-Length {declared} exceeds upload max of {upload_max}"),
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(413u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            )
                            .with_header(
                                Header::from_bytes(
                                    "Access-Control-Allow-Origin",
                                    cors_origin.as_bytes().to_vec(),
                                )
                                .unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request("PUT", 413);
                    return None;
                }
            }
            let local = pylon_storage::files::local_from_env();
            // Owner gate: the byte-receiver writes only to an asset bound
            // to the caller at `/api/files/init`. A different owner, no
            // owner (a file server code saved with `store()`), or an
            // unreadable record all refuse, or any signed-in user could
            // overwrite a file whose id they had seen. It runs before the
            // body is read.
            use pylon_storage::files::FileStorage as _;
            let caller = auth_ctx.user_id.clone().unwrap_or_default();
            let prior_owner = local.owner_of(asset_id);
            // `is_unscoped_admin()`, not bare `is_admin`: an admin acting
            // WITHIN a tenant context must stay scoped to the owner check
            // (the #354/#355 access-control rule). Only an admin with NO
            // active tenant may overwrite another user's asset.
            let replace = auth_ctx.is_unscoped_admin();
            if local_put_owned_by_other(
                &prior_owner,
                &caller,
                auth_ctx.tenant_id.as_deref(),
                replace,
            ) {
                let (status, err) = not_your_upload(&prior_owner, auth_ctx);
                let _ = request.respond(upload_answer(status, &err, cors_origin));
                mt.record_request("PUT", status);
                return None;
            }
            let Some(_slot) = UploadSlot::acquire(&caller) else {
                let err = json_error(
                    "TOO_MANY_UPLOADS",
                    &format!(
                        "You send {MAX_UPLOADS_AT_ONCE} files at the same time, which is the limit."
                    ),
                );
                let _ = request.respond(
                    upload_answer(429, &err, cors_origin)
                        .with_header(Header::from_bytes("Retry-After", "5").unwrap()),
                );
                mt.record_request("PUT", 429);
                return None;
            };
            let declared = request.body_length().map(|n| n as u64);
            let received = local.receive(
                asset_id,
                request.as_reader(),
                declared,
                upload_max as u64,
                replace,
            );
            use pylon_storage::local_uploads::UploadError;
            let (status, body) = match received {
                Ok(_) => (204u16, String::new()),
                Err(UploadError::Read(e)) if e.kind() == std::io::ErrorKind::TimedOut => (
                    408,
                    json_error("REQUEST_TIMEOUT", "Upload body read timed out"),
                ),
                Err(UploadError::Read(_)) => {
                    (400, json_error("INVALID_BODY", "Incomplete upload body"))
                }
                Err(UploadError::TooLarge) => (
                    413,
                    json_error(
                        "PAYLOAD_TOO_LARGE",
                        &format!("Body exceeds upload max of {upload_max} bytes"),
                    ),
                ),
                Err(UploadError::Storage(e)) => (
                    upload_refusal(&e).unwrap_or(500),
                    json_error(&e.code, &e.message),
                ),
            };
            let _ = request.respond(upload_answer(status, &body, cors_origin));
            mt.record_request("PUT", status);
            return None;
        }
    }

    // DELETE /api/files/<assetId> — owner-gated delete that
    // routes through the active backend.
    if method == Method::Delete {
        if let Some(rest) = url.strip_prefix("/api/files/") {
            let asset_id = rest.split('?').next().unwrap_or(rest);
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "DELETE /api/files requires an authenticated session",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(401u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("DELETE", 401);
                return None;
            }
            let storage = &file_ops.storage;
            let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
            // `is_unscoped_admin()`, not bare `is_admin`: an admin acting
            // within a tenant context stays scoped to the owner check. A
            // backend that keeps no owners leaves deletes to that admin.
            // Someone else's file answers like one that does not exist.
            let allowed = if auth_ctx.is_unscoped_admin() {
                Ok(true)
            } else if storage.tracks_owners() {
                caller_owns_file(storage, asset_id, auth_ctx)
            } else {
                Ok(false)
            };
            let (status, body) = match allowed.map(|ok| ok.then(|| storage.delete(asset_id))) {
                Ok(Some(Ok(true))) => (204u16, String::new()),
                Ok(Some(Ok(false)) | None) => (404u16, json_error("NOT_FOUND", "File not found")),
                Ok(Some(Err(e))) => (500u16, json_error(&e.code, &e.message)),
                Err(e) => {
                    tracing::error!(
                        file_id = %asset_id,
                        error = %e.message,
                        "Failed to authorize file deletion"
                    );
                    (
                        500u16,
                        json_error("FILE_AUTH_FAILED", "Unable to authorize file deletion"),
                    )
                }
            };
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("DELETE", status);
            return None;
        }
    }

    // GET /api/files/<id> — retrieve a file. For backends with a
    // CDN URL (Stack0), 302-redirect to it so bytes go direct
    // from the CDN to the client. For local backend, stream the
    // bytes from disk through pylon. Owner check enforced for
    // backends that require it.
    if method == Method::Get {
        if let Some(rest) = url.strip_prefix("/api/files/") {
            let asset_id = rest.split('?').next().unwrap_or(rest);
            // Skip the reserved sub-paths handled separately above
            // (e.g. /api/files/init, /api/files/confirm,
            // /api/files/local-put/...).
            let is_reserved =
                asset_id == "init" || asset_id == "confirm" || asset_id.starts_with("local-put/");
            if !asset_id.is_empty() && !is_reserved {
                // Signed URL (ctx.files.signedUrl): a valid, unexpired
                // HMAC over (asset_id, exp) authorizes the read WITHOUT a
                // session or owner match — server functions mint these
                // behind app-side authorization (e.g. an organizer
                // reviewing a speaker's upload gets a URL from a
                // membership-gated function). Invalid or expired
                // signatures fall through to the ordinary auth + owner
                // path rather than erroring, so an owner's stale link
                // still serves and nothing new becomes enumerable.
                let signed_ok = url
                    .split_once('?')
                    .and_then(|(_, q)| crate::file_urls::sig_params(q))
                    .map(|(sig, exp)| crate::file_urls::verify(asset_id, &exp, &sig))
                    .unwrap_or(false);
                let storage = &file_ops.storage;
                let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
                // Ownership-tracking backends: read the owner once. A file
                // its uploader marked public (`visibility: "public"` at
                // /api/files/init) is served to anyone, signed in or not.
                let owner_lookup = if !signed_ok && storage.requires_owner_check() {
                    Some(storage.owner_of(asset_id))
                } else {
                    None
                };
                let public_ok = owner_lookup.as_ref().is_some_and(file_is_public);
                // Storage could not say who owns the file: refuse for now
                // and ask the client to try again, instead of a 404.
                if owner_lookup.as_ref().is_some_and(file_owner_unavailable) {
                    let _ = request.respond(storage_busy(&cors_origin));
                    mt.record_request("GET", 503);
                    return None;
                }
                if !signed_ok && !public_ok && auth_ctx.user_id.is_none() {
                    let err = json_error(
                        "AUTH_REQUIRED",
                        "GET /api/files requires an authenticated session",
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(401u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            )
                            .with_header(
                                Header::from_bytes(
                                    "Access-Control-Allow-Origin",
                                    cors_origin.as_bytes().to_vec(),
                                )
                                .unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request("GET", 401);
                    return None;
                }
                // Owner check for backends that track ownership. FAIL
                // CLOSED: serve only when the asset has a recorded owner
                // that matches the caller. Previously this denied only on
                // a present-but-mismatched owner and fell through (served
                // the bytes) when owner_of returned Ok(None) — no owner
                // recorded, e.g. a file written via local-put before
                // /confirm, or any store()'d file — or Err (unreadable
                // sidecar). That let any authenticated user read those
                // assets (IDOR). The sibling DELETE handler already fails
                // closed on Ok(None); GET now matches it.
                // `is_unscoped_admin()`, not bare `is_admin`: an admin
                // acting within a tenant context stays scoped to the owner
                // check (#354/#355). Only an admin with no active tenant
                // gets the cross-owner read bypass.
                if !signed_ok
                    && !public_ok
                    && storage.requires_owner_check()
                    && !auth_ctx.is_unscoped_admin()
                {
                    let owned_by_caller = owner_lookup.as_ref().is_some_and(|lookup| {
                        file_read_authorized(
                            lookup,
                            auth_ctx.user_id.as_deref(),
                            auth_ctx.tenant_id.as_deref(),
                        )
                    });
                    if !owned_by_caller {
                        {
                            let err = json_error("NOT_FOUND", "File not found");
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(404u16)
                                    .with_header(
                                        Header::from_bytes("Content-Type", "application/json")
                                            .unwrap(),
                                    )
                                    .with_header(
                                        Header::from_bytes(
                                            "Access-Control-Allow-Origin",
                                            cors_origin.as_bytes().to_vec(),
                                        )
                                        .unwrap(),
                                    ),
                            );
                            let _ = request.respond(response);
                            mt.record_request("GET", 404);
                            return None;
                        }
                    }
                }
                // CDN-backed backends: 302 redirect to direct_url so
                // bytes never transit pylon. Pre-0.3.91 pylon's
                // get() proxied bytes through the process — a
                // 30MB asset doubled memory pressure for no reason.
                match storage.direct_url(asset_id) {
                    Ok(Some(target)) => {
                        let response = with_security_headers(
                            Response::from_string("")
                                .with_status_code(302u16)
                                .with_header(
                                    Header::from_bytes("Location", target.as_bytes().to_vec())
                                        .unwrap(),
                                )
                                .with_header(
                                    Header::from_bytes(
                                        "Access-Control-Allow-Origin",
                                        cors_origin.as_bytes().to_vec(),
                                    )
                                    .unwrap(),
                                ),
                        );
                        let _ = request.respond(response);
                        mt.record_request("GET", 302);
                        return None;
                    }
                    Ok(None) => {}
                    Err(e) if e.is_unavailable() => {
                        let _ = request.respond(storage_busy(&cors_origin));
                        mt.record_request("GET", 503);
                        return None;
                    }
                    Err(e) => {
                        let err = json_error(&e.code, &e.message);
                        let response = with_security_headers(
                            Response::from_string(&err)
                                .with_status_code(500u16)
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                                )
                                .with_header(
                                    Header::from_bytes(
                                        "Access-Control-Allow-Origin",
                                        cors_origin.as_bytes().to_vec(),
                                    )
                                    .unwrap(),
                                ),
                        );
                        let _ = request.respond(response);
                        mt.record_request("GET", 500);
                        return None;
                    }
                }
                // No direct URL — local backend. Stream the bytes.
                //
                // Served through the same responder as `public/`, which
                // answers a Range request with 206 and always advertises
                // Accept-Ranges. Mobile browsers range-request media
                // before playing and refuse a 200; desktop tolerates it,
                // which hides the problem until someone opens a phone.
                //
                // A public file is the same bytes for every reader, so
                // shared caches may keep it.
                let cache = if public_ok {
                    public_file_cache_control()
                } else {
                    "private, max-age=0, must-revalidate".to_string()
                };
                let etag = storage.entity_tag(asset_id);
                if crate::frontend::client_has_current_copy(&request, etag.as_deref()) {
                    if let Some(etag) = etag.as_deref() {
                        mt.record_request("GET", 304);
                        crate::frontend::respond_not_modified(request, etag, &cache, &cors_origin);
                        return None;
                    }
                }
                // A backend whose bytes are a file on this machine hands
                // over the handle, so the response streams from disk.
                // Other backends return the bytes in memory.
                type Body = Box<dyn ReadSeek>;
                let opened: Result<(Body, usize), pylon_storage::files::FileStorageError> =
                    match storage.open(asset_id) {
                        Some(Ok((file, length))) => usize::try_from(length)
                            .map(|length| (Box::new(file) as Body, length))
                            .map_err(|_| pylon_storage::files::FileStorageError {
                                code: "READ_FAILED".into(),
                                message: "File is too large".into(),
                            }),
                        Some(Err(e)) => Err(e),
                        None => storage.get(asset_id).map(|content| {
                            let length = content.len();
                            (Box::new(std::io::Cursor::new(content)) as Body, length)
                        }),
                    };
                match opened {
                    Ok((body, length)) => {
                        let ct = stored_content_type(storage, asset_id);
                        mt.record_request("GET", 200);
                        crate::frontend::respond_user_file(
                            request,
                            body,
                            length,
                            &ct,
                            &cache,
                            etag.as_deref(),
                            &cors_origin,
                        );
                        return None;
                    }
                    Err(e) => {
                        let (status, body) = if e.code == "NOT_FOUND" {
                            (404u16, json_error("NOT_FOUND", "File not found"))
                        } else {
                            (500u16, json_error(&e.code, &e.message))
                        };
                        let response = with_security_headers(
                            Response::from_string(&body)
                                .with_status_code(status)
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                                )
                                .with_header(
                                    Header::from_bytes(
                                        "Access-Control-Allow-Origin",
                                        cors_origin.as_bytes().to_vec(),
                                    )
                                    .unwrap(),
                                ),
                        );
                        let _ = request.respond(response);
                        mt.record_request("GET", status);
                        return None;
                    }
                }
            }
        }
    }

    // Deprecated multipart upload — the 3-endpoint flow above replaces
    // it. Returns a clear migration hint so any old client sees a
    // useful error instead of a 404.
    if url == "/api/files/upload" && method == Method::Post {
        let err = json_error(
                "UPLOAD_DEPRECATED",
                "POST /api/files/upload was removed in pylon 0.3.91 — the multipart proxy OOM'd on large uploads. \
                 Use the new 3-step flow: POST /api/files/init → client PUTs bytes to the returned uploadUrl → POST /api/files/confirm. \
                 See https://docs.pylonsync.com/concepts/files.",
            );
        let response = with_security_headers(
            Response::from_string(&err)
                .with_status_code(410u16)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Origin",
                        cors_origin.as_bytes().to_vec(),
                    )
                    .unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("POST", 410);
        return None;
    }

    Some(request)
}

/// Uploads one user may start in an hour, on every backend.
const UPLOADS_PER_HOUR: u32 = 2_000;

fn upload_starts() -> &'static crate::rate_limit::RateLimiter {
    static STARTS: std::sync::OnceLock<crate::rate_limit::RateLimiter> = std::sync::OnceLock::new();
    STARTS.get_or_init(|| crate::rate_limit::RateLimiter::new(UPLOADS_PER_HOUR, 3600))
}

/// Files one user may send to this server at the same time.
const MAX_UPLOADS_AT_ONCE: usize = 32;

/// One running upload of a user. Dropping it frees the place.
struct UploadSlot(String);

static UPLOADING: std::sync::Mutex<Option<std::collections::HashMap<String, usize>>> =
    std::sync::Mutex::new(None);

impl UploadSlot {
    fn acquire(user: &str) -> Option<Self> {
        let mut uploading = UPLOADING.lock().unwrap_or_else(|p| p.into_inner());
        let running = uploading
            .get_or_insert_with(Default::default)
            .entry(user.to_string())
            .or_insert(0);
        if *running >= MAX_UPLOADS_AT_ONCE {
            return None;
        }
        *running += 1;
        Some(Self(user.to_string()))
    }
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        let mut uploading = UPLOADING.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(uploading) = uploading.as_mut() {
            if let Some(running) = uploading.get_mut(&self.0) {
                *running -= 1;
                if *running == 0 {
                    uploading.remove(&self.0);
                }
            }
        }
    }
}

/// The status for an upload that storage refuses, or `None` when storage
/// failed.
fn upload_refusal(e: &pylon_storage::files::FileStorageError) -> Option<u16> {
    use pylon_storage::local_uploads as uploads;
    match e.code.as_str() {
        uploads::TOO_MANY_UPLOADS => Some(429),
        uploads::STORAGE_FULL => Some(507),
        uploads::USER_STORAGE_FULL => Some(413),
        uploads::ALREADY_STORED => Some(409),
        uploads::UPLOAD_EXPIRED => Some(410),
        "NOT_FOUND" => Some(404),
        _ => None,
    }
}

fn upload_answer(status: u16, body: &str, cors_origin: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    with_security_headers(
        Response::from_string(body)
            .with_status_code(status)
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            .with_header(
                Header::from_bytes(
                    "Access-Control-Allow-Origin",
                    cors_origin.as_bytes().to_vec(),
                )
                .unwrap(),
            ),
    )
}

/// 503 for a file read when the storage backend cannot answer for now
/// (rate limited, failing, or not reachable). The file may exist, so this
/// is not a 404, and the client may try again after `Retry-After`.
fn storage_busy(cors_origin: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let err = json_error(
        "STORAGE_UNAVAILABLE",
        "File storage is busy. Try again in a few seconds.",
    );
    with_security_headers(
        Response::from_string(&err)
            .with_status_code(503u16)
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            .with_header(Header::from_bytes("Retry-After", "5").unwrap())
            .with_header(
                Header::from_bytes(
                    "Access-Control-Allow-Origin",
                    cors_origin.as_bytes().to_vec(),
                )
                .unwrap(),
            ),
    )
}
