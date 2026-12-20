//! File upload (init, local-put, confirm), Range-aware download, and delete routes (/api/files/*).

#[allow(unused_imports)]
use std::io::Read;

use crate::http_transport::{Header, Method, Response};

use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::*;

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
        // The client names the session it queued the upload in. The file
        // is recorded with the request's user and tenant, so a session
        // that changed since (an org switch, a sign-in as someone else)
        // would give the file to the wrong owner: refuse with 409
        // SESSION_CHANGED before anything is stored. No `expect` (older
        // clients) skips the check.
        let expect = match v.get("expect").filter(|e| !e.is_null()) {
            None => None,
            Some(raw) => match serde_json::from_value::<pylon_sync::SessionExpect>(raw.clone()) {
                Ok(expect) => Some(expect),
                Err(e) => {
                    let err = json_error("INVALID_EXPECT", &format!("expect: {e}"));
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
            },
        };
        if let Some(expect) = expect {
            if !expect.matches(auth_ctx.user_id.as_deref(), auth_ctx.tenant_id.as_deref()) {
                let err = json_error(
                    pylon_sync::SESSION_CHANGED,
                    "The session changed since this upload was queued. Read the session again.",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(409u16)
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
                mt.record_request("POST", 409);
                return None;
            }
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

        let storage = &file_ops.storage;
        let (status, body) = match storage.init_upload(
            filename,
            mime_type,
            size,
            pylon_storage::files::Visibility::from_public(public),
        ) {
            Ok(init) => {
                // Bind the freshly-minted asset to its initiator NOW so the
                // `local-put` byte-receiver can reject a write from any
                // OTHER user, and so a confirmed file can never later be
                // overwritten by a different caller. Without this the
                // owner was only recorded at confirm-time (after the PUT),
                // leaving a window where any authed user who knew/guessed
                // the id could overwrite another user's bytes. Ownership-
                // less backends (Stack0/public S3 — gated by the opaque URL
                // or intentionally public CDN) skip via
                // `requires_owner_check()`.
                let owner_result = if storage.requires_owner_check() {
                    match auth_ctx.user_id.as_ref() {
                        Some(uid) => storage.record_owner(
                            &init.asset_id,
                            &pylon_storage::files::FileOwner {
                                user_id: uid.clone(),
                                tenant_id: auth_ctx.tenant_id.clone(),
                                public,
                            },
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
                        (500u16, json_error("OWNERSHIP_RECORD_FAILED", &e.message))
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
        let requires_owner_check = storage.requires_owner_check();
        let check = if requires_owner_check {
            file_confirm_check(
                &storage.owner_of(&asset_id),
                auth_ctx.user_id.as_deref(),
                auth_ctx.tenant_id.as_deref(),
            )
        } else {
            FileConfirmCheck::Confirm
        };
        // Storage could not say who owns the file: the client tries again.
        if check == FileConfirmCheck::StorageBusy {
            let _ = request.respond(storage_busy(&cors_origin));
            mt.record_request("POST", 503);
            return None;
        }
        if check == FileConfirmCheck::NotFound {
            let err = json_error("NOT_FOUND", "File not found");
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(404u16)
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
            mt.record_request("POST", 404);
            return None;
        }

        let (status, body) = match storage.confirm_upload(&asset_id) {
            Ok(stored) => {
                let upload_max = upload_max_bytes();
                if !upload_size_allowed(stored.size, upload_max) {
                    // S3 binds the admitted size into the upload signature;
                    // this metadata check is defense-in-depth. Destructive
                    // cleanup is safe only after the owner check above has
                    // proven this caller's init-time claim. Public S3 and
                    // Stack0 have no such claim, so a caller-supplied ID
                    // must never be allowed to delete an existing asset.
                    if requires_owner_check {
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
                } else if requires_owner_check {
                    // The init-time owner is authoritative. Rewriting it
                    // here would turn confirmation into an ownership claim.
                    (
                        200u16,
                        serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
                    )
                } else if let Some(uid) = auth_ctx.user_id.as_ref() {
                    // Backends without owner checks serve by URL; the
                    // flag has no effect there.
                    let owner = pylon_storage::files::FileOwner {
                        user_id: uid.clone(),
                        tenant_id: auth_ctx.tenant_id.clone(),
                        public: false,
                    };
                    if let Err(e) = storage.record_owner(&stored.id, &owner) {
                        tracing::error!(
                            file_id = %stored.id,
                            error = %e.message,
                            "Failed to record file owner on confirm"
                        );
                        let _ = storage.delete(&stored.id);
                        (500u16, json_error("OWNERSHIP_RECORD_FAILED", &e.message))
                    } else {
                        (
                            200u16,
                            serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
                        )
                    }
                } else {
                    // Unreachable — we already 401'd above when user_id is None.
                    (500u16, json_error("INTERNAL", "auth lost between checks"))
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
            use std::io::Read;
            let mut bytes: Vec<u8> = Vec::with_capacity(8192);
            let mut limited = request.as_reader().take((upload_max as u64) + 1);
            if let Err(read_err) = limited.read_to_end(&mut bytes) {
                let (status, code, msg) = if read_err.kind() == std::io::ErrorKind::TimedOut {
                    (408u16, "REQUEST_TIMEOUT", "Upload body read timed out")
                } else {
                    (400u16, "INVALID_BODY", "Incomplete upload body")
                };
                let err = json_error(code, msg);
                let response = with_security_headers(
                    Response::from_string(&err)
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
                mt.record_request("PUT", status);
                return None;
            }
            if bytes.len() > upload_max {
                let err = json_error(
                    "PAYLOAD_TOO_LARGE",
                    &format!("Body exceeds upload max of {upload_max} bytes"),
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
            let local = pylon_storage::files::local_from_env();
            // Owner gate: the byte-receiver writes only to an asset bound
            // to the caller at `/api/files/init`. A different owner, no
            // owner (a file server code saved with `store()`), or an
            // unreadable record all refuse, or any signed-in user could
            // overwrite a file whose id they had seen.
            use pylon_storage::files::FileStorage as _;
            let caller = auth_ctx.user_id.clone().unwrap_or_default();
            let prior_owner = local.owner_of(asset_id);
            // `is_unscoped_admin()`, not bare `is_admin`: an admin acting
            // WITHIN a tenant context must stay scoped to the owner check
            // (the #354/#355 access-control rule). Only an admin with NO
            // active tenant may overwrite another user's asset.
            if local_put_owned_by_other(
                &prior_owner,
                &caller,
                auth_ctx.tenant_id.as_deref(),
                auth_ctx.is_unscoped_admin(),
            ) {
                // 404 (not 403) to avoid confirming the asset exists —
                // matches the GET/DELETE owner-mismatch behaviour.
                let err = json_error("NOT_FOUND", "File not found");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(404u16)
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
                mt.record_request("PUT", 404);
                return None;
            }
            let (status, body) = match local.write_bytes(asset_id, &bytes) {
                Ok(()) => (204u16, String::new()),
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
            // Owner check: backends that record ownership (local) must
            // match the requester. Stack0 returns None and we fall
            // through — its API-key gate covers access.
            if storage.requires_owner_check() {
                match storage.owner_of(asset_id) {
                    Ok(Some(owner)) => {
                        // `is_unscoped_admin()`, not bare `is_admin`: an
                        // admin acting within a tenant context stays scoped
                        // to the owner check (#354/#355). Only an admin with
                        // no active tenant may delete another user's asset.
                        if !auth_ctx.is_unscoped_admin()
                            && !file_owner_matches(
                                &owner,
                                auth_ctx.user_id.as_deref(),
                                auth_ctx.tenant_id.as_deref(),
                            )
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
                            mt.record_request("DELETE", 404);
                            return None;
                        }
                    }
                    Ok(None) => {
                        // No owner record — for local backend this means
                        // the file doesn't exist OR predates ownership
                        // tracking. Either way: 404 to avoid leaking
                        // existence.
                        let err = json_error("NOT_FOUND", "File not found");
                        let response = with_security_headers(
                            Response::from_string(&err)
                                .with_status_code(404u16)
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
                        mt.record_request("DELETE", 404);
                        return None;
                    }
                    Err(e) => {
                        tracing::error!(
                            file_id = %asset_id,
                            error = %e.message,
                            "Failed to authorize file deletion"
                        );
                        let err =
                            json_error("FILE_AUTH_FAILED", "Unable to authorize file deletion");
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
                        mt.record_request("DELETE", 500);
                        return None;
                    }
                }
            }
            let (status, body) = match storage.delete(asset_id) {
                Ok(true) => (204u16, String::new()),
                Ok(false) => (404u16, json_error("NOT_FOUND", "File not found")),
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
